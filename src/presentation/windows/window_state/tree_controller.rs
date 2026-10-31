use super::WindowState;
use super::tree_view_state::NodeHandle;
use crate::application::job_manager::{ExpansionTarget, TreeExpansionProducer};
use crate::domain::FileSystem;
use crate::domain::auth::ServiceType;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::virtual_path::VirtualPath;
use crate::domain::watcher::FsEvent;
use crate::infrastructure::async_utils::block_on_async;
use crate::infrastructure::onedrive_filesystem::{OneDriveFileSystem, OneDriveType};
use crate::presentation::components::specs::TreeViewOperation;
use crate::presentation::windows::window_state::DirectoryListingController;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

// The pseudo roots, sites and placeholder paths of SharePoint / OneDrive have the pseudo file
// system (#608/#609) as their single source of definition; they are re-exported so that the
// enumeration side (the FS) and the detection side (presentation) do not drift apart.
pub use crate::infrastructure::onedrive_root_filesystem::{
    ONEDRIVE_BUSINESS_PATH, ONEDRIVE_PERSONAL_PATH, ONEDRIVE_ROOT_PATH,
};
pub use crate::infrastructure::sharepoint_root_filesystem::{
    SHAREPOINT_ROOT_PATH, SHAREPOINT_SITE_PREFIX,
};

fn site_display_name(site_url: &str) -> &str {
    site_url.rsplit('/').next().unwrap_or(site_url)
}

/// How far fetching the children of a tree node is allowed to go (#1306).
///
/// The default [`ChildLoad::IfMissing`] means "fetch only when not loaded yet"; it is needed for
/// the lazy loading of ▶ and to prevent a double fetch on re-expansion. [`ChildLoad::Reload`]
/// **fetches again even when already loaded**. A file system without directory watching
/// (#537) — cloud, connection file system, archive — sends no event when the contents of a
/// folder change, so this is the only way to follow the change.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChildLoad {
    /// Fetch the children only when they are not loaded yet.
    IfMissing,
    /// Fetch the children again even when they are already loaded.
    Reload,
}

/// Whether to expand the section headings (`drives://` / `cloud://` etc.) while walking the
/// ancestor chain (#659 / #1752).
///
/// **This expresses two ways of calling the same function in one place.** Following navigation and
/// the user explicitly pressing "Expand to Current Folder" differ only in how a section is
/// treated, and the treatment is the opposite. Writing two separate functions would duplicate
/// even the ancestor resolution (the async-load retry, the synchronous expansion of SharePoint,
/// the one-time limit on re-fetching) and leave room for fixing only one of them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SectionExpansion {
    /// Do not touch. **Following navigation takes this one** — expanding every time would
    /// overwrite the persisted collapse state of #659, and "Drives" would always be
    /// re-expanded for the default current folder `C:\`.
    Keep,
    /// Expand. **Only when the user explicitly asks for it** (#1752).
    Expand,
}

pub struct TreeController;

impl TreeController {
    pub fn find_tree_item_by_virtual_path(
        state: &WindowState,
        vpath: &VirtualPath,
    ) -> Option<NodeHandle> {
        let matches: Vec<NodeHandle> = state
            .ui
            .tree_view_state
            .item_map
            .iter()
            .filter(|(_, p)| *p == vpath)
            .map(|(node, _)| *node)
            .collect();
        if matches.len() <= 1 {
            return matches.first().copied();
        }
        // The same folder can be registered in both the Pinned / synced folder sections and the
        // real hierarchy (#657. The Desktop and similar default pins also overlap with the one under
        // Home. #1508: the child `C:\Users\x\OneDrive` of a synced folder also overlaps with the
        // real hierarchy "Drives -> C: -> Users -> x -> OneDrive").
        // Depending on the iteration order of a HashMap would make the selection sync jump to a
        // different node on each run, so the choice is made deterministic in this order:
        // 1) keep the currently selected node if it matches (so that the re-sync right after a
        //    click on a pin does not move the selection from the pin to the real hierarchy)
        // 2) prefer a node that is not under the Pinned / synced folder sections (the real
        //    hierarchy side)
        // 3) among equals, the smallest handle
        let tv = state.ui.tree_view_state.view.as_ref();
        if let Some(tv) = tv
            && let Some(selected) = tv.selected_node()
            && matches.contains(&selected)
        {
            return Some(selected);
        }
        let mut section_descendants: std::collections::HashSet<NodeHandle> =
            std::collections::HashSet::new();
        if let Some(tv) = tv {
            for root_path in [
                crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
                crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH,
            ] {
                let root_vpath = VirtualPath::Physical(PathBuf::from(root_path));
                if let Some((root, _)) = state
                    .ui
                    .tree_view_state
                    .item_map
                    .iter()
                    .find(|(_, p)| **p == root_vpath)
                {
                    section_descendants
                        .extend(Self::collect_descendant_tree_handles(tv.as_ref(), *root));
                }
            }
        }
        Self::pick_preferring_outside(&matches, &section_descendants)
    }

    /// From the duplicate candidates, picks the smallest handle, preferring one that is not under
    /// a section (`excluded`). If every candidate is under a section, the smallest among them.
    fn pick_preferring_outside(
        matches: &[NodeHandle],
        excluded: &std::collections::HashSet<NodeHandle>,
    ) -> Option<NodeHandle> {
        matches
            .iter()
            .copied()
            .filter(|h| !excluded.contains(h))
            .min()
            .or_else(|| matches.iter().copied().min())
    }

    /// Backward compatibility: converts a PathBuf to a VirtualPath and searches
    pub fn find_tree_item_by_path(state: &WindowState, path: &Path) -> Option<NodeHandle> {
        let vpath = VirtualPath::from_string(&path.to_string_lossy());
        Self::find_tree_item_by_virtual_path(state, &vpath)
    }

    /// Makes the expansion and selection of the tree follow the current location of the active
    /// pane (following navigation).
    ///
    /// **Section headings are not touched.** For the reason see [`SectionExpansion::Keep`]. When
    /// the user explicitly says "Expand to Current Folder", use [`Self::reveal_current_path`].
    pub fn sync_tree_with_current_path(state: &mut WindowState, hwnd: HWND) {
        Self::sync_tree_to_current(state, hwnd, SectionExpansion::Keep);
    }

    /// Opens the tree until the current folder is visible (#1752. The "Expand to Current Folder"
    /// item of the blank-area menu and the `tree-reveal-current` command).
    ///
    /// The only difference from [`Self::sync_tree_with_current_path`] is that it **expands the
    /// section headings**. The following side does not touch the sections so that "navigation does
    /// not overwrite the collapse setting" (#659), but this operation is pressed by the user for
    /// exactly that purpose, so it may open them.
    ///
    /// **Without this split it would not pair with "Collapse All".** Confirmed on a real machine:
    /// when the following side is called right after `tree-collapse-all`, the ancestors `C:\` /
    /// `C:\Windows` get an expansion mark but `drives://` stays collapsed, so **nothing happens
    /// on screen** (the `nMax` of the vertical scroll stayed at 240).
    ///
    /// The async-load retry (via `pending_selection_path`) calls the following side, but that
    /// never collapses again — opening a section is one-way, and `Keep` does not close what was
    /// opened.
    pub fn reveal_current_path(state: &mut WindowState, hwnd: HWND) {
        Self::sync_tree_to_current(state, hwnd, SectionExpansion::Expand);
    }

    /// Whether the tree selection is locked (#1898).
    ///
    /// The convention while locked (`docs/dev/specs/ui/treeview.md`, "Selection lock"):
    /// - The selection moves but the active pane does not navigate. Navigation is Enter
    ///   (`ILVN_ITEM_ACTIVATED`).
    /// - The tree does not follow the navigation of the pane (`TreeViewPanel::on_url_changed`
    ///   stops).
    /// - BackSpace only moves the selection to the parent node in the tree.
    /// - The target of commands stays the tree selection (the visible highlight), as before.
    pub fn is_locked(state: &WindowState) -> bool {
        state.ui.tree_view_state.locked
    }

    /// Sets or clears the lock. Returns `true` when the state changed. It neither shows a toast nor
    /// updates the status bar — the user's toggle is [`Self::toggle_lock`], and a route that
    /// silently clears the lock, such as the release when the tree is hidden, calls this
    /// directly.
    ///
    /// **When clearing, it realigns to the current location.** Following was stopped while
    /// locked, so the selection stays on the node chosen during the lock. Left as is, the usual
    /// premise "selection = current location" would stay broken (the realignment runs under
    /// `ignore_selection_change`, so no navigation happens).
    ///
    /// When setting, it discards a suspended following (the `pending_selection_path` waiting for
    /// an async load). If kept, the arrival of the children would resume
    /// `sync_tree_with_current_path` and take away the locked selection.
    pub fn set_locked(state: &mut WindowState, hwnd: HWND, on: bool) -> bool {
        if state.ui.tree_view_state.locked == on {
            return false;
        }
        state.ui.tree_view_state.locked = on;
        if on {
            state.ui.tree_view_state.pending_selection_path = None;
        } else {
            Self::sync_tree_with_current_path(state, hwnd);
        }
        true
    }

    /// Silently clears the lock when its target is gone (#1898). No toast is shown; only the
    /// status bar's "Tree locked" is cleared. There are 2 routes that call it:
    ///
    /// - **When the tree is hidden** (the [Folder Tree] item of the menu, applying the settings).
    ///   If only the lock remained while there is no tree, the status bar would keep reporting the
    ///   state of a component that cannot be seen. The same treatment as dismissing the filter
    ///   (`OmnibarController::dismiss_tree_filter_for_hidden_tree`).
    /// - **When the tree model is rebuilt** (`MainWindowInitializer::rebuild_tree_roots`).
    ///   The rebuild discards the nodes together with `item_map`, so the locked selection
    ///   disappears. The rebuilt tree has loaded only shallow levels, so re-selecting by path
    ///   hardly succeeds. If the lock stayed, Enter and the tree-targeted commands would do nothing
    ///   in a tree without a selection.
    ///
    /// Unlike [`Self::set_locked`], it does not realign to the current location — on both routes
    /// the immediately following `PanelHost::reload` → `TreeViewPanel::on_url_changed` (which no
    /// longer passes through, since the lock is cleared) realigns. Realigning a hidden tree here
    /// would not be visible.
    pub fn release_lock_without_realign(state: &mut WindowState) {
        if std::mem::take(&mut state.ui.tree_view_state.locked) {
            super::StatusUiController::update_status_info(state);
        }
    }

    /// Toggles the lock (`toggle-tree-lock`, #1898). Announces the toggle with a toast and makes
    /// the status bar's "Tree locked" follow.
    ///
    /// **It does nothing unless the tree is shown.** `enabled: is_tree_visible` takes effect only
    /// for the display of the menu and the palette and for the check right before a `steps`
    /// execution; an execution arriving from `[keybindings]` does not look at whether it is
    /// allowed. Locking a hidden tree would make the re-shown tree appear locked without having
    /// been aligned to the current location (the realignment on re-show passes through while
    /// locked). The merge point of `WM_COMMAND` has the same gatekeeper
    /// (`command_handler::TREE_VISIBLE_COMMANDS`, #2742). The check here is for direct calls that
    /// do not pass the merge point, such as tests.
    pub fn toggle_lock(state: &mut WindowState, hwnd: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;

        if !state.ui.layout_state.show_tree_view || state.ui.tree_view_state.view.is_none() {
            return;
        }
        let on = !Self::is_locked(state);
        Self::set_locked(state, hwnd, on);
        if let Some(toast) = &mut state.ui.toast_manager {
            let message = if on {
                crate::fl!("toast-tree-lock-on")
            } else {
                crate::fl!("toast-tree-lock-off")
            };
            toast.show(ToastOptions::info(message));
        }
        super::StatusUiController::update_status_info(state);
        super::StatusUiController::update_command_states(state);
    }

    fn sync_tree_to_current(state: &mut WindowState, hwnd: HWND, sections: SectionExpansion) {
        let current_vpath = state.ui.pane_manager.panes[state.ui.pane_manager.active_pane_index()]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        // Reset the previous async-wait state, then start again
        state.ui.tree_view_state.pending_selection_path = None;

        // When the destination changes, discard the record of "re-fetching loaded ancestors"
        // (#1306). The record is an infinite-loop stop that limits re-fetching for the same
        // destination to once per node, so it must lose its effect once we move elsewhere.
        let reload_target = current_vpath.to_canonical_url();
        if state.ui.tree_view_state.reload_target.as_deref() != Some(reload_target.as_str()) {
            state.ui.tree_view_state.reload_target = Some(reload_target);
            state.ui.tree_view_state.reloaded_ancestors.clear();
        }

        if state.ui.tree_view_state.view.is_some() {
            state.ui.tree_view_state.ignore_selection_change = true;

            // The list of VirtualPaths to expand (the topmost ancestor first, the current one last).
            // The parent walk and the completion of the SharePoint site / cloud root / `cloud://`
            // heading need the same ordering as the breadcrumbs of the address bar (#676), so they
            // are gathered into the single pure function `ancestor_chain`.
            let paths_to_expand = crate::application::navigator::ancestor_chain(&current_vpath);

            // Whether an async load was started (if so, a retry is needed after it completes)
            let mut async_load_triggered = false;

            for path in &paths_to_expand {
                let h_item = if let Some(h) = Self::find_tree_item_by_virtual_path(state, path) {
                    h
                } else if crate::domain::virtual_path::unc_server_root(&path.to_path_buf())
                    .is_some()
                {
                    // The server `\\HOST` is not among the children of Network (#1489) — it was typed
                    // as an IP or FQDN, network discovery is disabled, the shell returned another
                    // spelling (an uppercase NetBIOS name), and so on. Re-fetching Network will most
                    // likely not make it appear, and a re-fetch involves the shell's Function
                    // Discovery enumeration (several seconds) and a `set_children` that collapses
                    // what is under an expanded server. Following does not touch it; the only
                    // effect is that no highlight is shown.
                    continue;
                } else {
                    // Expand the parent node and add the children (async)
                    if let Some(parent_path) = path.parent()
                        && let Some(h_parent) =
                            Self::find_tree_item_by_virtual_path(state, &parent_path)
                    {
                        // If the parent is **already loaded yet the child of the destination is
                        // missing**, that child was created after the attachment. A file system with
                        // directory watching (#537) gets it added by an event, but cloud, connection
                        // file systems and archives have no watching, and unless it is re-fetched
                        // here it never appears in the tree (#1306).
                        //
                        // However, some children do not appear even after a re-fetch (for example
                        // when a hidden folder is opened while hidden files are not shown).
                        // The round trip re-fetch -> completion -> re-sync -> re-fetch again
                        // would never end, so it is done only once per node for the same
                        // destination.
                        let loaded = state
                            .ui
                            .tree_view_state
                            .view
                            .as_ref()
                            .is_some_and(|tv| tv.is_node_loaded(h_parent));
                        // The record is consumed **only when re-fetching**. If it were also consumed
                        // by the first fetch of an unloaded node, a situation that needs a re-fetch
                        // after that completes (the fetch returned a stale listing, etc.) could
                        // never re-fetch even once.
                        let load = if loaded {
                            ChildLoad::Reload
                        } else {
                            ChildLoad::IfMissing
                        };
                        let allowed = load == ChildLoad::IfMissing
                            || state.ui.tree_view_state.reloaded_ancestors.insert(h_parent);
                        if allowed {
                            Self::load_tree_children(
                                state,
                                hwnd,
                                h_parent,
                                &parent_path.to_path_buf(),
                                load,
                            );
                        }
                        async_load_triggered = true;
                    }

                    // When the SharePoint URL is not in item_map: synchronously expand the upper nodes
                    if matches!(path, VirtualPath::SharePoint { .. }) {
                        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
                        if let Some(h_sp) = Self::find_tree_item_by_virtual_path(state, &sp_root) {
                            Self::populate_sharepoint_root_children(state, hwnd, h_sp);
                        }
                        // For an ordinary site, also synchronously expand the site node
                        if let VirtualPath::SharePoint { url } = path
                            && let Some((site_url, _, _)) =
                                VirtualPath::parse_sharepoint_url_parts(url)
                            && site_url.contains('/')
                        {
                            let site_vpath = VirtualPath::Physical(PathBuf::from(format!(
                                "{}{}",
                                SHAREPOINT_SITE_PREFIX, site_url
                            )));
                            if let Some(h_site) =
                                Self::find_tree_item_by_virtual_path(state, &site_vpath)
                            {
                                Self::populate_sharepoint_site_children(state, h_site, &site_url);
                            }
                        }
                    }

                    // The async load is in progress, so the children have not been inserted yet.
                    // It is retried via handle_tree_expansion_complete after the load completes.
                    match Self::find_tree_item_by_virtual_path(state, path) {
                        Some(h) => h,
                        None => continue,
                    }
                };
                // Ancestor nodes are expanded to make the target visible, but **the target (current)
                // node itself is not expanded**.
                // - A destination folder reached by arrow-key movement is not expanded on its own
                //   (real-machine report #11).
                // - The startup current folder C:\ does not end up inconsistent, "shown as ▼
                //   expanded but with no children" (#9).
                // The children of the target node are populated when the user explicitly expands it
                // by a ▶ click / the → key.
                //
                // **`sections` decides the section headings** (#659 / #1752). Following navigation
                // ([`SectionExpansion::Keep`]) does not expand them — the ancestor chain contains
                // `drives://` above `C:\` and `cloud://` under cloud, so expanding here would
                // overwrite the persisted collapse state every time ("Drives" would always be
                // re-expanded for the default current folder `C:\`). When the current location is
                // under a collapsed section, only the highlight in the tree is hidden; the list
                // display is not affected.
                // The shell's "Network" node (#1489) is treated the same as a heading. It comes
                // first in the ancestor chain of a UNC path, so expanding it here would open the
                // collapsed Network every time we move to a UNC path.
                let is_section = crate::application::navigator::is_section_root(
                    &path.to_path_buf().to_string_lossy(),
                ) || matches!(
                    path,
                    VirtualPath::Shell(s)
                        if s == crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME
                );
                let skip_section = is_section && sections == SectionExpansion::Keep;
                if path != &current_vpath
                    && !skip_section
                    && let Some(tv) = &state.ui.tree_view_state.view
                {
                    tv.expand_node(h_item);
                }
                // The expansion of the OneDrive/GD/Dropbox/Box roots and drives is async, so a retry is
                // set up. "Is it cloud" is drawn from the single definition (is_cloud, #777), while
                // SharePoint is excluded because it is expanded synchronously above (Box used to be
                // missed in the enumeration, was not retried, and its load stayed incomplete).
                if matches!(path, VirtualPath::Physical(p) if p.to_string_lossy() == ONEDRIVE_ROOT_PATH)
                    || (path.is_cloud() && !matches!(path, VirtualPath::SharePoint { .. }))
                {
                    async_load_triggered = true;
                }
            }

            // Select last
            if let Some(h_item) = Self::find_tree_item_by_virtual_path(state, &current_vpath)
                && let Some(tv) = &state.ui.tree_view_state.view
            {
                tv.select_node(h_item);
            }

            state.ui.tree_view_state.ignore_selection_change = false;

            // If an async load was started, record it so that this function is called again after it completes
            if async_load_triggered {
                state.ui.tree_view_state.pending_selection_path = Some(current_vpath);
            }
        }

        // Make the local directory watching (#537) of the tree follow the current expansion state.
        Self::reconcile_tree_watchers(state, hwnd);

        // The contents of the visible viewport changed through the expansion of ancestors and the
        // scrolling of `select_node`. If they are not submitted here, rows that first appear through
        // scrolling stay as provisional icons (#1104). `select_node` does not send
        // `ILVN_VIEWPORT_CHANGED` to the parent, so no chance to resolve them comes until the user
        // scrolls by hand.
        Self::submit_role_resolves_for_visible_tree_nodes(state);
    }

    /// Collects the list of pseudo root paths of the section headings that are currently
    /// **collapsed**, from the actual state of the tree (#659. For config persistence; called from
    /// `LayoutController::save_config`).
    ///
    /// The single source of the expansion state is the tree model side, so no separate flag is
    /// kept and it is looked up again here every time. The section check is delegated to the
    /// `is_section_root` registry, so this function needs no change even when sections are added
    /// (WSL #658, etc.).
    pub fn collect_collapsed_sections(state: &WindowState) -> Vec<String> {
        let Some(tv) = state.ui.tree_view_state.view.as_ref() else {
            return Vec::new();
        };
        tv.root_nodes()
            .into_iter()
            .filter_map(|node| {
                let vpath = state.ui.tree_view_state.item_map.get(&node)?;
                let root_path = vpath.to_path_buf().to_string_lossy().into_owned();
                (crate::application::navigator::is_section_root(&root_path)
                    && !tv.is_node_expanded(node))
                .then_some(root_path)
            })
            .collect()
    }

    /// The upper limit of expanded nodes saved to config (#1456).
    ///
    /// It grows without bound as deep hierarchies are opened one after another. Restoring runs a
    /// directory enumeration per entry, so this caps the amount of work at startup. What is cut
    /// off is the **deep side** — the entries are sorted shallowest first and then truncated, so
    /// the ancestors of a surviving branch always survive with it (a branch that lost its
    /// ancestors cannot be reopened).
    pub const MAX_PERSISTED_EXPANDED_NODES: usize = 200;

    /// Whether a path may have its expansion state persisted (#1456). **The only gate shared by
    /// the save side and the restore side**.
    ///
    /// Only local absolute paths pass.
    ///
    /// - **Network paths are rejected** (`is_network_path`; both UNC and mapped network drives).
    ///   Touching `\\wsl.localhost\<name>` triggers a 9P mount that starts the distribution
    ///   (dragging in even `docker-desktop`, #658), and enumerating a disconnected share blocks
    ///   for a long time. Neither is something that may happen merely because "the app was
    ///   opened". The check only looks up the drive type and does not touch the real entity
    ///   (#1374).
    /// - Cloud, connection file systems and archives return `None` from `as_physical_path()`, so
    ///   they are dropped by the caller before reaching here.
    /// - The pseudo roots of the section headings (`drives://` etc.) have `is_absolute()` false.
    ///   Their state is held separately by [`Self::collect_collapsed_sections`].
    ///
    /// **It must not be placed on the save side only.** The config can be written by hand, so the
    /// restore side (`MainWindowInitializer::seed_pending_tree_expansions`) goes through the same
    /// gate.
    pub fn is_persistable_expansion_path(path: &Path) -> bool {
        path.is_absolute() && !crate::infrastructure::network_path::is_network_path(path)
    }

    /// Collects the list of paths of the folder nodes that are currently **expanded**, from the
    /// actual state of the tree (#1456. For config persistence; called from
    /// `LayoutController::save_config`).
    ///
    /// As with [`Self::collect_collapsed_sections`], the single source of the expansion state is
    /// the tree model side, so no separate flag is kept and it is looked up again here every time.
    ///
    /// The predicate is the same as the collection of watch targets
    /// ([`Self::watchable_tree_nodes`]): **"on the visible tree and expanded"**. With
    /// `is_node_expanded` alone, expansion flags left under a collapsed parent would also be
    /// picked up, diverging from the shape that was visible on screen (the parent was collapsed
    /// before exit, yet its contents open on the next launch).
    ///
    /// The narrowing of targets is [`Self::is_persistable_expansion_path`].
    ///
    /// **It also writes out the previous entries that have not been opened yet
    /// (`pending_expansions`).** Looking only at the actual state of the tree would make branches
    /// not yet restored vanish as "not expanded" when the app exits midway through a restore —
    /// restoring a deep branch needs an async round trip per level, so the expansion state would
    /// shrink every time the app is closed right after launch. Until their fate is decided, the
    /// previous record is carried over (a folder that has disappeared is dropped from the queue
    /// by [`Self::apply_pending_expansions`], so it vanishes naturally there).
    pub fn collect_expanded_nodes(state: &WindowState) -> Vec<String> {
        let Some(tv) = state.ui.tree_view_state.view.as_ref() else {
            return Vec::new();
        };
        let mut rows: Vec<(usize, String)> = state
            .ui
            .tree_view_state
            .item_map
            .iter()
            .filter(|(node, _)| tv.is_node_visible(**node) && tv.is_node_expanded(**node))
            .filter_map(|(_, vpath)| Self::expansion_row(vpath))
            .collect();
        rows.extend(
            state
                .ui
                .tree_view_state
                .pending_expansions
                .iter()
                .filter_map(Self::expansion_row),
        );
        // Shallowest first. The same depth is made deterministic by path order — `item_map` is a
        // HashMap whose iteration order changes from run to run, so without sorting a diff would
        // appear in config at every save even when nothing was touched.
        rows.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        // The same path can be in both the actual state and the queue (a branch saved right after
        // being opened). After sorting, identical paths are adjacent.
        rows.dedup_by(|a, b| a.1 == b.1);
        rows.truncate(Self::MAX_PERSISTED_EXPANDED_NODES);
        rows.into_iter().map(|(_, path)| path).collect()
    }

    /// Builds one persisted row `(depth, path)`. A path that does not pass the gate gives `None`.
    fn expansion_row(vpath: &VirtualPath) -> Option<(usize, String)> {
        let path = vpath.as_physical_path()?;
        Self::is_persistable_expansion_path(path).then(|| {
            (
                path.components().count(),
                path.to_string_lossy().into_owned(),
            )
        })
    }

    /// Starts restoring the previous expansion at startup (#1456). Call it **only once, after
    /// `notifier.set_hwnd`** (after `CreateWindowExW` returns in `main_window.rs`).
    ///
    /// # Why it is not started from the URL following
    ///
    /// `sync_tree_to_current` **also runs from the initial enumeration of `WM_CREATE`**
    /// (`apply_initial_listing` → `apply_items_to_pane` → `PanelHost::url_changed` →
    /// `TreeViewPanel::on_url_changed`). If a child load is submitted from there, the destination
    /// of the completion notification does not exist yet, so it is **discarded with HWND=0**, and
    /// only the entry is left in `in_flight_expansions`. The guard "do not submit again while
    /// running" then blocks every later submission forever, and the tree stays stuck with
    /// **only the expansion mark and 0 children** (reproduced on a real machine). This is the same
    /// constraint as role resolution, status badges, directory watching and the reopening of the
    /// initial enumeration being re-issued in `main_window.rs`, and it is aligned to the same place.
    ///
    /// # Start after discarding the ledger
    ///
    /// The `in_flight_expansions` at the moment we get here holds only **jobs that were submitted
    /// during `WM_CREATE` and lost their completion notification** (the message loop is not
    /// running yet). If left in place, then in a session whose current location was restored to a
    /// deep place, the submission of the ancestor chain has already filled the ledger first, and
    /// the restore of that branch is blocked entirely. Even when discarded, a completion arriving
    /// late is merely dropped by the JobId check of `handle_tree_expansion_complete`, so there is
    /// no harm.
    pub fn start_pending_expansions(state: &mut WindowState, hwnd: HWND) {
        state.ui.tree_view_state.in_flight_expansions.clear();
        if Self::apply_pending_expansions(state, hwnd) {
            Self::on_tree_expansion_changed(state, hwnd);
        }
    }

    /// Advances the expansion restored at startup (#1456). Returns `true` if at least one node
    /// was opened.
    ///
    /// It is called from 2 places — the startup entry [`Self::start_pending_expansions`] and
    /// [`Self::handle_tree_expansion_complete`] (when the children have arrived and the next level
    /// can proceed). **It is not called from the URL following (`sync_tree_to_current`)**; for the
    /// reason see the doc of the entry side.
    ///
    /// Programmatic expansion does not fire `ILVN_EXPAND_NEEDED`, so **the child load is submitted
    /// by itself** (the same circumstance as [`Self::sync_tree_to_current`], which opens the
    /// ancestor chain).
    ///
    /// # Why one pass per call is enough
    ///
    /// `item_map` holds all nodes on the tree **regardless of the expansion state**. So the queue
    /// items that are "on the tree now" are all settled in this one pass, and what remains is only
    /// what is truly waiting for a child load. More passes would not resolve anything new (the
    /// submission of loads is deferred below, and the completion is async and does not return
    /// inside this call).
    ///
    /// # Stop conditions
    ///
    /// There is neither a timer nor an upper count. Each entry of the queue always falls into one
    /// of the following every time:
    ///
    /// - The node was found → open it and remove it from the queue
    /// - The parent is loaded but the child is missing → drop it as a **disappeared folder**
    /// - The parent is not loaded → have its children fetched and wait (return here on the
    ///   completion notification)
    /// - The parent is not on the tree either → carry it over, and [`Self::prune_unreachable`]
    ///   decides by "whether that parent itself is still in the queue" (if not, it cannot be
    ///   reached, so it is dropped)
    pub fn apply_pending_expansions(state: &mut WindowState, hwnd: HWND) -> bool {
        if state.ui.tree_view_state.pending_expansions.is_empty()
            || state.ui.tree_view_state.view.is_none()
        {
            return false;
        }
        let pending = std::mem::take(&mut state.ui.tree_view_state.pending_expansions);
        // `is_none()` was rejected above. This must come after the `&mut` that takes out `pending`,
        // otherwise the borrows overlap.
        let Some(tv) = state.ui.tree_view_state.view.as_ref() else {
            return false;
        };

        let mut expanded_any = false;
        let mut keep: Vec<VirtualPath> = Vec::new();
        // Do not submit the loads; only accumulate the nodes. `load_tree_children` takes
        // `&mut WindowState`, so it cannot be called while `item_map` and the view are being looked at.
        //
        // **Do not carry the path along.** If an enumeration is submitted with the spelling on the
        // queue side (the config can be written by hand, so `c:\` is possible too), the returned
        // children go into `item_map` in that spelling as is. The save reads from there, so the
        // foreign spelling keeps staying in config, and that branch also drops out of
        // [`Self::find_tree_item_by_virtual_path`] (URL following), which checks by exact match.
        // If it is looked up again from `item_map` at submission time, the caller cannot get it wrong.
        let mut loads: Vec<NodeHandle> = Vec::new();

        for target in pending {
            let Some(path) = target.as_physical_path().cloned() else {
                continue;
            };
            let nodes = Self::tree_nodes_for_path(state, &path);
            if !nodes.is_empty() {
                for node in nodes {
                    if !tv.is_node_expanded(node) {
                        tv.expand_node(node);
                        expanded_any = true;
                    }
                    if !tv.is_node_loaded(node) {
                        loads.push(node);
                    }
                }
                continue;
            }
            let Some(parent_path) = path.parent().map(|p| p.to_path_buf()) else {
                continue;
            };
            let parent_nodes = Self::tree_nodes_for_path(state, &parent_path);
            if parent_nodes.is_empty() {
                // The parent has not appeared on the tree yet. Here it is only carried over, and
                // whether it can be reached is left to the single [`Self::prune_unreachable`] after
                // the scan. If "was the parent in the original queue" were checked here, **the child
                // would remain even when the parent is dropped in the same round** (because the
                // material for the decision is the snapshot at the start of the scan).
                keep.push(target);
                continue;
            }
            let unloaded: Vec<NodeHandle> = parent_nodes
                .into_iter()
                .filter(|&node| !tv.is_node_loaded(node))
                .collect();
            if unloaded.is_empty() {
                // The parent is loaded. The child is still missing, i.e. that folder no longer exists.
                continue;
            }
            for node in unloaded {
                loads.push(node);
            }
            keep.push(target);
        }

        // Drop in a chain the descendants that became unreachable because their parent was dropped.
        Self::prune_unreachable(state, &mut keep);

        state.ui.tree_view_state.pending_expansions = keep;
        // Do not submit to the same node twice. `submit_tree_expansion` replaces the earlier job by
        // `request_cancel`, so submitting again **crushes the running enumeration by itself**.
        //
        // Looking only at duplicates inside this call (`submitted`) is not enough. If the queue has
        // several entries at the same depth, apply runs every time one sibling completes, and it
        // cancels and resubmits the jobs of the siblings still running every time (re-enumeration
        // of O(k^2) for k siblings; moreover the synchronous I/O of the canceled side runs to the
        // end before being discarded). `in_flight_expansions` is removed by `submit_tree_expansion`
        // on completion, so it does not hinder resubmission after completion.
        let mut submitted = std::collections::HashSet::new();
        for node in loads {
            if state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&node)
            {
                continue;
            }
            if !submitted.insert(node) {
                continue;
            }
            let Some(path) = Self::node_physical_path(state, node) else {
                continue;
            };
            Self::load_tree_children(state, hwnd, node, &path, ChildLoad::IfMissing);
        }
        expanded_any
    }

    /// Returns **all** tree nodes that point to the same place as `path`.
    ///
    /// It differs from [`Self::find_tree_item_by_virtual_path`] in 2 points.
    ///
    /// **It returns all of them instead of settling on one.** The same folder can appear in both
    /// the Pinned section and the real hierarchy (#657), and for restoring the expansion, opening
    /// both is correct — choosing only one would make the result depend on which of them appeared
    /// on the tree first at startup (the children of a pin exist from construction, while the real
    /// hierarchy side waits for an async load).
    ///
    /// **It matches by Windows identity, not by exact spelling** (`path_identity::same_path`;
    /// ordinal, case-insensitive, #1502 / #1563). `expanded_tree_nodes` is published in a form that
    /// can be written by hand, so `c:\work` may appear, and a rename that changes only the case
    /// may happen after the previous exit. With an exact match neither the node nor the parent
    /// would be found, the entry would be dropped from the queue, and **the expansion of that
    /// branch would be lost silently**.
    fn tree_nodes_for_path(state: &WindowState, path: &Path) -> Vec<NodeHandle> {
        state
            .ui
            .tree_view_state
            .item_map
            .iter()
            .filter(|(_, vpath)| {
                vpath
                    .as_physical_path()
                    .is_some_and(|p| crate::infrastructure::path_identity::same_path(p, path))
            })
            .map(|(node, _)| *node)
            .collect()
    }

    /// The real path that `node` holds in `item_map`.
    ///
    /// The path used to submit a child fetch must **always be this one**. If it is submitted with
    /// the spelling of the queue (derived from config), the children returned by the enumeration
    /// enter `item_map` in that spelling as is, and the foreign spelling lingers in later saves
    /// and in the URL-following check. Now that the check is case-insensitive, the spelling in the
    /// queue and the spelling of the real node can differ, so **the string used for the lookup
    /// must not be reused for I/O**.
    fn node_physical_path(state: &WindowState, node: NodeHandle) -> Option<PathBuf> {
        state
            .ui
            .tree_view_state
            .item_map
            .get(&node)
            .and_then(|vpath| vpath.as_physical_path())
            .cloned()
    }

    /// Removes the queue entries that became unreachable, **until nothing more falls out**.
    ///
    /// The body of the scan carries over every entry whose "parent is not on the tree" without
    /// distinction, so the reachability decision is held by this one function alone. An entry is
    /// kept under either of 2 conditions:
    ///
    /// - The parent is on the tree (i.e. not loaded, waiting for its children to be fetched)
    /// - The parent itself is still in the queue
    ///
    /// **One pass is not enough.** Even when a parent is dropped, the grandchild is kept because
    /// it sees "the child is still in the queue". If left undropped, that entry stays without
    /// anyone submitting a load — no completion that calls apply arrives, so it never disappears,
    /// and since [`Self::collect_expanded_nodes`] saves the queue as well, it stays in config too
    /// and eats a slot of the upper limit of 200.
    fn prune_unreachable(state: &WindowState, keep: &mut Vec<VirtualPath>) {
        loop {
            let alive: Vec<PathBuf> = keep
                .iter()
                .filter_map(|vp| vp.as_physical_path().cloned())
                .collect();
            let before = keep.len();
            keep.retain(|target| {
                let Some(path) = target.as_physical_path() else {
                    return false;
                };
                let Some(parent) = path.parent() else {
                    return false;
                };
                !Self::tree_nodes_for_path(state, parent).is_empty()
                    || alive
                        .iter()
                        .any(|p| crate::infrastructure::path_identity::same_path(p, parent))
            });
            if keep.len() == before {
                return;
            }
        }
    }

    /// Collapses all nodes of the tree (#1752. The "Collapse All" item of the blank-area menu and
    /// the `tree-collapse-all` command).
    ///
    /// It **calls the cleanup after collapsing by itself** (stopping the watching and the role
    /// resolution of the visible viewport). Programmatic expansion/collapse does not send
    /// `ILVN_TREE_EXPANSION_CHANGED`, so the route taken when the user presses ▶
    /// ([`Self::on_tree_expansion_changed`]) does not come here. If it were not called, the
    /// directory watching under the collapsed subtree would remain in place (#537).
    ///
    /// Writing the collapse state of the section headings to config is not done here — at save
    /// time [`Self::collect_collapsed_sections`] looks it up again from the actual state of the
    /// tree (#659).
    pub fn collapse_all_nodes(state: &mut WindowState, hwnd: HWND) {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        tv.collapse_all_nodes();
        Self::on_tree_expansion_changed(state, hwnd);
    }

    /// Collapses the branches **other than** the one leading to the current folder (#1468. The
    /// "Collapse All But Current Folder" item of the blank-area menu and the `tree-collapse-others`
    /// command).
    ///
    /// In substance it is "collapse everything, then reopen down to the current location" — the
    /// enumeration of the ancestor chain, the treatment of the section headings and the async-load
    /// retry are already held by [`Self::reveal_current_path`], and counting the "branches not to
    /// collapse" separately here would split the same rule into 2 places. Collapsing does not
    /// discard the children
    /// ([`crate::application::tree_item_model::TreeItemModel::collapse_all`] drops only the visible
    /// state), so the reopening finishes synchronously for branches that are already loaded.
    ///
    /// The cleanup (re-following the watching #537 and submitting the role resolution #1104) is
    /// left once to the end of `reveal_current_path` by **collapsing the view directly**.
    /// [`Self::collapse_all_nodes`] calls [`Self::on_tree_expansion_changed`] by itself, so going
    /// through it would run the same cleanup twice.
    pub fn collapse_to_current_path(state: &mut WindowState, hwnd: HWND) {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        tv.collapse_all_nodes();
        Self::reveal_current_path(state, hwnd);
    }

    /// Re-applies the tree headings (sections / cloud services) in the current locale (#1675).
    ///
    /// The heading strings are carried as is by the `FileItem`s built with `fl!` at startup, so
    /// [`i18n::change_language`](crate::infrastructure::i18n::change_language) does not write them
    /// back. The single source of the wording is the scheme registry (calling it returns the new
    /// language), so it **looks them up again and replaces only the node text**. The nodes are not
    /// rebuilt, so the expansion state, the selection and the scroll position do not move
    /// (`rebuild_tree_roots` drops all of these).
    ///
    /// The targets are **only the headings in the registry** — the section headings (Home /
    /// Pinned / Drives / Cloud Drives / WSL) and the service headings directly under the cloud
    /// section. Anything else cannot be looked up, so it is automatically left out:
    ///
    /// - Network / Recycle Bin and the pinned user folders (Desktop, etc.) are **display names of
    ///   the shell**, and following the display language of the OS is correct. They must not be
    ///   retranslated in the language of the app.
    /// - Drives, WSL distributions and the real entities of Pinned do not depend on language to
    ///   begin with.
    ///
    /// Children are looked at only for the cloud section. Cloud service roots can be registered
    /// directly under Pinned and the registry can look them up, but their display name belongs to
    /// another system decided by
    /// [`pinned_display_name`](crate::infrastructure::pinned_root_filesystem::pinned_display_name),
    /// and overriding it here would make the source double.
    pub fn reapply_scheme_labels(state: &WindowState) {
        use crate::application::navigator::descriptor_for_vpath;
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;

        let Some(tv) = state.ui.tree_view_state.view.as_ref() else {
            return;
        };
        let relabel = |node: NodeHandle| {
            let Some(vpath) = state.ui.tree_view_state.item_map.get(&node) else {
                return;
            };
            // The lookup is done on the `VirtualPath` as is. If reduced to a path string, only
            // Google Drive / Box cannot be looked up (the reason is in [`descriptor_for_vpath`]).
            if let Some(d) = descriptor_for_vpath(vpath) {
                tv.set_node_text(node, (d.display_name)());
            }
        };
        let is_cloud_section = |node: NodeHandle| {
            matches!(
                state.ui.tree_view_state.item_map.get(&node),
                Some(VirtualPath::Physical(p)) if p.to_string_lossy() == CLOUD_ROOT_PATH
            )
        };
        for root in tv.root_nodes() {
            relabel(root);
            if is_cloud_section(root) {
                for child in tv.node_children(root) {
                    relabel(child);
                }
            }
        }
    }

    /// Synchronizes the children of the "Drives" section (`drives://`, #656) with the current
    /// `list_drives()` differentially.
    ///
    /// `build_tree_roots` pre-sets the drives at startup and marks that section as loaded, so
    /// afterwards the `is_node_loaded` guard prevents re-enumeration and a USB drive and the like
    /// connected after startup is not reflected (#661). On receiving the device change
    /// notification (`WM_DEVICECHANGE`), it takes the difference here, removes the drives that
    /// were detached and adds the newly connected drives. It uses a difference rather than a full
    /// replacement so as not to collapse what is under the existing expanded drives.
    pub fn refresh_drives_section(state: &mut WindowState, hwnd: HWND) {
        let drives_vpath = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
        ));
        let Some(drives_node) = Self::find_tree_item_by_virtual_path(state, &drives_vpath) else {
            return;
        };
        let Ok(drives) = state.services.file_system.list_drives() else {
            return;
        };

        // Collect the drive child nodes currently on the tree as (display name, handle). The
        // display name of a drive node is exactly the return value of `list_drives()` ("C:\\"), so
        // it can be checked directly against desired.
        let existing: Vec<(String, NodeHandle)> = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            tv.node_children(drives_node)
                .into_iter()
                .filter_map(|c| tv.node_text(c).map(|t| (t, c)))
                .collect()
        };
        let desired: std::collections::HashSet<&str> = drives.iter().map(|s| s.as_str()).collect();

        let mut changed = false;

        // Remove the drives that were detached (the bookkeeping / watching of descendants is also cleaned up).
        for (name, node) in &existing {
            if !desired.contains(name.as_str()) {
                Self::remove_tree_child(state, drives_node, *node);
                changed = true;
            }
        }

        // Append the newly connected drives at the end (existing names are skipped).
        let existing_names: std::collections::HashSet<&str> =
            existing.iter().map(|(n, _)| n.as_str()).collect();
        let new_drives: Vec<String> = drives
            .iter()
            .filter(|d| !existing_names.contains(d.as_str()))
            .cloned()
            .collect();
        for d in &new_drives {
            Self::insert_drive_child(state, drives_node, d);
            changed = true;
        }

        // Re-establish the watching under the expanded subtrees that disappeared with the detachment.
        if changed {
            Self::reconcile_tree_watchers(state, hwnd);
            // Adding or removing a drive moves the rows below up or down (#1104).
            Self::submit_role_resolves_for_visible_tree_nodes(state);
        }
    }

    /// Differentially updates the children of the "Devices" section (`devices://`, #1401) to match
    /// plugging and unplugging (#2758).
    ///
    /// `changes` is the difference from the previous enumeration (already matched by PnP ID), and
    /// `devices` is the current enumeration (in PnP ID order). **Do not match by name**: when a
    /// device with the same name is added, the name of the existing device shifts to ` (2)`, and
    /// the node with the same name would point at a different device. So the nodes of the devices
    /// that were unplugged and of the devices whose name shifted are removed, and the devices that
    /// were added and the devices whose name shifted are added under the new names. The nodes of
    /// devices that did not change are not touched (the expanded contents are not collapsed, the
    /// same policy as `refresh_drives_section`). Finally they are reordered to the order of the
    /// current enumeration (no name sorting, as in `build_tree_roots`).
    pub fn refresh_devices_section(
        state: &mut WindowState,
        changes: &crate::infrastructure::wpd_filesystem::DeviceChanges,
        devices: &[crate::infrastructure::wpd_filesystem::WpdDeviceEntry],
    ) {
        if changes.is_empty() {
            return;
        }
        let section = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH,
        ));
        let Some(devices_node) = Self::find_tree_item_by_virtual_path(state, &section) else {
            return;
        };
        let child_of = |state: &WindowState, name: &str| {
            let tv = state.ui.tree_view_state.view.as_ref()?;
            let vpath = Self::device_root_vpath(name);
            tv.node_children(devices_node)
                .into_iter()
                .find(|c| state.ui.tree_view_state.item_map.get(c) == Some(&vpath))
        };

        // Remove first: the new name of a device whose name shifted can coincide with the old name
        // of the side being removed (an unplugged device, or another device before the shift).
        let stale = changes
            .gone
            .iter()
            .chain(changes.renamed.iter().map(|(old, _)| old));
        for name in stale {
            if let Some(node) = child_of(state, name) {
                Self::remove_tree_child(state, devices_node, node);
            }
        }
        let fresh = changes
            .arrived
            .iter()
            .chain(changes.renamed.iter().map(|(_, new)| new));
        for name in fresh {
            Self::insert_device_child(state, devices_node, name);
        }
        for (slot, device) in devices.iter().enumerate() {
            if let Some(node) = child_of(state, &device.name)
                && let Some(tv) = &state.ui.tree_view_state.view
            {
                tv.move_child(devices_node, node, slot);
            }
        }
        // Adding or removing a device moves the rows below (Network, Recycle Bin, etc.) up or down
        // (the same reason as `refresh_drives_section`, #1104).
        Self::submit_role_resolves_for_visible_tree_nodes(state);
    }

    /// The destination of one device child of the "Devices" section (`wpd://<name>/`).
    pub(crate) fn device_root_vpath(name: &str) -> VirtualPath {
        VirtualPath::Wpd {
            device: name.to_string(),
            path: "/".to_string(),
        }
    }

    /// The item of one device child of the "Devices" section (display name and canonical URL).
    pub(crate) fn device_root_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(crate::infrastructure::devices_root_filesystem::device_root_url(name)),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// The icon used for the children of the "Devices" section (`wpd://` has no real path even if
    /// sent to role resolution, so a stock icon is applied directly).
    pub(crate) fn device_icon() -> crate::application::item_model::IconRef {
        crate::application::item_model::IconRef::plain(
            crate::presentation::icon_helper::stock_icon_system_index(
                crate::presentation::icon_helper::DEVICE_STOCK_ICON,
            )
            .unwrap_or_else(|| {
                crate::infrastructure::system_icon::get_file_icon_index_virtual(
                    &FileType::Directory,
                    "",
                )
            }),
        )
    }

    /// Appends the device `name` at the end directly under the "Devices" section (the caller
    /// reorders). As with the insertion in `build_tree_roots`, it is treated as resolved (not sent
    /// to role resolution).
    fn insert_device_child(state: &mut WindowState, devices_node: NodeHandle, name: &str) {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        let Some(node) = tv.append_child(devices_node, Self::device_root_item(name)) else {
            return;
        };
        let icon = Self::device_icon();
        if icon.index >= 0 {
            tv.apply_resolved_icon_for_node(node, icon);
        }
        state
            .ui
            .tree_view_state
            .item_map
            .insert(node, Self::device_root_vpath(name));
        state.ui.tree_view_state.resolved_role_handles.insert(node);
    }

    /// Adds the drive `drive` ("C:\\" form) directly under the "Drives" section. As with the drive
    /// insertion in `build_tree_roots`, the drive icon is resolved synchronously and applied
    /// directly (#661).
    fn insert_drive_child(state: &mut WindowState, drives_node: NodeHandle, drive: &str) {
        let vpath = VirtualPath::Physical(PathBuf::from(drive));
        // This is a synchronous fetch from the UI thread, so it goes through the icon-fetch tuning
        // (#1374). With "simple for network paths only", the shell API is not fired at a mapped
        // network drive.
        let icon = crate::infrastructure::system_icon::resolve_icon(
            std::path::Path::new(drive),
            FileType::Directory,
            "",
            false,
            &state.ui.icons,
        );
        let item = FileItem::new(
            drive.to_string(),
            PathBuf::from(drive),
            FileType::Directory,
            0,
            None,
            0,
        );
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        if let Some(node) = tv.append_child(drives_node, item) {
            if icon.index >= 0 {
                tv.apply_resolved_icon_for_node(node, icon);
            }
            state.ui.tree_view_state.item_map.insert(node, vpath);
        }
    }

    /// Submits the child-expansion job of `h_item` for the given `(fs, path)` to the Concurrent
    /// lane. So that it can be called in common from the 5 kinds of cloud/local expansion routes,
    /// it gathers the has_dummy check, the cancellation of the old in-flight job and the
    /// submission of the new job.
    fn spawn_tree_expansion_job(
        state: &mut WindowState,
        node: NodeHandle,
        fs: Arc<dyn FileSystem>,
        path: PathBuf,
        load: ChildLoad,
    ) {
        // Do nothing if the children are already loaded (a replacement for the native TreeView's
        // "has a dummy child" check). `Reload` removes this guard — it is a request that assumes
        // the contents may have changed externally, so "already loaded" is not a reason not to
        // fetch (#1306).
        let needs_load = if let Some(tv) = &state.ui.tree_view_state.view {
            !tv.is_node_loaded(node)
        } else {
            return;
        };
        if !needs_load && load == ChildLoad::IfMissing {
            return;
        }
        // #835 / #1457: resolve the enumeration filter of the parent folder to expand, and exclude
        // the directories that are out of scope for the tree by the same criteria as the list pane.
        let visibility = DirectoryListingController::resolve_visibility(
            state,
            &VirtualPath::from_string(&path.to_string_lossy()),
        );
        Self::submit_tree_expansion(state, node, |jm, node| {
            jm.request_tree_expansion(
                fs,
                path,
                ExpansionTarget::TreeNode(node as isize),
                visibility,
            )
        });
    }

    /// The low layer called from `spawn_tree_expansion_job` / `populate_onedrive_root_children`.
    /// On the premise that the has_dummy check has been done by the caller, it cancels the old
    /// in-flight job and submits the new job.
    ///
    /// If an earlier job remains for the same `h_item`, it is stopped with `request_cancel` and
    /// then `in_flight_expansions` is overwritten with the JobId of the new job. This lets the
    /// receiving side (`handle_tree_expansion_complete`) identify and discard an old completion by
    /// the JobId check.
    fn submit_tree_expansion<F>(state: &mut WindowState, node: NodeHandle, submit: F)
    where
        F: FnOnce(
            &crate::application::job_manager::JobManager,
            NodeHandle,
        ) -> Option<crate::application::job_manager::JobId>,
    {
        // Cancel the old job that came from collapse -> re-expansion and the like, then submit the
        // new job. The completion of the old JobId is discarded at a later stage, so it does not
        // have to be removed from `in_flight_expansions` immediately here, but it is deleted once so
        // that a stale JobId does not remain when the submit fails (None).
        let old_id = state.ui.tree_view_state.in_flight_expansions.remove(&node);
        if let (Some(old_id), Some(jm)) = (old_id, state.services.job_manager.as_ref()) {
            jm.request_cancel(old_id);
        }
        if let Some(jm) = state.services.job_manager.as_ref()
            && let Some(job_id) = submit(jm, node)
        {
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .insert(node, job_id);
        }
    }

    /// The common route that **posts** the sign-in confirmation dialog when the tree of an
    /// unauthenticated cloud service is expanded. It gathers into one place the nearly identical
    /// copies (confirm -> run_login) that were scattered over the tree-expansion branches of
    /// Google Drive / Dropbox / Box (#780). The dummy child is left as is, and the real children
    /// are loaded by the re-expansion after a successful sign-in. The dialog body uses the
    /// `service_display_label` of the unified scheme registry (the single source of display), and
    /// the log_name of the authentication uses `ServiceType::brand_name` (which requires
    /// `'static`).
    ///
    /// It posts instead of showing the dialog because the caller holds `&mut WindowState` (#1957).
    /// From the asking onward, [`AuthenticationOrchestrator::confirm_and_login`] splits the borrow.
    ///
    /// [`AuthenticationOrchestrator::confirm_and_login`]: crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator::confirm_and_login
    pub(crate) fn confirm_and_run_login(hwnd: HWND, service: ServiceType) {
        use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
        use crate::presentation::windows::main_window::app_message::PendingAfterLogin;

        let label =
            crate::application::navigator::service_display_label(service).unwrap_or_default();
        AuthenticationOrchestrator::post_login_confirm(
            hwnd,
            crate::presentation::windows::main_window::app_message::CloudLoginRequest {
                auth_service: service,
                login_service: service,
                label,
                log_name: service.brand_name(),
                pending: PendingAfterLogin::None,
            },
        );
    }

    /// Loads the children of the given tree item asynchronously as a job on the Concurrent lane.
    /// After completion, it notifies the UI thread with the `AppMessage::TreeExpandComplete`
    /// message.
    ///
    /// It fetches only when not loaded yet (the lazy loading of ▶). To fetch again even when
    /// already loaded, use [`reload_tree_children`](Self::reload_tree_children).
    pub fn populate_tree_children(
        state: &mut WindowState,
        hwnd: HWND,
        h_item: NodeHandle,
        path: &Path,
    ) {
        Self::load_tree_children(state, hwnd, h_item, path, ChildLoad::IfMissing);
    }

    /// By the same route as [`populate_tree_children`](Self::populate_tree_children), **fetches the
    /// children again even when already loaded** (#1306).
    ///
    /// For a file system without directory watching (#537), no event arrives when the contents of
    /// a folder change, so only this explicit re-fetch is responsible for the tree following.
    /// Unlike [`refresh_tree_path`](Self::refresh_tree_path), which enumerates synchronously, it
    /// goes through the expansion job (Concurrent lane), so the UI thread does not stall on cloud
    /// round trips.
    pub fn reload_tree_children(
        state: &mut WindowState,
        hwnd: HWND,
        h_item: NodeHandle,
        path: &Path,
    ) {
        Self::load_tree_children(state, hwnd, h_item, path, ChildLoad::Reload);
    }

    fn load_tree_children(
        state: &mut WindowState,
        hwnd: HWND,
        h_item: NodeHandle,
        path: &Path,
        load: ChildLoad,
    ) {
        // The SharePoint parent node expands the registered sites synchronously
        let path_str = path.to_string_lossy();
        // A section pseudo root (#656 / #657) is enumerated by the corresponding pseudo file
        // system. If sent to the local FS, an enumeration error -> set_children with an empty Vec
        // would wipe all the preset children. It is built from the same section_spec registry as
        // the root resolution (wiring consolidation #664).
        if let Some(spec) = crate::application::navigator::section_spec_for(&path_str) {
            let fs = (spec.make_fs)(&state.services.file_system, &state.services.cloud_fs);
            Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf(), load);
            return;
        }
        if path_str == SHAREPOINT_ROOT_PATH {
            Self::populate_sharepoint_root_children(state, hwnd, h_item);
            return;
        }
        if let Some(site_url) = path_str.strip_prefix(SHAREPOINT_SITE_PREFIX) {
            let site_url = site_url.to_string();
            Self::populate_sharepoint_site_children(state, h_item, &site_url);
            return;
        }
        if path_str == ONEDRIVE_ROOT_PATH {
            Self::populate_onedrive_root_children(state, hwnd, h_item);
            return;
        }
        // OneDrive Personal placeholder: if not signed in, confirm the sign-in; if signed in,
        // delegate to the real URL
        //
        // The way of confirming and starting the authentication was the same copy as the list side
        // (`treeview_notify_handler::confirm_login_if_needed`), so it was gathered into one when
        // switching to posting in #1957.
        if path_str == ONEDRIVE_PERSONAL_PATH {
            crate::presentation::windows::treeview_notify_handler::confirm_login_if_needed(
                state,
                hwnd,
                crate::presentation::windows::treeview_notify_handler::LoginTarget::OneDrivePersonal,
            );
            // Leave the dummy as is (so that it can be re-expanded after sign-in)
            return;
        }
        // OneDrive Business placeholder: if not signed in, confirm the sign-in
        if path_str == ONEDRIVE_BUSINESS_PATH {
            crate::presentation::windows::treeview_notify_handler::confirm_login_if_needed(
                state,
                hwnd,
                crate::presentation::windows::treeview_notify_handler::LoginTarget::OneDriveBusiness,
            );
            return;
        }
        // Expansion of OneDrive Personal/Business drive root URLs. The personal/business
        // distinction is moved to `service_type()` instead of hard-coding a URL substring (the old
        // `contains("onedrive.live.com")`), and the matching slot is looked up with
        // `fs_for_service` (unified to the canonical decision that treats onedrive.live.com /
        // 1drv.ms as personal, #780).
        let od_vpath = VirtualPath::from_string(&path_str);
        if let VirtualPath::OneDrive { .. } = od_vpath {
            if let Some(fs) = od_vpath
                .service_type()
                .and_then(|s| state.services.cloud_fs.fs_for_service(s))
            {
                Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf(), load);
            }
            return;
        }
        // Expansion of a SharePoint URL (library root / subfolder)
        if matches!(
            VirtualPath::from_string(&path_str),
            VirtualPath::SharePoint { .. }
        ) {
            if let Some(fs) = state.services.cloud_fs.sharepoint() {
                Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf(), load);
            }
            return;
        }
        // Google Drive / Dropbox / Box: from_string() misjudges these as Physical from the path
        // (file_id / URL fragment) alone, so the node's own cloud VirtualPath in item_map is taken
        // as authoritative. The old 3 per-service copies (get the fs -> if not signed in, confirm
        // the sign-in -> spawn) are gathered into service_type + fs_for_service + the common
        // sign-in confirmation (#780). SharePoint / OneDrive URL nodes have been handled above, so
        // they do not come here.
        let cloud_vpath = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .filter(|vp| vp.is_cloud())
            .cloned();
        if let Some(vp) = cloud_vpath {
            let Some(service) = vp.service_type() else {
                return;
            };
            match state.services.cloud_fs.fs_for_service(service) {
                Some(fs) => {
                    Self::spawn_tree_expansion_job(state, h_item, fs, vp.to_fs_path(), load);
                }
                // Not signed in: confirmation dialog -> start authentication if accepted. The dummy
                // child is left as is.
                None => Self::confirm_and_run_login(hwnd, service),
            }
            return;
        }
        // Fallback for local / Shell paths
        let fs: Arc<dyn FileSystem> = if VirtualPath::is_shell_parsing_name(&path.to_string_lossy())
        {
            state.services.shell_fs.clone()
        } else if crate::domain::virtual_path::unc_server_root(path).is_some() {
            // A server-only `\\HOST` (a child of the "Network" node) enumerates the shares with
            // WNet. The local FS's `FindFirstFileW("\\HOST\*")` does not list the shares (#1489).
            // The tree has no router, so the same FS as the router's provider is chosen here.
            Arc::new(crate::infrastructure::server_share_filesystem::ServerShareFileSystem::new())
        } else {
            state.services.file_system.clone()
        };
        Self::spawn_tree_expansion_job(state, h_item, fs, path.to_path_buf(), load);
    }

    /// Inserts the list of children delivered by `TreeExpansionJob` into the tree.
    /// Called from the `AppMessage::TreeExpandComplete` handler (addressed to
    /// `ExpansionTarget::TreeNode`).
    ///
    /// After the insertion, if sync_tree_with_current_path was suspended, it retries and completes
    /// the expansion and selection down to the nodes of deep levels.
    pub fn handle_tree_expansion_complete(
        state: &mut WindowState,
        hwnd: HWND,
        node: isize,
        job_id: crate::application::job_manager::JobId,
        result: Result<Vec<FileItem>, crate::domain::error::AppError>,
    ) {
        // The node carried by the job is an opaque isize value. Convert it back to the stable node
        // handle (usize).
        let h_item: NodeHandle = node as NodeHandle;

        // Apply only if it matches the JobId currently registered as in-flight.
        // On a mismatch (= canceled / overwritten / already consumed), discard the payload and
        // finish. `TreeExpansionJob` cannot be stopped during synchronous I/O and sends a
        // completion of `OperationCancelled` even after cancellation. Applying an old completion
        // as is would run `delete_children` with an empty Vec and erase the children of re-expanded
        // nodes and of refreshed cloud roots.
        let is_current =
            state.ui.tree_view_state.in_flight_expansions.get(&h_item) == Some(&job_id);
        if !is_current {
            return;
        }
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .remove(&h_item);

        // When the result is Err (canceled / I/O failure), treat it as an empty Vec and perform only
        // the dummy deletion (the same behavior as `Err(_) => Vec::new()` in the old
        // std::thread::spawn implementation).
        //
        // However, when **re-fetching a node that already has children** (`ChildLoad::Reload` of
        // #1306) fails, do nothing. Applying an empty Vec would cause the real harm that "the
        // visible subtree vanishes all at once" on every network drop, expired authentication or
        // permission error. For a lazy load from a state with no children it is equivalent to an
        // empty Vec, so the existing behavior is left as is.
        let dirs = match result {
            Ok(items) => items,
            Err(_) => {
                let has_children = state
                    .ui
                    .tree_view_state
                    .view
                    .as_ref()
                    .is_some_and(|tv| !tv.node_children(h_item).is_empty());
                if has_children {
                    return;
                }
                Vec::new()
            }
        };

        // Ignore if the item has been deleted
        if !state.ui.tree_view_state.item_map.contains_key(&h_item) {
            return;
        }

        // For ID-based cloud (Google Drive / Box), get the parent VirtualPath directly and carry the
        // display name over to the child segment (because the path of a child FileItem holds only
        // the id). "Is it ID-based" is drawn from the single definition of VirtualPath
        // (is_id_based, #777).
        let parent_cloud_vpath: Option<VirtualPath> = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .filter(|vp| vp.is_id_based())
            .cloned();

        // While the tree selection is locked (#1898), note the path of the selected node before the
        // replacement. Replacing the children reassigns the handles below, so if the selection is
        // below, the locked selection is lost (the re-fetch of the parent after a file operation,
        // `reload_tree_parent_of_operated_node`, goes through this route). The note is taken before
        // the cleanup of `item_map` (`clear_tree_subtree_state`).
        let locked_selection = if Self::is_locked(state) {
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node())
                .and_then(|n| state.ui.tree_view_state.item_map.get(&n).cloned())
        } else {
            None
        };

        // Clean up the leftover bookkeeping of the old descendants before replacing the model's
        // children (#477 finding 5).
        Self::clear_tree_subtree_state(state, h_item);

        // The group of child FileItems to insert ("." / ".." excluded). The provisional icon is
        // assigned automatically by the model from file_type, and the visible-range role
        // resolution job (#477) replaces it with the real icon later.
        let children: Vec<FileItem> = dirs
            .into_iter()
            .filter(|d| d.name != "." && d.name != "..")
            .collect();

        // Precompute the VirtualPaths of the children in input order (set_children returns handles in
        // input order, so they can be zipped). Google Drive / Box register a VirtualPath made by
        // adding the file_id and the display name to the parent segments (the per-scheme prefix
        // stripping and the child construction are gathered into VirtualPath::id_based_child, #780).
        let child_vpaths: Vec<VirtualPath> = children
            .iter()
            .map(|dir| {
                let path_cow = dir.path.to_string_lossy();
                parent_cloud_vpath
                    .as_ref()
                    .and_then(|parent| parent.id_based_child(&path_cow, &dir.name))
                    .unwrap_or_else(|| VirtualPath::from_string(&path_cow))
            })
            .collect();

        // Attach the children to the model and get the node handles in input order (the old children are replaced).
        let handles = if let Some(tv) = &state.ui.tree_view_state.view {
            tv.set_children(h_item, children)
        } else {
            return;
        };
        // The children were replaced. The results of the background stat in progress (#1206)
        // become stale.
        state.ui.tree_view_state.bump_population_generation(h_item);
        for (node, vpath) in handles.into_iter().zip(child_vpaths) {
            state.ui.tree_view_state.item_map.insert(node, vpath);
        }

        // Attaching the children changed the contents of the visible viewport, so resolve the icons
        // of unresolved nodes asynchronously on the Concurrent lane. The result reaches
        // `apply_resolved_icon_to_tree` via `AppMessage::RoleResolved` and replaces the icon through
        // the node handle (#477).
        Self::submit_role_resolves_for_visible_tree_nodes(state);

        // Set up watching on the newly expanded local nodes (#537).
        Self::reconcile_tree_watchers(state, hwnd);

        // If sync_tree_with_current_path was suspended waiting for an async load, the insertion of
        // the children is now complete, so retry. Clear the flag with take() before calling.
        if state
            .ui
            .tree_view_state
            .pending_selection_path
            .take()
            .is_some()
        {
            Self::sync_tree_with_current_path(state, hwnd);
        }

        // Re-select the locked selection on the node after the replacement. If it has vanished
        // (deleted or renamed), clear the lock and realign to the current location (the same
        // convention as applying the watching diff, #1898). It is placed after the resumption of
        // the suspended following — so that the `pending_selection_path` set by the realignment on
        // release is not taken out right afterwards to follow twice.
        if let Some(vp) = &locked_selection {
            Self::restore_selection_after_diff(state, hwnd, vp);
        }

        // The children have arrived, so advance the expansion restored at startup (#1456) to the
        // next level. Clean up only when something was opened — `reconcile_tree_watchers` already
        // ran once above, and there is no point in running it a second time when nothing was opened.
        if Self::apply_pending_expansions(state, hwnd) {
            Self::on_tree_expansion_changed(state, hwnd);
        }
    }

    /// For each HTREEITEM of `handles`, submits a role resolution job only for those that are
    /// unresolved / not yet submitted. Those already resolved or submitted are skipped by looking
    /// at the bookkeeping.
    fn submit_role_resolves_for(state: &mut WindowState, handles: &[NodeHandle]) {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        let resolver = state.services.role_resolver.clone();
        for &node in handles {
            if state
                .ui
                .tree_view_state
                .resolved_role_handles
                .contains(&node)
                || state
                    .ui
                    .tree_view_state
                    .in_flight_role_jobs
                    .contains_key(&node)
            {
                continue;
            }
            let Some(vpath) = state.ui.tree_view_state.item_map.get(&node).cloned() else {
                continue;
            };
            // Decide (the path to pass to the resolver, is_virtual) according to the variant of
            // VirtualPath. Going through `to_path_buf` would give a canonical URL
            // ("file:///C:/...") even for Physical, which SHGetFileInfoW cannot resolve to a PIDL,
            // so Physical/Shell use the real OS path string directly.
            let (path, is_virtual) = match &vpath {
                VirtualPath::Physical(p) => (p.clone(), false),
                VirtualPath::Shell(s) => (std::path::PathBuf::from(s), false),
                _ => (vpath.to_path_buf(), true),
            };
            let item = crate::application::roles_updater::RoleItem {
                index: node,
                path,
                file_type: FileType::Directory,
                name: tv.node_text(node).unwrap_or_default(),
                is_virtual,
                // The tree resolves only icons and does not submit thumbnails (#534), so no requested size is needed.
                thumb_size: 0,
                entry_fs: None,
            };
            let job_id = jm.request_role_resolve(
                crate::application::roles_updater::TREE_VIEW_ID,
                item,
                crate::application::roles_updater::RoleKind::Icon,
                resolver.clone(),
            );
            state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .insert(node, job_id);
        }
    }

    /// For the current set of visible HTREEITEMs, additionally submits role resolution jobs for
    /// unresolved nodes and cancels the in-flight ones that are out of range.
    ///
    /// **After any operation that may change the contents of the visible viewport of the tree,
    /// always go through here** (#1104). The target is "the unresolved nodes that are in the
    /// viewport at the time of the call", regardless of which operation made them visible. The
    /// visible set changes not only by `ILVN_VIEWPORT_CHANGED` (user scroll/resize) but also by
    /// the following routes:
    ///
    /// - Attaching children (expansion completion, `refresh_tree_path`, insertion of watching diffs)
    /// - Expansion/collapse. On collapse, the rows below move up into the viewport
    /// - Programmatic scrolling by `select_node` (the following of `sync_tree_with_current_path`)
    ///
    /// It used to submit only the children "directly under the parent and visible at the time of
    /// the call", so rows that appeared by scrolling later within the same operation, or rows that
    /// moved up through the addition or removal of other rows, stayed as provisional icons (#1104).
    /// Taking the whole visible viewport as the unit removes this miss.
    pub fn submit_role_resolves_for_visible_tree_nodes(state: &mut WindowState) {
        let visible: Vec<NodeHandle> = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            tv.visible_nodes()
        };
        let visible_set: std::collections::HashSet<NodeHandle> = visible.iter().copied().collect();

        // Cancel the in-flight jobs that went out of range.
        if let Some(jm) = state.services.job_manager.as_ref() {
            let to_cancel: Vec<(NodeHandle, crate::application::job_manager::JobId)> = state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .iter()
                .filter(|(h, _)| !visible_set.contains(h))
                .map(|(h, id)| (*h, *id))
                .collect();
            for (h, id) in to_cancel {
                jm.request_cancel(id);
                state.ui.tree_view_state.in_flight_role_jobs.remove(&h);
            }
        }

        Self::submit_role_resolves_for(state, &visible);
    }

    /// Recursively enumerates the set of descendant node handles of `h_parent` from the model
    /// (`h_parent` itself is not included).
    fn collect_descendant_tree_handles(
        tv: &dyn TreeViewOperation,
        h_parent: NodeHandle,
    ) -> Vec<NodeHandle> {
        let mut result = Vec::new();
        let mut stack = vec![h_parent];
        while let Some(parent) = stack.pop() {
            for child in tv.node_children(parent) {
                result.push(child);
                stack.push(child);
            }
        }
        result
    }

    /// Always call this before replacing children (`set_children` / `reset_node_children`).
    /// Completely removes the nodes registered as descendants of `h_parent` from `item_map` /
    /// `resolved_role_handles` / `in_flight_role_jobs`, and cancels the in-flight jobs. This keeps
    /// stale "resolved" flags from being carried over to new nodes (#477 PR review finding 5).
    pub fn clear_tree_subtree_state(state: &mut WindowState, h_parent: NodeHandle) {
        let descendants = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            Self::collect_descendant_tree_handles(tv.as_ref(), h_parent)
        };
        if descendants.is_empty() {
            return;
        }
        let mut to_cancel = Vec::new();
        for h in &descendants {
            state.ui.tree_view_state.item_map.remove(h);
            state.ui.tree_view_state.resolved_role_handles.remove(h);
            if let Some(id) = state.ui.tree_view_state.in_flight_role_jobs.remove(h) {
                to_cancel.push(id);
            }
        }
        if let Some(jm) = state.services.job_manager.as_ref() {
            for id in to_cancel {
                jm.request_cancel(id);
            }
        }
    }

    /// Also cleans out of the bookkeeping the HTREEITEMs that vanished from `item_map`.
    /// Call it right after `item_map.retain` is called in `refresh_tree_path` and the like.
    pub fn gc_tree_role_bookkeeping(state: &mut WindowState) {
        let valid: std::collections::HashSet<NodeHandle> =
            state.ui.tree_view_state.item_map.keys().copied().collect();
        state
            .ui
            .tree_view_state
            .resolved_role_handles
            .retain(|h| valid.contains(h));
        if let Some(jm) = state.services.job_manager.as_ref() {
            let to_drop: Vec<(NodeHandle, crate::application::job_manager::JobId)> = state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .iter()
                .filter(|(h, _)| !valid.contains(h))
                .map(|(h, id)| (*h, *id))
                .collect();
            for (h, id) in to_drop {
                jm.request_cancel(id);
                state.ui.tree_view_state.in_flight_role_jobs.remove(&h);
            }
        }
    }

    /// Receives the TreeView payload from `AppMessage::RoleResolved` and replaces the icon of the
    /// HTREEITEM. `index` holds the `isize` of the HTREEITEM cast to `usize`, so it is converted
    /// back and used as is.
    pub fn apply_resolved_icon_to_tree(
        state: &mut WindowState,
        index: usize,
        icon: crate::application::item_model::IconRef,
    ) {
        // The `RoleItem.index` of the role resolution carries the node handle (usize) as is.
        let node: NodeHandle = index;
        // Remove it from in-flight and add it to the resolved set (ignore if it no longer exists in item_map).
        state.ui.tree_view_state.in_flight_role_jobs.remove(&node);
        if !state.ui.tree_view_state.item_map.contains_key(&node) {
            return;
        }
        state.ui.tree_view_state.resolved_role_handles.insert(node);

        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.apply_resolved_icon_for_node(node, icon);
        }
    }

    /// On the per-folder "show hidden files" toggle (#835) and the like, re-fetches the children
    /// and reflects the change of the hidden filter only when the tree node of `path` is already
    /// loaded. If it is not loaded or absent, nothing is done (so that a collapsed node is not
    /// expanded on its own by the toggle).
    pub fn reload_loaded_folder_node(state: &mut WindowState, path: &Path) {
        let vpath = VirtualPath::from_string(&path.to_string_lossy());
        let Some(h_item) = Self::find_tree_item_by_virtual_path(state, &vpath) else {
            return;
        };
        let loaded = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.is_node_loaded(h_item));
        if loaded {
            Self::refresh_tree_path(state, path);
        }
    }

    /// After a file operation completes, for the current folder of a pane that has a **file system
    /// without directory watching (#537)** open, re-fetches the children if the corresponding
    /// node of the tree is loaded (#1306).
    ///
    /// For local, watching reflects creation, deletion and rename into the tree as diffs (#549),
    /// but cloud and connection file systems have no watching, so the tree stays stale even when
    /// the folder structure changed through the operation. The entry point of the following is this
    /// one place — `sync_tree_with_current_path` follows the convention of not populating the
    /// current node itself (#659 / real-machine report #11), so it cannot pick this up.
    ///
    /// The targets are "the displayed folders the operation may have affected" = the current
    /// folder of each pane. Even when both panes have the same folder open, one re-fetch is
    /// enough, so they are deduplicated by canonical URL.
    pub fn reload_unwatched_current_folders(
        state: &mut WindowState,
        hwnd: HWND,
        operated: Option<(VirtualPath, usize)>,
    ) {
        // Re-fetch the parent **first**. If run at the same time as the current one, the parent's
        // `set_children` rebuilds the current node and the completion on the current side is
        // discarded as addressed to an old handle (review finding).
        let reloaded_parent = Self::reload_tree_parent_of_operated_node(state, hwnd, operated);

        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let targets: Vec<VirtualPath> = state
            .ui
            .pane_manager
            .panes
            .iter()
            .filter(|pane| pane.get_current_fs().as_watchable().is_none())
            .map(|pane| pane.get_current_path().clone())
            .filter(|vpath| seen.insert(vpath.to_canonical_url()))
            .collect();

        for vpath in targets {
            // Exclude the section headings (`cloud://` / `pinned://` / `drives://` / `wsl://`).
            // Their contents are decided by config and device enumeration and do not change through
            // file operations. Moreover the children are attached in a **fixed order**
            // (`set_children_ordered`, #656 / #657), and re-fetching through the expansion job would
            // reorder them by name.
            if crate::application::navigator::is_section_root(
                &vpath.to_path_buf().to_string_lossy(),
            ) {
                continue;
            }
            let Some(node) = Self::find_tree_item_by_virtual_path(state, &vpath) else {
                continue;
            };
            // Skip a node covered by the parent's re-fetch. If both were submitted, the completion
            // on the current side would arrive after the parent's `set_children` rebuilt this node
            // and be discarded as addressed to an old handle (i.e. the children that were supposed
            // to be re-fetched are not reflected).
            let covered_by_parent = state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.node_parent(node))
                == reloaded_parent;
            if covered_by_parent {
                continue;
            }
            // If not loaded, there are no children to re-fetch (the latest is read when it is expanded).
            let loaded = state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .is_some_and(|tv| tv.is_node_loaded(node));
            if !loaded {
                continue;
            }
            Self::reload_tree_children(state, hwnd, node, &vpath.to_path_buf());
        }
    }

    /// When an operation targeting the selected node of the tree removes or replaces that node
    /// itself, re-fetches the **parent noted at submission time** (#1306). Returns the node that
    /// was re-fetched.
    ///
    /// The material for the decision is split between submission time (the origin of the
    /// operation) and completion time (the kind of operation) because each is known only at that
    /// moment. Looking at the origin of the operation by the focus at completion time would miss it
    /// just because the focus moved after submission. The kind of operation cannot be looked at at
    /// submission time (the kind is carried by the completion notification). The JobId check of the
    /// note is done by `handle_file_op_complete`, and only the entry for the job in question comes
    /// here.
    fn reload_tree_parent_of_operated_node(
        state: &mut WindowState,
        hwnd: HWND,
        operated: Option<(VirtualPath, usize)>,
    ) -> Option<NodeHandle> {
        let (parent_vpath, op_type) = operated?;
        // An operation that does not remove or replace the selected node itself (creation, etc.)
        // does not change the child set of the parent. Re-fetching here would only conflict with
        // the re-fetch of the current (= selected) node and gain nothing.
        if !replaces_selected_node(op_type) {
            return None;
        }
        // Watching (#537) is provided only by the local FS that has `as_watchable()`, and on the
        // tree that corresponds to the `Physical` node (the same criterion as
        // `desired_tree_watch_paths`). For those, the diff application picks up deletion and rename.
        if matches!(parent_vpath, VirtualPath::Physical(_)) {
            return None;
        }
        let node = Self::find_tree_item_by_virtual_path(state, &parent_vpath)?;
        let loaded = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.is_node_loaded(node));
        if !loaded {
            return None;
        }
        Self::reload_tree_children(state, hwnd, node, &parent_vpath.to_path_buf());
        Some(node)
    }

    /// The `VirtualPath` of the **parent node** of the node selected in the tree (#1306).
    ///
    /// It uses **the parent on the tree**, not the parent on the path (`VirtualPath::parent()`).
    /// Under Pinned and sections the two do not coincide, and what should be re-fetched is the
    /// tree side that holds the child set.
    pub fn tree_selected_parent_vpath(state: &WindowState) -> Option<VirtualPath> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        if state.ui.layout_state.last_focused_pane
            != crate::presentation::windows::window_state::FocusedPane::TreeView
        {
            return None;
        }
        let node = tv.selected_node()?;
        let parent = tv.node_parent(node)?;
        state.ui.tree_view_state.item_map.get(&parent).cloned()
    }

    pub fn refresh_tree_path(state: &mut WindowState, path: &Path) {
        // The share list of a server-only `\\HOST` (#1489) is a WNet enumeration, and an unknown host
        // blocks for several seconds. This function is a synchronous enumeration on the UI thread,
        // so it does not handle it (and the `file_system` below is the local FS, where
        // `FindFirstFileW("\\HOST\*")` returns no shares and would replace the children with an
        // empty set). Only the async load on expansion (`load_tree_children`) fetches the list. The
        // same grounds apply to why no re-fetch from the show-hidden-files toggle is needed: shares
        // have no hidden attribute.
        if crate::domain::virtual_path::unc_server_root(path).is_some() {
            return;
        }
        let vpath = VirtualPath::from_string(&path.to_string_lossy());
        let Some(h_item) = Self::find_tree_item_by_virtual_path(state, &vpath) else {
            return;
        };
        // Remove the bookkeeping completely before replacing the model's children (#477 review
        // finding 5).
        Self::clear_tree_subtree_state(state, h_item);

        // Delete the descendant entries of path from item_map (the node itself is kept).
        // Compare with a separator-terminated prefix to keep the component boundary.
        let path_str = vpath.to_canonical_url();
        // The separator of the canonical URL: Shell uses a backslash (derived from the parsing name), others use `/`
        let sep = match &vpath {
            VirtualPath::Shell(_) => '\\',
            _ => '/',
        };
        let path_prefix = format!("{}{}", path_str, sep);
        state.ui.tree_view_state.item_map.retain(|_, vp| {
            let vp_str = vp.to_canonical_url();
            vp_str == path_str || !vp_str.starts_with(&path_prefix)
        });

        // Fetch the children synchronously and replace them. The provisional icon is assigned by the
        // model from file_type, and the visible-range role resolution job (#477) replaces it with
        // the real icon later.
        let fs = if VirtualPath::is_shell_parsing_name(&path.to_string_lossy()) {
            state.services.shell_fs.clone()
        } else {
            state.services.file_system.clone()
        };
        // #835 / #1457: exclude the out-of-scope directories with the same enumeration filter as on
        // expansion (spawn_tree_expansion_job). The reload after the toggle (toggle_show_hidden ->
        // refresh_tree_path) reflects the new setting.
        let visibility = DirectoryListingController::resolve_visibility(state, &vpath);
        let children: Vec<FileItem> = if let Ok(items) =
            crate::domain::file_system::collect_directory(fs.as_ref(), path)
        {
            let mut dirs: Vec<_> = items
                .into_iter()
                .filter(|i| {
                    i.file_type.is_dir() && i.name != "." && i.name != ".." && visibility.admits(i)
                })
                .collect();
            dirs.sort_by(|a, b| a.name.cmp(&b.name));
            dirs
        } else {
            Vec::new()
        };
        let child_vpaths: Vec<VirtualPath> = children
            .iter()
            .map(|dir| VirtualPath::from_string(&dir.path.to_string_lossy()))
            .collect();
        if let Some(tv) = &state.ui.tree_view_state.view {
            let handles = tv.set_children(h_item, children);
            for (node, vp) in handles.into_iter().zip(child_vpaths) {
                state.ui.tree_view_state.item_map.insert(node, vp);
            }
            tv.expand_node(h_item);
        }
        // The children were replaced. The results of the background stat in progress (#1206)
        // become stale.
        state.ui.tree_view_state.bump_population_generation(h_item);
        // Resolve asynchronously the icons of the visible viewport that changed through the
        // replacement of the children. (The bookkeeping of the old descendants has been removed by
        // `clear_tree_subtree_state` before set_children.)
        Self::submit_role_resolves_for_visible_tree_nodes(state);
    }

    /// Makes the local directory watching (#537) of the tree follow the current expansion state.
    ///
    /// The desired watch targets = the set of paths of "the local directory nodes currently
    /// expanded". Each node is watched non-recursively (`bWatchSubtree=FALSE`) to detect
    /// creation/deletion/rename directly under it. Watching that is no longer needed (collapse,
    /// moving to another root) is stopped by `Drop`, and watching is set up on newly expanded
    /// nodes. Called from `sync_tree_with_current_path` (URL following) and on expansion completion.
    /// Computes "the set of target paths of the local directory watching to set up" from the
    /// current tree state (the pure-function version of the decision logic of
    /// [`Self::reconcile_tree_watchers`], #701).
    ///
    /// The targets are only real local directories that "exist on the visible tree (all ancestors
    /// expanded) and are expanded". When a parent is collapsed, the model makes the descendants
    /// invisible while keeping their expanded flags, so with `is_node_expanded` alone the watching
    /// under a collapsed subtree would remain. `is_node_visible` restricts to the visible tree and
    /// removes unneeded watching. Pseudo Physical paths (`sharepoint-root://` etc.) have
    /// `is_absolute()==false`, and cloud `VirtualPath`s are not Physical, so they are excluded.
    /// Empty set when there is no view.
    ///
    /// The auto-refresh tuning (#1375) also takes effect here (pause, exclusion patterns). **Only
    /// the item-count threshold does not take effect** — a tree node does not know the item count
    /// of its folder (the number of subfolders read as children is a different thing), and
    /// recounting would need the directory scan that the threshold is trying to avoid, so it
    /// queries with `item_count = None` (unknown). This asymmetry is stated in
    /// `docs/dev/architecture/directory_watcher.md`.
    fn desired_tree_watch_paths(state: &WindowState) -> std::collections::HashSet<PathBuf> {
        Self::watchable_tree_nodes(state)
            .into_iter()
            .map(|(_, path)| path)
            .collect()
    }

    /// Returns the watch-target nodes as `(handle, path)` (the substance of
    /// [`Self::desired_tree_watch_paths`]).
    ///
    /// Re-establishing the watching needs only the path, but resuming the auto-refresh (#1375)
    /// re-fetches the children of this node, so **the handle is needed too**. If the same set were
    /// counted in 2 ways, a mismatch such as "watching was set up but no re-fetch happens (or the
    /// reverse)" would silently creep in when only one of the conditions changes, so the decision
    /// is placed in this one place and only the projection differs.
    fn watchable_tree_nodes(state: &WindowState) -> Vec<(NodeHandle, PathBuf)> {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return Vec::new();
        };
        state
            .ui
            .tree_view_state
            .item_map
            .iter()
            .filter(|(node, vpath)| {
                matches!(vpath, VirtualPath::Physical(p) if p.is_absolute())
                    && tv.is_node_visible(**node)
                    && tv.is_node_expanded(**node)
            })
            .filter_map(|(node, vpath)| Some((*node, vpath.as_physical_path()?.clone())))
            .filter(|(_, path)| state.ui.watch.allows(path, None))
            .collect()
    }

    /// When auto-refresh resumes, takes the changes made while it was stopped into the tree again
    /// (#1375).
    ///
    /// The targets are the same set as the watching (real local directories that are visible and
    /// expanded). Events for creation/deletion/rename during the stop have not arrived, so unless
    /// the children are re-fetched here, they **stay stale until collapsed and reopened**. The
    /// fetch goes through the expansion job (Concurrent lane), so the UI thread does not stall.
    pub fn reload_watched_nodes(state: &mut WindowState, hwnd: HWND) {
        for (node, path) in Self::watchable_tree_nodes(state) {
            Self::reload_tree_children(state, hwnd, node, &path);
        }
    }

    /// When the enumeration filter (always-hidden patterns, #1457) changes, re-fetches the
    /// children of the node of **each pane's current folder** if it is loaded (the same scope as
    /// the show-hidden-files toggle #835).
    ///
    /// "All visible and expanded nodes" must not be re-fetched — `set_children` replaces the
    /// expansion below it wholesale, so re-fetching even `C:\` and the section pseudo roots would
    /// collapse the whole tree up to the top level (observed in the real-machine verification of
    /// #1457). Other expanded nodes go through the new filter the next time they are collapsed and
    /// opened. The file system does not matter (the current folder of cloud is also a target), but
    /// the section headings are excluded because their contents are decided by settings and
    /// device enumeration and are in a fixed order (the same judgment as
    /// `reload_unwatched_current_folders`).
    pub fn reload_current_folder_nodes(state: &mut WindowState, hwnd: HWND) {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let targets: Vec<VirtualPath> = state
            .ui
            .pane_manager
            .panes
            .iter()
            .map(|pane| pane.get_current_path().clone())
            .filter(|vpath| seen.insert(vpath.to_canonical_url()))
            .collect();
        for vpath in targets {
            if crate::application::navigator::is_section_root(
                &vpath.to_path_buf().to_string_lossy(),
            ) {
                continue;
            }
            let Some(node) = Self::find_tree_item_by_virtual_path(state, &vpath) else {
                continue;
            };
            let loaded = state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .is_some_and(|tv| tv.is_node_loaded(node));
            if !loaded {
                continue;
            }
            Self::reload_tree_children(state, hwnd, node, &vpath.to_path_buf());
        }
    }

    /// The following after the state of the tree changed through expansion/collapse (on receiving
    /// `ILVN_TREE_EXPANSION_CHANGED`).
    ///
    /// It bundles the re-establishment of watching (stopped on collapse, #537) and the submission
    /// of role resolution for the visible viewport (#1104). Re-expanding a loaded node does not
    /// fire `ILVN_EXPAND_NEEDED`, and on collapse the rows below move up, so in both cases this
    /// notification is the only chance to submit.
    pub fn on_tree_expansion_changed(state: &mut WindowState, window: HWND) {
        Self::reconcile_tree_watchers(state, window);
        Self::submit_role_resolves_for_visible_tree_nodes(state);
    }

    pub fn reconcile_tree_watchers(state: &mut WindowState, window: HWND) {
        // Collect the desired watch-target paths. If there is no view, stop everything.
        if state.ui.tree_view_state.view.is_none() {
            state.ui.tree_watch.watchers.clear();
            return;
        }
        let desired = Self::desired_tree_watch_paths(state);

        // Stop watching that is no longer needed (the thread ends on Drop).
        state
            .ui
            .tree_watch
            .watchers
            .retain(|path, _| desired.contains(path));
        // Keep the child-attachment generations (#1206) in the same set as the watch targets too.
        // No events accumulate for a path that is not watched = no check target is needed either,
        // so they are dropped so as not to grow without bound during a session. Dropping is safe
        // because the value is a monotonic token (`population_clock`). With an implementation that
        // recounts from 1 per parent, an entry removed here would return to the same value on
        // re-expansion and miss an ABA.
        state
            .ui
            .tree_view_state
            .population_generations
            .retain(|path, _| desired.contains(path));

        // Set up the newly required watching (non-recursive, a dedicated events queue per watcher).
        // The watch root of each watcher = the parent directory path, so the base name carried by
        // events corresponds directly to the name of the child right under it (#549). Attaching
        // does not block (#1214): opening the handle is done on the worker side, and an open failure
        // (a path with no real entity, a temporary network drop, etc.) is recovered by the worker's
        // own retry (it cannot be observed from here, and the contains_key guard prevents
        // re-attaching). HWND is not Send, so it is captured as isize, restored inside the callback
        // and AppMessage::TreeFsChanged is posted (the infra layer does not know WM_APP, #685).
        let hwnd_raw = window.0 as isize;
        // Watching is set up through the FileSystem capability (#693). The watch targets are always
        // local Physical and `as_watchable()` returns Some. For a file system that does not support
        // it, fall back to no watching.
        let fs = state.services.file_system.clone();
        // The debounce window is handed over once per watch (#1375). When it changes through a
        // settings change, `on_settings_changed` re-establishes all watching.
        let debounce = state.ui.watch.debounce();
        for path in desired {
            if state.ui.tree_watch.watchers.contains_key(&path) {
                continue;
            }
            let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let watch_result = fs.as_watchable().map(|w| {
                w.watch(
                    &path,
                    Box::new(move || {
                        crate::presentation::windows::main_window::app_message::post_app_message(
                            windows::Win32::Foundation::HWND(hwnd_raw as *mut _),
                            crate::presentation::windows::main_window::app_message::AppMessage::TreeFsChanged,
                        );
                    }),
                    Some(events.clone()),
                    debounce,
                )
            });
            match watch_result {
                Some(Ok(watcher)) => {
                    state.ui.tree_watch.watchers.insert(
                        path,
                        crate::presentation::windows::window_state::state::TreeNodeWatcher {
                            watcher,
                            events,
                        },
                    );
                }
                Some(Err(e)) => {
                    log::warn!("Failed to watch tree node {:?}: {}", path, e);
                }
                None => {
                    log::warn!("File system is not watchable for tree node {:?}", path);
                }
            }
        }
    }

    /// Handles the change notification of tree watching (#537 / #549). It drains the normalized
    /// [`FsEvent`] queue accumulated by each watcher per parent directory (= the map key of the
    /// watcher) and **applies diffs per kind** to the children of the corresponding node (avoiding
    /// a full re-list of the children).
    ///
    /// It processes shallower paths first, and skips what is under an ancestor on which
    /// `refresh_tree_path` ran as a fallback (Overflow / stat failure / rename of a loaded
    /// subtree), because the ancestor's re-fetch covers the descendants and collapses them again.
    /// After applying the diffs, the expansion state, the selection and the resolved icons are
    /// preserved.
    ///
    /// **The per-item stat is not run on the UI thread (#1206).** `get_item` is needed to decide
    /// "is it a directory", and it blocks for 12 to 20 seconds on a network drive (measurement).
    /// After draining, the stats are taken together on a background thread, and once the result
    /// returns via `AppMessage::TreeFsEventsStatted`, [`Self::handle_tree_fs_events_statted`] runs
    /// the decision logic. A batch that needs no stat at all (only deletions, Modified and
    /// Overflow) is applied on the spot.
    pub fn handle_tree_fs_change(state: &mut WindowState, hwnd: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        use crate::presentation::windows::window_state::fs_event_stat::{self, StatKey};

        // **Do not drain** while waiting for the result of a background stat (#1206). If drained
        // here, subsequent events that arrived while waiting would be applied first and the order
        // would be swapped. This function is re-entered after the result is applied. The claim
        // ticket is taken **before** the drain (the same reason as on the list side).
        let Some(ticket) = fs_event_stat::begin_stat(&state.ui.fs_event_stat, StatKey::Tree) else {
            return;
        };

        // Drain the events accumulated by each watcher per parent directory (the map key). Also note
        // the child-attachment generation of that parent (to check, when the result is applied,
        // that it has not been re-expanded).
        let mut batches: Vec<fs_event_stat::TreeStatBatch> = state
            .ui
            .tree_watch
            .watchers
            .iter()
            .filter_map(|(path, w)| {
                let evs = w.events.lock().ok().map(|mut g| std::mem::take(&mut *g))?;
                (!evs.is_empty()).then(|| (path.clone(), evs))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|(dir, events)| fs_event_stat::TreeStatBatch {
                population_generation: state.ui.tree_view_state.population_generation_of(&dir),
                dir,
                events,
            })
            .collect();
        if batches.is_empty() {
            return;
        }
        // Process shallowest first (ascending component count) so that ancestors are handled first.
        batches.sort_by_key(|b| b.dir.components().count());

        // If no name needs a stat to build the diff, apply on the spot without going to the background.
        if !batches
            .iter()
            .any(|b| !fs_event_stat::tree_stat_targets(&b.events).is_empty())
        {
            drop(ticket);
            let stats = fs_event_stat::FsEventStats::default();
            Self::apply_tree_batches(state, hwnd, batches, &stats);
            return;
        }

        let fs = state.services.file_system.clone();
        let hwnd_raw = hwnd.0 as isize;
        let spawned = std::thread::Builder::new()
            .name("nf-tree-fs-event-stat".to_string())
            .spawn(move || {
                let stats =
                    fs_event_stat::collect_batches(&fs, &batches, fs_event_stat::tree_stat_targets);
                // Do not lower the mark; carry it in the message (the same reason as on the list
                // side = to prevent the order from being overtaken).
                if hwnd_raw != 0 {
                    post_app_message(
                        HWND(hwnd_raw as *mut _),
                        AppMessage::TreeFsEventsStatted(fs_event_stat::TreeStatResult {
                            batches,
                            stats,
                            ticket,
                        }),
                    );
                }
            });
        // `thread::spawn` panics when creation fails. It is received with `Builder`, and the drained
        // batches are lost together with the closure, so the nodes in question are fully re-fetched
        // to restore consistency.
        if let Err(e) = spawned {
            log::warn!("Failed to spawn tree fs event stat worker: {e}");
            Self::refresh_watched_tree_paths(state, hwnd);
        }
    }

    /// On the completion of a background stat (#1206), applies the drained batches to the tree as
    /// diffs.
    ///
    /// The applying side re-checks every time whether the parent node exists and whether it is
    /// expanded/loaded, so if the tree moved during the stat, the batch in question naturally
    /// becomes a no-op. After applying, it proceeds to process the pending items that accumulated
    /// while waiting.
    ///
    /// Only the batches of parents whose children were replaced during the stat are dropped.
    /// **Only that parent's batch** — the batches of unrelated parents are not caught up in it
    /// (PR#1213 re-review finding). Dropping loses the drained events, so collateral damage would
    /// create "an update that is never reflected unless an additional notification arrives".
    pub fn handle_tree_fs_events_statted(
        state: &mut WindowState,
        hwnd: HWND,
        result: crate::presentation::windows::window_state::fs_event_stat::TreeStatResult,
    ) {
        let crate::presentation::windows::window_state::fs_event_stat::TreeStatResult {
            batches,
            stats,
            ticket,
        } = result;
        // For a replaced parent, the re-fetched children are authoritative. Applying an old `Added`
        // there would grow a node that does not exist, and an old `Removed` would delete a node
        // that survives.
        let batches: Vec<_> = batches
            .into_iter()
            .filter(|b| {
                state.ui.tree_view_state.population_generation_of(&b.dir) == b.population_generation
            })
            .collect();
        if !batches.is_empty() {
            Self::apply_tree_batches(state, hwnd, batches, &stats);
        }
        // Lower the mark only after this batch has been applied. Until then the next stat is not
        // allowed to start.
        drop(ticket);
        // Drain here what was put off during the stat (if a new stat is needed, it goes to the
        // background again).
        Self::handle_tree_fs_change(state, hwnd);
    }

    /// Fully re-fetches the watched tree nodes (#1206). A defensive route for when drained events
    /// were lost; it restores, with a full fetch, the consistency that diffs cannot restore.
    fn refresh_watched_tree_paths(state: &mut WindowState, hwnd: HWND) {
        let mut paths: Vec<PathBuf> = state.ui.tree_watch.watchers.keys().cloned().collect();
        // Process shallowest first and skip what is under an already re-fetched ancestor (the
        // ancestor's re-fetch covers the descendants).
        paths.sort_by_key(|p| p.components().count());
        let mut refreshed: Vec<PathBuf> = Vec::new();
        for path in paths {
            if refreshed.iter().any(|a| path.starts_with(a)) {
                continue;
            }
            Self::refresh_tree_path(state, &path);
            refreshed.push(path);
        }
        Self::reconcile_tree_watchers(state, hwnd);
    }

    /// Applies the drained batches to the tree as diffs, using the stat results taken beforehand
    /// (#549 / #1206).
    fn apply_tree_batches(
        state: &mut WindowState,
        hwnd: HWND,
        batches: Vec<crate::presentation::windows::window_state::fs_event_stat::TreeStatBatch>,
        stats: &crate::presentation::windows::window_state::fs_event_stat::FsEventStats,
    ) {
        // Note the VirtualPath of the selected node before applying. If the selection handle is
        // discarded by a deletion or a fallback refresh, a selection that holds a visible index
        // shifts to an unrelated node, so selection changes during the application are ignored and
        // the selection is restored by vpath after the application.
        let selected_vpath = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .and_then(|tv| tv.selected_node())
            .and_then(|n| state.ui.tree_view_state.item_map.get(&n).cloned());

        let prev_ignore = state.ui.tree_view_state.ignore_selection_change;
        state.ui.tree_view_state.ignore_selection_change = true;

        let mut applied_any = false;
        let mut refreshed: Vec<PathBuf> = Vec::new();
        for batch in batches {
            // Skip what is under an ancestor already refreshed by the fallback (the ancestor's refresh
            // collapses again and covers it).
            if refreshed.iter().any(|a| batch.dir.starts_with(a)) {
                continue;
            }
            applied_any |= Self::apply_tree_fs_events_for_dir(
                state,
                &batch.dir,
                batch.events,
                stats,
                &mut refreshed,
            );
        }

        state.ui.tree_view_state.ignore_selection_change = prev_ignore;

        if applied_any {
            // Re-establish the watching made unnecessary by deletion/rename (collapsed nodes, under
            // vanished nodes).
            Self::reconcile_tree_watchers(state, hwnd);
            if let Some(vp) = &selected_vpath {
                Self::restore_selection_after_diff(state, hwnd, vp);
            }
            // The contents of the visible viewport changed through the insertion/deletion of the
            // diff and the scrolling of the selection restore. Resolve the icons of the rows that
            // moved up and appeared (#1104).
            Self::submit_role_resolves_for_visible_tree_nodes(state);
        }
    }

    /// Restores the selection after the children were replaced. If the selected node is intact,
    /// only the selection is put back. Only when the selected node was collapsed and vanished by
    /// the fallback refresh, it re-expands and re-selects down to the current location with sync.
    /// It is called from the application of watching diffs (`apply_tree_batches`) and from the
    /// async child re-fetch while locked (`handle_tree_expansion_complete`).
    ///
    /// If the selected node vanishes while the tree selection is locked (#1898), the lock's target
    /// is gone, so the lock is cleared (the realignment is held by `set_locked`). If the following
    /// side were called without clearing, the selection would move to the current location even
    /// though it is locked, and even a suspended following (`pending_selection_path`) would be set.
    fn restore_selection_after_diff(state: &mut WindowState, hwnd: HWND, selected: &VirtualPath) {
        match Self::find_tree_item_by_virtual_path(state, selected) {
            Some(h) => {
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.select_node(h);
                }
            }
            None => {
                if Self::set_locked(state, hwnd, false) {
                    super::StatusUiController::update_status_info(state);
                } else {
                    Self::sync_tree_with_current_path(state, hwnd);
                }
            }
        }
    }

    /// Applies the [`FsEvent`] queue of the parent directory `dir` to the children of that parent
    /// node as diffs, per kind (#549). Returns `true` if anything changed. In cases where a diff
    /// cannot be applied (Overflow / stat failure / rename of a loaded subtree), it fully
    /// re-fetches the parent with `refresh_tree_path`, records it in `refreshed` and returns `true`.
    ///
    /// If the parent node is not "expanded and loaded", nothing is done (the children are
    /// invisible and need no update; they are populated on re-expansion).
    ///
    /// `stats` are the stat results **taken beforehand on a background thread** (#1206). An item
    /// without a result (stat failure) cannot have a diff applied, so the parent falls back to a
    /// full re-fetch.
    fn apply_tree_fs_events_for_dir(
        state: &mut WindowState,
        dir: &Path,
        events: Vec<FsEvent>,
        stats: &crate::presentation::windows::window_state::fs_event_stat::FsEventStats,
        refreshed: &mut Vec<PathBuf>,
    ) -> bool {
        let dir_vpath = VirtualPath::from_string(&dir.to_string_lossy());
        let Some(parent) = Self::find_tree_item_by_virtual_path(state, &dir_vpath) else {
            return false;
        };
        let ready = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.is_node_expanded(parent) && tv.is_node_loaded(parent));
        if !ready {
            return false;
        }
        // The enumeration filter (#835 hidden attribute + #1457 always-hidden patterns) is applied to
        // diffs too, so that a directory dropped on expansion (`TreeExpansionJob`) is not inserted
        // via a watch event — the resolution is the same single function as for expansion
        // (`resolve_visibility`), once per directory.
        let visibility = DirectoryListingController::resolve_visibility(state, &dir_vpath);

        let mut changed = false;
        for ev in events {
            match ev {
                // The tree shows only the name/icon. Changes to the mtime/size/attributes of an
                // existing entry are irrelevant.
                FsEvent::Modified(_) => {}
                // Buffer overflow: information was lost, so the parent falls back to a full re-fetch.
                FsEvent::Overflow => {
                    Self::refresh_tree_path(state, dir);
                    refreshed.push(dir.to_path_buf());
                    return true;
                }
                FsEvent::Added(name) => match stats.get(&dir.join(&name)) {
                    Some(item) if item.file_type.is_dir() && visibility.admits(item) => {
                        if Self::find_tree_child_by_name(state, parent, &name).is_none() {
                            let item = item.clone();
                            Self::insert_tree_child(state, parent, item);
                            changed = true;
                        }
                    }
                    // Files, and directories dropped by the enumeration filter, are not shown in the tree.
                    Some(_) => {}
                    // stat failure (deleted/moved right afterwards, etc.) -> fall back to a full re-fetch.
                    None => {
                        Self::refresh_tree_path(state, dir);
                        refreshed.push(dir.to_path_buf());
                        return true;
                    }
                },
                FsEvent::Removed(name) => {
                    if let Some(child) = Self::find_tree_child_by_name(state, parent, &name) {
                        Self::remove_tree_child(state, parent, child);
                        changed = true;
                    }
                    // If it is not in the tree (it was a file to begin with), ignore it.
                }
                FsEvent::Renamed { old_name, new_name } => {
                    match Self::find_tree_child_by_name(state, parent, &old_name) {
                        Some(child) => {
                            // If a loaded subtree exists below, the paths of the descendants become
                            // stale, so the parent falls back to a full re-fetch (deep expansion is
                            // collapsed, but it is correct).
                            let loaded = state
                                .ui
                                .tree_view_state
                                .view
                                .as_ref()
                                .is_some_and(|tv| tv.is_node_loaded(child));
                            if loaded {
                                Self::refresh_tree_path(state, dir);
                                refreshed.push(dir.to_path_buf());
                                return true;
                            }
                            match stats.get(&dir.join(&new_name)) {
                                Some(item)
                                    if item.file_type.is_dir() && visibility.admits(item) =>
                                {
                                    let item = item.clone();
                                    Self::update_tree_child(state, parent, child, item);
                                    changed = true;
                                }
                                // It is no longer a directory / became a name caught by the
                                // enumeration filter / vanished -> remove the old node from the tree.
                                Some(_) => {
                                    Self::remove_tree_child(state, parent, child);
                                    changed = true;
                                }
                                None => {
                                    Self::refresh_tree_path(state, dir);
                                    refreshed.push(dir.to_path_buf());
                                    return true;
                                }
                            }
                        }
                        // The old name is not in the tree (it was a file / not shown) -> if the new name
                        // is a directory to be shown, add it.
                        None => {
                            if let Some(item) = stats.get(&dir.join(&new_name))
                                && item.file_type.is_dir()
                                && visibility.admits(item)
                                && Self::find_tree_child_by_name(state, parent, &new_name).is_none()
                            {
                                let item = item.clone();
                                Self::insert_tree_child(state, parent, item);
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        changed
    }

    /// Returns the handle of the child node with display name `name` directly under `parent` (for
    /// the name check of tree diffs, #549).
    fn find_tree_child_by_name(
        state: &WindowState,
        parent: NodeHandle,
        name: &str,
    ) -> Option<NodeHandle> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        tv.node_children(parent)
            .into_iter()
            .find(|&c| tv.node_text(c).as_deref() == Some(name))
    }

    /// Inserts the local directory `item` as a diff into the children of `parent` and registers
    /// node -> VirtualPath (#549).
    fn insert_tree_child(state: &mut WindowState, parent: NodeHandle, item: FileItem) {
        let vpath = VirtualPath::from_string(&item.path.to_string_lossy());
        let node = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            tv.append_child(parent, item)
        };
        if let Some(node) = node {
            state.ui.tree_view_state.item_map.insert(node, vpath);
        }
    }

    /// Removes the child `child` of `parent` from the tree as a diff and cleans the bookkeeping
    /// including the descendants (#549).
    fn remove_tree_child(state: &mut WindowState, parent: NodeHandle, child: NodeHandle) {
        // Clean the descendants' item_map / resolved / in-flight jobs first.
        Self::clear_tree_subtree_state(state, child);
        // Clean the child's own bookkeeping.
        state.ui.tree_view_state.item_map.remove(&child);
        state
            .ui
            .tree_view_state
            .resolved_role_handles
            .remove(&child);
        if let Some(id) = state.ui.tree_view_state.in_flight_role_jobs.remove(&child)
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(id);
        }
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.remove_child(parent, child);
        }
    }

    /// Replaces the source data of the child `child` of `parent` with `item` (new name/path) and
    /// updates node -> VirtualPath (#549). It is a directory -> directory rename, so the icon
    /// (folder) is unchanged and the resolved flag is kept as is.
    fn update_tree_child(
        state: &mut WindowState,
        parent: NodeHandle,
        child: NodeHandle,
        item: FileItem,
    ) {
        let vpath = VirtualPath::from_string(&item.path.to_string_lossy());
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.update_child(parent, child, item);
        }
        state.ui.tree_view_state.item_map.insert(child, vpath);
    }

    /// Returns a cloud root and the like to "unexpanded, unloaded, no children" (the bookkeeping is
    /// also cleaned). A replacement for the native TreeView's "delete_children + dummy
    /// re-insertion". It is populated again on re-expansion.
    fn collapse_to_unloaded(state: &mut WindowState, h_item: NodeHandle) {
        Self::clear_tree_subtree_state(state, h_item);
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.reset_node_children(h_item);
        }
    }

    /// Attaches the child nodes of a cloud container (SharePoint site/library, etc.) to the model
    /// in a form where the display name and the VirtualPath diverge. Each node uses a fixed folder
    /// icon and is excluded from async role resolution (registered in `resolved_role_handles`).
    /// The `(label, vpath)` sequence is attached in order.
    fn attach_cloud_children(
        state: &mut WindowState,
        h_item: NodeHandle,
        items: Vec<(String, VirtualPath)>,
        folder_icon: crate::application::item_model::IconRef,
    ) {
        let children: Vec<FileItem> = items
            .iter()
            .map(|(label, vpath)| {
                FileItem::new(
                    label.clone(),
                    vpath.to_path_buf(),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )
            })
            .collect();
        let vpaths: Vec<VirtualPath> = items.into_iter().map(|(_, vp)| vp).collect();
        if let Some(tv) = &state.ui.tree_view_state.view {
            let handles = tv.set_children(h_item, children);
            for (node, vp) in handles.into_iter().zip(vpaths) {
                tv.apply_resolved_icon_for_node(node, folder_icon);
                state.ui.tree_view_state.item_map.insert(node, vp);
                state.ui.tree_view_state.resolved_role_handles.insert(node);
            }
            // In the re-populate right after sign-in, this node may be collapsed (because it was
            // collapse_to_unloaded while not signed in). Expand it after attaching the children to
            // make it visible. In the normal expansion flow it is already expanded, so this is a
            // no-op.
            tv.expand_node(h_item);
        }
        // The children were replaced. The results of the background stat in progress (#1206)
        // become stale.
        state.ui.tree_view_state.bump_population_generation(h_item);
    }

    /// Opens the SharePoint site URL input dialog (the delivery target of
    /// [`ModalDialogKind::SharepointSite`], #1940).
    ///
    /// The borrow has 3 intervals (the same shape as `popup_host`):
    /// 1. **Before opening** — take only the font, **by value**.
    /// 2. **During the modal** — zero borrow.
    /// 3. **After closing** — take it again, register and expand again (if canceled, collapse and
    ///    return to unloaded — to keep the expand button).
    ///
    /// # The target node is not carried from the posting side; it is looked up again after closing
    ///
    /// `NodeHandle` is an arena index, and it is invalidated and reused by a re-fetch of the parent
    /// or a tree rebuild (the convention of `pending_parent_reloads` in `tree_view_state.rs`).
    /// During the modal, watch events and navigation are also delivered, so carrying the index from
    /// before opening would **collapse a different node after closing**. Looking it up again from
    /// `SHAREPOINT_ROOT_PATH` is the same shape as the re-populate after sign-in
    /// (`app_messages.rs`) takes.
    ///
    /// [`ModalDialogKind::SharepointSite`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::SharepointSite
    ///
    /// # Safety
    ///
    /// `hwnd` is the main window, and this must be called from the UI thread.
    pub unsafe fn open_sharepoint_site(hwnd: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // Interval 1.
        let Some(h_font) = (unsafe { popup_host::state_of(hwnd) })
            .map(|state| state.ui.theme_state.h_font.unwrap_or_default())
        else {
            return;
        };
        // Interval 2.
        let result =
            crate::presentation::dialogs::sharepoint_site_dialog::SharepointSiteDialog::show(
                hwnd, h_font,
            );
        // Interval 3. The node is looked up again here (see the doc above). Not found = the SP root
        // itself vanished during the modal, so there is nothing to collapse or expand.
        let Some(state) = (unsafe { popup_host::state_of(hwnd) }) else {
            return;
        };
        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
        let Some(h_item) = Self::find_tree_item_by_virtual_path(state, &sp_root) else {
            return;
        };
        let Some((url, label)) = result else {
            // Canceled: collapse and return to unloaded to keep the expand button
            Self::collapse_to_unloaded(state, h_item);
            return;
        };
        let label_opt = if label.is_empty() || label == url {
            None
        } else {
            Some(label)
        };
        state
            .services
            .registered_folder_manager
            .add_with_label(url, label_opt);
        crate::presentation::windows::window_state::LayoutController::save_config(state, None);
        crate::presentation::windows::window_state::FolderBarController::notify_changed();
        Self::populate_sharepoint_root_children(state, hwnd, h_item);
    }

    /// Synchronously inserts the children of the SharePoint parent node.
    /// - 0 registered sites and not authenticated: prompt for sign-in (the confirmation is a `MessageBox`)
    /// - 0 registered sites and authenticated: **post** and open the URL input dialog (#1940)
    /// - Default site (no /sites/): place the libraries directly under SP
    /// - Ordinary site: insert a site node (sharepoint-site://) and lazily expand the libraries under it
    pub fn populate_sharepoint_root_children(
        state: &mut WindowState,
        hwnd: HWND,
        h_item: NodeHandle,
    ) {
        // Do nothing if the children are already loaded (a replacement for the native TreeView's
        // "has a dummy child" check).
        let needs_load = if let Some(tv) = &state.ui.tree_view_state.view {
            !tv.is_node_loaded(h_item)
        } else {
            return;
        };
        if !needs_load {
            return;
        }

        // If not authenticated, prompt for sign-in regardless of whether there are registered sites
        let is_authed = state
            .services
            .auth_services
            .get(ServiceType::SharePoint)
            .as_ref()
            .and_then(|a| a.is_authenticated().ok())
            .unwrap_or(false);
        if !is_authed {
            // Collapse **before posting** (#1957). It was collapsed regardless of the answer to the
            // confirmation, so there is no reason to delay it — moving it after the post would make
            // the node look expanded only while the dialog is shown.
            Self::collapse_to_unloaded(state, h_item);
            crate::presentation::windows::treeview_notify_handler::confirm_login_if_needed(
                state,
                hwnd,
                crate::presentation::windows::treeview_notify_handler::LoginTarget::SharePointRoot,
            );
            return;
        }

        // Authenticated: collect the registered sites
        let folders: Vec<_> = state
            .services
            .registered_folder_manager
            .get()
            .into_iter()
            .filter(|f| {
                matches!(
                    VirtualPath::from_string(&f.path),
                    VirtualPath::SharePoint { .. }
                )
            })
            .collect();

        // When there are 0 registered sites: show the URL input dialog
        //
        // **Post instead of opening here** (#1940). This function holds `&mut WindowState`, and the
        // modal loop of the dialog would overlap with that borrow. The one that opens it is
        // [`Self::open_sharepoint_site`]. **`h_item` is not taken along** — `NodeHandle` is
        // invalidated and reused by a tree rebuild during the modal, so the delivery target looks
        // it up again after closing (see the doc there).
        if folders.is_empty() {
            use crate::presentation::windows::main_window::app_message::{
                AppMessage, ModalDialogKind, post_app_message,
            };
            post_app_message(
                hwnd,
                AppMessage::ShowModalDialog(ModalDialogKind::SharepointSite),
            );
            return;
        }

        // Safety valve: if sharepoint_fs is not initialized, abort the expansion
        if state.services.cloud_fs.sharepoint().is_none() {
            Self::collapse_to_unloaded(state, h_item);
            return;
        }

        // Collect the items to insert beforehand: (label, vpath)
        // Nodes are deduplicated per site/library, and the path is normalized to the library root.
        // Everything is attached to the model as a directory, so it is expandable (the old
        // has_dummy_child is not needed).
        let mut items: Vec<(String, VirtualPath)> = Vec::new();

        for folder in &folders {
            let Some((site_url, library, _)) =
                VirtualPath::parse_sharepoint_url_parts(&folder.path)
            else {
                continue;
            };
            if site_url.contains('/') {
                // Ordinary site: one node per site
                let site_vpath = VirtualPath::Physical(PathBuf::from(format!(
                    "{}{}",
                    SHAREPOINT_SITE_PREFIX, site_url
                )));
                if items.iter().any(|(_, p)| p == &site_vpath) {
                    continue;
                }
                let display_name = folder
                    .label
                    .clone()
                    .unwrap_or_else(|| site_display_name(&site_url).to_string());
                items.push((display_name, site_vpath));
            } else {
                // Default site: deduplicate by library root URL and place directly under SP
                let library_root_url = VirtualPath::build_sharepoint_url(&site_url, &library, &[]);
                let library_root_vpath = VirtualPath::from_string(&library_root_url);
                if items.iter().any(|(_, p)| p == &library_root_vpath) {
                    continue;
                }
                let label = folder.label.clone().unwrap_or_else(|| library.clone());
                items.push((label, library_root_vpath));
            }
        }

        let folder_icon = crate::application::item_model::IconRef::plain(
            crate::infrastructure::system_icon::get_file_icon_index_virtual(
                &FileType::Directory,
                "",
            ),
        );
        Self::clear_tree_subtree_state(state, h_item);
        Self::attach_cloud_children(state, h_item, items, folder_icon);
    }

    /// Synchronously inserts the child libraries of a SharePoint site node (sharepoint-site://).
    fn populate_sharepoint_site_children(
        state: &mut WindowState,
        h_item: NodeHandle,
        site_url: &str,
    ) {
        let needs_load = if let Some(tv) = &state.ui.tree_view_state.view {
            !tv.is_node_loaded(h_item)
        } else {
            return;
        };
        if !needs_load {
            return;
        }

        let folders: Vec<_> = state
            .services
            .registered_folder_manager
            .get()
            .into_iter()
            .filter(|f| {
                matches!(
                    VirtualPath::from_string(&f.path),
                    VirtualPath::SharePoint { .. }
                )
            })
            .filter(|f| {
                VirtualPath::parse_sharepoint_url_parts(&f.path)
                    .map(|(su, _, _)| su == site_url)
                    .unwrap_or(false)
            })
            .collect();

        // Deduplicate by library root URL: collect (label, vpath) beforehand
        let mut items: Vec<(String, VirtualPath)> = Vec::new();
        for folder in &folders {
            let Some((_, library, _)) = VirtualPath::parse_sharepoint_url_parts(&folder.path)
            else {
                continue;
            };
            let library_root_url = VirtualPath::build_sharepoint_url(site_url, &library, &[]);
            let library_root_vpath = VirtualPath::from_string(&library_root_url);
            if items.iter().any(|(_, p)| p == &library_root_vpath) {
                continue;
            }
            let label = folder.label.clone().unwrap_or_else(|| library.clone());
            items.push((label, library_root_vpath));
        }

        let folder_icon = crate::application::item_model::IconRef::plain(
            crate::infrastructure::system_icon::get_file_icon_index_virtual(
                &FileType::Directory,
                "",
            ),
        );
        Self::clear_tree_subtree_state(state, h_item);
        Self::attach_cloud_children(state, h_item, items, folder_icon);
    }

    /// Adds one child to the expanded cloud container `parent` and registers a VirtualPath that
    /// diverges from the display name. It sets a fixed folder icon and excludes the node from async
    /// role resolution.
    fn append_cloud_child(
        state: &mut WindowState,
        parent: NodeHandle,
        label: &str,
        vpath: VirtualPath,
        folder_icon: crate::application::item_model::IconRef,
    ) {
        if let Some(tv) = &state.ui.tree_view_state.view {
            let item = FileItem::new(
                label.to_string(),
                vpath.to_path_buf(),
                FileType::Directory,
                0,
                None,
                0,
            );
            if let Some(node) = tv.append_child(parent, item) {
                tv.apply_resolved_icon_for_node(node, folder_icon);
                state.ui.tree_view_state.item_map.insert(node, vpath);
                state.ui.tree_view_state.resolved_role_handles.insert(node);
            }
        }
    }

    /// Adds a new site/library node when the SharePoint parent node is expanded.
    /// If it is not expanded (not loaded), nothing is done (populate_sharepoint_root_children loads
    /// it on the next expansion).
    pub fn add_sharepoint_site_to_tree(state: &mut WindowState, url: &str) {
        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
        let Some(h_sp) = Self::find_tree_item_by_virtual_path(state, &sp_root) else {
            return;
        };

        // If the SP root is not loaded (not expanded), do nothing
        let sp_loaded = if let Some(tv) = &state.ui.tree_view_state.view {
            tv.is_node_loaded(h_sp)
        } else {
            return;
        };
        if !sp_loaded {
            return;
        }

        let Some((site_url, library, _)) = VirtualPath::parse_sharepoint_url_parts(url) else {
            return;
        };

        // Normalize to the library root URL (deduplicate per library even when a subfolder is registered)
        let library_root_url = VirtualPath::build_sharepoint_url(&site_url, &library, &[]);
        let library_root_vpath = VirtualPath::from_string(&library_root_url);

        let folder_icon = crate::application::item_model::IconRef::plain(
            crate::infrastructure::system_icon::get_file_icon_index_virtual(
                &FileType::Directory,
                "",
            ),
        );
        if !site_url.contains('/') {
            // Default site: add the library root directly under SP
            if Self::find_tree_item_by_virtual_path(state, &library_root_vpath).is_some() {
                return;
            }
            Self::append_cloud_child(state, h_sp, &library, library_root_vpath, folder_icon);
        } else {
            // Ordinary site
            let site_vpath = VirtualPath::Physical(PathBuf::from(format!(
                "{}{}",
                SHAREPOINT_SITE_PREFIX, site_url
            )));
            if let Some(h_site) = Self::find_tree_item_by_virtual_path(state, &site_vpath) {
                // The site node exists: if expanded (loaded), add the library; if not expanded, do nothing
                let site_loaded = if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.is_node_loaded(h_site)
                } else {
                    return;
                };
                if !site_loaded {
                    return;
                }
                if Self::find_tree_item_by_virtual_path(state, &library_root_vpath).is_some() {
                    return;
                }
                Self::append_cloud_child(state, h_site, &library, library_root_vpath, folder_icon);
            } else {
                // The site node does not exist: add a new site node directly under SP
                let display_name = state
                    .services
                    .registered_folder_manager
                    .get()
                    .into_iter()
                    .find(|f| {
                        VirtualPath::parse_sharepoint_url_parts(&f.path)
                            .map(|(su, _, _)| su == site_url)
                            .unwrap_or(false)
                    })
                    .and_then(|f| f.label.clone())
                    .unwrap_or_else(|| site_display_name(&site_url).to_string());
                Self::append_cloud_child(state, h_sp, &display_name, site_vpath, folder_icon);
            }
        }
    }

    /// Adds one pin node as a diff to the "Pinned" section (`pinned://`, #657).
    ///
    /// It avoids `rebuild_tree_roots` (rebuilding the whole tree) and only does one `append_child`
    /// of a node under the pin section, thereby preserving the expansion state of the other
    /// sections, the current selection and the scroll position (`append_child` redraws while
    /// keeping the selected node). When the section is not loaded (not expanded), nothing is done
    /// (the `pinned://` section pseudo file system loads it on the next expansion). If the same
    /// pin is already under it, it is not added twice.
    pub fn add_pin_to_tree(state: &mut WindowState, pin_path: &str) {
        let pinned_root = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
        ));
        let Some(h_pinned) = Self::find_tree_item_by_virtual_path(state, &pinned_root) else {
            return;
        };
        let vpath = VirtualPath::from_string(pin_path);
        if let Some(tv) = &state.ui.tree_view_state.view {
            if !tv.is_node_loaded(h_pinned) {
                return;
            }
            let dup = tv
                .node_children(h_pinned)
                .into_iter()
                .any(|c| state.ui.tree_view_state.item_map.get(&c) == Some(&vpath));
            if dup {
                return;
            }
            // A pin of a service root gets the brand SVG, a local one gets the real folder icon, and a
            // cloud subfolder gets the fixed folder icon (the same rule as the pin-child construction
            // of build_tree_roots). The shell resolution of the display name/icon accesses the real
            // path, so it is wrapped in FAILCRITICALERRORS so that the UI thread does not block on
            // the pin of a disconnected drive (#657 review).
            let (name, icon, resolved) =
                crate::infrastructure::drives_root_filesystem::with_fail_critical_errors(|| {
                    let name = crate::infrastructure::pinned_root_filesystem::pinned_display_name(
                        pin_path,
                    );
                    use crate::application::item_model::IconRef;
                    let (icon, resolved) = match crate::application::navigator::service_svg_id(
                        pin_path,
                    ) {
                        Some(res_id) => {
                            (IconRef::plain(tv.custom_icon_from_svg(res_id, None)), true)
                        }
                        // The share of a WSL distribution does not hand the real UNC to the shell API
                        // and uses the fixed folder icon (the same rule as `build_tree_roots`. This
                        // avoids starting the distribution through a 9P mount, #658).
                        None if crate::domain::virtual_path::is_wsl_distro_root(
                            &vpath.to_path_buf(),
                        ) =>
                        {
                            (
                                IconRef::plain(
                                    crate::infrastructure::system_icon::get_file_icon_index_virtual(
                                        &FileType::Directory,
                                        "",
                                    ),
                                ),
                                true,
                            )
                        }
                        // Only a pin of a real path can get the shell overlay (#898). The fetch is on
                        // the UI thread, so it goes through the tuning (#1374).
                        None if matches!(vpath, VirtualPath::Physical(_)) => (
                            crate::infrastructure::system_icon::resolve_icon(
                                &vpath.to_path_buf(),
                                FileType::Directory,
                                "",
                                false,
                                &state.ui.icons,
                            ),
                            false,
                        ),
                        None => (
                            IconRef::plain(
                                crate::infrastructure::system_icon::get_file_icon_index_virtual(
                                    &FileType::Directory,
                                    "",
                                ),
                            ),
                            true,
                        ),
                    };
                    (name, icon, resolved)
                });
            let item = FileItem::new(name, vpath.to_path_buf(), FileType::Directory, 0, None, 0);
            if let Some(node) = tv.append_child(h_pinned, item) {
                if icon.index >= 0 {
                    tv.apply_resolved_icon_for_node(node, icon);
                }
                state.ui.tree_view_state.item_map.insert(node, vpath);
                if resolved {
                    state.ui.tree_view_state.resolved_role_handles.insert(node);
                }
            }
        }
        // Adding a pin moves the rows below down. Resolve the rows that came in from the top edge of
        // the viewport (#1104).
        Self::submit_role_resolves_for_visible_tree_nodes(state);
    }

    /// Whether the node is **inside the subtree** of the "Pinned" section (`pinned://`, #657)
    /// (the heading itself, the pin rows, and all descendants of expanded pins).
    ///
    /// Whereas [`is_pinned_section_node`](Self::is_pinned_section_node) answers "is it the pin
    /// record itself", this answers "does it appear on screen inside the Pinned section". It is
    /// used to stop a D&D that grabbed a pin (#1899) from falling into a transfer — the children of
    /// an expanded pin are **real folders**, so as is, the accident this feature was supposed to
    /// eliminate, "a drop meant to reorder inside the section becomes a move of a real folder",
    /// would remain only inside the section.
    pub fn is_within_pinned_section(state: &WindowState, node: NodeHandle) -> bool {
        let pinned_root = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
        ));
        let Some(h_pinned) = Self::find_tree_item_by_virtual_path(state, &pinned_root) else {
            return false;
        };
        let Some(tv) = &state.ui.tree_view_state.view else {
            return false;
        };
        let mut current = Some(node);
        // The depth is bounded by the height of the tree (it only walks up parents, so no cycle).
        while let Some(n) = current {
            if n == h_pinned {
                return true;
            }
            current = tv.node_parent(n);
        }
        false
    }

    /// Within the "Pinned" section (`pinned://`, #657), moves the pin node matching `pin_path`
    /// (canonical URL) to just before the `slot`-th position (#1899). Returns `true` if it could
    /// be moved.
    ///
    /// `slot` is the insertion position counted in the order **before the move**. The children of
    /// the tree are in the same order, 1 to 1, as the pin list (the fixed order that
    /// `build_tree_roots` builds with `set_children_ordered`), so the same number computed from
    /// the drop position can be used as is.
    ///
    /// **It depends on the order of calls.** The only caller,
    /// [`reorder_pin`](crate::presentation::windows::window_state::FileOperationController), calls
    /// this right after `PinnedFolderManager::reorder` and before any other tree update. At that
    /// point the tree is still in the order before the move, so `slot` holds. If another tree
    /// update is put in between, the same number points to a different position.
    ///
    /// As with `add_pin_to_tree` / `remove_pin_from_tree`, it does not rebuild the whole tree.
    /// This differs from the rebuild of the "Tags" section
    /// ([`refresh_tag_section`](Self::refresh_tag_section)) — **a pin can be expanded and has
    /// children**, so rebuilding would collapse everything under the expanded pins.
    pub fn move_pin_in_tree(state: &mut WindowState, pin_path: &str, slot: usize) -> bool {
        let pinned_root = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
        ));
        let Some(h_pinned) = Self::find_tree_item_by_virtual_path(state, &pinned_root) else {
            return false;
        };
        let target = VirtualPath::from_string(pin_path);
        let Some(tv) = &state.ui.tree_view_state.view else {
            return false;
        };
        let Some(child) = tv
            .node_children(h_pinned)
            .into_iter()
            .find(|c| state.ui.tree_view_state.item_map.get(c) == Some(&target))
        else {
            return false;
        };
        if !tv.move_child(h_pinned, child, slot) {
            return false;
        }
        // Sorting brings some rows into the viewport (#1104).
        Self::submit_role_resolves_for_visible_tree_nodes(state);
        true
    }

    /// The icon applied to one child node of the "Tags" section (#1771). `index < 0` if it could
    /// not be baked.
    ///
    /// **Which picture is baked in which color is decided by
    /// [`section_listing_icon`](crate::presentation::utils::section_listing_icon)** — the same
    /// single place as for the rows of the `tag://` listing
    /// ([`DirectoryListingController::apply_section_listing_icons`]), so the colors do not diverge
    /// between the tree and the list. The tree side has nothing that corresponds to the current
    /// location, so the parent (the `tag://` section) is passed to align the arguments with the
    /// list side.
    ///
    /// The tree has 2 entry points (the initial construction `build_tree_roots` and the rebuild
    /// [`refresh_tag_section`](Self::refresh_tag_section)), and **both go through here**. If the
    /// color were written on only one of them, a different picture would appear right after
    /// startup and after the management dialog is confirmed.
    pub(crate) fn tag_node_icon(
        tv: &dyn TreeViewOperation,
        tags: &crate::presentation::itemviews::tag_badges::TagState,
        item_path: &str,
    ) -> crate::application::item_model::IconRef {
        use crate::application::item_model::IconRef;
        let tag_root = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH,
        ));
        match crate::presentation::utils::section_listing_icon(&tag_root, item_path, tags) {
            Some(spec) => IconRef::plain(tv.custom_icon_from_svg(spec.res_id, spec.tint)),
            // `build_tag_children` returns only `tag://{id}`, so this is not reached.
            None => IconRef::plain(-1),
        }
    }

    /// Rebuilds the children directly under the "Tags" section (`tag://`, #1318).
    ///
    /// Whereas Pinned is updated as diffs one at a time
    /// ([`add_pin_to_tree`](Self::add_pin_to_tree) /
    /// [`remove_pin_from_tree`](Self::remove_pin_from_tree)), this one **rebuilds them all at
    /// once**. One confirmation of the tag management dialog can mix creation, rename, color change
    /// and deletion, so assembling diffs would rather miss something. The children are the tags
    /// themselves (pseudo nodes that hold no contents even when expanded), so no state is lost by
    /// rebuilding.
    ///
    /// `rebuild_tree_roots` is not used. It drops the expansion state, the selection and the scroll
    /// position of the whole tree, so adding just one tag would make the user lose their place
    /// (the same reason as #657).
    ///
    /// **If the order is the same, the nodes are not rebuilt.** The caller is also reached by
    /// attaching and detaching tags, but what changes by attaching and detaching is the assignment,
    /// not the definition. Rebuilding unconditionally would destroy and regenerate the tag nodes
    /// every time a tag is attached, and the node selected at the time would vanish.
    ///
    /// **However, the icons are re-applied even when the order is the same** (#1771). The
    /// comparison above looks only at names and destinations, and the **color** of a tag is not
    /// included — a confirmation of the management dialog that changed only the color, and a theme
    /// switch (`LayoutController::apply_theme_all` goes through this function), pass through the
    /// "order is the same" route, so letting them pass would leave icons baked in the old color.
    ///
    /// If the tag feature is disabled (`[tags] enabled = false`), there is no heading node itself,
    /// so nothing is done.
    pub fn refresh_tag_section(state: &mut WindowState) {
        let tag_root = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH,
        ));
        let Some(h_tag) = Self::find_tree_item_by_virtual_path(state, &tag_root) else {
            return;
        };

        // The children are drawn from the same source as the list (the synthetic listing of `tag://`).
        let items = crate::infrastructure::tag_aggregate_filesystem::build_tag_children(
            &state.services.cloud_fs.tag_manager(),
        );
        let vpaths: Vec<VirtualPath> = items
            .iter()
            .map(|i| VirtualPath::from_string(&i.path.to_string_lossy()))
            .collect();

        let old_children = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .map(|tv| tv.node_children(h_tag))
            .unwrap_or_default();
        // **If the order is the same, do nothing.** The caller (`persist_and_refresh`) is also
        // reached by attaching and detaching tags, but what changes by attaching and detaching is
        // the assignment, not the definition. Rebuilding unconditionally would destroy and
        // regenerate the tag nodes of the tree every time a tag is attached, and **the tag node
        // selected at the time would vanish** (it happens when a tag is attached to a row while the
        // aggregate view is open).
        //
        // The reason for checking against the actual state here, without giving the caller a flag,
        // is that the decision stays in one place even when entry points increase (the same type
        // as #1753).
        let unchanged = old_children.len() == vpaths.len()
            && state.ui.tree_view_state.view.as_ref().is_some_and(|tv| {
                old_children
                    .iter()
                    .zip(&vpaths)
                    .zip(&items)
                    .all(|((node, vpath), item)| {
                        state.ui.tree_view_state.item_map.get(node) == Some(vpath)
                            && tv.node_text(*node).as_deref() == Some(item.name.as_str())
                    })
            });
        if unchanged {
            // **Re-apply the icons even when the order is the same** (#1771). If this is let
            // through, a confirmation of the management dialog that changed **only the color**, and
            // a theme switch (`apply_theme_all` goes through this function), would leave icons
            // baked in the old color as they are — the comparison above looks only at names and
            // destinations, and the color is not part of "the order is the same". The scan amount is
            // the number of tags, and a color that needs no re-baking is returned by the in-view
            // cache.
            if let Some(tv) = &state.ui.tree_view_state.view {
                for (node, item) in old_children.iter().zip(&items) {
                    let icon = Self::tag_node_icon(
                        tv.as_ref(),
                        &state.ui.tags,
                        &item.path.to_string_lossy(),
                    );
                    if icon.index >= 0 {
                        tv.apply_resolved_icon_for_node(*node, icon);
                    }
                }
            }
            return;
        }

        // Drop the existing children together with their bookkeeping. If they stay in `item_map`, a
        // reused numeric handle could be resolved as a different node (the same reason that
        // `build_tree_roots` cleans the ledger before rebuilding).
        for child in old_children {
            Self::remove_tree_child(state, h_tag, child);
        }
        if let Some(tv) = &state.ui.tree_view_state.view {
            // Do not sort by name, to keep the definition order (creation order), as in
            // `build_tree_roots`.
            let handles = tv.set_children_ordered(h_tag, items.clone());
            for ((node, vpath), item) in handles.iter().zip(vpaths).zip(&items) {
                // The icon is baked in a **different color per tag** (#1771). One image is not reused.
                let icon =
                    Self::tag_node_icon(tv.as_ref(), &state.ui.tags, &item.path.to_string_lossy());
                if icon.index >= 0 {
                    tv.apply_resolved_icon_for_node(*node, icon);
                }
                state.ui.tree_view_state.item_map.insert(*node, vpath);
                // It is a pseudo path, so it is not sent to role resolution (doing so would
                // overwrite it with the generic folder icon).
                state.ui.tree_view_state.resolved_role_handles.insert(*node);
                // Make it a leaf (the same reason as `build_tree_roots`. What lies beyond the
                // expansion is a view, not a real entity).
                tv.set_children(*node, Vec::new());
            }
        }
        // When the count changes, the rows below move up or down (#1104).
        Self::submit_role_resolves_for_visible_tree_nodes(state);
    }

    /// Whether the node is a pin node directly under the "Pinned" section (`pinned://`, #657).
    ///
    /// **The decision is made by structure, not by vpath.** What the `item_map` of a pin node holds
    /// is the real vpath it refers to, so if the same folder also appears in the real hierarchy,
    /// the vpath alone cannot tell them apart. Looking at "is it a child of the `pinned://`
    /// section" does not mix them up even when the root of a cloud service is pinned.
    ///
    /// **The one place shared by the context menu (offering "Unpin") and deletion (#1755).** If
    /// the same kind of rule were kept in 2 places, fixing one would leave the other behind
    /// (#1753).
    pub fn is_pinned_section_node(state: &WindowState, node: NodeHandle) -> bool {
        Self::is_direct_child_of_section(
            state,
            node,
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
        )
    }

    /// Whether the node is a **row directly under** the "Synced folders" section (`sync://`,
    /// #1508).
    ///
    /// The real entity of a sync root is the root of the sync client, and deleting it also deletes
    /// everything on the cloud side. A user accustomed to "Delete = unpin" in the Pinned section is
    /// expected to press it, so deletion from this row of the tree is refused (a predicate shared
    /// by the entry points of deletion). The same folder appearing in the real hierarchy is not a
    /// target, and the decision is made by structure.
    pub fn is_synced_section_node(state: &WindowState, node: NodeHandle) -> bool {
        Self::is_direct_child_of_section(
            state,
            node,
            crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH,
        )
    }

    /// Whether `node` is a child directly under the section heading of `root_path` (a structural
    /// decision).
    fn is_direct_child_of_section(state: &WindowState, node: NodeHandle, root_path: &str) -> bool {
        let section = VirtualPath::Physical(PathBuf::from(root_path));
        // It is called from `command_context` (the hot path of #1266), which runs every time the
        // selection moves, so a full scan of item_map is avoided; the parent is looked up once and
        // matched against the heading.
        let Some(tv) = state.ui.tree_view_state.view.as_ref() else {
            return false;
        };
        let Some(parent) = tv.node_parent(node) else {
            return false;
        };
        // Also check that it is still in the parent's child list. `remove_child` only removes it
        // from the child list, and `parent` remains on the detached handle — deciding by the parent
        // alone would answer that even an old handle is a child of the section. The children of a
        // section are few (synced, pinned), so enumerating them is no burden on the hot path.
        state.ui.tree_view_state.item_map.get(&parent) == Some(&section)
            && tv.node_children(parent).contains(&node)
    }

    /// Whether the node is a drive row directly under the "Drives" section (`drives://`) (#1495).
    ///
    /// As with [`is_pinned_section_node`](Self::is_pinned_section_node), the decision is made **by
    /// structure**. A pinned `E:\` is a child of `pinned://` and not a drive row, so it is false
    /// even when the vpath is the same (the eject item is not offered).
    pub fn is_drives_section_node(state: &WindowState, node: NodeHandle) -> bool {
        let drives_root = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH,
        ));
        let Some(h_drives) = Self::find_tree_item_by_virtual_path(state, &drives_root) else {
            return false;
        };
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .is_some_and(|tv| tv.node_children(h_drives).contains(&node))
    }

    /// Removes as a diff the pin node matching `pin_path` (canonical URL) from the "Pinned"
    /// section (`pinned://`, #657). As with `add_pin_to_tree`, it does not use
    /// `rebuild_tree_roots` and preserves the expansion state of the whole tree and the current
    /// selection (`remove_child` redraws while keeping the selected node).
    pub fn remove_pin_from_tree(state: &mut WindowState, pin_path: &str) {
        let pinned_root = VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH,
        ));
        let Some(h_pinned) = Self::find_tree_item_by_virtual_path(state, &pinned_root) else {
            return;
        };
        let target = VirtualPath::from_string(pin_path);
        let child = {
            let Some(tv) = &state.ui.tree_view_state.view else {
                return;
            };
            tv.node_children(h_pinned)
                .into_iter()
                .find(|c| state.ui.tree_view_state.item_map.get(c) == Some(&target))
        };
        let Some(child) = child else {
            return;
        };
        // Remove as a diff together with the bookkeeping including descendants (merges into
        // remove_tree_child of #549). Unpinning an expanded pin leaves no item_map entries or
        // in-flight role jobs of descendants (this prevents select/refresh on an orphaned handle,
        // #657 review).
        Self::remove_tree_child(state, h_pinned, child);
        // Removing a pin moves the rows below up into the viewport (#1104).
        Self::submit_role_resolves_for_visible_tree_nodes(state);
    }

    /// Inserts the children of the OneDrive parent node.
    /// The Personal / Business nodes are always shown. When not signed in, a placeholder path is
    /// used.
    ///
    /// It includes the authentication label and the fetching of Business's real URL (OAuth API), so
    /// it runs as a custom producer through `request_tree_expansion_custom` rather than
    /// `fs.list_directory`.
    pub fn populate_onedrive_root_children(
        state: &mut WindowState,
        _hwnd: HWND,
        h_item: NodeHandle,
    ) {
        let needs_load = if let Some(tv) = &state.ui.tree_view_state.view {
            !tv.is_node_loaded(h_item)
        } else {
            return;
        };
        if !needs_load {
            return;
        }

        let personal_auth = state
            .services
            .auth_services
            .get(ServiceType::OneDrivePersonal);
        let business_auth = state
            .services
            .auth_services
            .get(ServiceType::OneDriveBusiness);

        let producer: TreeExpansionProducer = Box::new(move |_token| {
            let mut items: Vec<FileItem> = Vec::new();

            // Personal: if authenticated, the real user name label + real URL; if not signed in, the placeholder
            let (personal_label, personal_path) = if let Some(auth) = personal_auth
                && auth.is_authenticated().unwrap_or(false)
            {
                let display = auth
                    .get_user_display()
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| "OneDrive".to_string());
                (
                    format!("{} - Personal", display),
                    "https://onedrive.live.com".to_string(),
                )
            } else {
                (
                    crate::fl!("tree-onedrive-personal"),
                    ONEDRIVE_PERSONAL_PATH.to_string(),
                )
            };
            items.push(FileItem::new(
                personal_label,
                PathBuf::from(personal_path),
                FileType::Directory,
                0,
                None,
                0,
            ));

            // Business: if authenticated, fetch the real URL via the API; if not signed in, the placeholder
            let (business_label, business_path) = if let Some(auth) = business_auth
                && auth.is_authenticated().unwrap_or(false)
            {
                let od_fs = OneDriveFileSystem::new(auth.clone(), OneDriveType::Business);
                if let Ok(Ok(web_url)) = block_on_async(od_fs.get_drive_root_url()) {
                    let display = auth
                        .get_user_display()
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "OneDrive".to_string());
                    let suffix = auth
                        .get_organization_display()
                        .unwrap_or_else(|_| "Business".to_string());
                    (format!("{} - {}", display, suffix), web_url)
                } else {
                    (
                        crate::fl!("tree-onedrive-business"),
                        ONEDRIVE_BUSINESS_PATH.to_string(),
                    )
                }
            } else {
                (
                    crate::fl!("tree-onedrive-business"),
                    ONEDRIVE_BUSINESS_PATH.to_string(),
                )
            };
            items.push(FileItem::new(
                business_label,
                PathBuf::from(business_path),
                FileType::Directory,
                0,
                None,
                0,
            ));

            Ok(items)
        });

        Self::submit_tree_expansion(state, h_item, |jm, node| {
            jm.request_tree_expansion_custom(ExpansionTarget::TreeNode(node as isize), producer)
        });
    }

    /// Resets the child nodes of the OneDrive parent node and re-inserts the dummy.
    /// Calling it on a successful sign-in makes the latest authentication state be reflected on
    /// re-expansion.
    /// "Resets to the collapsed state" the root nodes of SharePoint / OneDrive / Google Drive.
    /// Calling it after a change of bookmarks makes the latest list be loaded on the next
    /// expansion.
    pub fn refresh_cloud_roots(state: &mut WindowState) {
        // Return the SharePoint root to collapsed and unloaded (the latest list is loaded on the next expansion).
        let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
        if let Some(h_sp) = Self::find_tree_item_by_virtual_path(state, &sp_root) {
            state.ui.tree_view_state.ignore_selection_change = true;
            Self::collapse_to_unloaded(state, h_sp);
            state.ui.tree_view_state.ignore_selection_change = false;
        }
        // OneDrive root (reuses the existing method)
        Self::refresh_onedrive_root_children(state);
        // Google Drive root
        let gd_root = VirtualPath::GoogleDrive {
            segments: vec![("root".to_string(), "Google Drive".to_string())],
        };
        if let Some(h_gd) = Self::find_tree_item_by_virtual_path(state, &gd_root) {
            state.ui.tree_view_state.ignore_selection_change = true;
            Self::collapse_to_unloaded(state, h_gd);
            state.ui.tree_view_state.ignore_selection_change = false;
        }
        // Box root
        let box_root = VirtualPath::Box {
            segments: vec![("0".to_string(), "Box".to_string())],
        };
        if let Some(h_box) = Self::find_tree_item_by_virtual_path(state, &box_root) {
            state.ui.tree_view_state.ignore_selection_change = true;
            Self::collapse_to_unloaded(state, h_box);
            state.ui.tree_view_state.ignore_selection_change = false;
        }
        // pCloud root
        let pcloud_root = VirtualPath::PCloud {
            segments: vec![("d0".to_string(), "pCloud".to_string())],
        };
        if let Some(h_pcloud) = Self::find_tree_item_by_virtual_path(state, &pcloud_root) {
            state.ui.tree_view_state.ignore_selection_change = true;
            Self::collapse_to_unloaded(state, h_pcloud);
            state.ui.tree_view_state.ignore_selection_change = false;
        }
    }

    pub fn refresh_onedrive_root_children(state: &mut WindowState) {
        let od_root = VirtualPath::Physical(PathBuf::from(ONEDRIVE_ROOT_PATH));
        let Some(h_od) = Self::find_tree_item_by_virtual_path(state, &od_root) else {
            return;
        };
        // So that a selection change caused by deleting the children does not chain into a sign-in
        // dialog, ignore selection changes during the reset.
        state.ui.tree_view_state.ignore_selection_change = true;
        Self::collapse_to_unloaded(state, h_od);
        state.ui.tree_view_state.ignore_selection_change = false;
    }

    /// Gets the path of the item selected in the tree view
    pub fn get_tree_selected_path(state: &WindowState) -> Option<PathBuf> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let node = tv.selected_node()?;
        state
            .ui
            .tree_view_state
            .item_map
            .get(&node)
            .map(|vp| vp.to_path_buf())
    }

    /// Returns (`VirtualPath`, display name) of the selected tree node. **The only material of the
    /// 3 accessors that return (path, display name)**
    /// ([`Self::get_tree_selected_path_with_name`] = lossy form /
    /// [`Self::get_tree_selected_boundary_item`] = FS boundary form / this one = the `VirtualPath`
    /// itself); the other 2 are written as mappings of this return value.
    ///
    /// If each looked up `item_map` separately, nobody would notice even when each route passed a
    /// different form — #1880 was exactly that: only the path text (#863) restored the lossy form
    /// with `from_string`, and for flat-ID cloud (Google Drive / Box) it collapsed to a bare ID.
    ///
    /// The accessors that do not need the display name ([`Self::get_tree_selected_path`] /
    /// [`Self::get_tree_selected_vpath`]) look up `item_map` directly, **without going through
    /// here**. This is to avoid paying for the string conversion of `node_text`, and the
    /// path-shaped selection has only one form on the caller side anyway (the former is
    /// `to_path_buf()`, the latter stays a `VirtualPath`).
    ///
    /// The display name uses the text shown on the node (`node_text`), so that the real name is
    /// kept even for a file system whose path and display name do not match, such as
    /// `gdrive://{id}`.
    pub fn get_tree_selected_vpath_with_name(
        state: &WindowState,
    ) -> Option<(&VirtualPath, String)> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let node = tv.selected_node()?;
        let vpath = state.ui.tree_view_state.item_map.get(&node)?;
        Some((vpath, tv.node_text(node).unwrap_or_default()))
    }

    /// Returns (path, display name) of the selected tree node.
    ///
    /// The path is `to_path_buf()` (a canonical URL for connection file systems) = **the lossy
    /// form for display and logs**, and for flat-ID cloud it collapses to only the ID of the last
    /// segment. **It must not be restored from this form with `VirtualPath::from_string`** (only
    /// `Physical` and file systems that return a canonical URL round-trip, #1880). For uses that
    /// need the meaning of a path, use [`Self::get_tree_selected_vpath_with_name`]; to hand it to a
    /// file system, use [`Self::get_tree_selected_boundary_item`] (#1545).
    pub fn get_tree_selected_path_with_name(state: &WindowState) -> Option<(PathBuf, String)> {
        Self::get_tree_selected_vpath_with_name(state)
            .map(|(vpath, name)| (vpath.to_path_buf(), name))
    }

    /// Returns (path in **FS boundary form**, display name) of the selected tree node (#1545).
    /// **This is the one to hand to file system operations**, not
    /// [`Self::get_tree_selected_path_with_name`].
    ///
    /// `to_path_buf()` is a lossy conversion for display and logs, and returns a **canonical URL**
    /// for connection file systems (SFTP / FTP / WebDAV / S3) and `archive.zip\internal-path` for
    /// archives. Handing it to a file system as is leads to the same mix-up as #870, and for
    /// connection file systems `debug_assert_server_path` (#963) fires. The only form that may be
    /// handed to a file system is [`VirtualPath::fs_boundary_path`]. The targets on the list side
    /// (`FileItem::path`) are values the file system returned at enumeration, so they are in
    /// boundary form from the start, and **only the tree had strayed from this convention**.
    ///
    /// That the display name is the text of the node (keeping the real name even for a file system
    /// whose path does not match, such as `gdrive://{id}`) is the same as
    /// [`Self::get_tree_selected_path_with_name`].
    pub fn get_tree_selected_boundary_item(state: &WindowState) -> Option<(PathBuf, String)> {
        Self::get_tree_selected_vpath_with_name(state)
            .map(|(vpath, name)| (vpath.fs_boundary_path(), name))
    }

    /// Returns the full `VirtualPath` of the node selected in the tree (#542). It is used to derive
    /// the restore destination of a move's Undo from the node's parent. `item_map` holds the full
    /// path including the GD segments, so `VirtualPath::parent()` can walk to the correct parent
    /// folder (the real ID).
    pub fn get_tree_selected_vpath(state: &WindowState) -> Option<VirtualPath> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let node = tv.selected_node()?;
        state.ui.tree_view_state.item_map.get(&node).cloned()
    }

    /// If the selected node is a target of rename in place (#1050), returns its node handle.
    ///
    /// For non-targets (pseudo node, no selection, no tree) it is `None`. The caller falls back to
    /// the conventional rename dialog (aligned with the behavior of `R`).
    pub fn renamable_selected_tree_node(state: &WindowState) -> Option<NodeHandle> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let node = tv.selected_node()?;
        let item_map = &state.ui.tree_view_state.item_map;
        let vpath = item_map.get(&node)?;
        let parent = tv
            .node_parent(node)
            .and_then(|parent| item_map.get(&parent));
        is_renamable_tree_node(vpath, parent).then_some(node)
    }
}

/// Whether a tree node may be renamed in place (#1050). `tree_parent` is the path of the **parent
/// node on the tree** (`None` for a root node), which is different from `vpath.parent()` (the
/// parent on the path).
///
/// Besides real directories, the tree contains pseudo nodes. None of them can be renamed:
/// - Section headings (`pinned://` / `drives://` / `cloud://` / `wsl://`) and the pseudo roots of
///   cloud (`onedrive-root://` / `sharepoint-root://` / `sharepoint-site://…`)
/// - Drives (`C:\`) and the roots of cloud services (`gdrive://root`, etc.). In both, the parent
///   on the path is a section heading (`VirtualPath::parent()`, #656)
/// - Pinned items (**directly under** `pinned://`). They hold the path of a real folder, so the
///   path alone cannot tell them from a node of the real hierarchy, and the only way to tell is the
///   parent on the tree
/// - The shell namespace (Recycle Bin, Network), inside archives (a ZIP is writable since #1477,
///   but renaming a node on the tree is refused until a follow-up Issue; other archives are
///   read-only file systems), and search results
fn is_renamable_tree_node(vpath: &VirtualPath, tree_parent: Option<&VirtualPath>) -> bool {
    // A root node is a special node such as a section heading or Home, and is not a target of rename.
    let Some(tree_parent) = tree_parent else {
        return false;
    };
    // Directly under a heading (drives, cloud roots, Pinned), the node's own path does not match the real entity.
    if is_pseudo_root_vpath(tree_parent) {
        return false;
    }
    if is_pseudo_root_vpath(vpath) || vpath.is_shell() || vpath.is_in_archive() || vpath.is_search()
    {
        return false;
    }
    // Not allowed if there is no parent on the path (or the parent is a section heading = a
    // drive/cloud root).
    match vpath.parent() {
        Some(parent) => !is_pseudo_root_vpath(&parent),
        None => false,
    }
}

/// Whether this operation kind removes or replaces "the target item itself" (#1306).
///
/// If true, **the child set of the parent folder** where the item was **changes** — if the node
/// selected in the tree was the target, the node remains unless the parent is re-fetched. False
/// (creation, duplication, attribute change, etc.) either does not change the child set of the
/// parent, or changes it in a way the re-fetch on the current-folder side suffices for.
///
/// Unknown / unlisted kinds are false (= the parent is not re-fetched). Missing one only returns
/// to the behavior before this PR, while wrongly making it true is more harmful, as the expanded
/// subtree would be collapsed on every operation.
fn replaces_selected_node(op_type: usize) -> bool {
    use crate::application::job_manager::file_op;
    matches!(
        op_type,
        file_op::DELETE_ITEMS | file_op::MOVE_ITEMS | file_op::RENAME | file_op::BATCH_RENAME
    )
}

/// Whether the `VirtualPath` is a pseudo root (a section heading such as `pinned://`, or a cloud
/// pseudo root).
///
/// Besides deciding whether rename in place is possible ([`is_renamable_tree_node`]), the same
/// decision is used by the entry points of file system operations that target the node selected
/// in the tree (timestamp change = `IDM_TREE_TIMESTAMP` #1527 / attribute change =
/// `IDM_TREE_ATTRIBUTES` #1620; both via `FilePropertiesController::tree_target`).
pub(crate) fn is_pseudo_root_vpath(vpath: &VirtualPath) -> bool {
    match vpath {
        VirtualPath::Physical(p) => crate::domain::virtual_path::is_pseudo_root_path(p),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    //! ツリー監視差分適用（#549 の `apply_tree_fs_events_for_dir`）と、監視対象集合の算出
    //! （`desired_tree_watch_paths`, #701 で抽出）を検証する。
    //!
    //! ステートフルな [`MockTreeView`](crate::tests::mocks::MockTreeView)（実データ構造
    //! `TreeItemModel` 裏打ち）と [`MockFileSystem`] を組み合わせ、HWND / 実 watcher に依存せず
    //! 差分適用ロジックを end-to-end で回す。`job_manager` は `None`（非同期ロール解決は投入
    //! されず素通り）。
    use super::*;
    use crate::domain::archive_provider::ArchiveFileSystemFactory;
    use crate::domain::file_system::{FileItem, FileType};
    use crate::domain::virtual_path::VirtualPath;
    use crate::domain::watcher::FsEvent;
    use crate::presentation::components::pane::Pane;
    use crate::presentation::theme::Theme;
    use crate::presentation::windows::window_state::UIState;
    use crate::presentation::windows::window_state::layout_state::LayoutState;
    use crate::presentation::windows::window_state::pane_manager::PaneManager;
    use crate::presentation::windows::window_state::pane_test_support::{
        ViewportHandle, enable_role_resolve_jobs, gd_path,
    };
    use crate::presentation::windows::window_state::search_state::SearchState;
    use crate::presentation::windows::window_state::state::WindowServices;
    use crate::presentation::windows::window_state::theme_state::ThemeState;
    use crate::presentation::windows::window_state::tree_view_state::TreeViewState;
    use crate::presentation::windows::window_state::ui_components::UIComponents;
    use crate::tests::mocks::{
        CapturingFileOperationNotifier, MockDialogService, MockFactory, MockFileSystem,
        MockTreeView, MockViewFactory,
    };
    use crate::tests::modal_pump::with_modal_pump;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    /// ディレクトリの `FileItem`（表示名 = パス末尾コンポーネント）。
    fn dir_item(path: &str) -> FileItem {
        FileItem::new(
            leaf_name(path),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn leaf_name(path: &str) -> String {
        Path::new(path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string())
    }

    /// pane_controller のテストヘルパーに倣った最小 `WindowState`。ツリービューは未設定
    /// （`view = None`）。`job_manager` は `None`。返す `Arc<MockFileSystem>` は `services` /
    /// `pane` と同一インスタンスなので、`mark_as_dir` などで `get_item` 応答を制御できる。
    fn create_test_state() -> (WindowState, Arc<MockFileSystem>) {
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let history_manager = Arc::new(crate::application::history_manager::HistoryManager::new());
        let notifier = Arc::new(CapturingFileOperationNotifier::new());
        let dialog_service = Arc::new(MockDialogService::new());
        let view_factory = Arc::new(MockViewFactory);
        let archive_factory = Box::new(MockFactory {});
        let cloud_fs = Arc::new(crate::application::navigator::CloudFileSystems::new());
        let sftp_connections = crate::infrastructure::sftp_filesystem::SftpConnections::for_test();
        let ftp_connections = crate::infrastructure::ftp_filesystem::FtpConnections::for_test();
        let webdav_connections =
            crate::infrastructure::webdav_filesystem::WebDavConnections::for_test();
        let s3_connections = crate::infrastructure::s3_filesystem::S3Connections::for_test();
        let seafile_connections =
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test();
        let mega_connections = crate::infrastructure::mega_filesystem::MegaConnections::for_test();
        let wpd_devices = crate::infrastructure::wpd_filesystem::WpdDevices::for_test();
        let tab_decoration_manager =
            Arc::new(crate::application::tab_decoration_manager::TabDecorationManager::new());

        let pane = Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs.clone(),
            fs.clone(),
            cloud_fs.clone(),
            Arc::new(crate::application::auth_services::AuthServices::new()),
            sftp_connections.clone(),
            ftp_connections.clone(),
            webdav_connections.clone(),
            s3_connections.clone(),
            seafile_connections.clone(),
            mega_connections.clone(),
            wpd_devices.clone(),
            archive_factory.clone_box(),
            Vec::new(),
            tab_decoration_manager.clone(),
        );

        let state = WindowState {
            ui: UIState {
                pane_manager: PaneManager::new(pane),
                tree_view_state: TreeViewState::default(),
                layout_state: LayoutState::default(),
                ui_components: UIComponents::default(),
                theme_state: ThemeState::new(Theme::new(&None)),
                search_state: SearchState::default(),
                pending_prefix: Default::default(),
                migemo: Default::default(),
                disk_space: Default::default(),
                home_load: Default::default(),
                folder_existence: Default::default(),
                fs_event_stat: Default::default(),
                wpd_device_watch: Default::default(),
                main_window: None,
                processing_tasks_count: 0,
                progress_dialogs: Default::default(),
                current_op_label: None,
                pending_op_labels: Default::default(),
                job_history: Default::default(),
                pending_apply_view_props: Default::default(),
                pending_unblock: Default::default(),
                pending_folder_sync: Default::default(),
                pending_file_verify: Default::default(),
                pending_create_checksum: Default::default(),
                pending_verify_checksum: Default::default(),
                pending_analyze_text: Default::default(),
                pending_convert_text: Default::default(),
                pending_rotate_images: Default::default(),
                pending_transfer_report: Default::default(),
                archive_prompt: Default::default(),
                folder_size: None,
                pending_duplicate_scan: Default::default(),
                pending_export_list: Default::default(),
                pending_create_dirs: Default::default(),
                pending_create_files: Default::default(),
                pending_copy_dir_tree: Default::default(),
                pending_compare_mark: Default::default(),
                pending_diff_fetch: Default::default(),
                remote_edits: Default::default(),
                remote_opens: Default::default(),
                pending_filtered_delete: Default::default(),
                pending_paste_move: Default::default(),
                pending_paste_temp: Default::default(),
                pending_move_into_new_dir: Default::default(),
                pending_enter_created_dir: Default::default(),
                command_sequence: None,
                last_focused_hwnd: None,
                toast_manager: None,
                roles_updater: crate::application::roles_updater::ViewportRolesUpdater::new(),
                tip_thumb_job: None,
                panels: Vec::new(),
                dir_watchers: Vec::new(),
                search_watchers: Vec::new(),
                watch: Default::default(),
                nav_sync: None,
                global_hide: Default::default(),
                applied_view: Default::default(),
                icons: Default::default(),
                tree_watch: Default::default(),
                undo: Default::default(),
                active_shell_menu: None,
                clipboard: Default::default(),
                file_colors: Default::default(),
                overlay_badges: Default::default(),
                overlay_scan: Default::default(),
                tags: Default::default(),
                in_flight_shortcut: None,
                in_flight_duplicate_name: None,
                frozen_drag_source: None,
                pinned_drag_source: None,
                mark_memory: None,
            },
            services: WindowServices {
                shared: None,
                job_manager: None,
                auth_services: Arc::new(crate::application::auth_services::AuthServices::new()),
                history_manager,
                registered_folder_manager: Arc::new(
                    crate::application::registered_folder_manager::RegisteredFolderManager::new(),
                ),
                tab_decoration_manager: tab_decoration_manager.clone(),
                config_repository: None,
                tag_repository: None,
                tab_set_repository: None,
                folder_size_cache: None,
                folder_size_cache_repository: None,
                file_system: fs.clone(),
                shell_fs: fs.clone(),
                cloud_fs,
                sftp_connections,
                ftp_connections,
                webdav_connections,
                s3_connections,
                seafile_connections,
                mega_connections,
                wpd_devices,
                file_operation_notifier: notifier,
                list_directory_notifier: Arc::new(
                    crate::application::job_manager::NoopListDirectoryNotifier,
                ),
                tree_expansion_notifier: Arc::new(
                    crate::application::job_manager::NoopTreeExpansionNotifier,
                ),
                role_resolved_notifier: Arc::new(
                    crate::application::job_manager::NoopRoleResolvedNotifier,
                ),
                sort_done_notifier: Arc::new(crate::application::job_manager::NoopSortDoneNotifier),
                preview_ready_notifier: Arc::new(
                    crate::application::job_manager::NoopPreviewReadyNotifier,
                ),
                shortcut_resolved_notifier: Arc::new(
                    crate::application::job_manager::NoopShortcutResolvedNotifier,
                ),
                duplicate_name_resolved_notifier: Arc::new(
                    crate::application::job_manager::NoopDuplicateNameResolvedNotifier,
                ),
                folder_size_notifier: Arc::new(
                    crate::application::job_manager::NoopFolderSizeNotifier,
                ),
                metadata_scan_notifier: Arc::new(
                    crate::application::job_manager::NoopMetadataScanNotifier,
                ),
                info_metadata_notifier: Arc::new(
                    crate::application::job_manager::NoopInfoMetadataNotifier,
                ),
                preview_resolver: Arc::new(
                    crate::infrastructure::preview_resolver::NativePreviewResolver::new(),
                ),
                shortcut_resolver: Arc::new(
                    crate::infrastructure::shortcut::NativeShortcutResolver,
                ),
                role_resolver: Arc::new(
                    crate::infrastructure::system_icon::DefaultRoleResolver::default(),
                ),
                thumbnail_resolver: Arc::new(
                    crate::infrastructure::thumbnail::ThumbnailResolver::new(),
                ),
                sync_status_resolver: Arc::new(
                    crate::infrastructure::sync_status::SyncStatusResolver,
                ),
                zone_id_resolver: Arc::new(crate::infrastructure::zone_identifier::ZoneIdResolver),
                metadata_resolver: Arc::new(crate::infrastructure::item_metadata::MetadataResolver),
                overlay_providers: Arc::new(
                    crate::application::overlay_provider::OverlayProviderRegistry::new(),
                ),
                archive_factory,
                archive_providers: Vec::new(),
                archive_encoding: Arc::new(
                    crate::application::archive_encoding::ArchiveEncoding::default(),
                ),
                archive_password: Arc::new(
                    crate::application::archive_password::ArchivePassword::new(),
                ),
                dialog_service,
                view_factory,
                jump_list_publisher: Arc::new(crate::domain::jump_list::NoopJumpListPublisher),
                published_jump_list: None,
                jump_list_recent_enabled: true,
            },
        };
        (state, fs)
    }

    // ===== 「タグ」節の子のアイコン色（#1771）=====

    /// 「タグ」節だけを持つツリーと、赤・青の 2 タグを定義した状態を組む。
    ///
    /// 返すのは `(state, 見出しノード, svg 要求ログ, 適用ログ)`。ログは
    /// `Box<dyn TreeViewOperation>` へ入れた後は覗けないので、差し込む前に複製しておく
    /// （`MockTreeView` の他の観測点と同じ流儀）。
    fn tag_section_state() -> (
        WindowState,
        NodeHandle,
        crate::tests::mocks::SvgIconRequests,
        crate::tests::mocks::AppliedNodeIcons,
    ) {
        use crate::application::tag_manager::TagManager;
        use crate::domain::config::AppConfig;
        use crate::domain::tag::TagColor;
        use crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};

        let (mut state, _fs) = create_test_state();

        let store = Arc::new(TagManager::new());
        store.create("作業中", TagColor::Red);
        store.create("あとで読む", TagColor::Blue);
        state.services.cloud_fs.set_tag_manager(store.clone());
        state.ui.tags = TagState::new(store);
        state.ui.tags.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );

        let view = Box::new(MockTreeView::new(vec![dir_item(TAG_ROOT_PATH)]));
        let svg_requests = view.svg_icon_requests.clone();
        let applied = view.applied_node_icons.clone();
        let handles = view.root_nodes();
        let h_tag = handles[0];
        state
            .ui
            .tree_view_state
            .item_map
            .insert(h_tag, VirtualPath::Physical(PathBuf::from(TAG_ROOT_PATH)));
        state.ui.tree_view_state.view = Some(view);

        (state, h_tag, svg_requests, applied)
    }

    /// 子ノードのアイコンはタグごとに**違う色**で焼かれる（#1771）。
    ///
    /// 1 枚を使い回していた頃はここが同じ iIcon になり、7 色すべてが同じ絵になっていた。
    #[test]
    fn tag_nodes_get_one_icon_per_tag_color() {
        let (mut state, h_tag, svg_requests, applied) = tag_section_state();
        TreeController::refresh_tag_section(&mut state);

        let requests = svg_requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "タグ 2 件ぶん焼く: {requests:?}");
        assert!(
            requests
                .iter()
                .all(|(res_id, _)| *res_id
                    == crate::presentation::icon_helper::TAG_SECTION_SVG_RES_ID),
            "値札の絵は 1 枚を共有する: {requests:?}"
        );
        assert_eq!(
            requests[0].1,
            Some(0x00B3_261E),
            "赤タグはライトの実効色で焼く"
        );
        assert_eq!(
            requests[1].1,
            Some(0x001A_5FB4),
            "青タグはライトの実効色で焼く"
        );

        let applied = applied.lock().unwrap().clone();
        let children = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .node_children(h_tag);
        assert_eq!(children.len(), 2);
        assert_eq!(applied.len(), 2, "2 ノードとも当てる: {applied:?}");
        assert_ne!(
            applied[0].1.index, applied[1].1.index,
            "別タグが同じ iIcon を引いている"
        );
    }

    /// **並びが変わらなくてもアイコンは当て直す**（#1771）。
    ///
    /// テーマ切替（`apply_theme_all` がこの関数を通す）と、管理ダイアログで色だけ変えた確定は、
    /// どちらも「並びが同じ」の早期 return を通る。素通りさせると古い色を焼いたアイコンが残る
    /// ——`unchanged` の比較は名前と行き先しか見ておらず、色はそこに含まれない。
    #[test]
    fn tag_node_icons_are_rebaked_when_only_the_color_changed() {
        use crate::domain::config::AppConfig;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};

        let (mut state, h_tag, svg_requests, applied) = tag_section_state();
        TreeController::refresh_tag_section(&mut state);
        let before: Vec<_> = applied.lock().unwrap().clone();
        let children_before = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .node_children(h_tag);
        svg_requests.lock().unwrap().clear();
        applied.lock().unwrap().clear();

        // ダークへ切り替える。タグの定義（名前・行き先・件数）は 1 つも動かない。
        state.ui.tags.refresh_colors(
            &ColorTokens::new(true, AccentColors::DEFAULT),
            &AppConfig::default(),
        );
        TreeController::refresh_tag_section(&mut state);

        let children_after = state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .node_children(h_tag);
        assert_eq!(
            children_before, children_after,
            "ノードは作り直さない（選択が消える）"
        );

        let requests = svg_requests.lock().unwrap().clone();
        assert_eq!(
            requests.first().map(|(_, tint)| *tint),
            Some(Some(0x00FF_8A80)),
            "ダークの実効色で焼き直していない: {requests:?}"
        );

        let after = applied.lock().unwrap().clone();
        assert_eq!(after.len(), before.len(), "全ノードへ当て直す: {after:?}");
        for (b, a) in before.iter().zip(&after) {
            assert_eq!(b.0, a.0, "同じノードへ当てる");
            assert_ne!(
                b.1.index, a.1.index,
                "ノード {} に古い色のアイコンが残っている",
                b.0
            );
        }
    }

    /// ハイコントラストでは色を焼かない＝素の値札アイコンへ戻す（#1771 / #1317 と同じ判断）。
    #[test]
    fn tag_node_icons_drop_the_color_on_high_contrast() {
        use crate::domain::config::AppConfig;
        use crate::presentation::theme::color_tokens::{ColorTokens, SystemColors};
        use windows::Win32::Foundation::COLORREF;

        let (mut state, _h_tag, svg_requests, _applied) = tag_section_state();
        TreeController::refresh_tag_section(&mut state);
        svg_requests.lock().unwrap().clear();

        state.ui.tags.refresh_colors(
            &ColorTokens::high_contrast(SystemColors {
                window: COLORREF(0x00_00_00_00),
                window_text: COLORREF(0x00_FF_FF_FF),
                highlight: COLORREF(0x00_FF_EB_1A),
                highlight_text: COLORREF(0x00_00_00_00),
                gray_text: COLORREF(0x00_3F_F2_3F),
                hotlight: COLORREF(0x00_00_FF_FF),
            }),
            &AppConfig::default(),
        );
        TreeController::refresh_tag_section(&mut state);

        let requests = svg_requests.lock().unwrap().clone();
        assert!(!requests.is_empty(), "焼き直し自体が走っていない");
        assert!(
            requests.iter().all(|(_, tint)| tint.is_none()),
            "ハイコントラストで色を焼いている: {requests:?}"
        );
    }

    /// `roots`（`(item_map に登録する VirtualPath, ツリーへ積む FileItem)` 列）でツリービューを
    /// 据え、各ルートの node→VirtualPath を登録する。ルートハンドルは入力順で返る。
    fn install_view(
        state: &mut WindowState,
        roots: Vec<(VirtualPath, FileItem)>,
    ) -> Vec<NodeHandle> {
        let items: Vec<FileItem> = roots.iter().map(|(_, it)| it.clone()).collect();
        let view = Box::new(MockTreeView::new(items));
        let handles = view.root_nodes();
        for ((vpath, _), &h) in roots.iter().zip(&handles) {
            state.ui.tree_view_state.item_map.insert(h, vpath.clone());
        }
        state.ui.tree_view_state.view = Some(view);
        handles
    }

    /// `parent` を展開し `children` を取り付け（＝ロード済みにし）、各子の node→VirtualPath を
    /// 登録する。取り付けた子ハンドルを入力順で返す。
    fn expand_and_load(
        state: &mut WindowState,
        parent: NodeHandle,
        children: Vec<FileItem>,
    ) -> Vec<NodeHandle> {
        let handles = {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(parent);
            tv.set_children(parent, children.clone())
        };
        for (&h, item) in handles.iter().zip(&children) {
            let vp = VirtualPath::from_string(&item.path.to_string_lossy());
            state.ui.tree_view_state.item_map.insert(h, vp);
        }
        // 本番の populate 経路（`set_children` を呼ぶ 3 箇所）と同じく子取り付け世代を進める
        // (#1206)。ここを省くと世代が 0 のままになり、背景 stat の照合テストが「世代を持たない
        // 親」という本番に無い状態を見てしまう。
        state.ui.tree_view_state.bump_population_generation(parent);
        handles
    }

    /// `C:\p` を展開・ロード済みルートにし、`child_items` を子として取り付けた状態を用意する。
    /// 返り値: `(state, fs, parent ハンドル, 子ハンドル列)`。
    fn parent_with_children(
        child_items: Vec<FileItem>,
    ) -> (
        WindowState,
        Arc<MockFileSystem>,
        NodeHandle,
        Vec<NodeHandle>,
    ) {
        let (mut state, fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        let parent = roots[0];
        let kids = expand_and_load(&mut state, parent, child_items);
        (state, fs, parent, kids)
    }

    /// `parent` 直下の表示順の子表示名を返す。
    fn child_names(state: &WindowState, parent: NodeHandle) -> Vec<String> {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.node_children(parent)
            .into_iter()
            .filter_map(|c| tv.node_text(c))
            .collect()
    }

    /// 本番と同じ 2 段構え（#1206）で 1 ディレクトリ分を適用する。stat は背景スレッドの代わりに
    /// ここで同期に済ませ（`collect`）、判定ロジックへはその結果を渡す。
    fn apply(state: &mut WindowState, dir: &str, events: Vec<FsEvent>) -> (bool, Vec<PathBuf>) {
        use crate::presentation::windows::window_state::fs_event_stat;

        let dir = Path::new(dir);
        let fs = state.services.file_system.clone();
        let stats = fs_event_stat::collect(&fs, dir, &fs_event_stat::tree_stat_targets(&events));
        let mut refreshed = Vec::new();
        let changed = TreeController::apply_tree_fs_events_for_dir(
            state,
            dir,
            events,
            &stats,
            &mut refreshed,
        );
        (changed, refreshed)
    }

    /// 実 watcher（`ReadDirectoryChangesW`）を張らずに `TreeNodeWatcher` を組み立てるためのスタブ。
    struct StubWatch;

    impl crate::domain::watcher::DirectoryWatch for StubWatch {
        fn wait_until_armed(&self, _timeout: std::time::Duration) -> bool {
            true
        }
    }

    /// ツリー側も差分適用の per-item stat を **UI スレッドで走らせない** (#1206)。
    ///
    /// 「ディレクトリか」を決める `get_item` はネットワークドライブで十数秒ブロックする。
    /// 同期実装なら `handle_tree_fs_change` から戻った時点で子が入っているので、**モックの
    /// 速い FS でも**背景化できているかを判別できる。
    #[test]
    fn tree_diff_does_not_stat_on_ui_thread() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));
        state.ui.tree_watch.watchers.insert(
            PathBuf::from("C:\\p"),
            crate::presentation::windows::window_state::state::TreeNodeWatcher {
                watcher: Box::new(StubWatch),
                events: Arc::new(std::sync::Mutex::new(vec![FsEvent::Added("b".into())])),
            },
        );

        TreeController::handle_tree_fs_change(&mut state, HWND(std::ptr::null_mut()));

        assert_eq!(
            child_names(&state, parent),
            vec!["a"],
            "stat は背景で走るべきで、その場では子が増えない"
        );
    }

    /// 削除だけのバッチは stat が要らないので、背景へ出さずその場で適用する (#1206)。
    ///
    /// 「全部背景へ回す」実装だとここが赤くなる。ファイルシステムに触らない差分まで遅らせる
    /// 理由は無い。
    #[test]
    fn tree_removal_only_batch_applies_without_background_stat() {
        let (mut state, _fs, parent, _) =
            parent_with_children(vec![dir_item("C:\\p\\a"), dir_item("C:\\p\\b")]);
        state.ui.tree_watch.watchers.insert(
            PathBuf::from("C:\\p"),
            crate::presentation::windows::window_state::state::TreeNodeWatcher {
                watcher: Box::new(StubWatch),
                events: Arc::new(std::sync::Mutex::new(vec![FsEvent::Removed("a".into())])),
            },
        );

        TreeController::handle_tree_fs_change(&mut state, HWND(std::ptr::null_mut()));

        assert_eq!(child_names(&state, parent), vec!["b"]);
    }

    /// `dir` 直下に `Added(name)` 1 件のバッチを作り、その時点の親世代を控える。
    fn stat_batch(
        state: &WindowState,
        dir: &str,
        name: &str,
    ) -> crate::presentation::windows::window_state::fs_event_stat::TreeStatBatch {
        use crate::presentation::windows::window_state::fs_event_stat::TreeStatBatch;
        let dir = PathBuf::from(dir);
        TreeStatBatch {
            population_generation: state.ui.tree_view_state.population_generation_of(&dir),
            dir,
            events: vec![FsEvent::Added(name.to_string())],
        }
    }

    /// 背景 stat の結果は、**stat 中に子ノードが差し替わっていれば捨てる**（PR#1213 レビュー指摘）。
    ///
    /// 畳んで再展開すると同じノード・同じパスのまま子だけが権威的な内容へ入れ替わる。そこへ古い
    /// `Added` を当てると、実体の無いノードが生える。
    #[test]
    fn tree_statted_batch_is_dropped_when_children_repopulated() {
        use crate::presentation::windows::window_state::fs_event_stat;

        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));
        let batch = stat_batch(&state, "C:\\p", "b");
        let stats = fs_event_stat::collect_batches(
            &state.services.file_system.clone(),
            std::slice::from_ref(&batch),
            fs_event_stat::tree_stat_targets,
        );

        // stat 中にこの親の子が差し替わった（再展開・再取得）。
        state
            .ui
            .tree_view_state
            .bump_population_generation(parent_node(&state, "C:\\p"));
        let ticket =
            fs_event_stat::begin_stat(&state.ui.fs_event_stat, fs_event_stat::StatKey::Tree)
                .expect("stat が進行中でない状態なら取れる");
        TreeController::handle_tree_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            fs_event_stat::TreeStatResult {
                batches: vec![batch],
                stats,
                ticket,
            },
        );

        assert_eq!(
            child_names(&state, parent),
            vec!["a"],
            "差し替え後の子が権威的。古いバッチでノードを生やしてはいけない"
        );
        assert!(
            !fs_event_stat::is_in_flight(&state.ui.fs_event_stat, fs_event_stat::StatKey::Tree),
            "捨てる場合も印は下ろす"
        );
    }

    /// 世代は**親ごと**。無関係な親の再 population で他の親のバッチを巻き添えにしない
    /// （PR#1213 再レビュー指摘）。巻き添えにすると、ドレイン済みイベントが失われて
    /// 「追加の通知が来なければ二度と反映されない更新」ができる。
    #[test]
    fn tree_statted_batch_survives_repopulation_of_another_parent() {
        use crate::presentation::windows::window_state::fs_event_stat;

        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));
        let batch = stat_batch(&state, "C:\\p", "b");
        let stats = fs_event_stat::collect_batches(
            &state.services.file_system.clone(),
            std::slice::from_ref(&batch),
            fs_event_stat::tree_stat_targets,
        );

        // stat 中に**別の親**（この結果と無関係なノード）の子が差し替わった。
        state
            .ui
            .tree_view_state
            .bump_population_generation(parent_node(&state, "C:\\p\\a"));
        let ticket =
            fs_event_stat::begin_stat(&state.ui.fs_event_stat, fs_event_stat::StatKey::Tree)
                .expect("stat が進行中でない状態なら取れる");
        TreeController::handle_tree_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            fs_event_stat::TreeStatResult {
                batches: vec![batch],
                stats,
                ticket,
            },
        );

        assert_eq!(
            child_names(&state, parent),
            vec!["a", "b"],
            "無関係な親の再 population でバッチを捨ててはいけない"
        );
    }

    /// stat 中に**畳んで再展開**しても検出できること（PR#1213 再々レビュー指摘）。
    ///
    /// 折りたたむと `reconcile_tree_watchers` が監視と一緒に世代エントリも落とす。世代が親ごとに
    /// 1 から数え直す実装だと、再展開で元と同じ値へ戻ってしまい（ABA）、**まさに検出したかった
    /// ケース**を取り逃がす。単調トークンを配ることで、生死をまたいでも同じ値にならない。
    #[test]
    fn tree_statted_batch_is_dropped_after_collapse_and_reexpand() {
        use crate::presentation::windows::window_state::fs_event_stat;

        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));
        let batch = stat_batch(&state, "C:\\p", "b");
        let stats = fs_event_stat::collect_batches(
            &state.services.file_system.clone(),
            std::slice::from_ref(&batch),
            fs_event_stat::tree_stat_targets,
        );
        assert!(
            batch.population_generation > 0,
            "展開済みの親は population 済み＝世代を持つ"
        );

        // stat 中に畳む → 監視対象から外れ、reconcile が世代エントリごと落とす。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.collapse_node(parent);
        }
        TreeController::reconcile_tree_watchers(&mut state, HWND(std::ptr::null_mut()));
        assert_eq!(
            state
                .ui
                .tree_view_state
                .population_generation_of(Path::new("C:\\p")),
            0,
            "監視から外れた親の世代は落ちる（この状態から再展開しても値は戻らないこと）"
        );

        // 再展開して子を取り付け直す（権威的な子は "a" のみ）。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(parent);
            tv.set_children(parent, vec![dir_item("C:\\p\\a")]);
        }
        state.ui.tree_view_state.bump_population_generation(parent);

        let ticket =
            fs_event_stat::begin_stat(&state.ui.fs_event_stat, fs_event_stat::StatKey::Tree)
                .expect("stat が進行中でない状態なら取れる");
        TreeController::handle_tree_fs_events_statted(
            &mut state,
            HWND(std::ptr::null_mut()),
            fs_event_stat::TreeStatResult {
                batches: vec![batch],
                stats,
                ticket,
            },
        );

        assert_eq!(
            child_names(&state, parent),
            vec!["a"],
            "畳んで再展開した後の子が権威的。古いバッチでノードを生やしてはいけない"
        );
    }

    // ---- 自動更新のチューニング (#1375) ------------------------------------

    /// 一時停止中と除外パターン該当時は、展開中でもツリーのノード監視を張らない (#1375)。
    ///
    /// ツリー側は一覧と**別の**判定関数（`desired_tree_watch_paths`）を通るので、一覧のテストが
    /// 緑でもここだけ抜けうる。既定のモック FS は監視能力を持たず、張ろうとしても
    /// `tree_watch.watchers` が空のままで「張らなかった」と見分けられないため、監視能力を
    /// 持つモックへ差し替えてから観測する。
    #[test]
    fn tree_nodes_are_not_watched_while_paused_or_excluded() {
        let expanded_parent_is_watched = |state: &mut WindowState| {
            TreeController::reconcile_tree_watchers(state, HWND(std::ptr::null_mut()));
            state
                .ui
                .tree_watch
                .watchers
                .contains_key(Path::new("C:\\p"))
        };

        let (mut state, _fs, _parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).watchable());
        assert!(
            expanded_parent_is_watched(&mut state),
            "前提: 展開中の実ローカルディレクトリは監視対象"
        );

        state.ui.watch.toggle_paused();
        assert!(
            !expanded_parent_is_watched(&mut state),
            "一時停止中は 1 ノードも監視しない"
        );
        state.ui.watch.toggle_paused();
        assert!(
            expanded_parent_is_watched(&mut state),
            "再開すれば戻る（片道の判定になっていないこと）"
        );

        state
            .ui
            .watch
            .apply_config(&crate::domain::config::AppConfig {
                watch: Some(crate::domain::config::WatchConfig {
                    excludes: Some(vec!["C:\\p".to_string()]),
                    ..Default::default()
                }),
                ..Default::default()
            });
        assert!(
            !expanded_parent_is_watched(&mut state),
            "除外パターンに掛かるノードは監視しない"
        );
    }

    /// `dir` のツリーノードハンドル。
    fn parent_node(state: &WindowState, dir: &str) -> NodeHandle {
        TreeController::find_tree_item_by_virtual_path(state, &VirtualPath::from_string(dir))
            .expect("ノードが見つかるはず")
    }

    // ---- apply_tree_fs_events_for_dir: Added -------------------------------

    #[test]
    fn added_new_directory_is_inserted() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Added("b".into())]);

        assert!(changed);
        assert!(
            refreshed.is_empty(),
            "差分適用のみ。フォールバック refresh は起きない"
        );
        assert_eq!(child_names(&state, parent), vec!["a", "b"]);
        // 挿入子の node→VirtualPath が登録される。
        let inserted = TreeController::find_tree_child_by_name(&state, parent, "b").unwrap();
        assert_eq!(
            state.ui.tree_view_state.item_map.get(&inserted),
            Some(&VirtualPath::from_string("C:\\p\\b"))
        );
    }

    #[test]
    fn added_file_is_ignored() {
        let (mut state, _fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        // "f.txt" は mark_as_dir しない → get_item はファイル扱い → ツリー非表示。
        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Added("f.txt".into())]);

        assert!(!changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    #[test]
    fn added_existing_directory_is_not_duplicated() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\a"));

        let (changed, _) = apply(&mut state, "C:\\p", vec![FsEvent::Added("a".into())]);

        assert!(!changed);
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    #[test]
    fn added_stat_failure_falls_back_to_refresh() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        // get_item を失敗させる（直後に消えた等）。refresh の collect_directory も失敗し空になる。
        fs.set_should_fail(true);

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Added("b".into())]);

        assert!(changed);
        assert_eq!(refreshed, vec![PathBuf::from("C:\\p")]);
        assert!(child_names(&state, parent).is_empty());
    }

    // ---- apply_tree_fs_events_for_dir: Removed -----------------------------

    #[test]
    fn removed_existing_directory_is_dropped() {
        let (mut state, _fs, parent, kids) =
            parent_with_children(vec![dir_item("C:\\p\\a"), dir_item("C:\\p\\b")]);
        let removed_handle = kids[0]; // "a"（入力順ハンドル）

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Removed("a".into())]);

        assert!(changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["b"]);
        // 除去された子の bookkeeping が掃除される。
        assert!(
            !state
                .ui
                .tree_view_state
                .item_map
                .contains_key(&removed_handle)
        );
    }

    #[test]
    fn removed_unknown_name_is_noop() {
        let (mut state, _fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);

        let (changed, _) = apply(&mut state, "C:\\p", vec![FsEvent::Removed("zzz".into())]);

        assert!(!changed);
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    // ---- apply_tree_fs_events_for_dir: Renamed -----------------------------

    #[test]
    fn renamed_unloaded_directory_is_updated_in_place() {
        let (mut state, fs, parent, kids) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        let child = kids[0];
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, refreshed) = apply(
            &mut state,
            "C:\\p",
            vec![FsEvent::Renamed {
                old_name: "a".into(),
                new_name: "b".into(),
            }],
        );

        assert!(changed);
        assert!(
            refreshed.is_empty(),
            "未ロードなので差分 update。refresh は起きない"
        );
        assert_eq!(child_names(&state, parent), vec!["b"]);
        // ハンドルは不変・item_map は新パスへ更新。
        assert_eq!(
            state.ui.tree_view_state.item_map.get(&child),
            Some(&VirtualPath::from_string("C:\\p\\b"))
        );
    }

    #[test]
    fn renamed_loaded_subtree_falls_back_to_refresh() {
        let (mut state, fs, parent, kids) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        let child = kids[0];
        // 子 "a" をロード済み（孫あり）にする → リネームはフォールバック refresh になる。
        expand_and_load(&mut state, child, vec![dir_item("C:\\p\\a\\g")]);
        // refresh 後の再列挙で "b" を返す。
        fs.set_directory_listing(PathBuf::from("C:\\p"), vec![dir_item("C:\\p\\b")]);

        let (changed, refreshed) = apply(
            &mut state,
            "C:\\p",
            vec![FsEvent::Renamed {
                old_name: "a".into(),
                new_name: "b".into(),
            }],
        );

        assert!(changed);
        assert_eq!(refreshed, vec![PathBuf::from("C:\\p")]);
        assert_eq!(child_names(&state, parent), vec!["b"]);
    }

    #[test]
    fn renamed_directory_to_file_removes_node() {
        let (mut state, _fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        // "b" は mark_as_dir しない → 新名はファイル → 旧ディレクトリノードを外す。

        let (changed, refreshed) = apply(
            &mut state,
            "C:\\p",
            vec![FsEvent::Renamed {
                old_name: "a".into(),
                new_name: "b".into(),
            }],
        );

        assert!(changed);
        assert!(refreshed.is_empty());
        assert!(child_names(&state, parent).is_empty());
    }

    #[test]
    fn renamed_from_untracked_to_directory_inserts_node() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        // 旧名 "x" はツリーに無い（元々ファイル/未表示）。新名 "b" はディレクトリ → 追加。
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, _) = apply(
            &mut state,
            "C:\\p",
            vec![FsEvent::Renamed {
                old_name: "x".into(),
                new_name: "b".into(),
            }],
        );

        assert!(changed);
        assert_eq!(child_names(&state, parent), vec!["a", "b"]);
    }

    // ---- apply_tree_fs_events_for_dir: Overflow / Modified / ガード ---------

    #[test]
    fn overflow_falls_back_to_refresh() {
        let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.set_directory_listing(PathBuf::from("C:\\p"), vec![dir_item("C:\\p\\c")]);

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Overflow]);

        assert!(changed);
        assert_eq!(refreshed, vec![PathBuf::from("C:\\p")]);
        assert_eq!(child_names(&state, parent), vec!["c"]);
    }

    #[test]
    fn modified_event_is_ignored() {
        let (mut state, _fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Modified("a".into())]);

        assert!(!changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    #[test]
    fn unexpanded_parent_is_noop() {
        // 親をロード済みにするが展開しない → ready=false で何もしない。
        let (mut state, fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        let parent = roots[0];
        // set_children でロード済みにするが expand しない。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.set_children(parent, vec![dir_item("C:\\p\\a")]);
        }
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Added("b".into())]);

        assert!(!changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["a"]);
    }

    #[test]
    fn unknown_directory_is_noop() {
        let (mut state, fs, _parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        fs.mark_as_dir(PathBuf::from("C:\\other\\b"));

        // item_map に無いディレクトリ → 親ノードが見つからず false。
        let (changed, refreshed) = apply(&mut state, "C:\\other", vec![FsEvent::Added("b".into())]);

        assert!(!changed);
        assert!(refreshed.is_empty());
    }

    #[test]
    fn multiple_events_apply_in_one_batch() {
        let (mut state, fs, parent, _) =
            parent_with_children(vec![dir_item("C:\\p\\a"), dir_item("C:\\p\\keep")]);
        fs.mark_as_dir(PathBuf::from("C:\\p\\b"));

        let (changed, refreshed) = apply(
            &mut state,
            "C:\\p",
            vec![
                FsEvent::Added("b".into()),
                FsEvent::Removed("a".into()),
                FsEvent::Modified("keep".into()),
            ],
        );

        assert!(changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["b", "keep"]);
    }

    // ---- desired_tree_watch_paths -----------------------------------------

    #[test]
    fn desired_includes_expanded_visible_local_dir() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        expand_and_load(&mut state, roots[0], vec![dir_item("C:\\p\\a")]);

        let desired = TreeController::desired_tree_watch_paths(&state);
        assert!(desired.contains(&PathBuf::from("C:\\p")));
    }

    #[test]
    fn desired_excludes_collapsed_node() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        // ロード済みだが折りたたみ（未展開）→ 監視対象外。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.set_children(roots[0], vec![dir_item("C:\\p\\a")]);
        }

        let desired = TreeController::desired_tree_watch_paths(&state);
        assert!(desired.is_empty());
    }

    /// 「すべて折りたたむ」（#1752）は畳んだサブツリーの監視まで止めること。
    ///
    /// プログラム的な折りたたみは `ILVN_TREE_EXPANSION_CHANGED` を送らないので、利用者が ▶ を
    /// 押したときの後始末（`on_tree_expansion_changed`）はここには来ない。呼び忘れると、
    /// 見えていないノードのディレクトリ監視が張られたまま残る（#537）。
    ///
    /// 既定のモック FS は監視能力を持たず、張ろうとしても `tree_watch.watchers` が空のままで
    /// 「張らなかった」と見分けられないため、監視能力を持つモックへ差し替えてから観測する。
    #[test]
    fn collapse_all_stops_the_watchers_of_the_folded_subtree() {
        let hwnd = HWND(std::ptr::null_mut());
        let (mut state, _fs, parent, kids) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        state.services.file_system = Arc::new(MockFileSystem::new(vec![]).watchable());
        let child = kids[0];
        expand_and_load(&mut state, child, vec![dir_item("C:\\p\\a\\x")]);

        TreeController::reconcile_tree_watchers(&mut state, hwnd);
        assert_eq!(
            state.ui.tree_watch.watchers.len(),
            2,
            "前提: 展開中の親と子がどちらも監視対象"
        );

        TreeController::collapse_all_nodes(&mut state, hwnd);

        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            assert!(!tv.is_node_expanded(parent));
            assert!(!tv.is_node_expanded(child), "孫の段まで畳むこと");
        }
        assert!(
            state.ui.tree_watch.watchers.is_empty(),
            "畳んだのに監視が残っている＝折りたたみ後の後始末を呼んでいない"
        );
    }

    #[test]
    fn desired_excludes_pseudo_and_cloud_roots() {
        let (mut state, _fs) = create_test_state();
        // 疑似 Physical（sharepoint-root://, is_absolute=false）とクラウド（GoogleDrive）は
        // 展開・可視でも監視対象にしない。実絶対パスの "C:\\p" のみ対象。
        let gd = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let gd_item = FileItem::new(
            "Google Drive".into(),
            gd.to_path_buf(),
            FileType::Directory,
            0,
            None,
            0,
        );
        let roots = install_view(
            &mut state,
            vec![
                (VirtualPath::from_string("C:\\p"), dir_item("C:\\p")),
                (
                    VirtualPath::from_string(SHAREPOINT_ROOT_PATH),
                    dir_item("sharepoint"),
                ),
                (gd, gd_item),
            ],
        );
        for &r in &roots {
            expand_and_load_marker(&mut state, r);
        }

        let desired = TreeController::desired_tree_watch_paths(&state);
        assert_eq!(
            desired,
            std::collections::HashSet::from([PathBuf::from("C:\\p")])
        );
    }

    #[test]
    fn desired_excludes_invisible_descendant() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        let parent = roots[0];
        let kids = expand_and_load(&mut state, parent, vec![dir_item("C:\\p\\a")]);
        // 子 a を展開・ロード（可視・展開中）。
        expand_and_load(&mut state, kids[0], vec![dir_item("C:\\p\\a\\g")]);
        // 親を折りたたむ → a は expanded フラグを保持したまま不可視になる。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.collapse_node(parent);
        }

        let desired = TreeController::desired_tree_watch_paths(&state);
        // 親は折りたたみ（未展開）で対象外、子 a は不可視で対象外 → 空。
        assert!(desired.is_empty());
    }

    /// ノードを展開しロード済みにする（子は 1 件のダミー）。監視対象集合テスト用。
    fn expand_and_load_marker(state: &mut WindowState, node: NodeHandle) {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.expand_node(node);
        tv.set_children(node, vec![dir_item("child")]);
    }

    // ---- collect_collapsed_sections (#659) ---------------------------------

    /// セクション見出しのルート（疑似パスは `Physical` 表現で item_map に載る）。
    fn section_root(root_path: &str) -> (VirtualPath, FileItem) {
        (
            VirtualPath::Physical(PathBuf::from(root_path)),
            dir_item(root_path),
        )
    }

    /// 折りたたみ中のセクション見出しだけが収集される。展開済みセクションと、
    /// 折りたたみ中でもセクションでないノードは含めない。
    #[test]
    fn collect_collapsed_sections_reports_only_collapsed_section_headers() {
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                section_root(DRIVES_ROOT_PATH),
                section_root(PINNED_ROOT_PATH),
                // セクションではない通常ノード。折りたたみでも収集対象外。
                (VirtualPath::from_string("C:\\p"), dir_item("C:\\p")),
            ],
        );
        // ピン留めだけ展開する（ドライブと C:\p は未展開＝折りたたみのまま）。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(roots[1]);
        }

        let collapsed = TreeController::collect_collapsed_sections(&state);

        assert_eq!(
            collapsed,
            vec![DRIVES_ROOT_PATH.to_string()],
            "折りたたみ中のセクションのみ。展開済みの pinned:// と非セクションの C:\\p は入らない"
        );
    }

    // ---- collect_expanded_nodes / apply_pending_expansions (#1456) ---------

    /// 収集されるのは「可視ツリー上にあり、かつ展開中」のローカル絶対パスだけ。
    ///
    /// 4 つの除外を 1 本で押さえる: 折りたたみ中・**畳んだ親の下**（不可視だが expanded
    /// フラグは残る）・セクション見出しの疑似ルート・クラウド。不可視の 1 件を落とすのが
    /// この述語の要で、`is_node_expanded` だけで拾うと「親を畳んで終了したのに次回起動で
    /// その中身が開く」になる。
    #[test]
    fn collect_expanded_nodes_reports_visible_expanded_local_dirs_only() {
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                section_root(DRIVES_ROOT_PATH),
                (VirtualPath::from_string(r"C:\open"), dir_item(r"C:\open")),
                (VirtualPath::from_string(r"C:\shut"), dir_item(r"C:\shut")),
                (VirtualPath::from_string(r"C:\outer"), dir_item(r"C:\outer")),
                (
                    VirtualPath::from_string(r"\\server\share"),
                    dir_item(r"\\server\share"),
                ),
                (
                    VirtualPath::from_string("gdrive://cloud-root"),
                    dir_item("gdrive://cloud-root"),
                ),
            ],
        );
        // セクション見出し・UNC・クラウドルートも「展開中」にしてみせる（それでも収集されない）。
        expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\")]);
        expand_and_load(&mut state, roots[1], vec![dir_item(r"C:\open\a")]);
        expand_and_load(&mut state, roots[4], vec![dir_item(r"\\server\share\a")]);
        expand_and_load(
            &mut state,
            roots[5],
            vec![dir_item("gdrive://cloud-root/a")],
        );
        // outer の子 inner を展開してから outer を畳む → inner は expanded のまま不可視になる。
        let inner = expand_and_load(&mut state, roots[3], vec![dir_item(r"C:\outer\inner")]);
        expand_and_load(&mut state, inner[0], vec![dir_item(r"C:\outer\inner\x")]);
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.collapse_node(roots[3]);
        }

        let expanded = TreeController::collect_expanded_nodes(&state);

        assert_eq!(
            expanded,
            vec![r"C:\open".to_string()],
            "折りたたみ中の C:\\shut・不可視の C:\\outer\\inner・セクション見出し・クラウド・UNC は入らない"
        );
    }

    /// 即時絞り込み（#1447）で表示から外れても、監視対象と展開状態の永続化は構造上の可視で
    /// 判定し続ける。絞り込みは表示だけの層で、展開を畳んだのではない。
    #[test]
    fn watchable_and_persisted_nodes_ignore_tree_filter() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\open"), dir_item(r"C:\open"))],
        );
        expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\open\a")]);

        let expanded_before = TreeController::collect_expanded_nodes(&state);
        let watch_before = TreeController::watchable_tree_nodes(&state);
        assert_eq!(expanded_before, vec![r"C:\open".to_string()]);
        assert_eq!(watch_before.len(), 1);

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.set_tree_filter(Some("一致しない語"));
        assert!(tv.tree_filter_active());

        assert_eq!(
            TreeController::collect_expanded_nodes(&state),
            expanded_before
        );
        assert_eq!(TreeController::watchable_tree_nodes(&state), watch_before);
    }

    /// 絞り込み中（#1447）に表示外のノードを `select_node` すると、前の選択を残さず外す。
    ///
    /// 落ちる条件: 前の選択が残る（強調が現在地と食い違い、その行をクリックしても
    /// `last_selected_node` と同じなので移動しない）／絞り込み中でも表示中のノードは選べない。
    #[test]
    fn select_node_outside_the_tree_filter_clears_the_selection() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\open"), dir_item(r"C:\open"))],
        );
        let kids = expand_and_load(
            &mut state,
            roots[0],
            vec![dir_item(r"C:\open\foo"), dir_item(r"C:\open\bar")],
        );
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.set_tree_filter(Some("foo"));
        tv.select_node(kids[0]);
        assert_eq!(tv.selected_node(), Some(kids[0]), "表示中のノードは選べる");

        tv.select_node(kids[1]);
        assert_eq!(tv.selected_node(), None, "表示外なら前の選択を外す");
    }

    /// 並びは浅い順（同じ深さはパス順）で、上限を超えたぶんは**深い側**が落ちる。
    ///
    /// 順序は装飾ではない。復元は祖先から順に開く前提なので、深い枝を先に置いて truncate
    /// すると祖先を失った枝が残り、その枝は二度と開き直せない。
    #[test]
    fn collect_expanded_nodes_orders_shallow_first_and_drops_the_deepest() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                (VirtualPath::from_string(r"C:\b"), dir_item(r"C:\b")),
                (VirtualPath::from_string(r"C:\a"), dir_item(r"C:\a")),
            ],
        );
        let deep = expand_and_load(&mut state, roots[1], vec![dir_item(r"C:\a\deep")]);
        expand_and_load(&mut state, deep[0], vec![dir_item(r"C:\a\deep\x")]);
        expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\b\x")]);

        assert_eq!(
            TreeController::collect_expanded_nodes(&state),
            vec![
                r"C:\a".to_string(),
                r"C:\b".to_string(),
                r"C:\a\deep".to_string(),
            ],
            "深さ 2 の 2 件がパス順で先、深さ 3 が後"
        );
    }

    /// 上限 `MAX_PERSISTED_EXPANDED_NODES` で切られる。
    #[test]
    fn collect_expanded_nodes_truncates_at_the_cap() {
        let over = TreeController::MAX_PERSISTED_EXPANDED_NODES + 50;
        let (mut state, _fs) = create_test_state();
        let specs: Vec<(VirtualPath, FileItem)> = (0..over)
            .map(|i| {
                let path = format!(r"C:\d{i:04}");
                (VirtualPath::from_string(&path), dir_item(&path))
            })
            .collect();
        let roots = install_view(&mut state, specs);
        for (i, &root) in roots.iter().enumerate() {
            expand_and_load(&mut state, root, vec![dir_item(&format!(r"C:\d{i:04}\x"))]);
        }

        let expanded = TreeController::collect_expanded_nodes(&state);

        assert_eq!(expanded.len(), TreeController::MAX_PERSISTED_EXPANDED_NODES);
        assert_eq!(expanded.first().map(String::as_str), Some(r"C:\d0000"));
        assert_eq!(expanded.last().map(String::as_str), Some(r"C:\d0199"));
    }

    /// 復元の途中で保存しても、**まだ開けていない前回分が消えない**（#1456）。
    ///
    /// 深い枝の復元は 1 段ごとに非同期のラウンドトリップが要る。その途中で終了すると
    /// `WM_DESTROY` → `save_config` が走るので、ツリーの実状態だけを見ると未復元の枝が
    /// 「展開していない」として恒久的に消える——起動してすぐ閉じるたびに展開状態が段階的に
    /// 痩せていく壊れ方になる。実状態と待ち行列の両方に居るパスが重複しないことも併せて見る。
    #[test]
    fn collect_expanded_nodes_keeps_the_entries_still_waiting_to_be_restored() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\"), dir_item(r"C:\"))],
        );
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(roots[0]);
        }
        // `C:\` は開けた。`C:\Users\foo` はまだツリーに現れていない（親の子ロード待ち）。
        state.ui.tree_view_state.pending_expansions = vec![
            VirtualPath::from_string(r"C:\"),
            VirtualPath::from_string(r"C:\Users\foo"),
        ];

        assert_eq!(
            TreeController::collect_expanded_nodes(&state),
            vec![r"C:\".to_string(), r"C:\Users\foo".to_string()],
            "未復元の枝も書き出す。両方に居る C:\\ は 1 度だけ"
        );
    }

    /// 「親が未ロード → 子を取りに行かせて待つ」の**前半**を測る（#1456）。
    ///
    /// `job_manager` を据えないと投入は丸ごと no-op になり、`loads` の組み立てと投入ループを
    /// 削っても緑のままになる。本番ではそれは「最初の未ロード親で復元が永久に止まる」
    /// （完了通知が来ないので apply は二度と呼ばれない）という壊れ方をする。
    #[test]
    fn apply_pending_expansions_submits_the_load_for_an_unloaded_parent() {
        let (mut state, roots) = pending_expansion_with_unloaded_parent();

        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&roots[0]),
            "親の子取得を投入していない"
        );
    }

    /// 投入済み（走行中）のロードは**投げ直さない**（#1456）。
    ///
    /// `submit_tree_expansion` は先行ジョブを `request_cancel` して差し替えるので、apply の
    /// たびに投げ直すと、同じ深さに待ち行列が複数あるとき（兄弟がそれぞれ展開されていた
    /// 復元）に走行中の列挙を互いに潰し合う。しかもキャンセルされた側の同期 I/O は最後まで
    /// 走ってから捨てられるので、遅いパスほど復元が遅れる。
    #[test]
    fn apply_pending_expansions_does_not_resubmit_a_load_already_in_flight() {
        let (mut state, roots) = pending_expansion_with_unloaded_parent();
        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));
        let first = state.ui.tree_view_state.in_flight_expansions[&roots[0]];

        // 待ち行列は残ったまま（親はまだロード済みにならない）なので、次の apply で同じ
        // 親をもう一度投げようとする。
        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert_eq!(
            state.ui.tree_view_state.in_flight_expansions[&roots[0]], first,
            "走行中のジョブを差し替えている（＝キャンセルして投げ直した）"
        );
    }

    /// 親を捨てたラウンドで、**到達不能になった子孫も**落とす（PR#1995 レビュー P2）。
    ///
    /// 判定材料を走査開始時のスナップショットで持つと、同じラウンドで親を捨てても子は残る。
    /// 残った子は誰もロードを投げないので apply を呼ぶ completion も来ず、待ち行列に永久に
    /// 居座る——`collect_expanded_nodes` が待ち行列ごと保存し直すため、config にも残り続けて
    /// 上限 200 件の枠を食う。
    ///
    /// **孫まで置くのが要**。1 巡だけの実装では、孫は「子がまだ待ち行列にいる」と見て残る。
    #[test]
    fn apply_pending_expansions_drops_the_descendants_of_an_unreachable_parent() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\"), dir_item(r"C:\"))],
        );
        // `C:\` はロード済み。ただし子に `Gone` は居ない。
        expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\Users")]);
        state.ui.tree_view_state.pending_expansions = vec![
            VirtualPath::from_string(r"C:\Gone"),
            VirtualPath::from_string(r"C:\Gone\Child"),
            VirtualPath::from_string(r"C:\Gone\Child\Deep"),
        ];

        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            state.ui.tree_view_state.pending_expansions.is_empty(),
            "辿り着けない枝が待ち行列に残っている: {:?}",
            state.ui.tree_view_state.pending_expansions
        );
    }

    /// 子取得は**ノード自身のパス**で投げる（PR#1995 実機検証で見つけた二次欠陥）。
    ///
    /// 引き当ては大文字小文字非区別なので、待ち行列の綴り（config 由来）と実ノードの綴りは
    /// 食い違いうる。引き当てに使った文字列をそのまま列挙へ流すと、返ってきた子がその綴りで
    /// `item_map` に載り、保存にも URL 追随の照合（完全一致）にも外来の綴りが尾を引く。
    ///
    /// 投入経路そのものは HWND を要する非同期なのでここからは覗けない（完了通知は捨てられる）。
    /// **投入時に引き直す**という構造で呼び出し側から綴りを選ぶ余地を消してあり、ここではその
    /// 引き直しが実ノードの綴りを返すことを固定する。実経路は実機検証で測る。
    #[test]
    fn the_load_path_comes_from_the_node_not_from_the_queue() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\Work"), dir_item(r"C:\Work"))],
        );

        assert_eq!(
            TreeController::node_physical_path(&state, roots[0]),
            Some(std::path::PathBuf::from(r"C:\Work")),
            "引き当てに使った綴りではなくノード自身の綴りを返すこと"
        );
    }

    /// ローカルパスの照合は **Windows の同一性**（序数・大文字小文字非区別）で行う
    /// （PR#1995 レビュー P2）。
    ///
    /// `expanded_tree_nodes` は手で書ける形で公開しているので `c:\work` と書かれうるし、
    /// 前回終了後に大文字小文字だけの改名が起きることもある。綴りの完全一致だとノードも親も
    /// 見つからず、待ち行列から捨てられて**その枝の展開が黙って失われる**。
    #[test]
    fn apply_pending_expansions_matches_local_paths_case_insensitively() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\"), dir_item(r"C:\"))],
        );
        let work = expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\Work")]);
        expand_and_load(&mut state, work[0], vec![dir_item(r"C:\Work\src")]);
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.collapse_all_nodes();
        }
        // config 側の綴りだけが違う。ツリーは `C:\` / `C:\Work`。
        state.ui.tree_view_state.pending_expansions = vec![
            VirtualPath::from_string(r"c:\"),
            VirtualPath::from_string(r"c:\work"),
        ];

        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(tv.is_node_expanded(roots[0]), "c:\\ で C:\\ を開けていない");
        assert!(
            tv.is_node_expanded(work[0]),
            "c:\\work で C:\\Work を開けていない"
        );
        assert!(
            state.ui.tree_view_state.pending_expansions.is_empty(),
            "綴り違いのまま待ち行列へ残している（次の保存で config が二重になる）"
        );
    }

    /// **URL 追随からは復元を起こさない**（#1456 の実機不合格の回帰止め）。
    ///
    /// `sync_tree_to_current` は `WM_CREATE` の初回列挙からも走る（`apply_initial_listing`
    /// → `apply_items_to_pane` → `PanelHost::url_changed`）。そこから子ロードを投入すると
    /// 完了通知が HWND=0 で破棄され、`in_flight_expansions` に残ったエントリが以降の再投入を
    /// 塞ぐ。実機では「`C:\` の展開の印は付くのに子が 0 件」で止まった。
    #[test]
    fn syncing_the_tree_does_not_start_the_restore() {
        let (mut state, _roots) = pending_expansion_with_unloaded_parent();

        TreeController::sync_tree_with_current_path(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            state.ui.tree_view_state.in_flight_expansions.is_empty(),
            "追随から子ロードを投入している（HWND 確定前だと完了通知が捨てられる）"
        );
        assert_eq!(
            state.ui.tree_view_state.pending_expansions.len(),
            1,
            "待ち行列は起動時の入口まで手つかずで残る"
        );
    }

    /// 起動時の入口は、**`WM_CREATE` 期の死んだ投入記録を捨ててから**始める（#1456）。
    ///
    /// 現在地が深い場所に復元されたセッションでは、`WM_CREATE` 中の祖先チェーンの投入が
    /// 先に `in_flight_expansions` を埋めている。その完了通知は HWND=0 で捨てられて二度と
    /// 来ないので、台帳を残したまま始めると「走行中は投げ直さない」ガードがその枝の復元を
    /// 永久に塞ぐ。
    #[test]
    fn starting_the_restore_discards_the_pre_hwnd_submissions() {
        let (mut state, roots) = pending_expansion_with_unloaded_parent();
        // `WM_CREATE` 期の投入を模す。この completion は届かない。
        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));
        let stale = state.ui.tree_view_state.in_flight_expansions[&roots[0]];

        TreeController::start_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        let fresh = state.ui.tree_view_state.in_flight_expansions[&roots[0]];
        assert_ne!(
            fresh, stale,
            "届かない投入記録が残ったままで、子ロードが投げ直されていない"
        );
    }

    /// 「親はツリーに居るが未ロード」で待ち行列が 1 件残る状態を、**実ジョブマネージャー付き**で
    /// 作る。存在しないパスを使うのは、投入そのものを見たいだけで列挙結果は要らないため。
    fn pending_expansion_with_unloaded_parent() -> (WindowState, Vec<NodeHandle>) {
        const PARENT: &str = r"C:\__nextfiler_1456__";
        const CHILD: &str = r"C:\__nextfiler_1456__\child";

        let (mut state, _fs) = create_test_state();
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(PARENT), dir_item(PARENT))],
        );
        state.ui.tree_view_state.pending_expansions = vec![VirtualPath::from_string(CHILD)];
        (state, roots)
    }

    /// ツリーに既に居るノードは、1 回の呼び出しで祖先から末端まで開き切る。
    ///
    /// `item_map` は展開状態と無関係に全ノードを持つので、待ち行列は 1 巡で片づく。
    #[test]
    fn apply_pending_expansions_opens_the_whole_chain_in_one_call() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\"), dir_item(r"C:\"))],
        );
        let users = expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\Users")]);
        let foo = expand_and_load(&mut state, users[0], vec![dir_item(r"C:\Users\foo")]);
        expand_and_load(&mut state, foo[0], vec![dir_item(r"C:\Users\foo\bar")]);
        // すべて畳んで、復元の初期状態（ノードは在るが未展開）を作る。
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.collapse_all_nodes();
        }
        state.ui.tree_view_state.pending_expansions = vec![
            VirtualPath::from_string(r"C:\"),
            VirtualPath::from_string(r"C:\Users"),
            VirtualPath::from_string(r"C:\Users\foo"),
        ];

        let expanded =
            TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert!(expanded, "1 つ以上開いたので true");
        assert!(
            state.ui.tree_view_state.pending_expansions.is_empty(),
            "全部片づいたので待ち行列は空"
        );
        assert_eq!(
            TreeController::collect_expanded_nodes(&state),
            vec![
                r"C:\".to_string(),
                r"C:\Users".to_string(),
                r"C:\Users\foo".to_string(),
            ],
        );
    }

    /// 親が未ロードのうちは待ち行列に残す（子が着いた完了通知でもう一度呼ばれる）。
    #[test]
    fn apply_pending_expansions_waits_while_the_parent_is_unloaded() {
        let (mut state, _fs) = create_test_state();
        install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\"), dir_item(r"C:\"))],
        );
        state.ui.tree_view_state.pending_expansions = vec![VirtualPath::from_string(r"C:\Users")];

        let expanded =
            TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert!(!expanded, "まだ何も開いていない");
        assert_eq!(
            state.ui.tree_view_state.pending_expansions,
            vec![VirtualPath::from_string(r"C:\Users")],
            "親 C:\\ が未ロードなので待つ"
        );
    }

    /// **停止条件その 1**: 親がロード済みなのに子が居なければ、そのフォルダーはもう無い。
    ///
    /// ここで捨てないと、同じ親のロードを投げ直しては待つのを永久に繰り返す。
    #[test]
    fn apply_pending_expansions_drops_the_entry_when_the_loaded_parent_has_no_such_child() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\"), dir_item(r"C:\"))],
        );
        // C:\ はロード済み。ただし子は Users だけで、待っている Gone は居ない。
        expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\Users")]);
        state.ui.tree_view_state.pending_expansions = vec![VirtualPath::from_string(r"C:\Gone")];

        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            state.ui.tree_view_state.pending_expansions.is_empty(),
            "消えたフォルダーは待ち行列から落とす"
        );
    }

    /// **停止条件その 2**: 親がツリーにも待ち行列にも無ければ、辿り着けないので捨てる。
    #[test]
    fn apply_pending_expansions_drops_the_entry_when_no_ancestor_can_be_reached() {
        let (mut state, _fs) = create_test_state();
        install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"D:\"), dir_item(r"D:\"))],
        );
        state.ui.tree_view_state.pending_expansions =
            vec![VirtualPath::from_string(r"C:\Users\foo")];

        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            state.ui.tree_view_state.pending_expansions.is_empty(),
            "親 C:\\Users はツリーにも待ち行列にも無い"
        );
    }

    /// 同じパスのノードが複数あれば**全部**開く。
    ///
    /// ピン留めセクションと実階層に同じフォルダーが載ることがあり（#657）、片方だけ選ぶと
    /// 「起動時にどちらが先にツリーへ現れたか」で結果が変わる（ピンの子は構築時から居るが、
    /// 実階層側は非同期のロードを待つ）。
    #[test]
    fn apply_pending_expansions_opens_every_node_sharing_the_path() {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                section_root(PINNED_ROOT_PATH),
                (VirtualPath::from_string(r"C:\"), dir_item(r"C:\")),
            ],
        );
        // 同じ `C:\work` がピン留め直下と実階層の両方に載る。
        let pinned = expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\work")]);
        let real = expand_and_load(&mut state, roots[1], vec![dir_item(r"C:\work")]);
        for node in [pinned[0], real[0]] {
            let handles = {
                let tv = state.ui.tree_view_state.view.as_ref().unwrap();
                tv.set_children(node, vec![dir_item(r"C:\work\x")])
            };
            for h in handles {
                state
                    .ui
                    .tree_view_state
                    .item_map
                    .insert(h, VirtualPath::from_string(r"C:\work\x"));
            }
        }
        state.ui.tree_view_state.pending_expansions = vec![VirtualPath::from_string(r"C:\work")];

        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(tv.is_node_expanded(pinned[0]), "ピン留め側も開く");
        assert!(tv.is_node_expanded(real[0]), "実階層側も開く");
    }

    /// **タブ切替では展開状態を畳まない**（#1456 の前提の回帰止め）。
    ///
    /// ツリーはウィンドウに 1 本の共有ビューで、タブ切替が通るツリー側の入口は
    /// `TreeViewPanel::on_url_changed` → [`TreeController::sync_tree_with_current_path`] だけ。
    /// ここが祖先を**開く**しかしないことが「切り替えても開いたまま」の根拠なので、別タブの
    /// パスへ追随させても既存の展開が残ることを固定する。
    ///
    /// 実際のタブ切替（`activate_tab` / `on_tab_selected`）は Win32 のウィンドウを要るため
    /// ここでは駆動しない。押さえているのは切替が呼ぶ**ツリー側の入口**の振る舞い。
    #[test]
    fn switching_tabs_does_not_collapse_the_tree() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                (VirtualPath::from_string(r"C:\"), dir_item(r"C:\")),
                (VirtualPath::from_string(r"D:\"), dir_item(r"D:\")),
            ],
        );
        // タブ 1 で C:\work\deep まで開いた状態を作る。
        let work = expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\work")]);
        expand_and_load(&mut state, work[0], vec![dir_item(r"C:\work\deep")]);
        let before = TreeController::collect_expanded_nodes(&state);
        assert_eq!(before, vec![r"C:\".to_string(), r"C:\work".to_string()]);

        // タブ 2（別ドライブ）を足してアクティブにし、ツリーを追随させる。
        let pane = &mut state.ui.pane_manager.panes[0];
        let tab = pane.add_tab(VirtualPath::from_string(r"D:\"));
        pane.switch_tab(tab);
        TreeController::sync_tree_with_current_path(&mut state, HWND(std::ptr::null_mut()));

        assert_eq!(
            TreeController::collect_expanded_nodes(&state),
            before,
            "別タブへ切り替えても C:\\ 側の展開はそのまま残る"
        );
    }

    /// ツリー選択のロック（#1898）の追随側の規約。ルートに `C:\`（＝テスト状態のカレント）と
    /// `D:\` を置いたツリーを使う。
    mod tree_lock {
        use super::*;
        use crate::presentation::panels::{Panel, PanelContext, TreeViewPanel};

        fn two_drives() -> (WindowState, Vec<NodeHandle>) {
            let (mut state, _fs) = create_test_state();
            let roots = install_view(
                &mut state,
                vec![
                    (VirtualPath::from_string(r"C:\"), dir_item(r"C:\")),
                    (VirtualPath::from_string(r"D:\"), dir_item(r"D:\")),
                ],
            );
            (state, roots)
        }

        fn selected(state: &WindowState) -> Option<NodeHandle> {
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node())
        }

        /// アクティブタブを `D:\` の新規タブへ切り替え、ツリー側の追随の入口
        /// （`TreeViewPanel::on_url_changed`）を通す。
        fn navigate_active_pane_to_d(state: &mut WindowState) {
            let pane = &mut state.ui.pane_manager.panes[0];
            let tab = pane.add_tab(VirtualPath::from_string(r"D:\"));
            pane.switch_tab(tab);
            let mut panel = TreeViewPanel::new();
            let mut ctx = PanelContext {
                state,
                window: HWND(std::ptr::null_mut()),
            };
            panel.on_url_changed(&mut ctx);
        }

        /// ロック中はペインの移動にツリーが追随しない。
        ///
        /// **落ちる条件**: `TreeViewPanel::on_url_changed` のガードが無い（ペインの移動のたびに
        /// ロックした選択が現在地へ引き戻される）。対照としてロックしていない側で、同じ入口が
        /// 実際に選択を動かすことも見る——動かない入口で「動かない」を測っても証明にならない。
        #[test]
        fn locked_tree_does_not_follow_pane_navigation() {
            let (mut state, roots) = two_drives();
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .select_node(roots[0]);
            TreeController::set_locked(&mut state, HWND(std::ptr::null_mut()), true);

            navigate_active_pane_to_d(&mut state);

            assert_eq!(
                selected(&state),
                Some(roots[0]),
                "ロック中は D:\\ へ移っても選択は C:\\ に残るべき"
            );

            let (mut control, roots) = two_drives();
            control
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .select_node(roots[0]);
            navigate_active_pane_to_d(&mut control);
            assert_eq!(
                selected(&control),
                Some(roots[1]),
                "対照: ロックしていなければ同じ入口で D:\\ へ追随する"
            );
        }

        /// 解除すると現在地へ揃え直す。ロック中に選んだ `D:\` から、カレントの `C:\` へ戻る。
        ///
        /// **落ちる条件**: `set_locked(false)` が揃え直さない（「選択＝現在地」が崩れたまま
        /// 通常時へ戻る）。
        #[test]
        fn unlocking_realigns_tree_to_current_path() {
            let (mut state, roots) = two_drives();
            TreeController::set_locked(&mut state, HWND(std::ptr::null_mut()), true);
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .select_node(roots[1]);

            assert!(TreeController::set_locked(
                &mut state,
                HWND(std::ptr::null_mut()),
                false
            ));

            assert!(!TreeController::is_locked(&state));
            assert_eq!(selected(&state), Some(roots[0]), "現在地 C:\\ へ戻るべき");
        }

        /// `toggle_lock` はツリーが出ているときだけ切り替え、切り替えたらステータスバーへ
        /// 「ツリー ロック中」を書く。ツリーが隠れていれば何もしない。
        ///
        /// **落ちる条件**: 隠れたツリーへロックを立てる（`[keybindings]` からの実行は
        /// `enabled` を見ないので、再表示したツリーが揃わないままロックされて現れる）／切り替え後に
        /// ステータスバーを書き直さない。
        #[test]
        fn toggle_lock_needs_a_visible_tree_and_updates_the_status_bar() {
            use crate::presentation::windows::window_state::status_ui_controller::take_last_part0_write;

            crate::tests::i18n::init_i18n();
            let (mut state, _roots) = two_drives();
            state.ui.layout_state.show_tree_view = false;
            TreeController::toggle_lock(&mut state, HWND(std::ptr::null_mut()));
            assert!(
                !TreeController::is_locked(&state),
                "隠れたツリーにはロックを立てない"
            );

            state.ui.layout_state.show_tree_view = true;
            let _ = take_last_part0_write();
            TreeController::toggle_lock(&mut state, HWND(std::ptr::null_mut()));
            assert!(TreeController::is_locked(&state));
            let written = take_last_part0_write().expect("ステータスバーを書き直すべき");
            assert!(
                written.contains(&crate::fl!("status-tree-locked")),
                "ロック中の区画が出るべき: {written}"
            );

            TreeController::toggle_lock(&mut state, HWND(std::ptr::null_mut()));
            assert!(!TreeController::is_locked(&state));
            let written = take_last_part0_write().expect("解除でも書き直すべき");
            assert!(!written.contains(&crate::fl!("status-tree-locked")));
        }

        /// ツリーのモデルを作り直すとロックが外れる。作り直しはロックした選択ノードごと
        /// 捨てるので、残すと選択の無いツリーで Enter もツリー対象のコマンドも空振りする。
        #[test]
        fn rebuilding_the_tree_releases_the_lock() {
            let (mut state, _roots) = two_drives();
            state.ui.tree_view_state.locked = true;

            crate::presentation::windows::main_window_initializer::MainWindowInitializer::rebuild_tree_roots(
                &mut state,
            );

            assert!(!TreeController::is_locked(&state));
        }

        /// 差分適用で選択ノードが消えたら、ロック中はロックを外して現在地へ揃え直す。
        ///
        /// **落ちる条件**: ロック中のまま追随の側（`sync_tree_with_current_path`）を呼ぶ
        /// ——ロックが立ったまま選択だけ現在地へ動く。
        #[test]
        fn a_vanished_locked_selection_releases_the_lock() {
            let (mut state, roots) = two_drives();
            TreeController::set_locked(&mut state, HWND(std::ptr::null_mut()), true);

            TreeController::restore_selection_after_diff(
                &mut state,
                HWND(std::ptr::null_mut()),
                &VirtualPath::from_string(r"D:\gone"),
            );

            assert!(
                !TreeController::is_locked(&state),
                "対象が消えたらロックを外す"
            );
            assert_eq!(selected(&state), Some(roots[0]), "現在地 C:\\ へ揃え直す");
        }

        /// 立てるときは中断中の追随を捨てる。残すと子の到着で追随が再開し、ロックした
        /// 選択を奪う。同じ値への `set_locked` は何もせず `false` を返す。
        #[test]
        fn locking_drops_a_pending_follow() {
            let (mut state, _roots) = two_drives();
            state.ui.tree_view_state.pending_selection_path =
                Some(VirtualPath::from_string(r"C:\deep"));

            assert!(TreeController::set_locked(
                &mut state,
                HWND(std::ptr::null_mut()),
                true
            ));
            assert_eq!(state.ui.tree_view_state.pending_selection_path, None);
            assert!(!TreeController::set_locked(
                &mut state,
                HWND(std::ptr::null_mut()),
                true
            ));
        }
    }

    /// `drives://` セクションの直下に `C:\`（＝テスト状態のカレント）をぶら下げ、
    /// **セクションは折りたたんだまま**の状態を作る。#1752 の 2 つの入口の差はここに出る。
    fn collapsed_section_with_current_drive() -> (WindowState, NodeHandle) {
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(&mut state, vec![section_root(DRIVES_ROOT_PATH)]);
        let section = roots[0];
        // 子は取り付ける（＝ロード済み）が、セクション自体は展開しない。
        let kids = {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.set_children(section, vec![dir_item("C:\\")])
        };
        state
            .ui
            .tree_view_state
            .item_map
            .insert(kids[0], VirtualPath::from_string("C:\\"));
        (state, section)
    }

    /// ナビゲーションの追随はセクション見出しを開かない（#659）。折りたたみ永続化を
    /// 上書きしないための既存の規約で、ここが変わると起動のたびに「ドライブ」が開く。
    #[test]
    fn sync_leaves_a_collapsed_section_alone() {
        let (mut state, section) = collapsed_section_with_current_drive();

        TreeController::sync_tree_with_current_path(&mut state, HWND(std::ptr::null_mut()));

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(
            !tv.is_node_expanded(section),
            "ナビゲーションでセクションを開くと #659 の折りたたみ設定が毎回上書きされる"
        );
    }

    /// 「現在のフォルダーまで展開」（#1752）はセクション見出しも開く。
    ///
    /// **ここを追随の側と同じにすると、「すべて折りたたむ」と対にならない**——祖先の `C:\` に
    /// 展開の印は付くのにセクションが畳まれたままなので、画面上は何も起きない（実機で確認）。
    #[test]
    fn reveal_opens_a_collapsed_section() {
        let (mut state, section) = collapsed_section_with_current_drive();

        TreeController::reveal_current_path(&mut state, HWND(std::ptr::null_mut()));

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(
            tv.is_node_expanded(section),
            "セクションを開かないとカレントの `C:\\` は不可視のまま"
        );
    }

    /// 全セクションが展開済みなら空になる（＝config へは「折りたたみ無し」が保存される）。
    #[test]
    fn collect_collapsed_sections_is_empty_when_all_expanded() {
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                section_root(DRIVES_ROOT_PATH),
                section_root(CLOUD_ROOT_PATH),
            ],
        );
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            for &node in &roots {
                tv.expand_node(node);
            }
        }

        assert!(TreeController::collect_collapsed_sections(&state).is_empty());
    }

    /// ツリービュー未設定なら空を返す（呼び出し側はこれを「全展開」と混同しないよう、
    /// `save_config` 側で `view.is_some()` を確認してから保存する）。
    #[test]
    fn collect_collapsed_sections_without_view_is_empty() {
        let (state, _fs) = create_test_state();
        assert!(state.ui.tree_view_state.view.is_none());
        assert!(TreeController::collect_collapsed_sections(&state).is_empty());
    }

    /// ツリーのその場改名（#1050）の可否。実ディレクトリのノードだけが対象で、疑似ノードは
    /// すべて弾く。**ピン留め項目は実フォルダーのパスを持つ**ため、パスだけでは実階層の
    /// ノードと区別できず、ツリー上の親（`pinned://`）でしか判別できないのが要点。
    #[test]
    fn tree_node_renamability_decision_table() {
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
        use crate::infrastructure::onedrive_root_filesystem::ONEDRIVE_ROOT_PATH;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let physical = |s: &str| VirtualPath::Physical(PathBuf::from(s));
        let gdrive = |segs: &[&str]| VirtualPath::GoogleDrive {
            segments: segs
                .iter()
                .map(|s| (s.to_string(), s.to_string()))
                .collect(),
        };

        // (ノード, ツリー上の親, 改名できるか, 説明)
        let cases: Vec<(VirtualPath, Option<VirtualPath>, bool, &str)> = vec![
            (
                physical(PINNED_ROOT_PATH),
                None,
                false,
                "セクション見出しはルートノードで改名対象ではない",
            ),
            (
                physical("C:\\"),
                Some(physical(DRIVES_ROOT_PATH)),
                false,
                "ドライブは「ドライブ」セクション直下",
            ),
            (
                gdrive(&["root"]),
                Some(physical(CLOUD_ROOT_PATH)),
                false,
                "クラウドサービスのルートは「クラウドドライブ」セクション直下",
            ),
            (
                physical(ONEDRIVE_ROOT_PATH),
                Some(physical(CLOUD_ROOT_PATH)),
                false,
                "クラウドの疑似ルートも不可",
            ),
            (
                physical("C:\\Users\\me\\Documents"),
                Some(physical(PINNED_ROOT_PATH)),
                false,
                "ピン留め項目は実パスを持つがツリー上の親で弾く",
            ),
            (
                VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()),
                Some(physical("C:\\")),
                false,
                "シェル名前空間（ごみ箱）は改名できない",
            ),
            (
                physical("C:\\dir\\sub"),
                Some(physical("C:\\dir")),
                true,
                "実階層のフォルダーは対象",
            ),
            (
                gdrive(&["root", "folder"]),
                Some(gdrive(&["root"])),
                true,
                "クラウドのルート配下のフォルダーも対象",
            ),
            (
                physical("C:\\dir\\sub"),
                None,
                false,
                "ツリー上の親を持たない（ルートに据えた）ノードは対象外",
            ),
        ];

        for (vpath, parent, expected, why) in cases {
            assert_eq!(
                is_renamable_tree_node(&vpath, parent.as_ref()),
                expected,
                "{why}"
            );
        }
    }

    /// 選択ノードからの可否判定（#1050）。同じ実フォルダーでも、ピン留めセクション配下の
    /// ノードを選んでいるときは対象にならない。
    #[test]
    fn renamable_selected_tree_node_rejects_pinned_entry() {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                section_root(PINNED_ROOT_PATH),
                (
                    VirtualPath::Physical(PathBuf::from("C:\\dir")),
                    dir_item("C:\\dir"),
                ),
            ],
        );
        let pinned = expand_and_load(&mut state, roots[0], vec![dir_item("C:\\dir\\sub")]);
        let real = expand_and_load(&mut state, roots[1], vec![dir_item("C:\\dir\\sub")]);

        // (選択するノード, 対象になるか, 説明)
        let cases: &[(NodeHandle, bool, &str)] = &[
            (roots[0], false, "セクション見出し自体は対象外"),
            (pinned[0], false, "ピン留め配下は同じパスでも対象外"),
            (real[0], true, "実階層の同じフォルダーは対象"),
        ];

        for (node, expected, why) in cases {
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .select_node(*node);
            assert_eq!(
                TreeController::renamable_selected_tree_node(&state).is_some(),
                *expected,
                "{why}"
            );
        }
    }

    // ---- ピンノードの構造判定と削除 (#1755) ---------------------------------

    /// 「ピン留め」セクション直下の 1 件と、実階層の同じフォルダーを持つツリーを作る（#1755）。
    ///
    /// 返り値: `(state, ピン管理, ダイアログ観測, セクション見出し, ピンノード, 実階層ノード)`。
    /// ピン留めしているのと同じフォルダーが実階層にも見えている——`item_map` の vpath は
    /// **どちらも同じ**なので、区別できるのは構造だけ、という状況を作る。
    #[allow(clippy::type_complexity)]
    fn pinned_and_real_tree() -> (
        WindowState,
        Arc<crate::application::pinned_folder_manager::PinnedFolderManager>,
        Arc<crate::tests::mocks::MockDialogService>,
        NodeHandle,
        NodeHandle,
        NodeHandle,
    ) {
        use crate::application::pinned_folder_manager::PinnedFolderManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::tests::mocks::MockDialogService;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                section_root(PINNED_ROOT_PATH),
                (
                    VirtualPath::Physical(PathBuf::from("C:\\dir")),
                    dir_item("C:\\dir"),
                ),
            ],
        );
        let pinned = expand_and_load(&mut state, roots[0], vec![dir_item("C:\\dir\\sub")]);
        let real = expand_and_load(&mut state, roots[1], vec![dir_item("C:\\dir\\sub")]);

        let mgr = Arc::new(PinnedFolderManager::new());
        mgr.load_state(&["C:\\dir\\sub".to_string()]);
        state
            .services
            .cloud_fs
            .set_pinned_folder_manager(mgr.clone());
        let dialogs = Arc::new(MockDialogService::new());
        state.services.dialog_service = dialogs.clone();
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::TreeView;

        (state, mgr, dialogs, roots[0], pinned[0], real[0])
    }

    /// ピンノードの判定は**構造**（`pinned://` セクション直下か）で行う（#1755）。
    ///
    /// `item_map` の vpath は参照先の実 vpath なので、同じフォルダーが実階層にも現れていると
    /// vpath だけでは区別できない。[`renamable_selected_tree_node_rejects_pinned_entry`] と
    /// 同じ 3 ケースを、右クリックメニューと削除が共有する述語の側で固定する（#1753）。
    #[test]
    fn is_pinned_section_node_distinguishes_the_record_from_the_real_folder() {
        let (state, _mgr, _dialogs, section, pinned, real) = pinned_and_real_tree();

        // (ノード, ピンノードか, 説明)
        let cases: &[(NodeHandle, bool, &str)] = &[
            (pinned, true, "ピン留めセクション直下はピンノード"),
            (real, false, "実階層の同じフォルダーはピンノードではない"),
            (section, false, "セクション見出し自身はピンノードではない"),
        ];
        for (node, expected, why) in cases {
            assert_eq!(
                TreeController::is_pinned_section_node(&state, *node),
                *expected,
                "{why}"
            );
        }
    }

    /// ドライブ行の判定も**構造**（`drives://` セクション直下か）で行う（#1495）。
    /// ピン留めした同じドライブルートや見出し自身は、vpath が同じでも偽。
    #[test]
    fn is_drives_section_node_is_structural() {
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                section_root(PINNED_ROOT_PATH),
                section_root(DRIVES_ROOT_PATH),
            ],
        );
        let pinned = expand_and_load(&mut state, roots[0], vec![dir_item("E:\\")]);
        let drives = expand_and_load(&mut state, roots[1], vec![dir_item("E:\\")]);

        let cases: &[(NodeHandle, bool, &str)] = &[
            (drives[0], true, "drives:// 直下のドライブ行"),
            (
                pinned[0],
                false,
                "pinned:// 直下の同じ E:\\ はドライブ行ではない",
            ),
            (roots[1], false, "見出し自身はドライブ行ではない"),
        ];
        for (node, expected, why) in cases {
            assert_eq!(
                TreeController::is_drives_section_node(&state, *node),
                *expected,
                "{why}"
            );
        }
    }

    /// ツリーのピンノードの `Delete` は**ピン留めの解除**で、参照先の実フォルダーは消さない
    /// （#1755）。実階層の同じフォルダーを選んでいるときは従来どおり実体の削除へ進む。
    ///
    /// 修正前は前者も実体の削除へ進んでいた（`get_tree_selected_vpath` が返すのは参照先の実
    /// vpath で、そこから実 FS が解決され読み取り専用ガードも通過する）。リネームは
    /// `is_renamable_tree_node` で同じ取り違えを除外済みで、削除だけが取りこぼしていた。
    #[test]
    fn deleting_a_pinned_tree_node_unpins_while_the_real_folder_still_deletes() {
        // (選択するノードの取り方, ピンが残るか, 確認ダイアログに出る名前, 説明)
        type Pick = fn(NodeHandle, NodeHandle) -> NodeHandle;
        let cases: &[(Pick, bool, &[&str], &str)] = &[
            (
                |pinned, _real| pinned,
                false,
                &[],
                "ピンノードは解除だけ——実体の削除の確認も出さない",
            ),
            (
                |_pinned, real| real,
                true,
                &["sub"],
                "実階層の同じフォルダーは従来どおり実体の削除",
            ),
        ];

        for (pick, pin_remains, confirmed, why) in cases {
            let (mut state, mgr, dialogs, _section, pinned, real) = pinned_and_real_tree();
            dialogs
                .delete_confirm_results
                .lock()
                .unwrap()
                .push_back(true);
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .select_node(pick(pinned, real));

            with_modal_pump(&mut state, |s, w| {
                crate::presentation::windows::window_state::FileOperationController::handle_delete_paths(s, w)
            });

            // 先に確認ダイアログを見る——「削除しますか」に答えさせた時点で、実体を消す道へ
            // 入っている（修正前のピンノードはここへ来ていた）。
            assert_eq!(
                *dialogs.delete_confirm_names.lock().unwrap(),
                confirmed
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect::<Vec<_>>(),
                "確認ダイアログ: {why}"
            );
            assert_eq!(!mgr.to_vec().is_empty(), *pin_remains, "ピンの残り: {why}");
        }
    }

    // ---- ピン留めの D&D 並べ替え (#1899) ------------------------------------

    /// ピン留めセクションに 3 件のピンを**固定順**で取り付け、その 1 件と**同じフォルダー**が
    /// 実階層にも現れているツリー（#1899）。
    /// 返り値: `(state, mgr, セクション, ピン 3 件, 実階層に現れた同じフォルダー)`。
    ///
    /// 実階層にも同じフォルダーを置くのが肝。ピンノードの `item_map` が持つのは**参照先の実
    /// vpath** なので、URL だけで判定すると実階層の行の上でも並べ替えが成立してしまう
    /// （#1755 が構造判定 `is_pinned_section_node` を置いた理由）。
    ///
    /// 子の取り付けは本番（`build_tree_roots`）と同じ `set_children_ordered`。`set_children`
    /// だと名前順に並べ直され、登録順（`c`, `a`, `b`）と表示順が食い違ってテストが成立しない。
    ///
    /// モックの `node_half_at` は**1 行 = 2 単位**で座標を読む（`y / 2` が表示 index、
    /// `y % 2` が下半分か）。可視行は
    /// `0:セクション / 1:c / 2:a / 3:b / 4:C:\pin / 5:C:\pin\a（実階層）`。
    fn pinned_reorder_tree() -> (
        WindowState,
        Arc<crate::application::pinned_folder_manager::PinnedFolderManager>,
        NodeHandle,
        Vec<NodeHandle>,
        NodeHandle,
    ) {
        use crate::application::pinned_folder_manager::PinnedFolderManager;
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                section_root(PINNED_ROOT_PATH),
                (
                    VirtualPath::Physical(PathBuf::from("C:\\pin")),
                    dir_item("C:\\pin"),
                ),
            ],
        );

        let pin_paths = ["C:\\pin\\c", "C:\\pin\\a", "C:\\pin\\b"];
        let items: Vec<FileItem> = pin_paths.iter().map(|p| dir_item(p)).collect();
        let pins = {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(roots[0]);
            tv.set_children_ordered(roots[0], items)
        };
        for (&h, path) in pins.iter().zip(&pin_paths) {
            state
                .ui
                .tree_view_state
                .item_map
                .insert(h, VirtualPath::from_string(path));
        }
        state
            .ui
            .tree_view_state
            .bump_population_generation(roots[0]);

        // ピン `a` と**同じフォルダー**を実階層にも置く（構造判定を測るための 1 行）。
        let real = expand_and_load(&mut state, roots[1], vec![dir_item("C:\\pin\\a")]);

        let mgr = Arc::new(PinnedFolderManager::new());
        mgr.load_state(&pin_paths.map(|p| p.to_string()));
        state
            .services
            .cloud_fs
            .set_pinned_folder_manager(mgr.clone());
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::TreeView;

        (state, mgr, roots[0], pins, real[0])
    }

    /// ピン留めセクション直下の表示順（ノードのテキスト）。
    fn pin_row_names(state: &WindowState, section: NodeHandle) -> Vec<String> {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.node_children(section)
            .into_iter()
            .filter_map(|c| tv.node_text(c))
            .collect()
    }

    /// ピン一覧（正規 URL）の末尾セグメント。`mgr` の並びを読みやすくするだけ。
    fn pin_order(
        mgr: &crate::application::pinned_folder_manager::PinnedFolderManager,
    ) -> Vec<String> {
        mgr.to_vec()
            .iter()
            .map(|u| u.rsplit('/').next().unwrap_or(u).to_string())
            .collect()
    }

    /// ツリーのピンを掴んで別のピンの上下へ落とすと、**並べ替え**になる（#1899）。
    ///
    /// ピンは登録レコードであって参照先のフォルダーではない（`Delete` がピン留めの解除である
    /// #1755 と同じ語彙）ので、転送は投入されず config の並びだけが動く。config・ツリー・
    /// 展開状態の 3 つを一度に見る——どれか 1 つでも取り残すと「ツリーだけ動いて次回起動で
    /// 戻る」「並べ替えるたびに展開が畳まれる」のどちらかになる。
    #[test]
    fn dragging_a_pin_onto_another_pin_reorders_instead_of_transferring() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        // (掴むピンの登録順 index, ドロップ y, 期待する並び, 説明)。
        // 1 行 = 2 単位で、可視行は `0:見出し 1:c 2:a 3:b`。
        let cases: &[(usize, i32, [&str; 3], &str)] = &[
            (0, 5, ["a", "c", "b"], "行の下半分＝その行の後ろへ入る"),
            (2, 2, ["b", "c", "a"], "行の上半分＝その行の手前へ入る"),
            (0, 7, ["a", "b", "c"], "末尾の行の下半分＝いちばん後ろへ"),
            (
                0,
                3,
                ["c", "a", "b"],
                "自分の行の下半分は動かない（挿入線は出しつつ何もしない）",
            ),
        ];

        for (grabbed, y, expected, why) in cases {
            let (mut state, mgr, section, pins, _real) = pinned_reorder_tree();
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            let grabbed_node = pins[*grabbed];
            let grabbed_path = ["C:\\pin\\c", "C:\\pin\\a", "C:\\pin\\b"][*grabbed];
            {
                let tv = state.ui.tree_view_state.view.as_ref().unwrap();
                // 実ビューは `DragDetect` の時点で掴んだ行を単独選択している。
                tv.select_node(grabbed_node);
                // 展開しておく——並べ替えで畳まれないことを見る。
                tv.expand_node(grabbed_node);
            }
            assert!(
                FileOperationController::arm_pinned_drag(&mut state, view),
                "ピンノードを掴んだドラッグは武装する: {why}"
            );

            let handled = crate::tests::modal_pump::with_modal_pump(&mut state, |_s, w| unsafe {
                FileOperationController::handle_external_drop(
                    w,
                    vec![PathBuf::from(grabbed_path)],
                    DropDestination::View { view, x: 0, y: *y },
                    false,
                    false,
                )
            });

            assert!(handled, "並べ替えを引き受ける: {why}");
            assert_eq!(pin_order(&mgr), *expected, "config の並び: {why}");
            assert_eq!(
                pin_row_names(&state, section),
                *expected,
                "ツリーの並び: {why}"
            );
            assert!(
                state
                    .ui
                    .tree_view_state
                    .view
                    .as_ref()
                    .unwrap()
                    .is_node_expanded(grabbed_node),
                "動かしたピンの展開状態は残る: {why}"
            );
            assert!(
                state.ui.current_op_label.is_none(),
                "転送は投入されない（実体は動かさない）: {why}"
            );
        }
    }

    /// 並べ替えになるのは**ピンを掴んだドラッグ**だけ（#1899）。
    ///
    /// ローカルピンのドラッグは `CF_HDROP` の OLE ドラッグなので、Explorer から同じフォルダーを
    /// 持ってきたドラッグと**データだけでは区別が付かない**。判断はドラッグ開始点の武装が持つ。
    /// 武装を畳み損ねると、ピンを選んだままの外部ドラッグが並べ替えに化ける。
    #[test]
    fn only_an_armed_pin_drag_reorders() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        // (武装するか, 説明)
        let cases: &[(bool, &str)] = &[
            (false, "一度も武装していない（外部アプリからのドラッグ）"),
            (true, "武装したがドラッグの終端で畳んだ"),
        ];

        for (arm_then_disarm, why) in cases {
            let (mut state, mgr, section, pins, _real) = pinned_reorder_tree();
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            if *arm_then_disarm {
                state
                    .ui
                    .tree_view_state
                    .view
                    .as_ref()
                    .unwrap()
                    .select_node(pins[0]);
                FileOperationController::arm_pinned_drag(&mut state, view);
                FileOperationController::disarm_pinned_drag(&mut state);
            }

            assert!(
                FileOperationController::pinned_insertion_row(&state, view, 0, 5).is_none(),
                "挿入線を出さない: {why}"
            );
            crate::tests::modal_pump::with_modal_pump(&mut state, |_s, w| unsafe {
                FileOperationController::handle_external_drop(
                    w,
                    vec![PathBuf::from(r"C:\pin\c")],
                    DropDestination::View { view, x: 0, y: 5 },
                    false,
                    false,
                )
            });
            assert_eq!(pin_order(&mgr), ["c", "a", "b"], "config の並び: {why}");
            assert_eq!(
                pin_row_names(&state, section),
                ["c", "a", "b"],
                "ツリーの並び: {why}"
            );
        }
    }

    /// クラウドピンの並べ替えは**内部ドロップの経路**でしか起きない（#1899）。
    ///
    /// `drag_source_local_paths` は項目パスが絶対でなければ `None` を返すので、`gdrive://` の
    /// ようなピンは `CF_HDROP` にならず、仮想ドラッグ（#597）→ `drop_effect_at` →
    /// `handle_internal_drop` を通る。`handle_external_drop` を測るだけでは、ローカルもクラウドも
    /// 同列に扱えるはずのピン機構の**片側しか緑にならない**。
    ///
    /// この 2 つは対で、`drop_effect_at` が `Move` を返さないと `submit_virtual_internal_drop` は
    /// `handle_internal_drop` を呼ばない（効果が `None` なら投入しない）。どちらが壊れても
    /// 「掴めるのに何も起きない」になるので、両方をここで固定する。
    #[test]
    fn a_cloud_pin_reorders_through_the_internal_drop_path() {
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::FileOperationController;
        use windows::Win32::Foundation::HWND;

        let (mut state, mgr, section, _pins, _real) = pinned_reorder_tree();
        let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
        // 4 件目にクラウドピンを足し、それを掴む（正規形の固定点をそのまま使う）。
        let cloud = "gdrive://root:Google%20Drive";
        mgr.add(cloud.to_string());
        let cloud_node = {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            let node = tv.append_child(section, dir_item(cloud)).unwrap();
            state
                .ui
                .tree_view_state
                .item_map
                .insert(node, VirtualPath::from_string(cloud));
            tv.select_node(node);
            node
        };
        assert!(
            TreeController::is_pinned_section_node(&state, cloud_node),
            "クラウドピンもセクション直下のピンノード"
        );
        assert!(FileOperationController::arm_pinned_drag(&mut state, view));

        // 可視行 `0:見出し 1:c 2:a 3:b 4:クラウド`。`a` の上半分（y=4）＝ 1 番目の手前へ。
        let target = DropDestination::View { view, x: 0, y: 4 };
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, target, false, false),
            Some(DropEffectKind::Move),
            "可否カーソルは move（ここが None だと仮想ドラッグは投入へ進まない）"
        );

        FileOperationController::handle_internal_drop(
            &mut state,
            HWND(std::ptr::null_mut()),
            PendingDrop {
                target,
                effect: DropEffectKind::Move,
            },
        );

        assert_eq!(
            mgr.to_vec(),
            [
                "file:///C:/pin/c",
                cloud,
                "file:///C:/pin/a",
                "file:///C:/pin/b",
            ],
            "config の並び"
        );
        assert_eq!(
            pin_row_names(&state, section),
            ["c", "root:Google%20Drive", "a", "b"],
            "ツリーの並び"
        );
        assert!(
            state.ui.current_op_label.is_none(),
            "転送は投入されない（並べ替えは FS 操作を伴わない）"
        );
    }

    /// ピンを掴んだまま**展開したピンの子**の上で離しても、実フォルダーは動かない（#1899）。
    ///
    /// 子は実フォルダーのノードなので、素通しすると `resolve_drop_target` が転送の宛先として
    /// 解決し、同一ボリュームなので move になる——展開済みのピンを跨いで上下へ運ぶ途中で指を
    /// 離しただけで、掴んだピンの参照先がその子フォルダーへ入る。セクションの中では並べ替え
    /// しか起きない、という規約が展開しているときだけ破れる形だった。
    ///
    /// **武装していないドラッグには掛からない**（外部からのファイルはピンの子フォルダーへ
    /// 従来どおり落とせる）ことも同時に固定する。
    #[test]
    fn a_pin_drag_cannot_transfer_onto_the_children_of_an_expanded_pin() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        // (武装するか, ドラッグ元のパス, ドロップを引き受けるか, 説明)。
        //
        // **掴むのは展開したピンとは別のピン**（`c` を展開し、掴むのは `b`）。掴んだピン自身を
        // 展開してその子へ落とすと、`evaluate_drop` が `IntoSelfOrChild` で弾くので、ガードを
        // 外しても `false` のまま＝**変異が生き残る**（実際に一度そう書いて素通りした）。
        //
        // ドラッグ元も場合ごとに変える。武装しない側は外部アプリから来たファイルで、ピンの
        // 子フォルダーへ従来どおり転送できることを見る（ガードが効きすぎていないことの確認）。
        // 可視行は `0:見出し 1:c 2:c の子 3:a 4:b 5:C:\pin 6:C:\pin\a（実階層）`。
        let cases: &[(bool, &str, i32, bool, &str)] = &[
            (
                true,
                "C:\\pin\\b",
                5,
                false,
                "ピンを掴んだドラッグは別のピンの子行へ落とせない（禁止）",
            ),
            (
                false,
                "C:\\outside\\file.txt",
                5,
                true,
                "外部からのドラッグは従来どおり子フォルダーへ転送できる",
            ),
            (
                true,
                "C:\\pin\\b",
                13,
                true,
                "ピン留めセクションの外なら、ピンを掴んだドラッグも従来どおり転送になる",
            ),
        ];

        for (armed, source, y, handled_expected, why) in cases {
            let (mut state, mgr, section, pins, _real) = pinned_reorder_tree();
            // `handle_external_drop` の戻り値は **`submit_transfer` の成否**（#1484）。
            // ドラッグ元へ返す `DROPEFFECT` になるので、操作前の確認で断られてジョブが 1 件も
            // 投入されなければ `DROPEFFECT_NONE` を返さなければならない。ジョブマネージャーを
            // 据えないと「引き受けたが投入器が無い」まで「拒否された」と読むことになり、
            // ここが本番と違う条件で緑になる。
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            // 先頭のピン `c` を展開して子を持たせる。可視行は
            // `0:見出し 1:c 2:c の子 3:a 4:b`。
            {
                let tv = state.ui.tree_view_state.view.as_ref().unwrap();
                tv.expand_node(pins[0]);
                let child = tv.set_children(pins[0], vec![dir_item("C:\\pin\\c\\inner")]);
                state
                    .ui
                    .tree_view_state
                    .item_map
                    .insert(child[0], VirtualPath::from_string("C:\\pin\\c\\inner"));
                // 掴むのは末尾のピン `b`。
                tv.select_node(pins[2]);
            }
            if *armed {
                assert!(FileOperationController::arm_pinned_drag(&mut state, view));
            }

            let target = DropDestination::View { view, x: 0, y: *y };
            assert!(
                FileOperationController::pinned_insertion_row(&state, view, 0, *y).is_none(),
                "ピン行以外に挿入線は出ない: {why}"
            );
            let handled = crate::tests::modal_pump::with_modal_pump(&mut state, |_s, w| unsafe {
                FileOperationController::handle_external_drop(
                    w,
                    vec![PathBuf::from(*source)],
                    target,
                    false,
                    false,
                )
            });

            assert_eq!(handled, *handled_expected, "ドロップの引き受け: {why}");
            // どちらの場合もピンの並びは動かない（並べ替えではない）。
            assert_eq!(
                pin_row_names(&state, section),
                ["c", "a", "b"],
                "ピンの並び: {why}"
            );
            assert_eq!(pin_order(&mgr), ["c", "a", "b"], "config の並び: {why}");
        }
    }

    // ---- タグノードへの D&D 付与 (#1770) ------------------------------------

    /// [`tag_drop_state`] が組む状態一式（#1770）。
    struct TagDropFixture {
        state: WindowState,
        store: Arc<crate::application::tag_manager::TagManager>,
        /// 1 つ目のタグノード（可視行 1）のタグ。
        red: crate::domain::tag::TagId,
        /// 2 つ目のタグノード（可視行 2）のタグ。
        blue: crate::domain::tag::TagId,
        /// 一覧の選択 index（`MockListView::checked_indices`）。
        checked: Arc<std::sync::Mutex<Vec<i32>>>,
    }

    /// 「タグ」節（赤・青の 2 タグ）と実フォルダー `C:\work` を持つツリーに、`C:\work` の
    /// ファイル 2 件（`a.txt` / `b.txt`）を選択した一覧ペインを組み合わせた状態（#1770）。
    ///
    /// 可視行は `0:タグ見出し 1:作業中（赤） 2:あとで読む（青） 3:C:\work`。モックの
    /// `node_at` は **1 行 = 2 単位**（`y / 2` が表示 index）で座標を読む。
    ///
    /// 一覧の選択は `Arc` を返して後から空にできるようにしてある——凍結ソース（#902）が
    /// 読まれていることは、凍結後に選択を消しても付与が起きることでしか測れない。
    fn tag_drop_state() -> TagDropFixture {
        use crate::application::tag_manager::TagManager;
        use crate::domain::tag::TagColor;
        use crate::infrastructure::tag_aggregate_filesystem::TAG_ROOT_PATH;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::tests::mocks::MockListView;

        let (mut state, _fs) = create_test_state();

        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        let blue = store.create("あとで読む", TagColor::Blue).id;
        state.services.cloud_fs.set_tag_manager(store.clone());
        state.ui.tags = TagState::new(store.clone());

        let roots = install_view(
            &mut state,
            vec![
                section_root(TAG_ROOT_PATH),
                (
                    VirtualPath::Physical(PathBuf::from("C:\\work")),
                    dir_item("C:\\work"),
                ),
            ],
        );
        // 子は本番と同じ `refresh_tag_section` で作る（`item_map` に `TagQuery` が載る）。
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .expand_node(roots[0]);
        TreeController::refresh_tag_section(&mut state);

        // 一覧ペイン: `C:\work` を開き、`a.txt` / `b.txt` を選択。
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::ListView;
        let lv = MockListView::new();
        for name in ["a.txt", "b.txt"] {
            lv.model_items.lock().unwrap().push(FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\work\\{name}")),
                FileType::File,
                0,
                None,
                0,
            ));
        }
        *lv.item_count.lock().unwrap() = 2;
        lv.checked_indices.lock().unwrap().extend([0, 1]);
        let checked = lv.checked_indices.clone();
        let tab = state.ui.pane_manager.panes[0].active_tab_mut();
        tab.list_view = Some(Box::new(lv));
        tab.navigator
            .set_current_path_for_test(VirtualPath::Physical(PathBuf::from("C:\\work")));

        TagDropFixture {
            state,
            store,
            red,
            blue,
            checked,
        }
    }

    /// ローカル物理パスの同一性キー（`item_identity_key` の規則＝正規 URL）。
    fn key_of(path: &str) -> String {
        VirtualPath::Physical(PathBuf::from(path)).to_canonical_url()
    }

    /// 一覧の選択をツリーのタグノードへ落とすと、**転送ではなくそのタグの付与**になる（#1770）。
    ///
    /// 修飾キー（コピー / 移動 / ショートカット）はどれで来ても付与で、可否カーソルは Link。
    /// 既に付いている項目へ落としても外れない（トグルではない）。転送が投入されていないことは
    /// `current_op_label` の番兵が残ることで見る（投入経路は置き直して消費する）。
    #[test]
    fn dropping_a_selection_onto_a_tag_node_assigns_the_tag() {
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::{FileOperationController, OpLabel};
        use windows::Win32::Foundation::HWND;

        const SENTINEL: &str = "not-submitted";
        // (ドロップ y, 落とす効果, 期待するタグ, 説明)。行 1 = 赤（y=2）/ 行 2 = 青（y=4）。
        let cases: &[(i32, DropEffectKind, &str, &str)] = &[
            (2, DropEffectKind::Default, "red", "修飾なし"),
            (2, DropEffectKind::Copy, "red", "Ctrl（コピー）でも付与"),
            (2, DropEffectKind::Move, "red", "Shift（移動）でも付与"),
            (
                2,
                DropEffectKind::Link,
                "red",
                "Ctrl+Shift（ショートカット）でも付与",
            ),
            (
                4,
                DropEffectKind::Default,
                "blue",
                "2 つ目のタグノードなら 2 つ目のタグ",
            ),
        ];
        for (y, effect, which, why) in cases {
            let TagDropFixture {
                mut state,
                store,
                red,
                blue,
                ..
            } = tag_drop_state();
            let expected = if *which == "red" { &red } else { &blue };
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            let target = DropDestination::View { view, x: 0, y: *y };

            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, false, false),
                Some(DropEffectKind::Link),
                "可否カーソルはリンク: {why}"
            );
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, true, true),
                Some(DropEffectKind::Link),
                "修飾キーは可否を変えない: {why}"
            );

            state.ui.current_op_label = Some(OpLabel::new(SENTINEL.to_string()));
            for round in 1..=2 {
                FileOperationController::handle_internal_drop(
                    &mut state,
                    HWND::default(),
                    PendingDrop {
                        target,
                        effect: *effect,
                    },
                );
                for name in ["a.txt", "b.txt"] {
                    assert_eq!(
                        store.assigned_ids(&key_of(&format!("C:\\work\\{name}"))),
                        vec![expected.clone()],
                        "{name} への付与（{round} 回目）: {why}"
                    );
                }
            }
            assert_eq!(
                state
                    .ui
                    .current_op_label
                    .as_ref()
                    .map(|l| l.operation.as_str()),
                Some(SENTINEL),
                "転送は投入されない: {why}"
            );
        }
    }

    /// 「タグ」セクションの**見出し**（`tag://`）は宛先にならない（#1770）。どのタグに付けるか
    /// 決まらないので、カーソルは禁止・落としても何も起きない。
    #[test]
    fn the_tag_section_header_is_not_a_drop_target() {
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::FileOperationController;
        use windows::Win32::Foundation::HWND;

        let TagDropFixture {
            mut state, store, ..
        } = tag_drop_state();
        let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
        let target = DropDestination::View { view, x: 0, y: 0 };

        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, target, false, false),
            None,
            "見出しは禁止カーソル"
        );
        FileOperationController::handle_internal_drop(
            &mut state,
            HWND::default(),
            PendingDrop {
                target,
                effect: DropEffectKind::Default,
            },
        );
        assert!(
            store.assigned_keys().is_empty(),
            "見出しへ落としても付与は起きない"
        );
        assert!(
            !FileOperationController::drop_assigns_tag(&mut state, target),
            "右ドラッグの判定でも見出しは付与にならない"
        );
    }

    /// `CF_HDROP` のローカルパス（Explorer から／自インスタンス発の OLE ドラッグ）を
    /// タグノードへ落とすと、パス自身の正規 URL をキーに付与する（#1770）。
    ///
    /// **ローカルファイルのドラッグは `handle_internal_drop` を通らない**（#1899 と同じ）。
    /// 既定構成で最も多い経路はこちらなので、内部 D&D だけ直しても 1 度も通らない。
    /// 引き受けたら `true`（＝ドラッグ元へ `DROPEFFECT_COPY`）で、出所のファイルは消えない。
    #[test]
    fn an_external_drop_onto_a_tag_node_tags_the_local_paths() {
        use crate::presentation::components::specs::{DropDestination, DropEffectKind};
        use crate::presentation::windows::window_state::FileOperationController;

        let paths = vec![
            PathBuf::from("C:\\other\\x.txt"),
            PathBuf::from("C:\\other\\y.txt"),
        ];
        // (ドロップ y, Ctrl, Shift, 引き受けるか, 説明)
        let cases: &[(i32, bool, bool, bool, &str)] = &[
            (2, false, false, true, "修飾なしでタグノードへ"),
            (
                2,
                true,
                true,
                true,
                "Ctrl+Shift でも付与（修飾キーは見ない）",
            ),
            (0, false, false, false, "見出しは引き受けない"),
        ];
        for (y, ctrl, shift, accepted, why) in cases {
            let TagDropFixture {
                mut state,
                store,
                red,
                ..
            } = tag_drop_state();
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            let target = DropDestination::View { view, x: 0, y: *y };

            assert_eq!(
                FileOperationController::external_drop_effect_at(
                    &mut state, target, *ctrl, *shift, &paths
                ),
                accepted.then_some(DropEffectKind::Link),
                "可否カーソル: {why}"
            );

            let handled = with_modal_pump(&mut state, |_s, w| unsafe {
                FileOperationController::handle_external_drop(
                    w,
                    paths.clone(),
                    target,
                    *ctrl,
                    *shift,
                )
            });
            assert_eq!(handled, *accepted, "引き受け: {why}");
            for p in ["C:\\other\\x.txt", "C:\\other\\y.txt"] {
                let expected: Vec<crate::domain::tag::TagId> = if *accepted {
                    vec![red.clone()]
                } else {
                    Vec::new()
                };
                assert_eq!(store.assigned_ids(&key_of(p)), expected, "{p}: {why}");
            }
            assert!(
                state.ui.current_op_label.is_none(),
                "転送は投入されない: {why}"
            );
        }
    }

    /// スプリング遷移（#902）で凍結したソースがあれば、付与もそれを読む（#1770）。
    ///
    /// 遷移後の一覧は作り直されて選択が無いので、生の選択を読むと「カーソルは禁止・落としても
    /// 何も起きない」になる——転送側が凍結を読んでいるのに付与だけ読まなければ、同じドラッグ
    /// で宛先がフォルダーかタグかによって成否が変わる。
    #[test]
    fn a_frozen_drag_source_is_what_gets_tagged() {
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::FileOperationController;
        use windows::Win32::Foundation::HWND;

        // (凍結するか, 期待する可否, 付与されるか, 説明)
        let cases: &[(bool, Option<DropEffectKind>, bool, &str)] = &[
            (
                true,
                Some(DropEffectKind::Link),
                true,
                "凍結後に選択が消えても凍結した項目へ付く",
            ),
            (false, None, false, "凍結が無く選択も無ければ付ける先が無い"),
        ];
        for (freeze, effect, assigned, why) in cases {
            let TagDropFixture {
                mut state,
                store,
                red,
                checked,
                ..
            } = tag_drop_state();
            if *freeze {
                FileOperationController::freeze_drag_source(&mut state);
            }
            checked.lock().unwrap().clear();
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            let target = DropDestination::View { view, x: 0, y: 2 };

            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, false, false),
                *effect,
                "可否カーソル: {why}"
            );
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target,
                    effect: DropEffectKind::Default,
                },
            );
            let expected: Vec<crate::domain::tag::TagId> = if *assigned {
                vec![red.clone()]
            } else {
                Vec::new()
            };
            assert_eq!(
                store.assigned_ids(&key_of("C:\\work\\a.txt")),
                expected,
                "付与: {why}"
            );
        }
    }

    /// ごみ箱の中の項目はタグノードへ落とせない（#1770）。元の場所へ戻る前提のもので、
    /// 今のパスに付けても復元後には残らない（右クリックの「タグ」を出さないのと同じ判定）。
    ///
    /// 明示のガードではなく、`Shell` の一覧からは同一性キーが 1 つも導けないことで落ちる
    /// （`child_location_of` がシェル一覧の配下を `None` にする）。
    #[test]
    fn a_drop_from_the_recycle_bin_onto_a_tag_is_refused() {
        use crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME;
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::FileOperationController;
        use windows::Win32::Foundation::HWND;

        let TagDropFixture {
            mut state, store, ..
        } = tag_drop_state();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Shell(RECYCLE_BIN_PARSING_NAME.to_string()));
        let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
        let target = DropDestination::View { view, x: 0, y: 2 };

        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, target, false, false),
            None,
            "ごみ箱の中からは禁止カーソル"
        );
        FileOperationController::handle_internal_drop(
            &mut state,
            HWND::default(),
            PendingDrop {
                target,
                effect: DropEffectKind::Default,
            },
        );
        assert!(store.assigned_keys().is_empty(), "付与は起きない");
    }

    /// 右ボタンドラッグのドロップ時メニューを出すかの判定（#1770）。タグノードでは真
    /// （メニューを出さずそのまま付与）、実フォルダーのノードと見出しでは偽（従来どおり
    /// コピー / 移動 / ショートカットのメニュー、または禁止）。
    #[test]
    fn a_right_drag_onto_a_tag_node_skips_the_menu() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        // (ドロップ y, 期待, 説明)。可視行は `0:見出し 1:作業中 2:あとで読む 3:C:\work`。
        let cases: &[(i32, bool, &str)] = &[
            (2, true, "タグノード"),
            (4, true, "2 つ目のタグノード"),
            (6, false, "実フォルダーのノード"),
            (0, false, "タグの見出し"),
            (99, false, "ノードの無い余白"),
        ];
        let TagDropFixture { mut state, .. } = tag_drop_state();
        let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
        for (y, expected, why) in cases {
            assert_eq!(
                FileOperationController::drop_assigns_tag(
                    &mut state,
                    DropDestination::View { view, x: 0, y: *y }
                ),
                *expected,
                "{why}"
            );
        }
    }

    /// 付与キーは **FS 境界形へ落とす前の値**から導く（#1770, PR#2068 レビュー P2）。
    ///
    /// 転送の項目列（`TransferSource::path`）は境界パスで、ツリーの Google Drive ノードは
    /// 末尾 ID だけ、横断集約一覧の接続型 FS の行は `/home/alice/a.txt` になってスキームを失う。
    /// そこから `identity_key_of` を引くと `file:///…` という誰も指さないキーへ付き、ドロップは
    /// 受理されるのにバッジにも集約ビューにも現れない。ローカルの通常一覧では境界形と正規形が
    /// 一致するので、そこだけ測っていると検出できない。
    ///
    /// ツリーのフラット ID クラウドと、`tag://{id}` 一覧に並んだ SFTP の行の 2 例で固定する。
    #[test]
    fn drop_keys_come_from_the_location_not_the_boundary_path() {
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};
        use windows::Win32::Foundation::HWND;

        /// 状態の仕立て（ドラッグ元をフィクスチャの既定から差し替える）。
        type Arrange = fn(&mut WindowState);

        let sftp_row = "sftp://host/home/alice/a.txt";
        // (説明, 状態の仕立て, 期待するキー)
        let cases: &[(&str, Arrange, String)] = &[
            (
                "ツリーの Google Drive ノードは末尾 ID の正規形（祖先と表示名は含まない）",
                |state| {
                    // 実フォルダー `C:\work`（可視行 3）の下に GD のノードをぶら下げて選ぶ。
                    let tv = state.ui.tree_view_state.view.as_ref().unwrap();
                    let roots = tv.root_nodes();
                    tv.expand_node(roots[1]);
                    let gd = tv.set_children(roots[1], vec![dir_item("報告書")])[0];
                    state.ui.tree_view_state.item_map.insert(
                        gd,
                        gd_path(&[("root", "Google Drive"), ("abc123", "報告書")]),
                    );
                    tv.select_node(gd);
                    state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
                },
                VirtualPath::from_string("gdrive://abc123").to_canonical_url(),
            ),
            (
                "タグ集約一覧に並んだ SFTP の行は行の正規 URL そのもの",
                |state| {
                    let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                    tab.navigator
                        .set_current_path_for_test(VirtualPath::from_string("tag://t1"));
                    // フィクスチャの一覧（`a.txt` / `b.txt`）を SFTP の 1 行へ差し替える。
                    let lv = crate::tests::mocks::MockListView::new();
                    lv.model_items.lock().unwrap().push(FileItem::new(
                        "a.txt".to_string(),
                        PathBuf::from("sftp://host/home/alice/a.txt"),
                        FileType::File,
                        0,
                        None,
                        0,
                    ));
                    *lv.item_count.lock().unwrap() = 1;
                    lv.checked_indices.lock().unwrap().push(0);
                    tab.list_view = Some(Box::new(lv));
                },
                VirtualPath::from_string(sftp_row).to_canonical_url(),
            ),
        ];

        for (why, arrange, expected_key) in cases {
            let TagDropFixture {
                mut state,
                store,
                red,
                ..
            } = tag_drop_state();
            arrange(&mut state);
            assert!(
                !expected_key.starts_with("file://"),
                "期待キーの前提: {expected_key}"
            );
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            let target = DropDestination::View { view, x: 0, y: 2 };

            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, false, false),
                Some(DropEffectKind::Link),
                "可否カーソル: {why}"
            );
            FileOperationController::handle_internal_drop(
                &mut state,
                HWND::default(),
                PendingDrop {
                    target,
                    effect: DropEffectKind::Default,
                },
            );
            assert_eq!(
                store.assigned_keys(),
                vec![expected_key.clone()],
                "付いたキー（境界形由来の `file:///…` へ流れていない）: {why}"
            );
            assert_eq!(
                store.assigned_ids(expected_key),
                vec![red.clone()],
                "付いたタグ: {why}"
            );
        }
    }

    /// 凍結ソース（#902）はキーそのものを持つ（#1770）。遷移後に境界形の `sources` から
    /// 導き直すと、上と同じ理由でフラット ID のクラウドで別のキーになる。
    #[test]
    fn a_frozen_drag_source_keeps_the_identity_keys_themselves() {
        use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};

        let TagDropFixture { mut state, .. } = tag_drop_state();
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            let roots = tv.root_nodes();
            tv.expand_node(roots[1]);
            let gd = tv.set_children(roots[1], vec![dir_item("報告書")])[0];
            state.ui.tree_view_state.item_map.insert(
                gd,
                gd_path(&[("root", "Google Drive"), ("abc123", "報告書")]),
            );
            tv.select_node(gd);
        }
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        FileOperationController::freeze_drag_source(&mut state);
        assert_eq!(
            state
                .ui
                .frozen_drag_source
                .as_ref()
                .map(|f| f.tag_keys.clone()),
            Some(vec![
                VirtualPath::from_string("gdrive://abc123").to_canonical_url()
            ]),
            "凍結時点で正規形のキーを確定して持つ"
        );
    }

    /// 外部ドロップの確認（#1484）を断ったら、**ドロップを引き受けなかった**と返す。
    ///
    /// 戻り値は `IDropTarget::Drop` がドラッグ元へ返す `DROPEFFECT` になる（真＝`COPY`＝受理
    /// 成功 / 偽＝`NONE`）。ジョブが 1 件も投入されていないのに受理成功を返すと、ドラッグ元の
    /// アプリには「コピーが成立した」と伝わる（PR#1914 のレビュー指摘）。
    ///
    /// **この経路だけは確認を投函しない**（#1957。理由は `handle_external_drop` の doc）。
    /// 投函して戻ると逆に「受理しなかった」と伝えた操作を後から実行することになり、ドラッグ元が
    /// 拒否を見て一時データを片付けたり、利用者が引き直したりすると出所の消失や二重投入に
    /// なる（PR#1963 のレビュー指摘）。ここが測るのは**戻り値が答えに追随すること**。
    ///
    /// **承諾側も測る**——常に偽を返す退行なら、断った側だけ見ていても緑のまま通る。投入の
    /// 有無も併せて見るのは、戻り値だけでは「そもそも確認が出ていない」と区別が付かないため。
    #[test]
    fn a_refused_external_drop_confirmation_is_not_accepted() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        for (answer, submitted, why) in [
            (false, false, "断ったら転送は投入されない"),
            (true, true, "承諾したら従来どおり投入する"),
        ] {
            let (mut state, _mgr, _section, _pins, _real) = pinned_reorder_tree();
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));
            // コピー / 移動の両方を確認対象にする——外部ドロップの向きは
            // `default_is_move` が同一 FS かどうかで決めるので、片方だけだと
            // 「そもそも確認が出ていない」を「承諾した」と読みかねない。
            let config = crate::tests::temp_files::TempConfig::new();
            std::fs::write(
                config.path(),
                "[confirmations]\nbefore_copy = true\nbefore_move = true\n",
            )
            .expect("設定ファイルを書けるべき");
            state.services.config_repository = Some(config.shared());
            let dialogs = Arc::new(MockDialogService::new());
            dialogs.push_confirm_result(answer);
            state.services.dialog_service = dialogs.clone();

            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            let handled = crate::tests::modal_pump::with_modal_pump(&mut state, |_s, w| unsafe {
                FileOperationController::handle_external_drop(
                    w,
                    vec![PathBuf::from(r"C:\outside\file.txt")],
                    DropDestination::View { view, x: 0, y: 5 },
                    false,
                    false,
                )
            });

            assert_eq!(
                dialogs.confirm_calls.lock().unwrap().len(),
                1,
                "確認ダイアログが出ていない（設定が届いていない）: {why}"
            );
            // **戻り値は答えに追随する**（#1957）。この経路だけ確認を投函せず同期で待つのは、
            // 戻り値がそのままドラッグ元へ返す `DROPEFFECT` になるため。
            assert_eq!(handled, submitted, "ドロップの引き受け: {why}");
            assert_eq!(
                !state.ui.pending_transfer_report.is_empty(),
                submitted,
                "投入の有無: {why}"
            );
        }
    }

    /// 並べ替えの対象は**ピン留めセクション直下の行**だけ（#1899）。
    ///
    /// セクション見出しそのもの・実階層のフォルダーの行は従来どおり転送の宛先。判定を
    /// vpath でなく構造（`is_pinned_section_node`）で行うので、同じフォルダーが実階層にも
    /// 現れていても取り違えない。挿入線（描画）と挿入位置（投入）は同じ述語を通るので、
    /// 「線は出るのに何も起きない」も起きない。
    #[test]
    fn insertion_line_appears_only_over_pinned_section_rows() {
        use crate::presentation::windows::window_state::FileOperationController;

        let (mut state, _mgr, _section, pins, _real) = pinned_reorder_tree();
        let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .select_node(pins[0]);
        FileOperationController::arm_pinned_drag(&mut state, view);

        // 挿入線の期待値＝`(挿入線を描く表示 index, 行の下辺か)`。
        type Insertion = Option<(usize, bool)>;
        // (y, 期待する挿入線, 説明)。可視行は `0:見出し 1:c 2:a 3:b 4:C:\pin 5:C:\pin\a`。
        let cases: &[(i32, Insertion, &str)] = &[
            (4, Some((2, false)), "ピン行の上半分"),
            (5, Some((2, true)), "ピン行の下半分"),
            (1, None, "セクション見出しはピンではない"),
            (8, None, "実階層のルートは対象外"),
            (
                10,
                None,
                "実階層に現れた同じフォルダーも対象外（URL が一致しても構造で弾く）",
            ),
            (99, None, "行の無い余白"),
        ];

        for (y, expected, why) in cases {
            assert_eq!(
                FileOperationController::pinned_insertion_row(&state, view, 0, *y),
                *expected,
                "{why}"
            );
        }
    }

    // ---- 可視ビューポートのロール解決投入 (#1104) ---------------------------

    /// [`install_view`] のビューポート付き版（#1104）。先頭 `rows` 行だけが見えるツリービューを
    /// 据え、ルートハンドルと窓の観測ハンドルを返す（`Box` へ入れた後も窓の移動を覗ける）。
    fn install_view_with_viewport(
        state: &mut WindowState,
        roots: Vec<(VirtualPath, FileItem)>,
        rows: usize,
    ) -> (Vec<NodeHandle>, ViewportHandle) {
        let items: Vec<FileItem> = roots.iter().map(|(_, it)| it.clone()).collect();
        let view = Box::new(MockTreeView::new(items));
        view.set_viewport(0, rows);
        let viewport = view.viewport.clone();
        let handles = view.root_nodes();
        for ((vpath, _), &h) in roots.iter().zip(&handles) {
            state.ui.tree_view_state.item_map.insert(h, vpath.clone());
        }
        state.ui.tree_view_state.view = Some(view);
        (handles, viewport)
    }

    /// `C:\p` 配下に `count` 件の子を持ち、先頭 `rows` 行だけが見えるツリーを用意する。
    /// 返り値: `(state, ルート, 子ハンドル列, ビューポート観測ハンドル)`。
    fn tree_with_viewport(
        count: usize,
        rows: usize,
    ) -> (WindowState, NodeHandle, Vec<NodeHandle>, ViewportHandle) {
        let (mut state, _fs) = create_test_state();
        let (roots, viewport) = install_view_with_viewport(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
            rows,
        );
        enable_role_resolve_jobs(&mut state);
        let children: Vec<FileItem> = (0..count)
            .map(|i| dir_item(&format!("C:\\p\\d{i}")))
            .collect();
        let kids = expand_and_load(&mut state, roots[0], children);
        (state, roots[0], kids, viewport)
    }

    /// 投入対象は「可視ツリー上の全ノード」ではなく**ビューポートに入っている行**に限る。
    /// 窓の外まで投入すると大きなツリーで無駄な解決が走る（#477 の可視範囲ベースの前提）。
    #[test]
    fn role_resolves_are_limited_to_viewport_window() {
        let (mut state, parent, kids, _viewport) = tree_with_viewport(8, 3);

        TreeController::submit_role_resolves_for_visible_tree_nodes(&mut state);

        let submitted: std::collections::HashSet<NodeHandle> = state
            .ui
            .tree_view_state
            .in_flight_role_jobs
            .keys()
            .copied()
            .collect();
        assert_eq!(
            submitted,
            std::collections::HashSet::from([parent, kids[0], kids[1]]),
            "見えている 3 行（親＋先頭 2 子）だけが対象。窓の外の子は投入しない"
        );
    }

    /// #1104: 折りたたみで下の行がビューポートへ繰り上がったときも投入される。ロード済みノードの
    /// 再展開・折りたたみでは `ILVN_EXPAND_NEEDED` も遅延 populate も走らないため、展開状態変化の
    /// 通知（`on_tree_expansion_changed`）が唯一の投入機会になる。
    #[test]
    fn expansion_changed_submits_role_resolves_for_rows_pulled_up() {
        let (mut state, _fs) = create_test_state();
        // ルートは 2 つ。窓は先頭 3 行だけ。
        let (roots, _viewport) = install_view_with_viewport(
            &mut state,
            vec![
                (VirtualPath::from_string("C:\\p"), dir_item("C:\\p")),
                (VirtualPath::from_string("C:\\q"), dir_item("C:\\q")),
            ],
            3,
        );
        enable_role_resolve_jobs(&mut state);
        let children: Vec<FileItem> = (0..8).map(|i| dir_item(&format!("C:\\p\\d{i}"))).collect();
        expand_and_load(&mut state, roots[0], children);
        // C:\p の子 8 件に押し出され、C:\q は表示 index 9（窓 [0,3) の外）。
        TreeController::submit_role_resolves_for_visible_tree_nodes(&mut state);
        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .contains_key(&roots[1]),
            "前提: 押し出された C:\\q は窓の外で未投入"
        );

        // C:\p を折りたたむ → C:\q が表示 index 1 へ繰り上がって窓に入る。
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .collapse_node(roots[0]);
        TreeController::on_tree_expansion_changed(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .contains_key(&roots[1]),
            "折りたたみで繰り上がった行にもロール解決が投入される（#1104）"
        );
    }

    /// #1104: 祖先の展開と `select_node` のスクロールで初めてビューポートへ入った行にも
    /// ロール解決が投入される。`select_node` は親へ `ILVN_VIEWPORT_CHANGED` を送らないため、
    /// ツリー追従の最後に投入しないと、ユーザーが手でスクロールするまで仮アイコンが残る。
    #[test]
    fn sync_tree_submits_role_resolves_for_rows_revealed_by_scroll() {
        let (mut state, _parent, kids, viewport) = tree_with_viewport(8, 3);
        let target = *kids.last().unwrap();
        // 追従先を末尾の子にする（表示 index 8 = 窓 [0,3) の外）。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_string("C:\\p\\d7"));

        TreeController::sync_tree_with_current_path(&mut state, HWND(std::ptr::null_mut()));

        assert_eq!(
            *viewport.lock().unwrap(),
            Some((6, 9)),
            "末尾の子が見えるまで窓が動く（実ビューの offset_to_reveal 相当）"
        );
        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .contains_key(&target),
            "スクロールで初めて可視になった行にもロール解決が投入される（#1104）"
        );
    }

    // ─── 監視を持たない FS でのツリー追従（#1306） ──────────────────────────
    //
    // ローカルはディレクトリ監視（#537 / #549）が作成・削除・改名を差分でツリーへ入れる。
    // クラウド・接続型 FS には監視が無く、追従の経路は 2 本しかない:
    //
    // 1. 遷移したとき、祖先チェーンの補完がロード済みの親を取り直す
    // 2. ファイル操作の完了後にカレントフォルダーを取り直す
    //
    // どちらも「ロード済みなら取りに行かない」ガード（▶ の二重ロード防止）と正面から
    // ぶつかるため、両方の向き——取り直すべきときに取り直す／取り直さなくてよいときは
    // 往復を増やさない——を固定する。

    // Google Drive の `gdrive://{id}` 形式のノード（フラット ID 系）は
    // `pane_test_support::gd_path` で組む（#1310 で共有化）。

    fn gd_child_item(id: &str, name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("gdrive://{id}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// Dropbox の URL チェーン系ノード（フラット ID ではない側の対照）。
    const DROPBOX_HOME: &str = "https://www.dropbox.com/home";

    fn dropbox_item(url: &str, name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(url),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// 「クラウドドライブ」見出しの下にサービスルートを 1 つ置いたツリーを作る。
    /// 返り値はサービスルートのノードハンドル。
    fn install_cloud_tree(state: &mut WindowState, service_root: FileItem) -> NodeHandle {
        let roots = install_view(
            state,
            vec![(
                VirtualPath::from_string("cloud://"),
                FileItem::new(
                    "クラウドドライブ".to_string(),
                    PathBuf::from("cloud://"),
                    FileType::Directory,
                    0,
                    None,
                    0,
                ),
            )],
        );
        expand_and_load(state, roots[0], vec![service_root])[0]
    }

    /// `current` へ遷移した体でツリーを同期し、`node` に投入された展開ジョブへ `children` を
    /// 返す。投入されていなければ panic する（前提が崩れたまま緑にしない）。
    fn sync_and_complete(
        state: &mut WindowState,
        current: &VirtualPath,
        node: NodeHandle,
        children: Vec<FileItem>,
    ) {
        let hwnd = HWND(std::ptr::null_mut());
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(current.clone());
        TreeController::sync_tree_with_current_path(state, hwnd);
        let job = *state
            .ui
            .tree_view_state
            .in_flight_expansions
            .get(&node)
            .unwrap_or_else(|| panic!("ノード {node} へ展開ジョブが投入されているはず"));
        TreeController::handle_tree_expansion_complete(
            state,
            hwnd,
            node as isize,
            job,
            Ok(children),
        );
    }

    /// Google Drive を「ルート → Folder1 → Folder1/Folder2」まで辿った状態を用意する。
    /// この時点で Folder1 のノードは**ロード済み**（子は Folder2 だけ）。
    fn gdrive_tree_with_loaded_folder1() -> (WindowState, NodeHandle) {
        let mut state = {
            let (state, _fs) = create_test_state();
            state
        };
        enable_role_resolve_jobs(&mut state);
        let gd_fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_google_drive(Some(gd_fs));
        let gd_root = install_cloud_tree(&mut state, gd_child_item("root", "Google Drive"));

        let f1 = gd_path(&[("root", "Google Drive"), ("id1", "Folder1")]);
        sync_and_complete(
            &mut state,
            &f1,
            gd_root,
            vec![gd_child_item("id1", "Folder1")],
        );
        let f1_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f1).expect("Folder1 が現れる");

        let f2 = gd_path(&[
            ("root", "Google Drive"),
            ("id1", "Folder1"),
            ("id2", "Folder2"),
        ]);
        sync_and_complete(
            &mut state,
            &f2,
            f1_node,
            vec![gd_child_item("id2", "Folder2")],
        );
        assert!(
            TreeController::find_tree_item_by_virtual_path(&state, &f2).is_some(),
            "前提: 既に在るフォルダーへの遷移はツリーへ反映される"
        );
        assert!(
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .is_node_loaded(f1_node),
            "前提: Folder1 はロード済みになっている"
        );
        (state, f1_node)
    }

    /// ロード済みの親の下に**あとから作られた**フォルダーへ遷移したら、親を取り直して
    /// そのノードを出す（#1306 の実機再現: `Folder1` で `Folder3` を作って開く）。
    #[test]
    fn navigating_to_a_folder_created_after_its_parent_was_loaded_reloads_the_parent() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();

        let f3 = gd_path(&[
            ("root", "Google Drive"),
            ("id1", "Folder1"),
            ("id3", "Folder3"),
        ]);
        sync_and_complete(
            &mut state,
            &f3,
            f1_node,
            vec![
                gd_child_item("id2", "Folder2"),
                gd_child_item("id3", "Folder3"),
            ],
        );

        assert!(
            TreeController::find_tree_item_by_virtual_path(&state, &f3).is_some(),
            "新しく作られた Folder3 もツリーへ現れるべき（#1306）"
        );
    }

    /// 同じ形は URL チェーン系（Dropbox）でも起きる。原因は FS のパス表現ではなく
    /// 「監視が無い」ことなので、フラット ID 系（GD/Box）に閉じた話にしない。
    #[test]
    fn the_same_reload_applies_to_url_chain_clouds() {
        let (mut state, _fs) = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let db_fs: Arc<dyn crate::domain::FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.services.cloud_fs.set_dropbox(Some(db_fs));
        let db_root = install_cloud_tree(&mut state, dropbox_item(DROPBOX_HOME, "Dropbox"));

        let f1 = VirtualPath::from_string(&format!("{DROPBOX_HOME}/Folder1"));
        sync_and_complete(
            &mut state,
            &f1,
            db_root,
            vec![dropbox_item(&format!("{DROPBOX_HOME}/Folder1"), "Folder1")],
        );
        let f1_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f1).expect("Folder1 が現れる");

        let f2 = VirtualPath::from_string(&format!("{DROPBOX_HOME}/Folder1/Folder2"));
        sync_and_complete(
            &mut state,
            &f2,
            f1_node,
            vec![dropbox_item(
                &format!("{DROPBOX_HOME}/Folder1/Folder2"),
                "Folder2",
            )],
        );

        let f3 = VirtualPath::from_string(&format!("{DROPBOX_HOME}/Folder1/Folder3"));
        sync_and_complete(
            &mut state,
            &f3,
            f1_node,
            vec![
                dropbox_item(&format!("{DROPBOX_HOME}/Folder1/Folder2"), "Folder2"),
                dropbox_item(&format!("{DROPBOX_HOME}/Folder1/Folder3"), "Folder3"),
            ],
        );
        assert!(
            TreeController::find_tree_item_by_virtual_path(&state, &f3).is_some(),
            "Dropbox でも新しいフォルダーがツリーへ現れるべき（#1306）"
        );
    }

    /// 取り直しても現れない子（非表示設定の隠しフォルダー等）で、再取得 → 再同期 →
    /// 再取得の往復が終わらなくならないこと。同じ遷移先では 1 ノード 1 回に抑える。
    #[test]
    fn a_loaded_ancestor_is_reloaded_at_most_once_per_navigation_target() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());

        // 取り直しても現れない子へ遷移する。
        let ghost = gd_path(&[
            ("root", "Google Drive"),
            ("id1", "Folder1"),
            ("id9", "Ghost"),
        ]);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(ghost.clone());
        TreeController::sync_tree_with_current_path(&mut state, hwnd);
        let job = *state
            .ui
            .tree_view_state
            .in_flight_expansions
            .get(&f1_node)
            .expect("1 回目は取り直す");
        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            job,
            Ok(vec![gd_child_item("id2", "Folder2")]),
        );

        // 完了で再同期が走った後、2 回目の取り直しは投入されない。
        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "同じ遷移先に対する再取得は 1 回だけ（無限ループ止め・#1306）"
        );

        // 別の場所へ移れば記録は失効し、また取り直せる。
        let f3 = gd_path(&[
            ("root", "Google Drive"),
            ("id1", "Folder1"),
            ("id3", "Folder3"),
        ]);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(f3);
        TreeController::sync_tree_with_current_path(&mut state, hwnd);
        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "遷移先が変われば再取得の記録は失効すべき"
        );
    }

    /// 常時非表示パターンの変更（#1457）で取り直すのは**各ペインの現在フォルダーのノードだけ**。
    ///
    /// 「可視かつ展開中のノード全部」を取り直すと、`C:\` のような祖先の `set_children` が
    /// 配下の展開を丸ごと置き換えてツリーが最上位まで畳まれる（実機で観測）。現在フォルダーが
    /// ロード済みの祖先の下にあっても、その祖先へは投入しないことを固定する。
    #[test]
    fn a_global_hide_change_reloads_only_the_current_folder_node() {
        let (mut state, _fs, parent, kids) =
            parent_with_children(vec![dir_item(r"C:\p\a"), dir_item(r"C:\p\b")]);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let hwnd = HWND(std::ptr::null_mut());

        // 現在フォルダー `C:\p\a` は未ロード（子を読んでいない）。展開中の祖先 `C:\p` は
        // 取り直さない＝何も投入しない。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_string(r"C:\p\a"));
        TreeController::reload_current_folder_nodes(&mut state, hwnd);
        assert!(
            state.ui.tree_view_state.in_flight_expansions.is_empty(),
            "祖先を取り直すとツリーが畳まれる。未ロードの現在フォルダーには投入しない"
        );
        assert_eq!(
            child_names(&state, parent),
            vec!["a", "b"],
            "ツリーは触られない"
        );

        // 現在フォルダーがロード済みの `C:\p` なら、そのノードだけ取り直す。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_string(r"C:\p"));
        TreeController::reload_current_folder_nodes(&mut state, hwnd);
        let in_flight: Vec<NodeHandle> = state
            .ui
            .tree_view_state
            .in_flight_expansions
            .keys()
            .copied()
            .collect();
        assert_eq!(
            in_flight,
            vec![parent],
            "現在フォルダーのノードだけ取り直す"
        );
        assert!(!in_flight.iter().any(|n| kids.contains(n)));
    }

    /// ファイル操作の完了で、監視の無い FS のカレントフォルダーは取り直される（#1306）。
    /// 削除の追従（子が消える）まで見る——遷移では拾えない向き。
    #[test]
    fn a_file_operation_reloads_the_current_folder_on_an_unwatched_filesystem() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f1 = gd_path(&[("root", "Google Drive"), ("id1", "Folder1")]);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(f1);
        assert_eq!(
            child_names(&state, f1_node),
            vec!["Folder2"],
            "前提: 操作前は Folder2 だけが居る"
        );

        TreeController::reload_unwatched_current_folders(&mut state, hwnd, None);
        let job = *state
            .ui
            .tree_view_state
            .in_flight_expansions
            .get(&f1_node)
            .expect("操作完了でカレントフォルダーが取り直されるべき（#1306）");
        // Folder2 を消して Folder3 を作った、という結果を返す。
        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            job,
            Ok(vec![gd_child_item("id3", "Folder3")]),
        );

        assert_eq!(
            child_names(&state, f1_node),
            vec!["Folder3"],
            "削除された Folder2 は消え、作られた Folder3 が入るべき"
        );
    }

    // ─── ツリー由来の操作の後始末（#1306 レビュー指摘） ─────────────────────
    //
    // 「操作元がツリーだったか」は**投入時にしか分からない**（完了時のフォーカスは既に
    // 動いているかもしれない）。「選択ノード自身を差し替える操作か」は**完了時にしか
    // 分からない**（種別は完了通知が運ぶ）。材料を取る時点を分けているので、両方の向きを
    // 固定する。

    /// ツリーの選択ノードを対象にした操作を、実際の投入ファネル
    /// （`with_job_manager_history`）を通して投入する。`Folder2` を選んだ状態にし、
    /// カレントもそこへ合わせる（ツリーの選択はナビゲートを起こすため）。
    fn submit_from_tree_selection(
        state: &mut WindowState,
        selected: NodeHandle,
        selected_path: &VirtualPath,
    ) -> crate::application::job_manager::JobId {
        submit_from_tree_selection_as(state, selected, selected_path, 4242)
    }

    fn submit_from_tree_selection_as(
        state: &mut WindowState,
        selected: NodeHandle,
        selected_path: &VirtualPath,
        raw_job: u64,
    ) -> crate::application::job_manager::JobId {
        let job = crate::application::job_manager::JobId::from_raw(raw_job);
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .select_node(selected);
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::TreeView;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(selected_path.clone());
        crate::presentation::windows::window_state::FileOperationController::with_job_manager_history(
            state,
            None,
            |_jm| Some(job),
        );
        job
    }

    /// ▶ の遅延ロードと同じ経路でノードをロード済みにする。`sync_tree_with_current_path` は
    /// カレントノード自身を populate しない規約（#659）なので、そちらでは載せられない。
    fn load_node(
        state: &mut WindowState,
        node: NodeHandle,
        path: &VirtualPath,
        children: Vec<FileItem>,
    ) {
        let hwnd = HWND(std::ptr::null_mut());
        TreeController::populate_tree_children(state, hwnd, node, &path.to_path_buf());
        let job = *state
            .ui
            .tree_view_state
            .in_flight_expansions
            .get(&node)
            .expect("▶ の遅延ロードが投入される");
        TreeController::handle_tree_expansion_complete(
            state,
            hwnd,
            node as isize,
            job,
            Ok(children),
        );
    }

    fn folder1_path() -> VirtualPath {
        gd_path(&[("root", "Google Drive"), ("id1", "Folder1")])
    }

    fn folder2_path() -> VirtualPath {
        gd_path(&[
            ("root", "Google Drive"),
            ("id1", "Folder1"),
            ("id2", "Folder2"),
        ])
    }

    /// ツリーのノードを選んで削除すると、そのノードは**カレントフォルダー自身**になる
    /// （選択がナビゲートを起こすため）。カレントの取り直しは消えたフォルダーの列挙に
    /// なって失敗するだけなので、投入時に控えた**親**を取り直してノードを消す（#1306 実機）。
    #[test]
    fn a_delete_from_the_tree_reloads_the_parent_of_the_selected_node() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        submit_from_tree_selection(&mut state, f2_node, &f2);

        TreeController::reload_unwatched_current_folders(
            &mut state,
            hwnd,
            Some((
                folder1_path(),
                crate::application::job_manager::file_op::DELETE_ITEMS,
            )),
        );

        let reload = *state
            .ui
            .tree_view_state
            .in_flight_expansions
            .get(&f1_node)
            .expect("選択ノードの親（Folder1）を取り直すべき（#1306）");
        // Folder2 が消えた結果を返す。
        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            reload,
            Ok(vec![]),
        );
        assert!(
            TreeController::find_tree_item_by_virtual_path(&state, &f2).is_none(),
            "削除された Folder2 のノードはツリーから消えるべき"
        );
    }

    /// ロック中（#1898）にツリーで選んだノードを削除すると、親の取り直し（非同期の子再取得）で
    /// ノードが消える。ロックの対象が無くなったのでロックを外す。
    ///
    /// **落ちる条件**: 非同期の子再取得の完了側が選択の消失を見ない（選択の無いツリーで
    /// 「ツリー ロック中」だけが残り、ペインを移動してもツリーが追随しない）。
    #[test]
    fn a_locked_selection_deleted_through_a_cloud_reload_releases_the_lock() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .select_node(f2_node);
        TreeController::set_locked(&mut state, hwnd, true);
        submit_from_tree_selection(&mut state, f2_node, &f2);
        TreeController::reload_unwatched_current_folders(
            &mut state,
            hwnd,
            Some((
                folder1_path(),
                crate::application::job_manager::file_op::DELETE_ITEMS,
            )),
        );
        let reload = *state
            .ui
            .tree_view_state
            .in_flight_expansions
            .get(&f1_node)
            .expect("親（Folder1）を取り直す");

        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            reload,
            Ok(vec![]),
        );

        assert!(
            !TreeController::is_locked(&state),
            "ロックした Folder2 が消えたらロックを外すべき"
        );
    }

    /// 対照: 親を取り直しても選択ノードが残っていれば（ハンドルは振り直される）、ロックを
    /// 保ったまま新しいノードを選び直す。
    #[test]
    fn a_locked_selection_surviving_a_cloud_reload_stays_locked_and_selected() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .select_node(f2_node);
        TreeController::set_locked(&mut state, hwnd, true);
        submit_from_tree_selection(&mut state, f2_node, &f2);
        TreeController::reload_unwatched_current_folders(
            &mut state,
            hwnd,
            Some((
                folder1_path(),
                crate::application::job_manager::file_op::DELETE_ITEMS,
            )),
        );
        let reload = *state
            .ui
            .tree_view_state
            .in_flight_expansions
            .get(&f1_node)
            .expect("親（Folder1）を取り直す");

        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            reload,
            Ok(vec![gd_child_item("id2", "Folder2")]),
        );

        assert!(
            TreeController::is_locked(&state),
            "対象が残るならロックも残る"
        );
        let new_f2 =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が残る");
        assert_eq!(
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node()),
            Some(new_f2),
            "差し替え後の Folder2 を選び直すべき"
        );
    }

    /// 投入**後**にフォーカスが一覧へ移っても親を取り直す。ファイル操作は非同期なので、
    /// 完了時のフォーカスで操作元を決めると、この間にフォーカスが動いただけで
    /// 削除済みノードが残る（レビュー指摘）。
    #[test]
    fn moving_focus_after_submitting_still_reloads_the_parent() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        submit_from_tree_selection(&mut state, f2_node, &f2);
        // 投入後にユーザーが一覧へフォーカスを移した。
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::ListView;

        TreeController::reload_unwatched_current_folders(
            &mut state,
            hwnd,
            Some((
                folder1_path(),
                crate::application::job_manager::file_op::DELETE_ITEMS,
            )),
        );

        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "操作元は投入時に確定しているので、その後のフォーカス移動で取りこぼさない"
        );
    }

    /// 一覧にフォーカスがある状態で投入した操作では親を取り直さない。取り直すと
    /// カレントフォルダーのノードが作り直され、展開済みのサブツリーが毎回畳まれる。
    #[test]
    fn an_operation_submitted_from_the_list_does_not_reload_the_parent() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .select_node(f2_node);
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::ListView;
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(f2);
        let job = crate::application::job_manager::JobId::from_raw(4242);
        crate::presentation::windows::window_state::FileOperationController::with_job_manager_history(
            &mut state,
            None,
            |_jm| Some(job),
        );
        assert!(
            state.ui.tree_view_state.pending_parent_reloads.is_empty(),
            "一覧側の投入ではツリー由来の控えを残さない"
        );

        crate::presentation::windows::window_state::FileOperationController::handle_file_op_complete(
            &mut state,
            hwnd,
            crate::presentation::windows::file_operation_notifier::CompletePayload {
                subjects: None,
                job_id: job,
                op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "一覧側の操作で親まで取り直さない（サブツリーが畳まれる）"
        );
    }

    /// 選択ノード**自身**を差し替えない操作（ツリーで選んだフォルダーの中に新規作成）では
    /// 親を取り直さない。取り直すと、親の `set_children` がカレントのノードを作り直し、
    /// カレント側の取り直しの完了が古いハンドル宛として捨てられる（レビュー指摘の競合）。
    #[test]
    fn creating_inside_the_selected_node_reloads_only_that_node() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        // Folder2 をロード済みにしておく（カレント側の取り直し対象になる条件）。
        load_node(&mut state, f2_node, &f2, vec![]);
        submit_from_tree_selection(&mut state, f2_node, &f2);

        TreeController::reload_unwatched_current_folders(
            &mut state,
            hwnd,
            Some((
                folder1_path(),
                crate::application::job_manager::file_op::CREATE_DIR,
            )),
        );

        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "作成では親の子集合は変わらない——取り直すとカレント側と競合する"
        );
        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f2_node),
            "作成先（＝カレント＝選択ノード）自身は取り直す"
        );
    }

    /// 親を取り直すときは、その子であるカレントを二重に取り直さない。両方投入すると、
    /// 親の `set_children` がカレントのノードを作り直したあとにカレント側の完了が届き、
    /// 古いハンドル宛として捨てられる（レビュー指摘の競合）。
    #[test]
    fn reloading_the_parent_does_not_also_reload_the_current_child() {
        let (mut state, _f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        load_node(&mut state, f2_node, &f2, vec![]);
        submit_from_tree_selection(&mut state, f2_node, &f2);

        TreeController::reload_unwatched_current_folders(
            &mut state,
            hwnd,
            Some((
                folder1_path(),
                crate::application::job_manager::file_op::DELETE_ITEMS,
            )),
        );

        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f2_node),
            "親の取り直しに含まれるカレントへは投入しない（完了が捨てられる競合になる）"
        );
    }

    /// **削除の実投入経路**（`submit_delete`）がツリー由来の控えを残すこと。
    ///
    /// `submit_delete` / `submit_transfer` / `submit_batch_rename` は投入後の後始末を自前で
    /// 書いており、共有ファネルを通っていなかった。そのため控えが取られず、実機で
    /// 「ツリーから削除したノードが残る」が再発した。ファネルを 1 本にした上で、**実際の
    /// 投入関数を通して**控えが残ることを固定する（ファネルの単体テストでは素通りする）。
    #[test]
    fn the_real_delete_submission_records_the_tree_source() {
        let (mut state, _f1_node) = gdrive_tree_with_loaded_folder1();
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .select_node(f2_node);
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::TreeView;

        let fs = state.services.file_system.clone();
        crate::presentation::windows::window_state::FileOperationController::submit_delete(
            &mut state,
            crate::domain::file_system::TransferSource::all_from(
                vec![f2.to_path_buf()],
                vec!["Folder2".to_string()],
                &fs,
            ),
            Default::default(),
            HWND(std::ptr::null_mut()),
            false,
            true,
        );

        let parent = state
            .ui
            .tree_view_state
            .pending_parent_reloads
            .values()
            .next()
            .cloned()
            .expect("削除の投入でツリー由来の控えが残るべき（#1306 レビュー後の再発）");
        assert_eq!(
            parent.to_canonical_url(),
            folder1_path().to_canonical_url(),
            "控えるのは選択ノードの親（Folder1）"
        );
    }

    /// 操作は同時に走る。**先のツリー操作が完了する前に別のジョブを投入しても控えを失わない**
    /// （レビュー再確認の指摘: 単一スロットだと上書きされる）。
    #[test]
    fn a_later_submission_does_not_overwrite_an_earlier_tree_sources_record() {
        use crate::presentation::windows::file_operation_notifier::CompletePayload;
        use crate::presentation::windows::window_state::FileOperationController;

        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        let job_a = submit_from_tree_selection_as(&mut state, f2_node, &f2, 4242);

        // まだ完了していないうちに、一覧由来の操作をキューへ足す。
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::ListView;
        let job_b = crate::application::job_manager::JobId::from_raw(777);
        FileOperationController::with_job_manager_history(&mut state, None, |_jm| Some(job_b));

        // 先に投入したツリー操作が完了する。
        FileOperationController::handle_file_op_complete(
            &mut state,
            hwnd,
            CompletePayload {
                subjects: None,
                job_id: job_a,
                op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "後続の投入で先のツリー操作の控えを失ってはいけない（#1306 レビュー再確認）"
        );
    }

    /// 完了は**自分の控えだけ**を消費し、消費したら残さない（溜め込まない）。
    #[test]
    fn each_completion_consumes_only_its_own_record() {
        use crate::presentation::windows::file_operation_notifier::CompletePayload;
        use crate::presentation::windows::window_state::FileOperationController;

        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 が在る");
        let job_a = submit_from_tree_selection_as(&mut state, f2_node, &f2, 4242);
        let unrelated = crate::application::job_manager::JobId::from_raw(9999);

        FileOperationController::handle_file_op_complete(
            &mut state,
            hwnd,
            CompletePayload {
                subjects: None,
                job_id: unrelated,
                op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );
        assert!(
            state
                .ui
                .tree_view_state
                .pending_parent_reloads
                .contains_key(&job_a),
            "他人の完了で控えを消さない"
        );

        FileOperationController::handle_file_op_complete(
            &mut state,
            hwnd,
            CompletePayload {
                subjects: None,
                job_id: job_a,
                op_type: crate::application::job_manager::file_op::DELETE_ITEMS,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );
        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "自分の完了で親が取り直される"
        );
        assert!(
            state.ui.tree_view_state.pending_parent_reloads.is_empty(),
            "消費した控えは残さない（溜め込まない）"
        );
    }

    /// ツリーモデルを作り直したら再取得の記録も捨てる（レビュー指摘）。記録は **NodeHandle**
    /// （アリーナ index）で持つので、モデルを振り直すと同じ数値が別ノードに割り当たる。
    /// 現在 URL が変わらないままクラウド構成を再構築すると `reload_target` が一致してここでは
    /// clear されず、再利用されたハンドルが「取り直し済み」と誤認されて必要な Reload が止まる。
    #[test]
    fn rebuilding_the_tree_model_drops_the_reload_ledger() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());

        // Folder1 を「この遷移先では取り直し済み」にする。
        let ghost = gd_path(&[
            ("root", "Google Drive"),
            ("id1", "Folder1"),
            ("id9", "Ghost"),
        ]);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(ghost.clone());
        TreeController::sync_tree_with_current_path(&mut state, hwnd);
        assert!(
            state
                .ui
                .tree_view_state
                .reloaded_ancestors
                .contains(&f1_node),
            "前提: 取り直しが記録されている"
        );

        // ツリーを作り直す（`build_tree_roots` がやる台帳の掃除と同じこと）。
        crate::presentation::windows::main_window_initializer::MainWindowInitializer::rebuild_tree_roots(
            &mut state,
        );

        assert!(
            state.ui.tree_view_state.reloaded_ancestors.is_empty()
                && state.ui.tree_view_state.reload_target.is_none(),
            "モデル再構築でハンドル依存の記録は捨てられるべき（ハンドルは再利用される）"
        );
    }

    /// セクション見出しは取り直さない。子は config 由来で**固定順**に取り付けられており
    /// （`set_children_ordered`, #656 / #657）、展開ジョブ経由で取り直すと名前順へ並べ替えられる。
    /// 逆ペインがセクション見出しを開いたまま操作したときに踏む。
    #[test]
    fn a_file_operation_does_not_reload_section_headers() {
        let (mut state, _f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let cloud = VirtualPath::from_string("cloud://");
        let cloud_node = TreeController::find_tree_item_by_virtual_path(&state, &cloud)
            .expect("クラウド見出しが在る");
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(cloud);
        assert!(
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .is_node_loaded(cloud_node),
            "前提: 見出しは子を取り付け済み"
        );

        TreeController::reload_unwatched_current_folders(&mut state, hwnd, None);

        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&cloud_node),
            "セクション見出しの固定順を壊さないため取り直さない"
        );
    }

    /// 配線: ファイル操作の完了通知が実際にこの取り直しへつながっていること。
    /// 取り直しの実装が正しくても、完了経路から呼ばれていなければ実機では何も起きない
    /// （#708 の教訓: 実装のテストと配線のテストは別物）。
    #[test]
    fn the_file_operation_completion_is_wired_to_the_reload() {
        use crate::presentation::windows::file_operation_notifier::CompletePayload;

        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f1 = gd_path(&[("root", "Google Drive"), ("id1", "Folder1")]);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(f1);

        crate::presentation::windows::window_state::FileOperationController::handle_file_op_complete(
            &mut state,
            hwnd,
            CompletePayload {
                subjects: None,
                job_id: crate::application::job_manager::JobId::from_raw(9999),
                // `Generic`（＝再列挙する）完了経路を持つ操作。フォルダー作成は #1306 の
                // 実機再現そのもの。
                op_type: crate::application::job_manager::file_op::CREATE_DIR,
                result: Ok(()),
                transfer_undo: None,
                transfer_report: None,
            },
        );

        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "ファイル操作の完了からカレントフォルダーの取り直しへ配線されているべき（#1306）"
        );
    }

    /// 監視のある FS（ローカル）では取り直さない。監視が同じ更新を差分で入れるので、
    /// ここで再列挙すると往復が二重になり、展開済みサブツリーも畳み直される。
    #[test]
    fn a_file_operation_does_not_reload_when_the_filesystem_is_watched() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f1 = gd_path(&[("root", "Google Drive"), ("id1", "Folder1")]);
        {
            let nav = &mut state.ui.pane_manager.panes[0].active_tab_mut().navigator;
            nav.set_current_path_for_test(f1);
            nav.set_current_fs_for_test(Arc::new(
                crate::infrastructure::local_filesystem::LocalFileSystem::new(),
            ));
        }

        TreeController::reload_unwatched_current_folders(&mut state, hwnd, None);

        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "監視のある FS では取り直さない（差分適用と二重になる）"
        );
    }

    /// 取り直しが失敗しても、既に見えている子を消さない。通信断・認証切れのたびに
    /// サブツリーが一斉に消えるのは、追従できないことより重い実害になる。
    #[test]
    fn a_failed_reload_keeps_the_children_it_already_had() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f1 = gd_path(&[("root", "Google Drive"), ("id1", "Folder1")]);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(f1);

        TreeController::reload_unwatched_current_folders(&mut state, hwnd, None);
        let job = *state
            .ui
            .tree_view_state
            .in_flight_expansions
            .get(&f1_node)
            .expect("取り直しが投入される");
        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            job,
            Err(crate::domain::error::AppError::Io(std::io::Error::other(
                "network down",
            ))),
        );

        assert_eq!(
            child_names(&state, f1_node),
            vec!["Folder2"],
            "失敗した取り直しで既存の子を消してはいけない（#1306）"
        );
    }

    /// ▶ の遅延ロードは従来どおり「未ロードのときだけ」。ロード済みノードを再展開しても
    /// 列挙し直さない（クラウドでは往復がそのまま体感になる）。
    #[test]
    fn expanding_an_already_loaded_node_still_does_not_refetch() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f1 = gd_path(&[("root", "Google Drive"), ("id1", "Folder1")]);

        TreeController::populate_tree_children(&mut state, hwnd, f1_node, &f1.to_path_buf());

        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "▶ の再展開で列挙し直さない（遅延ロードのガードは残す）"
        );
    }

    // ---- 現在パス以外を折りたたむ (#1468) ---------------------------------

    /// `drives:// > C:\ > {C:\Work, C:\Other > C:\Other\Deep}` と、別セクション `pinned://` を
    /// **すべて展開した**ツリーを用意し、アクティブペインを `C:\Work` に置く。
    ///
    /// 返り値はノードハンドル `(drives, pinned, c_drive, work, other, deep)`。
    #[allow(clippy::type_complexity)]
    fn expanded_tree_with_current_at_work() -> (
        WindowState,
        (
            NodeHandle,
            NodeHandle,
            NodeHandle,
            NodeHandle,
            NodeHandle,
            NodeHandle,
        ),
    ) {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                (VirtualPath::from_string("drives://"), dir_item("drives://")),
                (
                    VirtualPath::from_string(PINNED_ROOT_PATH),
                    dir_item(PINNED_ROOT_PATH),
                ),
            ],
        );
        let (drives, pinned) = (roots[0], roots[1]);

        let c_drive = expand_and_load(&mut state, drives, vec![dir_item("C:\\")])[0];
        let kids = expand_and_load(
            &mut state,
            c_drive,
            vec![dir_item("C:\\Work"), dir_item("C:\\Other")],
        );
        let (work, other) = (kids[0], kids[1]);
        let deep = expand_and_load(&mut state, other, vec![dir_item("C:\\Other\\Deep")])[0];
        // 対象ノード自身も展開しておく。`reveal_current_path` は対象を展開しないので、
        // 「畳んだうえで開き直した」結果として畳まれたままになることを測れる。
        expand_and_load(&mut state, work, vec![dir_item("C:\\Work\\Sub")]);
        // ピン留めセクションも開けておく（現在パスの枝ではないので畳まれる側）。
        expand_and_load(&mut state, pinned, vec![dir_item("C:\\Pinned")]);

        // 現在地だけを据える（列挙は要らない——`sync_tree_to_current` が読むのは
        // `get_current_path()` だけ）。`NavigationController::set_path` は遷移先の列挙まで
        // 通すので、この FS には無い `C:\Work` では失敗する。
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_physical(PathBuf::from("C:\\Work")));

        (state, (drives, pinned, c_drive, work, other, deep))
    }

    fn is_expanded(state: &WindowState, node: NodeHandle) -> bool {
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .expect("ツリーが据わっている")
            .is_node_expanded(node)
    }

    /// 現在パスへ至る枝だけが開いたまま残り、他の枝とセクション見出しは畳まれる（#1468）。
    ///
    /// **セクション見出し（`drives://`）が開き直されることまで見る。** ここが畳まれたままだと
    /// 祖先の `C:\` に展開の印が付いても画面上は何も起きない（#1752 で実機確認済みの形）。
    #[test]
    fn collapsing_others_keeps_only_the_branch_to_the_current_folder() {
        let (mut state, (drives, pinned, c_drive, work, other, deep)) =
            expanded_tree_with_current_at_work();
        let hwnd = HWND(std::ptr::null_mut());

        TreeController::collapse_to_current_path(&mut state, hwnd);

        assert!(is_expanded(&state, drives), "現在地のセクションは開き直す");
        assert!(is_expanded(&state, c_drive), "祖先 C:\\ は開いたまま");
        assert!(!is_expanded(&state, other), "現在パス外の枝は畳む");
        assert!(!is_expanded(&state, deep), "その下の孫も畳む");
        assert!(!is_expanded(&state, pinned), "別セクションも畳む");
        assert!(
            !is_expanded(&state, work),
            "対象ノード自身は展開しない（`reveal_current_path` と同じ規約）"
        );
    }

    /// 現在地のノードが選択される。折りたたみの後始末（`restore_selection_to_node`）が
    /// 最寄りの可視祖先へ落とした選択を、開き直しが現在地まで戻す。
    #[test]
    fn collapsing_others_leaves_the_current_folder_selected() {
        let (mut state, (_drives, _pinned, _c_drive, work, _other, _deep)) =
            expanded_tree_with_current_at_work();
        let hwnd = HWND(std::ptr::null_mut());

        TreeController::collapse_to_current_path(&mut state, hwnd);

        assert_eq!(
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node()),
            Some(work),
            "現在のフォルダーが選択されているべき"
        );
    }

    /// 重複 vpath の決定化（#1508）: セクション（ピン留め／同期フォルダー）配下のノードより
    /// 実階層側を優先する。同期節配下が優先されると、選択同期が節の子へ飛ぶ。
    #[test]
    fn pick_preferring_outside_prefers_real_hierarchy_over_section_children() {
        let excluded: std::collections::HashSet<NodeHandle> = [3, 5].into_iter().collect();
        // 3 は同期節の子（最小ハンドル）、9 が実階層。実階層が勝つ。
        assert_eq!(
            TreeController::pick_preferring_outside(&[3, 9], &excluded),
            Some(9)
        );
        // 実階層が複数ならハンドル最小。
        assert_eq!(
            TreeController::pick_preferring_outside(&[12, 9, 5], &excluded),
            Some(9)
        );
        // 全候補がセクション配下ならその中の最小。
        assert_eq!(
            TreeController::pick_preferring_outside(&[5, 3], &excluded),
            Some(3)
        );
        assert_eq!(
            TreeController::pick_preferring_outside(&[], &excluded),
            None
        );
    }

    /// 「同期フォルダー」節・「ピン留め」節・実階層の 3 者に同じフォルダー（`C:\dir\sub`）が
    /// 現れるツリーを作る（#1508）。返り値: `(state, 同期節見出し, 同期節の子, ピン節の子, 実階層ノード)`。
    ///
    /// 子の取り付け順は同期節 → ピン節 → 実階層。ハンドルは取り付け順に増えるので、同期節の子が
    /// **最小ハンドル**になる——重複解決が節を除外しない実装へ退行すると、同期節の子が勝って
    /// テストが落ちる。
    fn synced_pinned_and_real_tree() -> (WindowState, NodeHandle, NodeHandle, NodeHandle, NodeHandle)
    {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![
                section_root(SYNCED_ROOT_PATH),
                section_root(PINNED_ROOT_PATH),
                (
                    VirtualPath::Physical(PathBuf::from("C:\\dir")),
                    dir_item("C:\\dir"),
                ),
            ],
        );
        let synced = expand_and_load(&mut state, roots[0], vec![dir_item("C:\\dir\\sub")]);
        let pinned = expand_and_load(&mut state, roots[1], vec![dir_item("C:\\dir\\sub")]);
        let real = expand_and_load(&mut state, roots[2], vec![dir_item("C:\\dir\\sub")]);
        (state, roots[0], synced[0], pinned[0], real[0])
    }

    /// 同期フォルダー節の子の判定は**構造**（`sync://` 直下か）で行う（#1508）。実階層の同じ
    /// フォルダー・ピン節の子・見出し自身は偽。
    #[test]
    fn is_synced_section_node_distinguishes_section_child_from_real_folder() {
        let (state, section, synced, pinned, real) = synced_pinned_and_real_tree();

        // (ノード, 同期節の子か, 説明)
        let cases: &[(NodeHandle, bool, &str)] = &[
            (synced, true, "同期フォルダー節の直下は対象"),
            (real, false, "実階層の同じフォルダーは対象外"),
            (pinned, false, "ピン留め節の子は対象外"),
            (section, false, "節の見出し自身は対象外"),
        ];
        for (node, expected, why) in cases {
            assert_eq!(
                TreeController::is_synced_section_node(&state, *node),
                *expected,
                "{why}"
            );
        }
    }

    /// ツリーのノードを選んでフォーカスをツリーへ置く（#2449 のテスト用）。
    fn focus_tree_on(state: &mut WindowState, node: NodeHandle) {
        use crate::presentation::windows::window_state::FocusedPane;
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .expect("ツリービュー")
            .select_node(node);
    }

    /// 同期節直下のノードでは移動・削除・切り取り系 12 個が淡色、実階層とピン節では全部有効
    /// （ピン節の削除はピン解除へ振り替わる, #2449）。コピーは同期ノードでも有効。
    ///
    /// **落ちる条件**: `CommandContext::synced_root_target` が埋まらない／12 個の述語のどれかが
    /// 無視する／ピン節や実階層まで巻き込む。各ケースで `has_target` が真なのを先に確かめ、
    /// 「対象なし」による偽の淡色で通らないようにしている。
    #[test]
    fn synced_section_node_grays_out_move_and_delete_but_real_folder_keeps_them() {
        use crate::presentation::command_registry::enabled;
        use crate::presentation::components::menu;
        use crate::presentation::windows::window_state::StatusUiController;

        let gated = [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_MOVE_KEEP_FOLDERS,
            menu::IDM_EDIT_MOVE_FLATTEN,
            menu::IDM_EDIT_MOVE_AS,
            menu::IDM_EDIT_MOVE_FILTERED,
            menu::IDM_EDIT_MOVE_EXCLUDING,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
            menu::IDM_EDIT_DELETE_FILTERED,
            menu::IDM_CLIPBOARD_CUT,
            menu::IDM_TRANSFER_REGISTERED_MOVE,
            menu::IDM_TRANSFER_CASCADE_MOVE,
        ];
        let (mut state, _section, synced, pinned, real) = synced_pinned_and_real_tree();

        focus_tree_on(&mut state, synced);
        let ctx = StatusUiController::command_context(&state);
        assert!(ctx.has_target, "前提: 同期ノードは対象になる");
        assert!(ctx.synced_root_target);
        for id in gated {
            assert!(!enabled(id, &ctx), "同期ノードで id={id} が有効");
        }
        for id in [menu::IDM_EDIT_COPY, menu::IDM_CLIPBOARD_COPY] {
            assert!(enabled(id, &ctx), "同期ノードでもコピー id={id} は有効");
        }

        focus_tree_on(&mut state, real);
        let ctx = StatusUiController::command_context(&state);
        assert!(ctx.has_target, "前提: 実階層ノードは対象になる");
        assert!(!ctx.synced_root_target);
        for id in gated {
            assert!(enabled(id, &ctx), "実階層ノードで id={id} が淡色");
        }

        focus_tree_on(&mut state, pinned);
        let ctx = StatusUiController::command_context(&state);
        assert!(ctx.has_target, "前提: ピンノードは対象になる");
        assert!(
            !ctx.synced_root_target,
            "ピン節のノードは同期ルートではない"
        );
        // ピン節はこの PR で塞がない（削除はピン解除へ振り替わる。移動等も従来どおり）。
        for id in gated {
            assert!(enabled(id, &ctx), "ピンノードで id={id} が淡色");
        }
    }

    /// 同期節・ピン節の直下と節の見出しでは名前の変更・一括リネームが淡色、実階層の子では有効
    /// （#2461）。
    ///
    /// **落ちる条件**: `CommandContext::unrenamable_tree_target` が埋まらない／実階層まで巻き込む。
    /// 各ケースで `has_target` が真なのを先に確かめ、「対象なし」による偽の淡色で通らないように
    /// している。
    #[test]
    fn pseudo_tree_nodes_gray_out_rename_but_real_folder_keeps_it() {
        use crate::presentation::command_registry::enabled;
        use crate::presentation::components::menu;
        use crate::presentation::windows::window_state::StatusUiController;

        let (mut state, section, synced, pinned, real) = synced_pinned_and_real_tree();
        // (ノード, 改名できるか, 説明)
        let cases: &[(NodeHandle, bool, &str)] = &[
            (section, false, "節の見出し"),
            (synced, false, "同期フォルダー節の直下"),
            (pinned, false, "ピン留め節の直下"),
            (real, true, "実階層の子フォルダー"),
        ];
        for (node, renamable, why) in cases {
            focus_tree_on(&mut state, *node);
            let ctx = StatusUiController::command_context(&state);
            assert!(ctx.has_target, "前提: {why}は対象になる");
            assert_eq!(ctx.unrenamable_tree_target, !renamable, "{why}");
            for id in [menu::IDM_EDIT_RENAME, menu::IDM_BATCH_RENAME] {
                assert_eq!(enabled(id, &ctx), *renamable, "{why}: id={id}");
            }
        }
    }

    /// `command_context().synced_root_target` は門番 `synced_root_selection` と常に一致する（#2449）。
    /// ツリーの同期／実／ピン各ノード、一覧フォーカスのカレントが `sync://` の場合と通常パスの場合。
    ///
    /// **落ちる条件**: 材料が門番と別の規則で組まれる（片側だけ条件が変わる）。
    #[test]
    fn synced_root_target_matches_the_gatekeeper() {
        use crate::infrastructure::synced_folders_filesystem::SYNCED_ROOT_PATH;
        use crate::presentation::windows::window_state::StatusUiController;
        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;

        let (mut state, _section, synced, pinned, real) = synced_pinned_and_real_tree();
        let mut saw_true = false;
        for node in [synced, real, pinned] {
            focus_tree_on(&mut state, node);
            let ctx = StatusUiController::command_context(&state);
            let gate = FileOperationController::synced_root_selection(&state);
            assert_eq!(ctx.synced_root_target, gate, "ツリー node={node}");
            saw_true |= gate;
        }
        assert!(saw_true, "前提: 真になるケースが少なくとも 1 つある");

        use crate::presentation::windows::window_state::FocusedPane;
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        for (path, expected) in [(SYNCED_ROOT_PATH, true), (r"C:\dir", false)] {
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(VirtualPath::Physical(PathBuf::from(path)));
            let ctx = StatusUiController::command_context(&state);
            let gate = FileOperationController::synced_root_selection(&state);
            assert_eq!(gate, expected, "前提: 門番の答え path={path}");
            assert_eq!(ctx.synced_root_target, gate, "一覧 path={path}");
        }
    }

    /// 同じ vpath が同期節の子・ピン節の子・実階層に並ぶとき、選択が無ければ実階層が選ばれる
    /// （#1508）。節の子へ飛ぶと、選択同期が同期節の行へ移ってしまう。
    #[test]
    fn find_tree_item_prefers_real_hierarchy_over_synced_and_pinned_children() {
        let (state, _section, _synced, _pinned, real) = synced_pinned_and_real_tree();
        assert!(
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node())
                .is_none(),
            "前提: 選択なし"
        );
        let vpath = VirtualPath::Physical(PathBuf::from("C:\\dir\\sub"));
        assert_eq!(
            TreeController::find_tree_item_by_virtual_path(&state, &vpath),
            Some(real)
        );
    }

    /// 「デバイス」見出しの下に `devices` を `build_tree_roots` と同じ形で並べた状態（#2758）。
    fn devices_section_state(
        devices: &[crate::infrastructure::wpd_filesystem::WpdDeviceEntry],
    ) -> (WindowState, NodeHandle) {
        use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
        let (mut state, _fs) = create_test_state();
        let view = Box::new(MockTreeView::new(vec![dir_item(DEVICES_ROOT_PATH)]));
        let section = view.root_nodes()[0];
        let items = devices
            .iter()
            .map(|d| TreeController::device_root_item(&d.name))
            .collect();
        let handles = view.set_children_ordered(section, items);
        let map = &mut state.ui.tree_view_state.item_map;
        map.insert(
            section,
            VirtualPath::Physical(PathBuf::from(DEVICES_ROOT_PATH)),
        );
        for (node, d) in handles.iter().zip(devices) {
            map.insert(*node, TreeController::device_root_vpath(&d.name));
        }
        state.ui.tree_view_state.view = Some(view);
        (state, section)
    }

    fn device(id: &str, name: &str) -> crate::infrastructure::wpd_filesystem::WpdDeviceEntry {
        crate::infrastructure::wpd_filesystem::WpdDeviceEntry {
            name: name.to_string(),
            pnp_id: id.to_string(),
        }
    }

    fn device_children(state: &WindowState, section: NodeHandle) -> Vec<(NodeHandle, String)> {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.node_children(section)
            .into_iter()
            .map(|c| (c, tv.node_text(c).unwrap_or_default()))
            .collect()
    }

    /// 同名の端末が加わって既存の端末の名前がずれたら、旧名のノードは外れ、今回の列挙の順
    /// （PnP ID 順）で 2 台が並ぶ。行き先も新しい名前を指す。名前で突き合わせると旧ノード
    /// 「Pixel」が残り、新しい端末の行として別の端末の展開内容を見せる。
    #[test]
    fn devices_section_follows_name_shift_by_pnp_id() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        let old = vec![device("usb#2", "Pixel")];
        let (mut state, section) = devices_section_state(&old);
        let before = device_children(&state, section)[0].0;

        let new = vec![device("usb#1", "Pixel"), device("usb#2", "Pixel (2)")];
        let changes = diff_device_snapshots(&old, &new);
        TreeController::refresh_devices_section(&mut state, &changes, &new);

        let after = device_children(&state, section);
        let names: Vec<&str> = after.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(names, vec!["Pixel", "Pixel (2)"]);
        assert!(
            after.iter().all(|(node, _)| *node != before),
            "旧名のノードが残っている: {after:?}"
        );
        assert!(!state.ui.tree_view_state.item_map.contains_key(&before));
        for (node, name) in &after {
            assert_eq!(
                state.ui.tree_view_state.item_map.get(node),
                Some(&TreeController::device_root_vpath(name))
            );
        }
    }

    /// 変わらなかった端末のノードは作り直さない（展開中の中身を畳まない）。抜けた端末だけ外れる。
    #[test]
    fn devices_section_keeps_unchanged_nodes() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        let old = vec![device("a", "Cam"), device("b", "Phone")];
        let (mut state, section) = devices_section_state(&old);
        let phone = device_children(&state, section)[1].0;

        let new = vec![device("b", "Phone")];
        let changes = diff_device_snapshots(&old, &new);
        TreeController::refresh_devices_section(&mut state, &changes, &new);

        assert_eq!(
            device_children(&state, section),
            vec![(phone, "Phone".to_string())]
        );
    }
}
