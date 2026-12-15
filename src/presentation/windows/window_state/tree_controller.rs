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
        // real hierarchy (#657. The Desktop and similar default pins also overlap with the one
        // under Home. #1508: the child `C:\Users\x\OneDrive` of a synced folder also overlaps with
        // the real hierarchy "Drives -> C: -> Users -> x -> OneDrive"). Depending on the iteration
        // order of a HashMap would make the selection sync jump to a different node on each run, so
        // the choice is made deterministic in this order: 1) keep the currently selected node if it
        // matches (so that the re-sync right after a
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
    /// item of the margin menu and the `tree-reveal-current` command).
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

            // The list of VirtualPaths to expand (the topmost ancestor first, the current one
            // last). The parent walk and the completion of the SharePoint site / cloud root /
            // `cloud://` heading need the same ordering as the breadcrumbs of the address bar
            // (#676), so they are gathered into the single pure function `ancestor_chain`.
            let paths_to_expand = crate::application::navigator::ancestor_chain(&current_vpath);

            // Whether an async load was started (if so, a retry is needed after it completes)
            let mut async_load_triggered = false;

            for path in &paths_to_expand {
                let h_item = if let Some(h) = Self::find_tree_item_by_virtual_path(state, path) {
                    h
                } else if crate::domain::virtual_path::unc_server_root(&path.to_path_buf())
                    .is_some()
                {
                    // The server `\\HOST` is not among the children of Network (#1489) — it was
                    // typed as an IP or FQDN, network discovery is disabled, the shell returned
                    // another spelling (an uppercase NetBIOS name), and so on. Re-fetching Network
                    // will most likely not make it appear, and a re-fetch involves the shell's
                    // Function Discovery enumeration (several seconds) and a `set_children` that
                    // collapses what is under an expanded server. Following does not touch it; the
                    // only effect is that no highlight is shown.
                    continue;
                } else {
                    // Expand the parent node and add the children (async)
                    if let Some(parent_path) = path.parent()
                        && let Some(h_parent) =
                            Self::find_tree_item_by_virtual_path(state, &parent_path)
                    {
                        // If the parent is **already loaded yet the child of the destination is
                        // missing**, that child was created after the attachment. A file system
                        // with directory watching (#537) gets it added by an event, but cloud,
                        // connection file systems and archives have no watching, and unless it is
                        // re-fetched here it never appears in the tree (#1306).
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
                        // The record is consumed **only when re-fetching**. If it were also
                        // consumed by the first fetch of an unloaded node, a situation that needs a
                        // re-fetch after that completes (the fetch returned a stale listing, etc.)
                        // could never re-fetch even once.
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

                    // When the SharePoint URL is not in item_map: synchronously expand the upper
                    // nodes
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
                // Ancestor nodes are expanded to make the target visible, but **the target
                // (current) node itself is not expanded**.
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
                // The expansion of the OneDrive/GD/Dropbox/Box roots and drives is async, so a
                // retry is set up. "Is it cloud" is drawn from the single definition (is_cloud,
                // #777), while SharePoint is excluded because it is expanded synchronously above
                // (Box used to be missed in the enumeration, was not retried, and its load stayed
                // incomplete).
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

            // If an async load was started, record it so that this function is called again after
            // it completes
            if async_load_triggered {
                state.ui.tree_view_state.pending_selection_path = Some(current_vpath);
            }
        }

        // Make the local directory watching (#537) of the tree follow the current expansion state.
        Self::reconcile_tree_watchers(state, hwnd);

        // The contents of the visible viewport changed through the expansion of ancestors and the
        // scrolling of `select_node`. If they are not submitted here, rows that first appear
        // through scrolling stay as provisional icons (#1104). `select_node` does not send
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

    /// The section roots that `config` hides from the tree (#2999), in `section_specs()` order.
    ///
    /// Entries that name no section (a typo, a section removed later) are dropped here, so they
    /// neither trigger a rebuild nor survive into the collapsed state. The config itself keeps
    /// them.
    pub fn hidden_section_roots(config: &crate::domain::config::AppConfig) -> Vec<&'static str> {
        crate::application::navigator::section_specs()
            .into_iter()
            .map(|spec| spec.root_path)
            .filter(|root| config.window.is_tree_section_hidden(root))
            .collect()
    }

    /// Whether the tree has to be rebuilt to follow the hidden sections of `config` (#2999).
    pub fn hidden_sections_changed(
        state: &WindowState,
        config: &crate::domain::config::AppConfig,
    ) -> bool {
        state.ui.tree_view_state.hidden_sections != Self::hidden_section_roots(config)
    }

    /// Whether the tree has to be rebuilt to follow `[tags] enabled` of `config` (#3031): the
    /// Tags section exists only while tags are enabled.
    ///
    /// It compares with the value the current model was built with, not with whether the Tags
    /// heading is on the tree, because a hidden Tags section (#2999) is absent too — that case
    /// belongs to [`hidden_sections_changed`](Self::hidden_sections_changed).
    pub fn tags_enabled_changed(
        state: &WindowState,
        config: &crate::domain::config::AppConfig,
    ) -> bool {
        state.ui.tree_view_state.tags_disabled == config.tags_enabled()
    }

    /// Whether a settings change has to rebuild the tree roots: a cloud service was turned on or
    /// off (#639), the hidden sections changed (#2999), or tags were turned on or off (#3031).
    ///
    /// The single condition `on_settings_changed` asks, so that a test sees every input — a
    /// check left out of this `||` would leave its section stale until a restart.
    pub fn tree_roots_need_rebuild(
        state: &WindowState,
        config: &crate::domain::config::AppConfig,
    ) -> bool {
        Self::cloud_roots_changed(state, config)
            || Self::hidden_sections_changed(state, config)
            || Self::tags_enabled_changed(state, config)
    }

    /// Whether the cloud service roots on the tree disagree with what `config` would build
    /// (#639 / #779): a service root is expected exactly when the service is enabled **and the
    /// Cloud section is not hidden** (#2999).
    ///
    /// Without the second half, hiding Cloud with a service enabled would make every settings
    /// save (a theme or font change alone) see "enabled but absent" and rebuild the tree,
    /// collapsing it each time — the regression #639 removed.
    pub fn cloud_roots_changed(
        state: &WindowState,
        config: &crate::domain::config::AppConfig,
    ) -> bool {
        let cloud_shown = !config
            .window
            .is_tree_section_hidden(crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH);
        let item_map = &state.ui.tree_view_state.item_map;
        crate::application::navigator::cloud_services()
            .iter()
            .any(|svc| {
                let root = (svc.root_vpath)();
                let present = item_map.values().any(|v| *v == root);
                present != (cloud_shown && (svc.enabled)(config))
            })
    }

    /// The `collapsed_tree_sections` to save (#659 / #2999): what the tree shows now, plus the
    /// saved entries of the sections that are hidden.
    ///
    /// A hidden section has no node, so [`collect_collapsed_sections`](Self::collect_collapsed_sections)
    /// cannot see it. Without this, merely saving while a section is hidden would forget that it
    /// was collapsed, and showing it again would bring it back expanded.
    ///
    /// The Devices section is also absent while no device is connected (#3323). Its collapsed state
    /// is then kept in `devices_collapsed` and saved from there (a hidden section is already
    /// covered by the saved entries above).
    pub fn collapsed_sections_to_save(
        state: &WindowState,
        previous: Option<&[String]>,
    ) -> Vec<String> {
        let mut collapsed = Self::collect_collapsed_sections(state);
        let hidden = &state.ui.tree_view_state.hidden_sections;
        for root in previous.unwrap_or(&[]) {
            if hidden.contains(&root.as_str()) && !collapsed.contains(root) {
                collapsed.push(root.clone());
            }
        }
        let devices_root = crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
        if state.ui.tree_view_state.devices_collapsed
            && !hidden.contains(&devices_root)
            && Self::find_tree_item_by_virtual_path(state, &Self::devices_section_vpath()).is_none()
            && !collapsed.iter().any(|c| c == devices_root)
        {
            collapsed.push(devices_root.to_string());
        }
        collapsed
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
    /// running" then blocks every later submission forever, and the tree stays stuck with **only
    /// the expansion mark and 0 children** (reproduced on a real machine). This is the same
    /// constraint as role resolution, status badges, directory watching and the reopening of the
    /// initial enumeration being re-issued in `main_window.rs`, and it is aligned to the same
    /// place.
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
        // Do not submit the loads; only accumulate the nodes. `load_tree_children` takes `&mut
        // WindowState`, so it cannot be called while `item_map` and the view are being looked at.
        //
        // **Do not carry the path along.** If an enumeration is submitted with the spelling on the
        // queue side (the config can be written by hand, so `c:\` is possible too), the returned
        // children go into `item_map` in that spelling as is. The save reads from there, so the
        // foreign spelling keeps staying in config, and that branch also drops out of
        // [`Self::find_tree_item_by_virtual_path`] (URL following), which checks by exact match. If
        // it is looked up again from `item_map` at submission time, the caller cannot get it wrong.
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
                // the scan. If "was the parent in the original queue" were checked here, **the
                // child would remain even when the parent is dropped in the same round** (because
                // the material for the decision is the snapshot at the start of the scan).
                keep.push(target);
                continue;
            }
            let unloaded: Vec<NodeHandle> = parent_nodes
                .into_iter()
                .filter(|&node| !tv.is_node_loaded(node))
                .collect();
            if unloaded.is_empty() {
                // The parent is loaded. The child is still missing, i.e. that folder no longer
                // exists.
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

    /// Collapses all nodes of the tree (#1752. The "Collapse All" item of the margin menu and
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
    /// "Collapse All But Current Folder" item of the margin menu and the `tree-collapse-others`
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

        // Remove the drives that were detached (the bookkeeping / watching of descendants is also
        // cleaned up).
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

        // Re-establish the watching under the expanded subtrees that disappeared with the
        // detachment.
        if changed {
            Self::reconcile_tree_watchers(state, hwnd);
            // Adding or removing a drive moves the rows below up or down (#1104).
            Self::submit_role_resolves_for_visible_tree_nodes(state);
        }
    }

    /// Keeps the "Devices" section (`devices://`, #1401) in step with plugging and unplugging
    /// (#2758). The section exists only while a device is connected (#3323), so there are three
    /// cases.
    ///
    /// - **0 -> N**: the heading is inserted just before Network (or at the end if there is none)
    ///   with the devices under it, expanded unless `devices_collapsed` says the user had
    ///   collapsed it.
    /// - **N -> 0**: the node's expansion is recorded into `devices_collapsed`, and the heading
    ///   is removed with its bookkeeping (a selection on or under it is cleared).
    /// - **N -> M**: a differential update of the children, described below.
    ///
    /// A section hidden in settings (#2999) is never created here.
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
        hwnd: HWND,
        changes: &crate::infrastructure::wpd_filesystem::DeviceChanges,
        devices: &[crate::infrastructure::wpd_filesystem::WpdDeviceEntry],
    ) {
        if changes.is_empty() {
            return;
        }
        let devices_root = crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
        if state
            .ui
            .tree_view_state
            .hidden_sections
            .contains(&devices_root)
        {
            return;
        }
        let section = Self::devices_section_vpath();
        let Some(devices_node) = Self::find_tree_item_by_virtual_path(state, &section) else {
            if !devices.is_empty() {
                Self::insert_devices_section(state, devices);
            }
            return;
        };
        if devices.is_empty() {
            if let Some(tv) = &state.ui.tree_view_state.view {
                state.ui.tree_view_state.devices_collapsed = !tv.is_node_expanded(devices_node);
            }
            // Decide before the removal whether the selection (and so the #1898 lock target) is on
            // or under the heading: `remove_root` clears it, and the lock must not outlive it.
            let selection_goes = state.ui.tree_view_state.view.as_ref().is_some_and(|tv| {
                let mut cur = tv.selected_node();
                while let Some(node) = cur {
                    if node == devices_node {
                        return true;
                    }
                    cur = tv.node_parent(node);
                }
                false
            });
            Self::clear_tree_subtree_state(state, devices_node);
            Self::clear_tree_node_state(state, devices_node);
            if let Some(tv) = &state.ui.tree_view_state.view {
                tv.remove_root(devices_node);
            }
            if selection_goes && Self::set_locked(state, hwnd, false) {
                super::StatusUiController::update_status_info(state);
            }
            Self::submit_role_resolves_for_visible_tree_nodes(state);
            return;
        }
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

    /// Re-selects the active pane's location in the tree after a plug or unplug re-read it,
    /// unless the tree is locked (#1898).
    ///
    /// When the device of the pane goes away, its node goes too and the tree selection is left on
    /// no node (or on the heading). The pane keeps its URL and is re-read when the device comes
    /// back, but a re-read does not change the URL, so the tree's usual following
    /// (`TreeViewPanel::on_url_changed`) does not run, and the tree would show no selection while
    /// the pane is inside the device (found on a real machine, #3323).
    ///
    /// **Which device the pane is on is not decided here.** The caller
    /// (`WpdDeviceController::apply_to_tabs`) decides it by the device the tab holds (PnP ID),
    /// like the re-read itself: matching by name would select another device that took over the
    /// name while the pane still shows the unplugged one.
    pub(crate) fn follow_pane_after_device_change(state: &mut WindowState, hwnd: HWND) {
        if !Self::is_locked(state) {
            Self::sync_tree_with_current_path(state, hwnd);
        }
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

    /// The destination of the "Devices" section heading.
    fn devices_section_vpath() -> VirtualPath {
        VirtualPath::Physical(PathBuf::from(
            crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH,
        ))
    }

    /// The item of the "Devices" section heading. The single source for `build_tree_roots` and
    /// the runtime insertion (#3323).
    pub(crate) fn devices_section_item() -> FileItem {
        FileItem::new(
            crate::fl!("tree-section-devices"),
            PathBuf::from(crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// The icon of the "Devices" section heading: the stock branch of `section_header_icon`
    /// (Devices has no dedicated SVG), held as an index into the system image list.
    pub(crate) fn devices_header_icon() -> crate::application::item_model::IconRef {
        use crate::presentation::icon_helper::SectionHeaderIcon;
        let fallback = || {
            crate::infrastructure::system_icon::get_file_icon_index_virtual(
                &FileType::Directory,
                "",
            )
        };
        let index = match crate::presentation::icon_helper::section_header_icon(
            crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH,
        ) {
            Some(SectionHeaderIcon::Stock(siid)) => {
                crate::presentation::icon_helper::stock_icon_system_index(siid)
                    .unwrap_or_else(fallback)
            }
            _ => fallback(),
        };
        crate::application::item_model::IconRef::plain(index)
    }

    /// Inserts the "Devices" heading with `devices` under it on the 0 -> N transition (#3323):
    /// just before Network, or at the end when there is no Network node.
    fn insert_devices_section(
        state: &mut WindowState,
        devices: &[crate::infrastructure::wpd_filesystem::WpdDeviceEntry],
    ) {
        let collapsed = state.ui.tree_view_state.devices_collapsed;
        let network =
            VirtualPath::Shell(crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME.to_string());
        let Some(tv) = &state.ui.tree_view_state.view else {
            return;
        };
        let roots = tv.root_nodes();
        let slot = roots
            .iter()
            .position(|n| state.ui.tree_view_state.item_map.get(n) == Some(&network))
            .unwrap_or(roots.len());
        let Some(node) = tv.insert_root(slot, Self::devices_section_item()) else {
            return;
        };
        let icon = Self::devices_header_icon();
        if icon.index >= 0 {
            tv.apply_resolved_icon_for_node(node, icon);
        }
        let items = devices
            .iter()
            .map(|d| Self::device_root_item(&d.name))
            .collect();
        let handles = tv.set_children_ordered(node, items);
        let child_icon = Self::device_icon();
        for child in &handles {
            if child_icon.index >= 0 {
                tv.apply_resolved_icon_for_node(*child, child_icon);
            }
        }
        if !collapsed {
            tv.expand_node(node);
        }
        let tvs = &mut state.ui.tree_view_state;
        tvs.item_map.insert(node, Self::devices_section_vpath());
        tvs.resolved_role_handles.insert(node);
        for (child, d) in handles.iter().zip(devices) {
            tvs.item_map
                .insert(*child, Self::device_root_vpath(&d.name));
            tvs.resolved_role_handles.insert(*child);
        }
        Self::submit_role_resolves_for_visible_tree_nodes(state);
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
        if !Self::needs_child_load(state, node, load) {
            return;
        }
        // #835 / #1457: resolve the enumeration filter of the parent folder to expand, and exclude
        // the directories that are out of scope for the tree by the same criteria as the list pane.
        let visibility = DirectoryListingController::resolve_visibility(
            state,
            &Self::visibility_location(state, node, &path),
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

    /// The location whose listing filter (hidden files per folder, #835 / #1457) applies to the
    /// expansion of `node` listing `path`.
    ///
    /// For a cloud or connection-type folder (WPD included) `path` is what that FS takes, not an
    /// address:
    /// the server-side boundary path (`/home/alice`, #3327), the in-device path
    /// (`/Internal/DCIM`), or a bare file ID for Google Drive / Box / pCloud (`id1`, #3336).
    /// `from_string` reads those as local paths, so a per-folder setting saved for the folder's
    /// own location would not be found and the tree would disagree with the list. The node's own
    /// location is used instead. Local and shell nodes keep reading `path` as before.
    ///
    /// Today none of these file systems marks an item hidden (they return attributes 0), so the
    /// mismatch had no visible effect; it would surface as soon as one of them did.
    fn visibility_location(state: &WindowState, node: NodeHandle, path: &Path) -> VirtualPath {
        state
            .ui
            .tree_view_state
            .item_map
            .get(&node)
            .filter(|vp| vp.is_cloud() || vp.is_connection())
            .cloned()
            .unwrap_or_else(|| VirtualPath::from_string(&path.to_string_lossy()))
    }

    /// What the log says about a connection-type location whose expansion failed (#3327): only the
    /// scheme. The failure reaches only the log, and logs are attached to bug reports, so neither
    /// the URL (account / access key ID, host, folder names) nor the error text (which repeats the
    /// endpoint) is written; the caller adds the error's message key as its classification.
    fn scheme_for_log(location: &VirtualPath) -> String {
        crate::domain::virtual_path::url_scheme(&location.to_canonical_url())
            .unwrap_or("connection")
            .to_string()
    }

    /// Whether `node`'s children should be fetched for `load`. Nothing is fetched when they are
    /// already loaded (a replacement for the native TreeView's "has a dummy child" check).
    /// `Reload` removes this guard — it is a request that assumes the contents may have changed
    /// externally, so "already loaded" is not a reason not to fetch (#1306).
    fn needs_child_load(state: &WindowState, node: NodeHandle, load: ChildLoad) -> bool {
        let Some(tv) = &state.ui.tree_view_state.view else {
            return false;
        };
        load == ChildLoad::Reload || !tv.is_node_loaded(node)
    }

    /// Submits the expansion of a WPD device root (`wpd://<device>/`, #3326).
    ///
    /// It differs from [`spawn_tree_expansion_job`](Self::spawn_tree_expansion_job) only in what
    /// an empty enumeration means. A device root can answer normally and still enumerate **no
    /// storage at all** while its storage is not available — a locked phone (or one still waiting
    /// for "Allow access"), a phone whose USB use is "Charge only" (#3341), or a camera with no
    /// card (wpd.md §7, #2766). That state is temporary from the tree's point of view, so it is
    /// reported as an error (`DeviceStorageUnavailable`), and the
    /// completion takes the failure route: a node with no children stays unloaded (collapsing
    /// and expanding it after unlocking lists it again), and one with children keeps them. Storages
    /// that exist but are all hidden by the visibility filter are an ordinary empty result and
    /// are applied, so the stale nodes go away.
    fn spawn_device_root_expansion(
        state: &mut WindowState,
        node: NodeHandle,
        fs: Arc<dyn FileSystem>,
        device: String,
        load: ChildLoad,
    ) {
        if !Self::needs_child_load(state, node, load) {
            return;
        }
        let visibility = DirectoryListingController::resolve_visibility(
            state,
            &Self::device_root_vpath(&device),
        );
        Self::submit_tree_expansion(state, node, |jm, node| {
            jm.request_tree_expansion_custom(
                ExpansionTarget::TreeNode(node as isize),
                Box::new(move |_token| device_root_children(fs.as_ref(), &device, &visibility)),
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
        // have to be removed from `in_flight_expansions` immediately here, but it is deleted once
        // so that a stale JobId does not remain when the submit fails (None).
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
        // A WPD device and the folders on it (#3326). The FS is the device's, looked up by name
        // through the same holder as `WpdSchemeProvider`, and the path handed to it is the
        // in-device path. Falling through to the local FS made the listing fail, so a device in
        // "Devices" could never be expanded. When the device is not connected, nothing is
        // submitted: the node stays unloaded and the next expansion after reconnecting tries again.
        if let Some(VirtualPath::Wpd { device, path }) =
            state.ui.tree_view_state.item_map.get(&h_item).cloned()
        {
            match state.services.wpd_devices.resolve(&device) {
                Ok(fs) if path.trim_end_matches('/').is_empty() => {
                    Self::spawn_device_root_expansion(state, h_item, fs, device, load)
                }
                Ok(fs) => {
                    Self::spawn_tree_expansion_job(state, h_item, fs, PathBuf::from(path), load)
                }
                Err(e) => log::warn!("tree: cannot expand WPD device {device:?}: {e}"),
            }
            return;
        }
        // A connection-type folder (SFTP / FTP / WebDAV / S3 / Seafile / MEGA), which reaches the
        // tree only as a pin and its descendants (#3327). The FS is resolved by the active pane's
        // router, the same route as the breadcrumb flyout, and the path handed to it is the
        // server-side boundary path. Falling through to the local FS made the listing fail, so a
        // pinned connection could never be expanded.
        //
        // The resolution does not communicate: with saved credentials it builds the FS lazily and
        // the connection is made by the listing job in the background. When the connection is not
        // registered (or its credentials were not saved), nothing is submitted and **no dialog is
        // shown** — a mere expansion must not ask for a connection. The node stays unloaded, so expanding it again after connecting from the
        // Network menu lists it.
        if let Some(vp) = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .filter(|vp| vp.is_connection())
            .cloned()
        {
            let pane_index = state.ui.pane_manager.active_pane_index();
            let resolved = state
                .ui
                .pane_manager
                .panes
                .get_mut(pane_index)
                .map(|pane| pane.active_tab_mut().navigator.resolve_fs(&vp));
            match resolved {
                Some(Ok(fs)) => {
                    Self::spawn_tree_expansion_job(state, h_item, fs, vp.to_fs_path(), load)
                }
                Some(Err(e)) => {
                    log::warn!(
                        "tree: cannot expand a {} folder: {}",
                        Self::scheme_for_log(&vp),
                        e.message_key()
                    );
                    // Collapse it, so the arrow points right instead of showing an expanded node
                    // with no children (found on a real machine).
                    Self::collapse_to_unloaded(state, h_item);
                }
                None => {}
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

    /// Marks the expansion job just submitted for `node` as asked for by the user (▶ / →, #3330;
    /// see `TreeViewState::user_expansions`). Nothing is marked when no job was submitted (already
    /// loaded, or nothing to resolve).
    pub fn note_user_expansion(state: &mut WindowState, node: NodeHandle) {
        let tree = &mut state.ui.tree_view_state;
        let Some(&job) = tree.in_flight_expansions.get(&node) else {
            return;
        };
        tree.user_expansions.insert(job);
        // A node on a device is also watched, so a long wait (a locked phone) is announced.
        if let Some(path) = tree.item_map.get(&node).cloned() {
            super::WpdDeviceController::note_wait(state, job, &path);
        }
    }

    /// Whether a failed expansion of a connection-type node is announced to the user, not only
    /// logged (#3330): the device guidance (locked or jammed, busy with a transfer, unplugged),
    /// whose next step is on the user's side. Other failures (a server that is down, an expired
    /// sign-in) stay in the log; selecting the node shows them in the list.
    fn announces_tree_failure(error: &crate::domain::error::AppError) -> bool {
        use crate::domain::error::AppError;
        matches!(
            error,
            AppError::DeviceUnresponsive(_)
                | AppError::DeviceBusy(_)
                | AppError::DeviceStorageUnavailable(_)
                | AppError::DeviceNotConnected(_)
        )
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
        // Taken before the stale check, so a stale completion does not leave its mark behind.
        let user_asked = state.ui.tree_view_state.user_expansions.remove(&job_id);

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

        // When the result is Err (canceled / I/O failure), treat it as an empty Vec and perform
        // only the dummy deletion (the same behavior as `Err(_) => Vec::new()` in the old
        // std::thread::spawn implementation).
        //
        // However, when **re-fetching a node that already has children** (`ChildLoad::Reload` of
        // #1306) fails, do nothing. Applying an empty Vec would cause the real harm that "the
        // visible subtree vanishes all at once" on every network drop, expired authentication or
        // permission error. For a lazy load from a state with no children it is equivalent to an
        // empty Vec, so the existing behavior is left as is.
        let dirs = match result {
            Ok(items) => items,
            Err(e) => {
                let has_children = state
                    .ui
                    .tree_view_state
                    .view
                    .as_ref()
                    .is_some_and(|tv| !tv.node_children(h_item).is_empty());
                if has_children {
                    return;
                }
                // A WPD device fails transiently far more often than it is truly empty: busy
                // (`ERROR_BUSY`), unplugged between the resolution and the listing, or a device
                // root that enumerated no storage at all (`device_root_children` reports that as
                // an error — a locked phone, for example). Fixing "no children" here would leave
                // the node loaded and empty, and neither re-expanding nor F5 in the list (which
                // re-lists only the list) would read it again (#3326). It is left unloaded, so
                // collapsing and expanding it lists it again.
                //
                // A connection-type folder is left unloaded for the same reason (#3327): its
                // failures are a server that is down, a dropped connection, a failed
                // authentication or a changed host key — all of which can be fixed and retried.
                // The reason reaches only the log (except the device guidance below); selecting
                // the node shows it in the list. The node is also collapsed, so its arrow points
                // right again: left expanded with no children, it looked like an empty folder that
                // had been read (found on a real machine).
                if let Some(vp) = state
                    .ui
                    .tree_view_state
                    .item_map
                    .get(&h_item)
                    .filter(|vp| vp.is_connection())
                    .cloned()
                {
                    log::warn!(
                        "tree: listing of a {} folder failed: {}",
                        Self::scheme_for_log(&vp),
                        e.message_key()
                    );
                    // A device that is locked, busy or gone gets its guidance as a toast when the
                    // user expanded the node (▶ / →): that does not select it, so the list never
                    // shows the reason, and a locked phone otherwise ends a two-minute wait with
                    // nothing visible (#3330). A load that follows the list's location is left
                    // out: it fails together with the list's own listing, which announces it, and
                    // a second toast would repeat it.
                    if user_asked && Self::announces_tree_failure(&e) {
                        crate::presentation::error_notification::ErrorPresenter::post_notify(
                            hwnd,
                            &crate::fl!("error-title-default"),
                            &e,
                        );
                    }
                    if !vp.is_wpd() {
                        Self::collapse_to_unloaded(state, h_item);
                    }
                    return;
                }
                Vec::new()
            }
        };

        // Ignore if the item has been deleted
        if !state.ui.tree_view_state.item_map.contains_key(&h_item) {
            return;
        }

        // For ID-based cloud (Google Drive / Box), get the parent VirtualPath directly and carry
        // the display name over to the child segment (because the path of a child FileItem holds
        // only the id). "Is it ID-based" is drawn from the single definition of VirtualPath
        // (is_id_based, #777).
        let parent_cloud_vpath: Option<VirtualPath> = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .filter(|vp| vp.is_id_based())
            .cloned();
        // A WPD device lists its children by their in-device paths (`/DCIM`), which
        // `from_string` would read as a local path. They are joined onto the parent instead
        // (#3326).
        let parent_wpd_vpath: Option<VirtualPath> = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .filter(|vp| vp.is_wpd())
            .cloned();
        // The other connection types list their children by server-side boundary paths
        // (`/home/alice/sub`), which `from_string` would also read as local paths. They are built
        // from the parent with the row's path, the same rule as a row of the list
        // (`row_location_of`): for Seafile (directly under the root) and MEGA (at every level) the
        // display name is not the path segment, so joining by name would point elsewhere (#3327).
        let parent_connection_vpath: Option<VirtualPath> = state
            .ui
            .tree_view_state
            .item_map
            .get(&h_item)
            .filter(|vp| vp.is_connection() && !vp.is_wpd())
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

        // Precompute the VirtualPaths of the children in input order (set_children returns handles
        // in input order, so they can be zipped). Google Drive / Box register a VirtualPath made by
        // adding the file_id and the display name to the parent segments (the per-scheme prefix
        // stripping and the child construction are gathered into VirtualPath::id_based_child,
        // #780).
        let child_vpaths: Vec<VirtualPath> = children
            .iter()
            .map(|dir| {
                let path_cow = dir.path.to_string_lossy();
                parent_cloud_vpath
                    .as_ref()
                    .and_then(|parent| parent.id_based_child(&path_cow, &dir.name))
                    .or_else(|| parent_wpd_vpath.as_ref().and_then(|p| p.join(&dir.name)))
                    .or_else(|| {
                        parent_connection_vpath
                            .as_ref()
                            .map(|p| p.sibling_from_fs_path(&dir.path))
                    })
                    .unwrap_or_else(|| VirtualPath::from_string(&path_cow))
            })
            .collect();

        // Attach the children to the model and get the node handles in input order (the old
        // children are replaced).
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
        // `apply_resolved_icon_to_tree` via `AppMessage::RoleResolved` and replaces the icon
        // through the node handle (#477).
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
        // ran once above, and there is no point in running it a second time when nothing was
        // opened.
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
                // The tree resolves only icons and does not submit thumbnails (#534), so no
                // requested size is needed.
                thumb_size: 0,
                entry_fs: None,
                remote_icon_mime: None,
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
    /// - Attaching children (expansion completion, `refresh_tree_path`, insertion of watching
    ///   diffs)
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
        // Remove it from in-flight and add it to the resolved set (ignore if it no longer exists in
        // item_map).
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
            // (`set_children_ordered`, #656 / #657), and re-fetching through the expansion job
            // would reorder them by name.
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
            // If not loaded, there are no children to re-fetch (the latest is read when it is
            // expanded).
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
        // `desired_tree_watch_paths`). For those, the diff application picks up deletion and
        // rename.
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
        // The share list of a server-only `\\HOST` (#1489) is a WNet enumeration, and an unknown
        // host blocks for several seconds. This function is a synchronous enumeration on the UI
        // thread, so it does not handle it (and the `file_system` below is the local FS, where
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
        // The separator of the canonical URL: Shell uses a backslash (derived from the parsing
        // name), others use `/`
        let sep = match &vpath {
            VirtualPath::Shell(_) => '\\',
            _ => '/',
        };
        let path_prefix = format!("{}{}", path_str, sep);
        state.ui.tree_view_state.item_map.retain(|_, vp| {
            let vp_str = vp.to_canonical_url();
            vp_str == path_str || !vp_str.starts_with(&path_prefix)
        });

        // Fetch the children synchronously and replace them. The provisional icon is assigned by
        // the model from file_type, and the visible-range role resolution job (#477) replaces it
        // with the real icon later.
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
    /// nodes. Called from `sync_tree_with_current_path` (URL following) and on expansion
    /// completion. Computes "the set of target paths of the local directory watching to set up"
    /// from the current tree state (the pure-function version of the decision logic of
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
        // does not block (#1214): opening the handle is done on the worker side, and an open
        // failure (a path with no real entity, a temporary network drop, etc.) is recovered by the
        // worker's own retry (it cannot be observed from here, and the contains_key guard prevents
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

        // Drain the events accumulated by each watcher per parent directory (the map key). Also
        // note the child-attachment generation of that parent (to check, when the result is
        // applied, that it has not been re-expanded).
        let mut batches: Vec<fs_event_stat::TreeStatBatch> = state
            .ui
            .tree_watch
            .watchers
            .iter()
            .filter_map(|(path, w)| {
                let evs = w.events.lock().ok().map(|mut g| std::mem::take(&mut *g))?;
                // A name that points outside the parent becomes an overflow before it is stat-ed
                // or inserted (#3284). The tree watch is non-recursive.
                let evs = crate::domain::watcher::contain_events(evs, false);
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

        // If no name needs a stat to build the diff, apply on the spot without going to the
        // background.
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
        // `thread::spawn` panics when creation fails. It is received with `Builder`, and the
        // drained batches are lost together with the closure, so the nodes in question are fully
        // re-fetched to restore consistency.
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
            // Skip what is under an ancestor already refreshed by the fallback (the ancestor's
            // refresh collapses again and covers it).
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
    /// re-fetches the parent with `refresh_tree_path`, records it in `refreshed` and returns
    /// `true`.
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
        // The enumeration filter (#835 hidden attribute + #1457 always-hidden patterns) is applied
        // to diffs too, so that a directory dropped on expansion (`TreeExpansionJob`) is not
        // inserted via a watch event — the resolution is the same single function as for expansion
        // (`resolve_visibility`), once per directory.
        let visibility = DirectoryListingController::resolve_visibility(state, &dir_vpath);

        let mut changed = false;
        for ev in events {
            match ev {
                // The tree shows only the name/icon. Changes to the mtime/size/attributes of an
                // existing entry are irrelevant.
                FsEvent::Modified(_) => {}
                // Buffer overflow: information was lost, so the parent falls back to a full
                // re-fetch.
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
                    // Files, and directories dropped by the enumeration filter, are not shown in
                    // the tree.
                    Some(_) => {}
                    // stat failure (deleted/moved right afterwards, etc.) -> fall back to a full
                    // re-fetch.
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
                                // enumeration filter / vanished -> remove the old node from the
                                // tree.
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
                        // The old name is not in the tree (it was a file / not shown) -> if the new
                        // name is a directory to be shown, add it.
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
        Self::clear_tree_node_state(state, child);
        if let Some(tv) = &state.ui.tree_view_state.view {
            tv.remove_child(parent, child);
        }
    }

    /// Cleans the bookkeeping of the single node `node` (item_map / resolved / in-flight role job).
    fn clear_tree_node_state(state: &mut WindowState, node: NodeHandle) {
        state.ui.tree_view_state.item_map.remove(&node);
        state.ui.tree_view_state.resolved_role_handles.remove(&node);
        if let Some(id) = state.ui.tree_view_state.in_flight_role_jobs.remove(&node)
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(id);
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
    ///
    /// A listing of the node itself that is still running is dropped too (#3152). Its completion
    /// carries the children of the state before the reset — a OneDrive root listed before a
    /// sign-in or sign-out — and `handle_tree_expansion_complete` would attach them to the reset
    /// node, since its JobId still matches. The entry left behind would also make
    /// `apply_pending_expansions` treat the node as being listed and never list it again.
    fn collapse_to_unloaded(state: &mut WindowState, h_item: NodeHandle) {
        let running = state
            .ui
            .tree_view_state
            .in_flight_expansions
            .remove(&h_item);
        if let (Some(id), Some(jm)) = (running, state.services.job_manager.as_ref()) {
            jm.request_cancel(id);
        }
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
    /// The borrow has 3 stages (the same shape as `popup_host`):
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
    /// - 0 registered sites and not authenticated: prompt for sign-in (the confirmation is a
    ///   `MessageBox`)
    /// - 0 registered sites and authenticated: **post** and open the URL input dialog (#1940)
    /// - Default site (no /sites/): place the libraries directly under SP
    /// - Ordinary site: insert a site node (sharepoint-site://) and lazily expand the libraries
    ///   under it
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

        // Normalize to the library root URL (deduplicate per library even when a subfolder is
        // registered)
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
                // The site node exists: if expanded (loaded), add the library; if not expanded, do
                // nothing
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
            // A pin of a service root gets the brand SVG, a local one gets the real folder icon,
            // and a cloud subfolder gets the fixed folder icon (the same rule as the pin-child
            // construction of build_tree_roots). The shell resolution of the display name/icon
            // accesses the real path, so it is wrapped in FAILCRITICALERRORS so that the UI thread
            // does not block on the pin of a disconnected drive (#657 review).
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
                        // The share of a WSL distribution does not hand the real UNC to the shell
                        // API and uses the fixed folder icon (the same rule as `build_tree_roots`.
                        // This avoids starting the distribution through a 9P mount, #658).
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
                        // Only a pin of a real path can get the shell overlay (#898). The fetch is
                        // on the UI thread, so it goes through the tuning (#1374).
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
        // Adding a pin moves the rows below down. Resolve the rows that came in from the top edge
        // of the viewport (#1104).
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

        // The children are drawn from the same source as the list (the synthetic listing of
        // `tag://`).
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
            // destinations, and the color is not part of "the order is the same". The scan amount
            // is the number of tags, and a color that needs no re-baking is returned by the in-view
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
                // The icon is baked in a **different color per tag** (#1771). One image is not
                // reused.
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
    /// **The one place shared by the context menu (offering "Remove Pin") and deletion (#1755).**
    /// If the same kind of rule were kept in 2 places, fixing one would leave the other behind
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
    /// The real entity of a synced folder is the root of the sync client, and deleting it also
    /// deletes everything on the cloud side. A user accustomed to "Delete = unpin" in the Pinned
    /// section is expected to press it, so deletion from this row of the tree is refused (a
    /// predicate shared by the entry points of deletion). The same folder appearing in the real
    /// hierarchy is not a target, and the decision is made by structure.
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

            // Personal: if authenticated, the real user name label + real URL; if not signed in,
            // the placeholder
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

            // Business: if authenticated, fetch the real URL via the API; if not signed in, the
            // placeholder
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
        // Return the SharePoint root to collapsed and unloaded (the latest list is loaded on the
        // next expansion).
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

    /// Resets the OneDrive root when `service`'s sign-in state changed and it is one of the
    /// services its children are built from (#3152).
    ///
    /// The Personal / Business children carry the authentication state of the moment they were
    /// listed (the user's label and real URL, or the sign-in placeholder), so a sign-in or a
    /// sign-out leaves them stale until they are listed again. SharePoint counts too: its one
    /// authentication opens OneDrive for Business. The other cloud roots are left alone — their
    /// children do not depend on the sign-in, and a node selected while signed out asks for a
    /// sign-in anyway.
    ///
    /// The root is left collapsed, not listed again: an expanded OneDrive root of a window that
    /// did not sign in closes, the same as every cloud root does on a bookmark change
    /// ([`refresh_cloud_roots`](Self::refresh_cloud_roots)). Listing it again would query the
    /// Business drive in every open window for a tree that may never be looked at.
    ///
    /// If the tree selection is locked (#1898) on a node below the root, the reset removes the
    /// lock's target, so the lock is cleared and the tree realigned to the current location — the
    /// same as when the locked node vanishes in a diff (`restore_selection_after_diff`). Left
    /// locked, the tree would stop following the pane with the selection moved up to the root,
    /// and Enter would open the root instead of the node that was chosen.
    pub fn refresh_onedrive_root_after_auth_change(
        state: &mut WindowState,
        hwnd: HWND,
        service: ServiceType,
    ) {
        if !matches!(
            service,
            ServiceType::OneDrivePersonal | ServiceType::OneDriveBusiness | ServiceType::SharePoint
        ) {
            return;
        }
        let loses_locked_selection =
            Self::is_locked(state) && Self::selection_is_below_onedrive_root(state);
        Self::refresh_onedrive_root_children(state);
        if loses_locked_selection && Self::set_locked(state, hwnd, false) {
            super::StatusUiController::update_status_info(state);
        }
    }

    /// Whether the selected tree node is a descendant (not the root itself) of the OneDrive root,
    /// i.e. one that [`refresh_onedrive_root_children`](Self::refresh_onedrive_root_children)
    /// removes.
    fn selection_is_below_onedrive_root(state: &WindowState) -> bool {
        let od_root = VirtualPath::Physical(PathBuf::from(ONEDRIVE_ROOT_PATH));
        let Some(h_od) = Self::find_tree_item_by_virtual_path(state, &od_root) else {
            return false;
        };
        let Some(tv) = state.ui.tree_view_state.view.as_ref() else {
            return false;
        };
        let mut node = tv.selected_node().and_then(|n| tv.node_parent(n));
        while let Some(n) = node {
            if n == h_od {
                return true;
            }
            node = tv.node_parent(n);
        }
        false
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

    /// The `VirtualPath` the selection-based items of the tree's right-click menu act on (#3044):
    /// the right-clicked node while a mouse menu is open, otherwise the selected node. See
    /// [`TreeViewOperation::menu_target_node`] for why the two differ.
    ///
    /// [`TreeViewOperation::menu_target_node`]:
    ///     crate::presentation::components::specs::TreeViewOperation::menu_target_node
    pub fn get_tree_menu_target_vpath(state: &WindowState) -> Option<VirtualPath> {
        let tv = state.ui.tree_view_state.view.as_ref()?;
        let node = tv.menu_target_node()?;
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
    // A root node is a special node such as a section heading or Home, and is not a target of
    // rename.
    let Some(tree_parent) = tree_parent else {
        return false;
    };
    // Directly under a heading (drives, cloud roots, Pinned), the node's own path does not match
    // the real entity.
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

/// The tree children of a WPD device root: its storages, filtered and ordered as any expansion
/// (`TreeExpansionJob::new_for_directory`). Runs on the expansion job's thread (#3326).
///
/// **An enumeration with no storage at all is an error** (`DeviceStorageUnavailable`, #3341;
/// `DeviceUnresponsive` before), not an empty result — see
/// [`TreeController::spawn_device_root_expansion`]. It is the same error a folder below such a
/// root gets in the list, so the tree and the list give the same guidance. The check is on the raw
/// enumeration, before the visibility filter: storages hidden by a pattern are an ordinary empty
/// result.
fn device_root_children(
    fs: &dyn FileSystem,
    device: &str,
    visibility: &crate::application::visibility_filter::VisibilityFilter,
) -> Result<Vec<FileItem>, crate::domain::error::AppError> {
    let items = crate::domain::file_system::collect_directory(fs, Path::new("/"))?;
    if items.is_empty() {
        return Err(crate::domain::error::AppError::DeviceStorageUnavailable(
            device.to_string(),
        ));
    }
    let mut dirs: Vec<FileItem> = items
        .into_iter()
        .filter(|i| i.file_type.is_dir() && visibility.admits(i))
        .collect();
    dirs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(dirs)
}

#[cfg(test)]
mod tests {
    //! Verifies the application of tree-watch diffs (`apply_tree_fs_events_for_dir` from #549) and
    //! the computation of the watch target set (`desired_tree_watch_paths`, extracted in #701).
    //!
    //! Combines the stateful [`MockTreeView`](crate::tests::mocks::MockTreeView) (backed by the
    //! real data structure `TreeItemModel`) with [`MockFileSystem`] to run the diff-application
    //! logic end to end, without depending on an HWND or a real watcher. `job_manager` is `None`
    //! (asynchronous role resolution is never submitted and passes straight through).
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

    /// A directory `FileItem` (display name = the last component of the path).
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

    /// A minimal `WindowState` modeled on the pane_controller test helper. The tree view is unset
    /// (`view = None`). `job_manager` is `None`. The returned `Arc<MockFileSystem>` is the same
    /// instance as the one in `services` / `pane`, so `mark_as_dir` and the like can control the
    /// `get_item` responses.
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
                drive_cycle_seq: 0,
                drive_cycle_pending: None,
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
                queued_properties: Default::default(),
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
                info_links_notifier: Arc::new(
                    crate::application::job_manager::NoopInfoLinksNotifier,
                ),
                link_info_reader: Arc::new(crate::infrastructure::link_info::NativeLinkInfoReader),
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

    // ===== Icon colors of the children of the "Tags" section (#1771) =====

    /// Builds a tree that has only the "Tags" section, with two tags defined: red and blue.
    ///
    /// Returns `(state, heading node, svg request log, apply log)`. The logs cannot be peeked at
    /// once they are put into a `Box<dyn TreeViewOperation>`, so they are cloned before being
    /// inserted (the same style as the other observation points of `MockTreeView`).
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

    /// The icon of a child node is baked in a **different color** for each tag (#1771).
    ///
    /// When a single image was reused, this ended up with the same iIcon, and all 7 colors became
    /// the same picture.
    #[test]
    fn tag_nodes_get_one_icon_per_tag_color() {
        let (mut state, h_tag, svg_requests, applied) = tag_section_state();
        TreeController::refresh_tag_section(&mut state);

        let requests = svg_requests.lock().unwrap().clone();
        assert_eq!(
            requests.len(),
            2,
            "bakes once per tag (2 tags): {requests:?}"
        );
        assert!(
            requests
                .iter()
                .all(|(res_id, _)| *res_id
                    == crate::presentation::icon_helper::TAG_SECTION_SVG_RES_ID),
            "the price-tag picture is shared as one image: {requests:?}"
        );
        assert_eq!(
            requests[0].1,
            Some(0x00B3_261E),
            "the red tag is baked in the light effective color"
        );
        assert_eq!(
            requests[1].1,
            Some(0x001A_5FB4),
            "the blue tag is baked in the light effective color"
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
        assert_eq!(applied.len(), 2, "applies to both nodes: {applied:?}");
        assert_ne!(
            applied[0].1.index, applied[1].1.index,
            "different tags drew the same iIcon"
        );
    }

    /// **The icons are re-applied even when the order does not change** (#1771).
    ///
    /// A theme switch (`apply_theme_all` goes through this function) and a commit in the management
    /// dialog that changed only a color both pass through the early return for "the order is the
    /// same". Letting them pass straight through would leave icons baked with the old color — the
    /// `unchanged` comparison looks only at names and destinations, and the color is not part of
    /// it.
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

        // Switch to dark. Not a single tag definition (name, destination, count) moves.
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
            "nodes are not recreated (the selection would vanish)"
        );

        let requests = svg_requests.lock().unwrap().clone();
        assert_eq!(
            requests.first().map(|(_, tint)| *tint),
            Some(Some(0x00FF_8A80)),
            "not re-baked in the dark effective color: {requests:?}"
        );

        let after = applied.lock().unwrap().clone();
        assert_eq!(
            after.len(),
            before.len(),
            "re-applies to every node: {after:?}"
        );
        for (b, a) in before.iter().zip(&after) {
            assert_eq!(b.0, a.0, "applies to the same node");
            assert_ne!(
                b.1.index, a.1.index,
                "node {} still has an icon in the old color",
                b.0
            );
        }
    }

    /// High contrast does not bake a color, i.e. it returns to the plain price-tag icon (the same
    /// decision as #1771 / #1317).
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
        assert!(!requests.is_empty(), "the re-bake itself did not run");
        assert!(
            requests.iter().all(|(_, tint)| tint.is_none()),
            "a color is baked in high contrast: {requests:?}"
        );
    }

    /// Sets up the tree view from `roots` (a sequence of `(VirtualPath to register in item_map,
    /// FileItem to push onto the tree)`) and registers the node→VirtualPath of each root. The root
    /// handles are returned in input order.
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

    /// Expands `parent`, attaches `children` (i.e. marks it loaded), and registers the
    /// node→VirtualPath of each child. Returns the attached child handles in input order.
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
        // Advance the child-attachment generation, as the production populate routes (the 3 places
        // that call `set_children`) do (#1206). Omitting it leaves the generation at 0, and the
        // background-stat check test would see a state that does not exist in production: "a parent
        // with no generation".
        state.ui.tree_view_state.bump_population_generation(parent);
        handles
    }

    /// Prepares a state where `C:\p` is an expanded, loaded root with `child_items` attached as its
    /// children. Returns `(state, fs, parent handle, child handles)`.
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

    /// Returns the display names of the direct children of `parent`, in display order.
    fn child_names(state: &WindowState, parent: NodeHandle) -> Vec<String> {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.node_children(parent)
            .into_iter()
            .filter_map(|c| tv.node_text(c))
            .collect()
    }

    /// Applies one directory's worth of events with the same two-stage structure as production
    /// (#1206). The stat is done synchronously here (`collect`) instead of on a background thread,
    /// and its result is handed to the decision logic.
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

    /// A stub for assembling a `TreeNodeWatcher` without arming a real watcher
    /// (`ReadDirectoryChangesW`).
    struct StubWatch;

    impl crate::domain::watcher::DirectoryWatch for StubWatch {
        fn wait_until_armed(&self, _timeout: std::time::Duration) -> bool {
            true
        }
    }

    /// The tree side also does **not run** the per-item stat of diff application **on the UI
    /// thread** (#1206).
    ///
    /// `get_item`, which decides "is it a directory", blocks for ten-odd seconds on a network
    /// drive. With a synchronous implementation the child is already present when
    /// `handle_tree_fs_change` returns, so this can tell whether the work was moved to the
    /// background **even with the mock's fast FS**.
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
            "the stat should run in the background, so no child is added on the spot"
        );
    }

    /// A name from a tree watch that points outside the parent is neither stat-ed nor inserted: it
    /// becomes an overflow, which re-fetches the parent on the spot (#3284). Before the fix each of
    /// these was stat-ed as `C:\p` joined with the name and inserted as a child node `outside`
    /// (measured).
    #[test]
    fn tree_watch_refuses_escaping_names_with_a_refresh() {
        for name in [
            r"D:\outside",
            r"..\outside",
            "D:outside",
            r"\\srv\share\outside",
        ] {
            let (mut state, fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
            fs.mark_as_dir(Path::new("C:\\p").join(name));
            fs.set_directory_listing(PathBuf::from("C:\\p"), vec![dir_item("C:\\p\\c")]);
            state.ui.tree_watch.watchers.insert(
                PathBuf::from("C:\\p"),
                crate::presentation::windows::window_state::state::TreeNodeWatcher {
                    watcher: Box::new(StubWatch),
                    events: Arc::new(std::sync::Mutex::new(vec![FsEvent::Added(name.into())])),
                },
            );

            TreeController::handle_tree_fs_change(&mut state, HWND(std::ptr::null_mut()));

            assert_eq!(
                child_names(&state, parent),
                vec!["c"],
                "{name:?} should re-fetch the parent on the spot instead of being stat-ed"
            );
        }
    }

    /// A removal-only batch needs no stat, so it is applied on the spot instead of being sent to
    /// the background (#1206).
    ///
    /// An implementation that "sends everything to the background" turns this red. There is no
    /// reason to delay even diffs that do not touch the file system.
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

    /// Builds a batch with a single `Added(name)` directly under `dir` and notes the parent
    /// generation at that moment.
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

    /// The result of a background stat is **discarded if the child nodes were replaced during the
    /// stat** (PR#1213 review finding).
    ///
    /// Collapsing and re-expanding keeps the same node and the same path while only the children
    /// are swapped for the authoritative content. Applying a stale `Added` to that grows a node
    /// with no real entity behind it.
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

        // The children of this parent were replaced during the stat (re-expanded / re-fetched).
        state
            .ui
            .tree_view_state
            .bump_population_generation(parent_node(&state, "C:\\p"));
        let ticket =
            fs_event_stat::begin_stat(&state.ui.fs_event_stat, fs_event_stat::StatKey::Tree)
                .expect("can be taken when no stat is in progress");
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
            "the replaced children are authoritative; a stale batch must not grow a node"
        );
        assert!(
            !fs_event_stat::is_in_flight(&state.ui.fs_event_stat, fs_event_stat::StatKey::Tree),
            "the mark is lowered even when the result is discarded"
        );
    }

    /// The generation is **per parent**. Re-populating an unrelated parent must not take another
    /// parent's batch down with it (PR#1213 re-review finding). Taking it down loses the drained
    /// events and produces "an update that is never reflected unless another notification
    /// arrives".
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

        // During the stat, the children of **another parent** (a node unrelated to this result)
        // were replaced.
        state
            .ui
            .tree_view_state
            .bump_population_generation(parent_node(&state, "C:\\p\\a"));
        let ticket =
            fs_event_stat::begin_stat(&state.ui.fs_event_stat, fs_event_stat::StatKey::Tree)
                .expect("can be taken when no stat is in progress");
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
            "the batch must not be discarded by re-populating an unrelated parent"
        );
    }

    /// It must be detected even when the node is **collapsed and re-expanded** during the stat
    /// (PR#1213 third review finding).
    ///
    /// Collapsing makes `reconcile_tree_watchers` drop the generation entry together with the
    /// watch. An implementation that counts the generation again from 1 per parent returns to the
    /// original value on re-expansion (ABA) and misses **exactly the case that was meant to be
    /// detected**. Handing out a monotonic token keeps the value from repeating across lifetimes.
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
            "an expanded parent has been populated, i.e. it has a generation"
        );

        // Collapse during the stat → it leaves the watch targets, and reconcile drops the
        // generation entry along with it.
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
            "the generation of a parent that left the watch is dropped (re-expanding from this \
             state must not bring the value back)"
        );

        // Re-expand and attach the children again (the only authoritative child is "a").
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(parent);
            tv.set_children(parent, vec![dir_item("C:\\p\\a")]);
        }
        state.ui.tree_view_state.bump_population_generation(parent);

        let ticket =
            fs_event_stat::begin_stat(&state.ui.fs_event_stat, fs_event_stat::StatKey::Tree)
                .expect("can be taken when no stat is in progress");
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
            "the children after collapse and re-expand are authoritative; a stale batch must not \
             grow a node"
        );
    }

    // ---- Tuning of auto-refresh (#1375) ------------------------------------

    /// While paused, and for paths matching an exclusion pattern, tree node watches are not armed
    /// even for expanded nodes (#1375).
    ///
    /// The tree goes through a **different** decision function (`desired_tree_watch_paths`) from
    /// the list, so only this side can slip through even when the list's tests are green. The
    /// default mock FS has no watch capability, and even if an arm is attempted
    /// `tree_watch.watchers` stays empty, so "not armed" cannot be told apart; the observation is
    /// therefore made after swapping in a mock that has watch capability.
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
            "precondition: an expanded real local directory is a watch target"
        );

        state.ui.watch.toggle_paused();
        assert!(
            !expanded_parent_is_watched(&mut state),
            "not a single node is watched while paused"
        );
        state.ui.watch.toggle_paused();
        assert!(
            expanded_parent_is_watched(&mut state),
            "resuming brings it back (the decision must not be one-way)"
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
            "a node matching an exclusion pattern is not watched"
        );
    }

    /// The tree node handle of `dir`.
    fn parent_node(state: &WindowState, dir: &str) -> NodeHandle {
        TreeController::find_tree_item_by_virtual_path(state, &VirtualPath::from_string(dir))
            .expect("the node should be found")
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
            "diff application only; no fallback refresh happens"
        );
        assert_eq!(child_names(&state, parent), vec!["a", "b"]);
        // The node→VirtualPath of the inserted child is registered.
        let inserted = TreeController::find_tree_child_by_name(&state, parent, "b").unwrap();
        assert_eq!(
            state.ui.tree_view_state.item_map.get(&inserted),
            Some(&VirtualPath::from_string("C:\\p\\b"))
        );
    }

    #[test]
    fn added_file_is_ignored() {
        let (mut state, _fs, parent, _) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        // "f.txt" is not passed to mark_as_dir → get_item treats it as a file → hidden from the
        // tree.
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
        // Make get_item fail (e.g. the entry vanished right after). The collect_directory of the
        // refresh also fails and returns empty.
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
        let removed_handle = kids[0]; // "a" (handle in input order)

        let (changed, refreshed) = apply(&mut state, "C:\\p", vec![FsEvent::Removed("a".into())]);

        assert!(changed);
        assert!(refreshed.is_empty());
        assert_eq!(child_names(&state, parent), vec!["b"]);
        // The bookkeeping of the removed child is cleaned up.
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
            "not loaded, so a diff update; no refresh happens"
        );
        assert_eq!(child_names(&state, parent), vec!["b"]);
        // The handle is unchanged and item_map is updated to the new path.
        assert_eq!(
            state.ui.tree_view_state.item_map.get(&child),
            Some(&VirtualPath::from_string("C:\\p\\b"))
        );
    }

    #[test]
    fn renamed_loaded_subtree_falls_back_to_refresh() {
        let (mut state, fs, parent, kids) = parent_with_children(vec![dir_item("C:\\p\\a")]);
        let child = kids[0];
        // Make child "a" loaded (with a grandchild) → the rename becomes a fallback refresh.
        expand_and_load(&mut state, child, vec![dir_item("C:\\p\\a\\g")]);
        // The re-enumeration after the refresh returns "b".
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
        // "b" is not passed to mark_as_dir → the new name is a file → the old directory node is
        // removed.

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
        // The old name "x" is not in the tree (originally a file / not shown). The new name "b" is
        // a directory → added.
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

    // ---- apply_tree_fs_events_for_dir: Overflow / Modified / guards --------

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
        // Make the parent loaded but do not expand it → ready=false and nothing happens.
        let (mut state, fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string("C:\\p"), dir_item("C:\\p"))],
        );
        let parent = roots[0];
        // Mark it loaded with set_children but do not expand.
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

        // A directory not in item_map → the parent node is not found and the result is false.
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
        // Loaded but collapsed (not expanded) → not a watch target.
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.set_children(roots[0], vec![dir_item("C:\\p\\a")]);
        }

        let desired = TreeController::desired_tree_watch_paths(&state);
        assert!(desired.is_empty());
    }

    /// "Collapse All" (#1752) must also stop the watches of the collapsed subtree.
    ///
    /// A programmatic collapse does not send `ILVN_TREE_EXPANSION_CHANGED`, so the cleanup
    /// (`on_tree_expansion_changed`) that runs when the user presses ▶ does not come here. If it
    /// is forgotten, the directory watches of nodes that are no longer visible stay armed (#537).
    ///
    /// The default mock FS has no watch capability, and even if an arm is attempted
    /// `tree_watch.watchers` stays empty, so "not armed" cannot be told apart; the observation is
    /// therefore made after swapping in a mock that has watch capability.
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
            "precondition: the expanded parent and child are both watch targets"
        );

        TreeController::collapse_all_nodes(&mut state, hwnd);

        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            assert!(!tv.is_node_expanded(parent));
            assert!(
                !tv.is_node_expanded(child),
                "must collapse down to the grandchild level"
            );
        }
        assert!(
            state.ui.tree_watch.watchers.is_empty(),
            "watches remain after collapsing, i.e. the post-collapse cleanup was not called"
        );
    }

    #[test]
    fn desired_excludes_pseudo_and_cloud_roots() {
        let (mut state, _fs) = create_test_state();
        // A pseudo Physical (sharepoint-root://, is_absolute=false) and the cloud (GoogleDrive) are
        // not watch targets even when expanded and visible. Only the real absolute path "C:\\p"
        // is a target.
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
        // Expand and load child a (visible, expanded).
        expand_and_load(&mut state, kids[0], vec![dir_item("C:\\p\\a\\g")]);
        // Collapse the parent → a becomes invisible while keeping its expanded flag.
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.collapse_node(parent);
        }

        let desired = TreeController::desired_tree_watch_paths(&state);
        // The parent is collapsed (not expanded) and excluded; child a is invisible and excluded →
        // empty.
        assert!(desired.is_empty());
    }

    /// Expands a node and marks it loaded (with a single dummy child). For the watch target set
    /// tests.
    fn expand_and_load_marker(state: &mut WindowState, node: NodeHandle) {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.expand_node(node);
        tv.set_children(node, vec![dir_item("child")]);
    }

    // ---- collect_collapsed_sections (#659) ---------------------------------

    /// The root of a section heading (the pseudo path goes into item_map in its `Physical`
    /// representation).
    fn section_root(root_path: &str) -> (VirtualPath, FileItem) {
        (
            VirtualPath::Physical(PathBuf::from(root_path)),
            dir_item(root_path),
        )
    }

    /// Only collapsed section headings are collected. Expanded sections, and nodes that are not
    /// sections even when collapsed, are not included.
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
                // An ordinary node that is not a section. Not collected even when collapsed.
                (VirtualPath::from_string("C:\\p"), dir_item("C:\\p")),
            ],
        );
        // Expand only Pinned (Drives and C:\p stay unexpanded, i.e. collapsed).
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(roots[1]);
        }

        let collapsed = TreeController::collect_collapsed_sections(&state);

        assert_eq!(
            collapsed,
            vec![DRIVES_ROOT_PATH.to_string()],
            "only collapsed sections; the expanded pinned:// and the non-section C:\\p are excluded"
        );
    }

    // ---- collect_expanded_nodes / apply_pending_expansions (#1456) ---------

    /// Only local absolute paths that are "on the visible tree and expanded" are collected.
    ///
    /// This pins the four exclusions with a single test: collapsed, **under a collapsed parent**
    /// (invisible, but the expanded flag remains), the pseudo roots of section headings, and the
    /// cloud. Dropping the invisible one is the crux of this predicate; picking up by
    /// `is_node_expanded` alone would mean "the parent was collapsed before quitting, yet its
    /// contents open on the next launch".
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
        // Make the section heading, the UNC and the cloud root "expanded" too (they are still not
        // collected).
        expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\")]);
        expand_and_load(&mut state, roots[1], vec![dir_item(r"C:\open\a")]);
        expand_and_load(&mut state, roots[4], vec![dir_item(r"\\server\share\a")]);
        expand_and_load(
            &mut state,
            roots[5],
            vec![dir_item("gdrive://cloud-root/a")],
        );
        // Expand outer's child inner and then collapse outer → inner becomes invisible while
        // staying expanded.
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
            "the collapsed C:\\shut, the invisible C:\\outer\\inner, the section heading, the cloud and the UNC are excluded"
        );
    }

    /// Even when a node leaves the display through the instant filter (#1447), watch targets and
    /// the persistence of the expansion state keep being decided by structural visibility. The
    /// filter is a display-only layer; it did not collapse the expansion.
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

    /// When `select_node` is called on a node outside the display during filtering (#1447), the
    /// previous selection is cleared instead of being kept.
    ///
    /// Fails when: the previous selection remains (the highlight disagrees with the current
    /// location, and clicking that row does not navigate because it equals `last_selected_node`)
    /// / a node that is displayed cannot be selected even during filtering.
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
        assert_eq!(
            tv.selected_node(),
            Some(kids[0]),
            "a displayed node can be selected"
        );

        tv.select_node(kids[1]);
        assert_eq!(
            tv.selected_node(),
            None,
            "outside the display, the previous selection is cleared"
        );
    }

    /// The order is shallow first (the same depth by path order), and what exceeds the cap is
    /// dropped from the **deep side**.
    ///
    /// The order is not decoration. Restoration assumes that nodes open from the ancestors down,
    /// so putting a deep branch first and then truncating leaves a branch that has lost its
    /// ancestors, and that branch can never be reopened.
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
            "the two entries at depth 2 come first in path order, then depth 3"
        );
    }

    /// It is cut at the cap `MAX_PERSISTED_EXPANDED_NODES`.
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

    /// Saving in the middle of a restore **does not lose the previous entries that have not been
    /// opened yet** (#1456).
    ///
    /// Restoring a deep branch needs an asynchronous round trip per level. Quitting in the middle
    /// runs `WM_DESTROY` → `save_config`, so looking only at the real state of the tree makes the
    /// unrestored branches vanish permanently as "not expanded" — a breakage in which the
    /// expansion state gradually thins out each time the app is closed right after launch. It
    /// also checks that a path present in both the real state and the queue is not duplicated.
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
        // `C:\` has been opened. `C:\Users\foo` has not appeared in the tree yet (waiting for the
        // parent's children to load).
        state.ui.tree_view_state.pending_expansions = vec![
            VirtualPath::from_string(r"C:\"),
            VirtualPath::from_string(r"C:\Users\foo"),
        ];

        assert_eq!(
            TreeController::collect_expanded_nodes(&state),
            vec![r"C:\".to_string(), r"C:\Users\foo".to_string()],
            "unrestored branches are written out too; C:\\, present in both, appears only once"
        );
    }

    /// Measures the **first half** of "the parent is unloaded → have its children fetched and
    /// wait" (#1456).
    ///
    /// Without a `job_manager` the submission is a complete no-op, and the test stays green even
    /// if the assembly of `loads` and the submission loop are removed. In production that breaks
    /// as "the restore stops forever at the first unloaded parent" (no completion notification
    /// arrives, so apply is never called again).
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
            "the fetch of the parent's children was not submitted"
        );
    }

    /// A load that has already been submitted (is running) is **not resubmitted** (#1456).
    ///
    /// `submit_tree_expansion` replaces the preceding job after `request_cancel`, so resubmitting
    /// on every apply makes running enumerations crush each other when the queue has several
    /// entries at the same depth (a restore where siblings had each been expanded). Moreover the
    /// synchronous I/O of the canceled side runs to the end before being discarded, so the slower
    /// the path, the later the restore.
    #[test]
    fn apply_pending_expansions_does_not_resubmit_a_load_already_in_flight() {
        let (mut state, roots) = pending_expansion_with_unloaded_parent();
        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));
        let first = state.ui.tree_view_state.in_flight_expansions[&roots[0]];

        // The queue stays as it is (the parent does not become loaded yet), so the next apply
        // tries to submit the same parent again.
        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert_eq!(
            state.ui.tree_view_state.in_flight_expansions[&roots[0]], first,
            "the running job was replaced (i.e. it was canceled and resubmitted)"
        );
    }

    /// In a round that drops a parent, **the descendants that became unreachable are dropped
    /// too** (PR#1995 review P2).
    ///
    /// If the decision material is held as a snapshot taken at the start of the scan, the
    /// children remain even though the parent was dropped in the same round. Nobody submits a load
    /// for the remaining children, so no completion that would call apply arrives either, and they
    /// stay in the queue forever — `collect_expanded_nodes` saves the queue along with the rest,
    /// so they also remain in the config and eat into the 200-entry cap.
    ///
    /// **Placing a grandchild is the crux.** With a single-pass implementation, the grandchild
    /// sees "its child is still in the queue" and stays.
    #[test]
    fn apply_pending_expansions_drops_the_descendants_of_an_unreachable_parent() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\"), dir_item(r"C:\"))],
        );
        // `C:\` is loaded. But there is no `Gone` among its children.
        expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\Users")]);
        state.ui.tree_view_state.pending_expansions = vec![
            VirtualPath::from_string(r"C:\Gone"),
            VirtualPath::from_string(r"C:\Gone\Child"),
            VirtualPath::from_string(r"C:\Gone\Child\Deep"),
        ];

        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            state.ui.tree_view_state.pending_expansions.is_empty(),
            "a branch that cannot be reached remains in the queue: {:?}",
            state.ui.tree_view_state.pending_expansions
        );
    }

    /// The fetch of children is submitted with **the node's own path** (a secondary defect found
    /// in the PR#1995 real-machine verification).
    ///
    /// The lookup is case-insensitive, so the spelling in the queue (from the config) and the
    /// spelling of the real node can disagree. If the string used for the lookup is passed to the
    /// enumeration as it is, the returned children land in `item_map` with that spelling, and the
    /// foreign spelling trails into both the save and the URL-following check (exact match).
    ///
    /// The submission route itself is asynchronous and needs an HWND, so it cannot be peeked at
    /// from here (the completion notification is discarded). The structure of **re-fetching at
    /// submission time** removes the caller's room to choose the spelling, and this test pins that
    /// the re-fetch returns the real node's spelling. The real route is measured by real-machine
    /// verification.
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
            "must return the node's own spelling, not the spelling used for the lookup"
        );
    }

    /// Local paths are matched by **Windows identity** (ordinal, case-insensitive) (PR#1995
    /// review P2).
    ///
    /// `expanded_tree_nodes` is exposed in a form that can be written by hand, so `c:\work` can be
    /// written, and a rename that changes only the case can also happen after the previous exit.
    /// With an exact spelling match neither the node nor the parent is found, it is dropped from
    /// the queue, and **the expansion of that branch is silently lost**.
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
        // Only the spelling on the config side differs. The tree has `C:\` / `C:\Work`.
        state.ui.tree_view_state.pending_expansions = vec![
            VirtualPath::from_string(r"c:\"),
            VirtualPath::from_string(r"c:\work"),
        ];

        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(tv.is_node_expanded(roots[0]), "C:\\ was not opened by c:\\");
        assert!(
            tv.is_node_expanded(work[0]),
            "C:\\Work was not opened by c:\\work"
        );
        assert!(
            state.ui.tree_view_state.pending_expansions.is_empty(),
            "entries with a different spelling remain in the queue (the config would be duplicated on the next save)"
        );
    }

    /// **A restore is not started from URL following** (regression guard for the #1456
    /// real-machine failure).
    ///
    /// `sync_tree_to_current` also runs from the initial enumeration of `WM_CREATE`
    /// (`apply_initial_listing` → `apply_items_to_pane` → `PanelHost::url_changed`). Submitting a
    /// child load from there makes the completion notification get discarded with HWND=0, and the
    /// entry left in `in_flight_expansions` blocks later resubmissions. On the real machine it
    /// stalled at "the expansion mark of `C:\` is set but there are 0 children".
    #[test]
    fn syncing_the_tree_does_not_start_the_restore() {
        let (mut state, _roots) = pending_expansion_with_unloaded_parent();

        TreeController::sync_tree_with_current_path(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            state.ui.tree_view_state.in_flight_expansions.is_empty(),
            "a child load was submitted from following (before the HWND is fixed the completion notification is discarded)"
        );
        assert_eq!(
            state.ui.tree_view_state.pending_expansions.len(),
            1,
            "the queue stays untouched until the startup entry point"
        );
    }

    /// The startup entry point begins by **discarding the dead submission records of the
    /// `WM_CREATE` phase** (#1456).
    ///
    /// In a session whose current location was restored to a deep place, the submission of the
    /// ancestor chain during `WM_CREATE` has already filled `in_flight_expansions`. Its completion
    /// notification is discarded with HWND=0 and never arrives, so starting with the ledger kept
    /// makes the "do not resubmit a running one" guard block the restore of that branch forever.
    #[test]
    fn starting_the_restore_discards_the_pre_hwnd_submissions() {
        let (mut state, roots) = pending_expansion_with_unloaded_parent();
        // Imitate a submission from the `WM_CREATE` phase. This completion never arrives.
        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));
        let stale = state.ui.tree_view_state.in_flight_expansions[&roots[0]];

        TreeController::start_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        let fresh = state.ui.tree_view_state.in_flight_expansions[&roots[0]];
        assert_ne!(
            fresh, stale,
            "the submission record that never arrives remains, and the child load was not resubmitted"
        );
    }

    /// **Resetting a node to unloaded drops its listing that is still running** (#3152). The
    /// completion carries the children of the state before the reset (a OneDrive root listed
    /// before a sign-in or sign-out elsewhere); with the JobId left registered it would be attached
    /// to the reset node, and the entry would keep `apply_pending_expansions` from listing it
    /// again.
    #[test]
    fn collapsing_to_unloaded_drops_the_running_listing() {
        let (mut state, roots) = pending_expansion_with_unloaded_parent();
        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));
        let running = state.ui.tree_view_state.in_flight_expansions[&roots[0]];

        TreeController::collapse_to_unloaded(&mut state, roots[0]);
        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&roots[0]),
            "the running listing is still registered"
        );

        TreeController::handle_tree_expansion_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            roots[0] as isize,
            running,
            Ok(vec![dir_item(r"C:\__nextfiler_1456__\stale")]),
        );
        let tree = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(
            tree.node_children(roots[0]).is_empty() && !tree.is_node_loaded(roots[0]),
            "the completion from before the reset was attached"
        );
    }

    /// Builds, **with a real job manager**, the state where "the parent is in the tree but not
    /// loaded" and one entry remains in the queue. A nonexistent path is used because only the
    /// submission itself needs to be observed, not the enumeration result.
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

    /// Nodes that are already in the tree are opened fully, from the ancestors to the leaf, in a
    /// single call.
    ///
    /// `item_map` holds every node regardless of the expansion state, so the queue is settled in
    /// one pass.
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
        // Collapse everything to build the initial state of the restore (the nodes exist but are
        // not expanded).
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

        assert!(expanded, "true because at least one was opened");
        assert!(
            state.ui.tree_view_state.pending_expansions.is_empty(),
            "everything is settled, so the queue is empty"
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

    /// While the parent is unloaded, the entry stays in the queue (it is called again by the
    /// completion notification when the children arrive).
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

        assert!(!expanded, "nothing has been opened yet");
        assert_eq!(
            state.ui.tree_view_state.pending_expansions,
            vec![VirtualPath::from_string(r"C:\Users")],
            "it waits because the parent C:\\ is unloaded"
        );
    }

    /// **Stop condition 1**: if the parent is loaded but the child is not there, that folder no
    /// longer exists.
    ///
    /// If it is not dropped here, the load of the same parent is resubmitted and awaited over and
    /// over, forever.
    #[test]
    fn apply_pending_expansions_drops_the_entry_when_the_loaded_parent_has_no_such_child() {
        let (mut state, _fs) = create_test_state();
        let roots = install_view(
            &mut state,
            vec![(VirtualPath::from_string(r"C:\"), dir_item(r"C:\"))],
        );
        // C:\ is loaded. But its only child is Users, and the awaited Gone is not there.
        expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\Users")]);
        state.ui.tree_view_state.pending_expansions = vec![VirtualPath::from_string(r"C:\Gone")];

        TreeController::apply_pending_expansions(&mut state, HWND(std::ptr::null_mut()));

        assert!(
            state.ui.tree_view_state.pending_expansions.is_empty(),
            "a vanished folder is dropped from the queue"
        );
    }

    /// **Stop condition 2**: if the parent is in neither the tree nor the queue, the entry is
    /// unreachable and is dropped.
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
            "the parent C:\\Users is in neither the tree nor the queue"
        );
    }

    /// If several nodes share the same path, **all of them** are opened.
    ///
    /// The same folder can appear in both the Pinned section and the real hierarchy (#657), and
    /// choosing only one makes the result depend on "which one appeared in the tree first at
    /// startup" (the pinned child exists from construction, but the real-hierarchy side waits for
    /// an asynchronous load).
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
        // The same `C:\work` appears both directly under Pinned and in the real hierarchy.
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
        assert!(
            tv.is_node_expanded(pinned[0]),
            "the pinned side is opened too"
        );
        assert!(
            tv.is_node_expanded(real[0]),
            "the real-hierarchy side is opened too"
        );
    }

    /// **Switching tabs does not collapse the expansion state** (regression guard for the
    /// premise of #1456).
    ///
    /// The tree is a single view shared by the window, and the only tree-side entry point that a
    /// tab switch goes through is `TreeViewPanel::on_url_changed` →
    /// [`TreeController::sync_tree_with_current_path`]. That this only ever **opens** ancestors is
    /// the basis of "it stays open even after switching", so this pins that the existing
    /// expansion remains even when the tree follows the path of another tab.
    ///
    /// The actual tab switch (`activate_tab` / `on_tab_selected`) needs a Win32 window and is not
    /// driven here. What is pinned is the behavior of the **tree-side entry point** that the
    /// switch calls.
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
        // Build the state where tab 1 is opened down to C:\work\deep.
        let work = expand_and_load(&mut state, roots[0], vec![dir_item(r"C:\work")]);
        expand_and_load(&mut state, work[0], vec![dir_item(r"C:\work\deep")]);
        let before = TreeController::collect_expanded_nodes(&state);
        assert_eq!(before, vec![r"C:\".to_string(), r"C:\work".to_string()]);

        // Add tab 2 (another drive), make it active, and let the tree follow.
        let pane = &mut state.ui.pane_manager.panes[0];
        let tab = pane.add_tab(VirtualPath::from_string(r"D:\"));
        pane.switch_tab(tab);
        TreeController::sync_tree_with_current_path(&mut state, HWND(std::ptr::null_mut()));

        assert_eq!(
            TreeController::collect_expanded_nodes(&state),
            before,
            "the expansion on the C:\\ side remains as it is even after switching to another tab"
        );
    }

    /// The following-side contract of the tree selection lock (#1898). Uses a tree with `C:\`
    /// (i.e. the current location of the test state) and `D:\` as roots.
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

        /// Switches the active tab to a new tab at `D:\` and goes through the tree-side following
        /// entry point (`TreeViewPanel::on_url_changed`).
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

        /// While locked, the tree does not follow pane navigation.
        ///
        /// **Fails when**: the guard of `TreeViewPanel::on_url_changed` is missing (every pane
        /// move pulls the locked selection back to the current location). As a control, it also
        /// checks on an unlocked tree that the same entry point does move the selection — measuring
        /// "does not move" through an entry point that never moves proves nothing.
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
                "while locked, the selection should stay on C:\\ even after moving to D:\\"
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
                "control: when not locked, the same entry point follows to D:\\"
            );
        }

        /// Unlocking realigns to the current location. It returns from the `D:\` selected while
        /// locked to the current `C:\`.
        ///
        /// **Fails when**: `set_locked(false)` does not realign (it returns to normal operation
        /// with "selection = current location" still broken).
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
            assert_eq!(
                selected(&state),
                Some(roots[0]),
                "should return to the current location C:\\"
            );
        }

        /// `toggle_lock` toggles only while the tree is shown, and after toggling it writes "Tree
        /// locked" to the status bar. If the tree is hidden it does nothing.
        ///
        /// **Fails when**: the lock is set on a hidden tree (execution from `[keybindings]` does
        /// not look at `enabled`, so a re-shown tree appears locked without being realigned) / the
        /// status bar is not rewritten after toggling.
        #[test]
        fn toggle_lock_needs_a_visible_tree_and_updates_the_status_bar() {
            use crate::presentation::windows::window_state::status_ui_controller::take_last_part0_write;

            crate::tests::i18n::init_i18n();
            let (mut state, _roots) = two_drives();
            state.ui.layout_state.show_tree_view = false;
            TreeController::toggle_lock(&mut state, HWND(std::ptr::null_mut()));
            assert!(
                !TreeController::is_locked(&state),
                "the lock is not set on a hidden tree"
            );

            state.ui.layout_state.show_tree_view = true;
            let _ = take_last_part0_write();
            TreeController::toggle_lock(&mut state, HWND(std::ptr::null_mut()));
            assert!(TreeController::is_locked(&state));
            let written = take_last_part0_write().expect("the status bar should be rewritten");
            assert!(
                written.contains(&crate::fl!("status-tree-locked")),
                "the locked section should appear: {written}"
            );

            TreeController::toggle_lock(&mut state, HWND(std::ptr::null_mut()));
            assert!(!TreeController::is_locked(&state));
            let written = take_last_part0_write().expect("it should be rewritten on unlock too");
            assert!(!written.contains(&crate::fl!("status-tree-locked")));
        }

        /// Rebuilding the tree model releases the lock. The rebuild discards the locked selected
        /// node along with everything else, so if the lock stayed, both Enter and the commands
        /// that target the tree would do nothing on a tree with no selection.
        #[test]
        fn rebuilding_the_tree_releases_the_lock() {
            let (mut state, _roots) = two_drives();
            state.ui.tree_view_state.locked = true;

            crate::presentation::windows::main_window_initializer::MainWindowInitializer::rebuild_tree_roots(
                &mut state,
            );

            assert!(!TreeController::is_locked(&state));
        }

        /// If the selected node vanishes in diff application, while locked the lock is released
        /// and the tree is realigned to the current location.
        ///
        /// **Fails when**: the following side (`sync_tree_with_current_path`) is called while
        /// still locked — the lock stays set while only the selection moves to the current
        /// location.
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
                "the lock is released when the target vanishes"
            );
            assert_eq!(
                selected(&state),
                Some(roots[0]),
                "realigns to the current location C:\\"
            );
        }

        /// Setting the lock discards a suspended follow. If it were kept, following would resume
        /// when the children arrive and steal the locked selection. `set_locked` with the same
        /// value does nothing and returns `false`.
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

    /// Hangs `C:\` (i.e. the current location of the test state) directly under the `drives://`
    /// section and builds the state where **the section stays collapsed**. The difference between
    /// the two entry points of #1752 shows up here.
    fn collapsed_section_with_current_drive() -> (WindowState, NodeHandle) {
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(&mut state, vec![section_root(DRIVES_ROOT_PATH)]);
        let section = roots[0];
        // Attach the child (i.e. mark it loaded), but do not expand the section itself.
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

    /// Navigation following does not open a section heading (#659). It is an existing contract
    /// that keeps the persisted collapse state from being overwritten; if this changes, "Drives"
    /// opens at every startup.
    #[test]
    fn sync_leaves_a_collapsed_section_alone() {
        let (mut state, section) = collapsed_section_with_current_drive();

        TreeController::sync_tree_with_current_path(&mut state, HWND(std::ptr::null_mut()));

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(
            !tv.is_node_expanded(section),
            "opening a section by navigation overwrites the collapse setting of #659 every time"
        );
    }

    /// "Expand to Current Folder" (#1752) opens the section heading too.
    ///
    /// **If this is made the same as the following side, it no longer pairs with "Collapse
    /// All"** — the expansion mark is set on the ancestor `C:\` but the section stays collapsed,
    /// so nothing happens on screen (confirmed on a real machine).
    #[test]
    fn reveal_opens_a_collapsed_section() {
        let (mut state, section) = collapsed_section_with_current_drive();

        TreeController::reveal_current_path(&mut state, HWND(std::ptr::null_mut()));

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(
            tv.is_node_expanded(section),
            "unless the section is opened, the current `C:\\` stays invisible"
        );
    }

    /// It is empty when every section is expanded (i.e. "no collapsed sections" is saved to the
    /// config).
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

    /// Returns empty when the tree view is unset (so that the caller does not confuse this with
    /// "all expanded", the `save_config` side checks `view.is_some()` before saving).
    #[test]
    fn collect_collapsed_sections_without_view_is_empty() {
        let (state, _fs) = create_test_state();
        assert!(state.ui.tree_view_state.view.is_none());
        assert!(TreeController::collect_collapsed_sections(&state).is_empty());
    }

    // ---- hidden sections (#2999) --------------------------------------------

    fn config_hiding(roots: &[&str]) -> crate::domain::config::AppConfig {
        let mut config = crate::domain::config::AppConfig::default();
        config.window.hidden_tree_sections = Some(roots.iter().map(|s| s.to_string()).collect());
        config
    }

    /// The hidden set keeps only real sections, in `section_specs()` order, whatever the order
    /// and the noise in the config.
    ///
    /// **Fails when**: an unknown entry (a typo) counts as a hidden section — it would make every
    /// save rebuild the tree — or the order follows the config, so the same set written in another
    /// order would look like a change.
    #[test]
    fn hidden_section_roots_keeps_only_sections_in_registry_order() {
        use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
        use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;

        let config = config_hiding(&[DEVICES_ROOT_PATH, "nosuch://", WSL_ROOT_PATH]);

        assert_eq!(
            TreeController::hidden_section_roots(&config),
            vec![WSL_ROOT_PATH, DEVICES_ROOT_PATH]
        );
    }

    /// A settings change asks for a rebuild only when the hidden set differs from the one the
    /// tree was built with (#2999).
    ///
    /// **Fails when**: the comparison misses a change (the tree keeps showing a section the user
    /// just hid) or reports one when nothing changed (every save collapses the tree).
    #[test]
    fn hidden_sections_changed_compares_with_the_applied_set() {
        use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        assert!(!TreeController::hidden_sections_changed(
            &state,
            &crate::domain::config::AppConfig::default()
        ));
        assert!(TreeController::hidden_sections_changed(
            &state,
            &config_hiding(&[WSL_ROOT_PATH])
        ));

        state.ui.tree_view_state.hidden_sections = vec![WSL_ROOT_PATH];
        assert!(!TreeController::hidden_sections_changed(
            &state,
            &config_hiding(&[WSL_ROOT_PATH, "nosuch://"])
        ));
        assert!(TreeController::hidden_sections_changed(
            &state,
            &crate::domain::config::AppConfig::default()
        ));
    }

    /// A settings change asks for a rebuild only when `[tags] enabled` differs from the value the
    /// tree was built with (#3031).
    ///
    /// **Fails when**: turning tags off or on is missed (the Tags section stays, or does not come
    /// back, until a restart) or reported when nothing changed (every save collapses the tree).
    #[test]
    fn tags_enabled_changed_compares_with_the_applied_state() {
        let tags_off = || {
            let mut config = crate::domain::config::AppConfig::default();
            config.tags = Some(crate::domain::config::TagConfig {
                enabled: Some(false),
            });
            config
        };

        let (mut state, _fs) = create_test_state();
        assert!(!TreeController::tags_enabled_changed(
            &state,
            &crate::domain::config::AppConfig::default()
        ));
        assert!(TreeController::tags_enabled_changed(&state, &tags_off()));

        state.ui.tree_view_state.tags_disabled = true;
        assert!(!TreeController::tags_enabled_changed(&state, &tags_off()));
        assert!(TreeController::tags_enabled_changed(
            &state,
            &crate::domain::config::AppConfig::default()
        ));
    }

    /// The rebuild condition of a settings change includes each of its inputs (#3031).
    ///
    /// **Fails when**: a check is dropped from `tree_roots_need_rebuild` — then turning tags off,
    /// hiding a section or enabling a cloud service leaves the tree stale until a restart — or
    /// when an unchanged config asks for a rebuild (every save collapses the tree, #639).
    #[test]
    fn tree_roots_need_rebuild_covers_every_input() {
        use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        install_view(&mut state, vec![]);
        let base = crate::domain::config::AppConfig::default();
        assert!(!TreeController::tree_roots_need_rebuild(&state, &base));

        let mut tags_off = base.clone();
        tags_off.tags = Some(crate::domain::config::TagConfig {
            enabled: Some(false),
        });
        assert!(
            TreeController::tree_roots_need_rebuild(&state, &tags_off),
            "turning tags off"
        );
        assert!(
            TreeController::tree_roots_need_rebuild(&state, &config_hiding(&[WSL_ROOT_PATH])),
            "hiding a section"
        );
        let mut dropbox_on = base.clone();
        dropbox_on.dropbox = Some(crate::domain::config::DropboxConfig {
            client_id: None,
            enabled: Some(true),
        });
        assert!(
            TreeController::tree_roots_need_rebuild(&state, &dropbox_on),
            "enabling a cloud service"
        );
    }

    /// With Cloud hidden, an enabled service whose root is absent is the expected state, not a
    /// change; with Cloud shown it is a change (#2999 / #639).
    ///
    /// **Fails when**: the comparison ignores the hidden Cloud section — then every settings save
    /// (even a theme change) rebuilds and collapses the tree while Cloud is hidden.
    #[test]
    fn cloud_roots_changed_respects_a_hidden_cloud_section() {
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        install_view(&mut state, vec![]);
        let mut config = config_hiding(&[CLOUD_ROOT_PATH]);
        config.dropbox = Some(crate::domain::config::DropboxConfig {
            client_id: None,
            enabled: Some(true),
        });

        assert!(
            !TreeController::cloud_roots_changed(&state, &config),
            "hidden Cloud: no service root is expected"
        );

        config.window.hidden_tree_sections = None;
        assert!(
            TreeController::cloud_roots_changed(&state, &config),
            "shown Cloud: the enabled Dropbox root is missing"
        );
    }

    /// Saving keeps the collapsed entry of a hidden section, and drops the entries of sections
    /// that are shown (their state is read from the tree) (#2999).
    ///
    /// **Fails when**: a hidden section loses its collapsed state on save (showing it again brings
    /// it back expanded), or a stale entry of a shown section survives and overrides the tree.
    #[test]
    fn collapsed_state_of_hidden_section_survives_save() {
        use crate::infrastructure::cloud_root_filesystem::CLOUD_ROOT_PATH;
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
        use crate::infrastructure::wsl_root_filesystem::WSL_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        let roots = install_view(&mut state, vec![section_root(DRIVES_ROOT_PATH)]);
        {
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            tv.expand_node(roots[0]);
        }
        state.ui.tree_view_state.hidden_sections = vec![WSL_ROOT_PATH];
        let previous = vec![
            WSL_ROOT_PATH.to_string(),
            DRIVES_ROOT_PATH.to_string(),
            CLOUD_ROOT_PATH.to_string(),
        ];

        let saved = TreeController::collapsed_sections_to_save(&state, Some(&previous));

        assert_eq!(saved, vec![WSL_ROOT_PATH.to_string()]);
    }

    /// Opening a path inside a hidden section neither creates its nodes nor starts a load
    /// (#2999).
    ///
    /// **Fails when**: following the current location re-creates the hidden heading or one of
    /// its children, or starts loading children under an unrelated node.
    #[test]
    fn sync_into_hidden_section_creates_no_node() {
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;

        let (mut state, _fs) = create_test_state();
        install_view(&mut state, vec![section_root(DRIVES_ROOT_PATH)]);
        let before = state.ui.tree_view_state.item_map.len();
        for path in [
            r"\\wsl.localhost\Ubuntu\home",
            "wpd://Phone/DCIM",
            "sync://",
        ] {
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(VirtualPath::from_string(path));

            TreeController::sync_tree_with_current_path(&mut state, HWND(std::ptr::null_mut()));

            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            assert_eq!(tv.root_nodes().len(), 1, "{path}: no root is added");
            assert_eq!(
                state.ui.tree_view_state.item_map.len(),
                before,
                "{path}: no node is registered"
            );
            assert!(
                state.ui.tree_view_state.in_flight_expansions.is_empty(),
                "{path}: no child load is started"
            );
        }
    }

    /// Whether in-place renaming in the tree (#1050) is allowed. Only nodes of real directories
    /// are eligible, and every pseudo node is rejected. The point is that **a pinned item holds
    /// the path of a real folder**, so the path alone cannot tell it apart from a real-hierarchy
    /// node, and it can be told apart only by its parent on the tree (`pinned://`).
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

        // (node, parent on the tree, whether it can be renamed, description)
        let cases: Vec<(VirtualPath, Option<VirtualPath>, bool, &str)> = vec![
            (
                physical(PINNED_ROOT_PATH),
                None,
                false,
                "a section heading is a root node and not a rename target",
            ),
            (
                physical("C:\\"),
                Some(physical(DRIVES_ROOT_PATH)),
                false,
                "a drive sits directly under the \"Drives\" section",
            ),
            (
                gdrive(&["root"]),
                Some(physical(CLOUD_ROOT_PATH)),
                false,
                "the root of a cloud service sits directly under the \"Cloud Drives\" section",
            ),
            (
                physical(ONEDRIVE_ROOT_PATH),
                Some(physical(CLOUD_ROOT_PATH)),
                false,
                "a cloud pseudo root is not allowed either",
            ),
            (
                physical("C:\\Users\\me\\Documents"),
                Some(physical(PINNED_ROOT_PATH)),
                false,
                "a pinned item has a real path but is rejected by its parent on the tree",
            ),
            (
                VirtualPath::Shell("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string()),
                Some(physical("C:\\")),
                false,
                "the shell namespace (Recycle Bin) cannot be renamed",
            ),
            (
                physical("C:\\dir\\sub"),
                Some(physical("C:\\dir")),
                true,
                "a folder in the real hierarchy is a target",
            ),
            (
                gdrive(&["root", "folder"]),
                Some(gdrive(&["root"])),
                true,
                "a folder under a cloud root is a target too",
            ),
            (
                physical("C:\\dir\\sub"),
                None,
                false,
                "a node with no parent on the tree (placed as a root) is not a target",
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

    /// The allowed/not-allowed decision from the selected node (#1050). Even for the same real
    /// folder, it is not a target when the selected node is under the Pinned section.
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

        // (node to select, whether it is a target, description)
        let cases: &[(NodeHandle, bool, &str)] = &[
            (roots[0], false, "the heading itself is not a target"),
            (pinned[0], false, "under Pinned: not a target (same path)"),
            (real[0], true, "same folder in real hierarchy: target"),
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

    // ---- Structural decision for pin nodes and deletion (#1755) ------------

    /// Builds a tree that has one entry directly under the "Pinned" section and the same folder
    /// in the real hierarchy (#1755).
    ///
    /// Returns `(state, pin manager, dialog observation, section heading, pin node,
    /// real-hierarchy node)`. The same folder that is pinned is also visible in the real
    /// hierarchy — the vpath in `item_map` is **the same for both**, so this creates the
    /// situation where only the structure can tell them apart.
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

    /// The decision for a pin node is made by **structure** (is it directly under the `pinned://`
    /// section) (#1755).
    ///
    /// The vpath in `item_map` is the real vpath of the referent, so when the same folder also
    /// appears in the real hierarchy the vpath alone cannot tell them apart. The same 3 cases as
    /// [`renamable_selected_tree_node_rejects_pinned_entry`] are pinned on the side of the
    /// predicate shared by the context menu and deletion (#1753).
    #[test]
    fn is_pinned_section_node_distinguishes_the_record_from_the_real_folder() {
        let (state, _mgr, _dialogs, section, pinned, real) = pinned_and_real_tree();

        // (node, whether it is a pin node, description)
        let cases: &[(NodeHandle, bool, &str)] = &[
            (pinned, true, "directly under Pinned: a pin node"),
            (real, false, "same real-hierarchy folder: not a pin"),
            (section, false, "the heading itself: not a pin node"),
        ];
        for (node, expected, why) in cases {
            assert_eq!(
                TreeController::is_pinned_section_node(&state, *node),
                *expected,
                "{why}"
            );
        }
    }

    /// The decision for a drive row is also made by **structure** (is it directly under the
    /// `drives://` section) (#1495). The same drive root pinned, and the heading itself, are false
    /// even when the vpath is the same.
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
            (drives[0], true, "the drive row directly under drives://"),
            (
                pinned[0],
                false,
                "the same E:\\ directly under pinned:// is not a drive row",
            ),
            (roots[1], false, "the heading itself is not a drive row"),
        ];
        for (node, expected, why) in cases {
            assert_eq!(
                TreeController::is_drives_section_node(&state, *node),
                *expected,
                "{why}"
            );
        }
    }

    /// `Delete` on a pin node in the tree **unpins** it and does not remove the real folder it
    /// refers to (#1755). When the same folder in the real hierarchy is selected, it proceeds to
    /// deleting the real entity as before.
    ///
    /// Before the fix, the former also proceeded to deleting the real entity
    /// (`get_tree_selected_vpath` returns the real vpath of the referent, from which the real FS is
    /// resolved and the read-only guard is also passed). Rename already excludes the same mix-up
    /// via `is_renamable_tree_node`, and only deletion had missed it.
    #[test]
    fn deleting_a_pinned_tree_node_unpins_while_the_real_folder_still_deletes() {
        // (how to pick the node to select, whether the pin remains, the names shown in the
        // confirmation dialog, description)
        type Pick = fn(NodeHandle, NodeHandle) -> NodeHandle;
        let cases: &[(Pick, bool, &[&str], &str)] = &[
            (
                |pinned, _real| pinned,
                false,
                &[],
                "a pin node is only unpinned — no confirmation for deleting the real entity either",
            ),
            (
                |_pinned, real| real,
                true,
                &["sub"],
                "the same folder in the real hierarchy deletes the real entity as before",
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

            // Look at the confirmation dialog first — once it has asked "delete?", the code is
            // already on the path that removes the real entity (before the fix, a pin node came
            // here).
            assert_eq!(
                *dialogs.delete_confirm_names.lock().unwrap(),
                confirmed
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect::<Vec<_>>(),
                "confirmation dialog: {why}"
            );
            assert_eq!(
                !mgr.to_vec().is_empty(),
                *pin_remains,
                "whether the pin remains: {why}"
            );
        }
    }

    // ---- Drag-and-drop reordering of pins (#1899) ---------------------------

    /// A tree where 3 pins are attached to the Pinned section in a **fixed order**, and the
    /// **same folder** as one of them also appears in the real hierarchy (#1899).
    /// Returns `(state, mgr, section, the 3 pins, the same folder that appeared in the real
    /// hierarchy)`.
    ///
    /// Placing the same folder in the real hierarchy too is the crux. What a pin node's `item_map`
    /// holds is the **real vpath of the referent**, so deciding by URL alone would let a reorder
    /// succeed even on a row of the real hierarchy (the reason #1755 introduced the structural
    /// decision `is_pinned_section_node`).
    ///
    /// The children are attached with `set_children_ordered`, the same as production
    /// (`build_tree_roots`). With `set_children` they are re-sorted by name, the registration
    /// order (`c`, `a`, `b`) and the display order disagree, and the test does not hold.
    ///
    /// The mock's `node_half_at` reads coordinates with **1 row = 2 units** (`y / 2` is the
    /// display index, `y % 2` is whether it is the lower half). The visible rows are
    /// `0:section / 1:c / 2:a / 3:b / 4:C:\pin / 5:C:\pin\a (real hierarchy)`.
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

        // Also place the **same folder** as pin `a` in the real hierarchy (one row to measure the
        // structural decision).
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

    /// The display order directly under the Pinned section (the text of the nodes).
    fn pin_row_names(state: &WindowState, section: NodeHandle) -> Vec<String> {
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        tv.node_children(section)
            .into_iter()
            .filter_map(|c| tv.node_text(c))
            .collect()
    }

    /// The last segments of the pin list (canonical URLs). It only makes the order of `mgr` easier
    /// to read.
    fn pin_order(
        mgr: &crate::application::pinned_folder_manager::PinnedFolderManager,
    ) -> Vec<String> {
        mgr.to_vec()
            .iter()
            .map(|u| u.rsplit('/').next().unwrap_or(u).to_string())
            .collect()
    }

    /// Grabbing a pin in the tree and dropping it above or below another pin makes a
    /// **reorder** (#1899).
    ///
    /// A pin is a registration record, not the folder it refers to (the same vocabulary as #1755,
    /// where `Delete` is an unpin), so no transfer is submitted and only the order in the config
    /// moves. It checks the config, the tree and the expansion state all at once — if any one of
    /// them is left behind, it becomes either "only the tree moves and it reverts on the next
    /// launch" or "the expansion collapses every time it is reordered".
    #[test]
    fn dragging_a_pin_onto_another_pin_reorders_instead_of_transferring() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        // (registration-order index of the grabbed pin, drop y, expected order, description).
        // 1 row = 2 units, and the visible rows are `0:heading 1:c 2:a 3:b`.
        let cases: &[(usize, i32, [&str; 3], &str)] = &[
            (0, 5, ["a", "c", "b"], "lower half: goes after the row"),
            (2, 2, ["b", "c", "a"], "upper half: goes before the row"),
            (0, 7, ["a", "b", "c"], "last row's lower half: to the end"),
            (
                0,
                3,
                ["c", "a", "b"],
                "the lower half of its own row does not move (the insertion line shows but nothing happens)",
            ),
        ];

        for (grabbed, y, expected, why) in cases {
            let (mut state, mgr, section, pins, _real) = pinned_reorder_tree();
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            let grabbed_node = pins[*grabbed];
            let grabbed_path = ["C:\\pin\\c", "C:\\pin\\a", "C:\\pin\\b"][*grabbed];
            {
                let tv = state.ui.tree_view_state.view.as_ref().unwrap();
                // The real view single-selects the grabbed row at the time of `DragDetect`.
                tv.select_node(grabbed_node);
                // Expand it — to check that it is not collapsed by the reorder.
                tv.expand_node(grabbed_node);
            }
            assert!(
                FileOperationController::arm_pinned_drag(&mut state, view),
                "a drag that grabbed a pin node is armed: {why}"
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

            assert!(handled, "takes on the reorder: {why}");
            assert_eq!(pin_order(&mgr), *expected, "order in the config: {why}");
            assert_eq!(
                pin_row_names(&state, section),
                *expected,
                "order in the tree: {why}"
            );
            assert!(
                state
                    .ui
                    .tree_view_state
                    .view
                    .as_ref()
                    .unwrap()
                    .is_node_expanded(grabbed_node),
                "the expansion state of the moved pin remains: {why}"
            );
            assert!(
                state.ui.current_op_label.is_none(),
                "no transfer is submitted (the real entity is not moved): {why}"
            );
        }
    }

    /// Only a **drag that grabbed a pin** becomes a reorder (#1899).
    ///
    /// Dragging a local pin is an OLE drag of `CF_HDROP`, so it **cannot be told apart by the data
    /// alone** from a drag that brought the same folder from Explorer. The decision rests with the
    /// arming at the drag start point. If the arming fails to be dismissed, an external drag made
    /// while a pin is still selected turns into a reorder.
    #[test]
    fn only_an_armed_pin_drag_reorders() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        // (whether to arm, description)
        let cases: &[(bool, &str)] = &[
            (false, "never armed (a drag from an external app)"),
            (true, "armed but dismissed at the end of the drag"),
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
                "no insertion line is shown: {why}"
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
            assert_eq!(
                pin_order(&mgr),
                ["c", "a", "b"],
                "order in the config: {why}"
            );
            assert_eq!(
                pin_row_names(&state, section),
                ["c", "a", "b"],
                "order in the tree: {why}"
            );
        }
    }

    /// Reordering a cloud pin happens **only through the internal-drop route** (#1899).
    ///
    /// `drag_source_local_paths` returns `None` when the item path is not absolute, so a pin such
    /// as `gdrive://` does not become `CF_HDROP` and goes through a virtual drag (#597) →
    /// `drop_effect_at` → `handle_internal_drop`. Measuring only `handle_external_drop` turns
    /// **only one side green** of a pin mechanism that is supposed to treat local and cloud alike.
    ///
    /// These two form a pair: unless `drop_effect_at` returns `Move`,
    /// `submit_virtual_internal_drop` does not call `handle_internal_drop` (nothing is submitted
    /// when the effect is `None`). Whichever breaks, the result is "it can be grabbed but nothing
    /// happens", so both are pinned here.
    #[test]
    fn a_cloud_pin_reorders_through_the_internal_drop_path() {
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::FileOperationController;
        use windows::Win32::Foundation::HWND;

        let (mut state, mgr, section, _pins, _real) = pinned_reorder_tree();
        let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
        // Add a cloud pin as the 4th entry and grab it (using the fixed point of the canonical
        // form as it is).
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
            "a cloud pin is also a pin node directly under the section"
        );
        assert!(FileOperationController::arm_pinned_drag(&mut state, view));

        // Visible rows `0:heading 1:c 2:a 3:b 4:cloud`. The upper half of `a` (y=4) = before the
        // 1st entry.
        let target = DropDestination::View { view, x: 0, y: 4 };
        assert_eq!(
            FileOperationController::drop_effect_at(&mut state, target, false, false),
            Some(DropEffectKind::Move),
            "the allowed/denied cursor is move (if this is None the virtual drag does not proceed to submission)"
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
            "order in the config"
        );
        assert_eq!(
            pin_row_names(&state, section),
            ["c", "root:Google%20Drive", "a", "b"],
            "order in the tree"
        );
        assert!(
            state.ui.current_op_label.is_none(),
            "no transfer is submitted (a reorder involves no FS operation)"
        );
    }

    /// Even when a grabbed pin is released over a **child of an expanded pin**, the real folder
    /// does not move (#1899).
    ///
    /// A child is a node of a real folder, so passing it straight through makes
    /// `resolve_drop_target` resolve it as the destination of a transfer, and since it is on the
    /// same volume it becomes a move — merely letting go while carrying the pin up or down across
    /// an expanded pin puts the referent of the grabbed pin into that child folder. The contract
    /// that "only a reorder happens inside the section" was broken only while a pin was expanded.
    ///
    /// It also pins that the guard **does not apply to an unarmed drag** (a file from outside can
    /// still be dropped onto a child folder of a pin as before).
    #[test]
    fn a_pin_drag_cannot_transfer_onto_the_children_of_an_expanded_pin() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        // (whether to arm, path of the drag source, whether the drop is taken, description).
        //
        // **The grabbed pin is a different pin from the expanded one** (`c` is expanded, `b` is
        // grabbed). If the grabbed pin itself were expanded and dropped onto its child,
        // `evaluate_drop` would reject it with `IntoSelfOrChild`, so the result would stay `false`
        // even with the guard removed = **the mutation survives** (it was actually written that
        // way once and slipped through).
        //
        // The drag source also varies by case. The unarmed side is a file that came from an
        // external app, and it checks that it can still be transferred to a child folder of a pin
        // as before (confirming the guard is not too strong).
        // The visible rows are `0:heading 1:c 2:child of c 3:a 4:b 5:C:\pin 6:C:\pin\a (real
        // hierarchy)`.
        let cases: &[(bool, &str, i32, bool, &str)] = &[
            (
                true,
                "C:\\pin\\b",
                5,
                false,
                "a drag that grabbed a pin cannot be dropped onto the child row of another pin (denied)",
            ),
            (
                false,
                "C:\\outside\\file.txt",
                5,
                true,
                "a drag from outside can still be transferred to the child folder as before",
            ),
            (
                true,
                "C:\\pin\\b",
                13,
                true,
                "outside the Pinned section, a drag that grabbed a pin is still a transfer as before",
            ),
        ];

        for (armed, source, y, handled_expected, why) in cases {
            let (mut state, mgr, section, pins, _real) = pinned_reorder_tree();
            // The return value of `handle_external_drop` is **whether `submit_transfer`
            // succeeded** (#1484). It becomes the `DROPEFFECT` returned to the drag source, so if
            // the pre-operation confirmation is declined and no job is submitted, it must return
            // `DROPEFFECT_NONE`. Without a job manager, even "taken but there is no submitter"
            // would be read as "refused", and this goes green under conditions different from
            // production.
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            // Expand the first pin `c` and give it a child. The visible rows are
            // `0:heading 1:c 2:child of c 3:a 4:b`.
            {
                let tv = state.ui.tree_view_state.view.as_ref().unwrap();
                tv.expand_node(pins[0]);
                let child = tv.set_children(pins[0], vec![dir_item("C:\\pin\\c\\inner")]);
                state
                    .ui
                    .tree_view_state
                    .item_map
                    .insert(child[0], VirtualPath::from_string("C:\\pin\\c\\inner"));
                // The grabbed one is the last pin `b`.
                tv.select_node(pins[2]);
            }
            if *armed {
                assert!(FileOperationController::arm_pinned_drag(&mut state, view));
            }

            let target = DropDestination::View { view, x: 0, y: *y };
            assert!(
                FileOperationController::pinned_insertion_row(&state, view, 0, *y).is_none(),
                "no insertion line appears outside the pin rows: {why}"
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

            assert_eq!(
                handled, *handled_expected,
                "whether the drop is taken: {why}"
            );
            // In either case the order of the pins does not move (it is not a reorder).
            assert_eq!(
                pin_row_names(&state, section),
                ["c", "a", "b"],
                "order of the pins: {why}"
            );
            assert_eq!(
                pin_order(&mgr),
                ["c", "a", "b"],
                "order in the config: {why}"
            );
        }
    }

    // ---- Assigning by dropping onto a tag node (#1770) ----------------------

    /// The full set of state that [`tag_drop_state`] builds (#1770).
    struct TagDropFixture {
        state: WindowState,
        store: Arc<crate::application::tag_manager::TagManager>,
        /// The tag of the first tag node (visible row 1).
        red: crate::domain::tag::TagId,
        /// The tag of the second tag node (visible row 2).
        blue: crate::domain::tag::TagId,
        /// The selection indices of the list (`MockListView::checked_indices`).
        checked: Arc<std::sync::Mutex<Vec<i32>>>,
    }

    /// A state that combines a tree having the "Tags" section (two tags, red and blue) and the
    /// real folder `C:\work` with a list pane in which 2 files of `C:\work` (`a.txt` / `b.txt`)
    /// are selected (#1770).
    ///
    /// The visible rows are `0:tag heading 1:作業中 (red) 2:あとで読む (blue) 3:C:\work`. The
    /// mock's `node_at` reads coordinates with **1 row = 2 units** (`y / 2` is the display
    /// index).
    ///
    /// The list selection returns an `Arc` so that it can be emptied afterwards — that the frozen
    /// source (#902) is being read can be measured only by the assignment still happening after
    /// the selection is cleared following the freeze.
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
        // The children are built with `refresh_tag_section`, the same as production (a `TagQuery`
        // goes into `item_map`).
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .expand_node(roots[0]);
        TreeController::refresh_tag_section(&mut state);

        // List pane: open `C:\work` and select `a.txt` / `b.txt`.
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

    /// The identity key of a local physical path (the rule of `item_identity_key` = the canonical
    /// URL).
    fn key_of(path: &str) -> String {
        VirtualPath::Physical(PathBuf::from(path)).to_canonical_url()
    }

    /// Dropping the list selection onto a tag node of the tree makes **an assignment of that tag,
    /// not a transfer** (#1770).
    ///
    /// Whichever modifier key (copy / move / shortcut) comes with it, it is an assignment, and the
    /// allowed/denied cursor is Link. Dropping onto an item that already has the tag does not
    /// remove it (it is not a toggle). That no transfer was submitted is checked by the sentinel
    /// in `current_op_label` remaining (the submission route replaces it and consumes it).
    #[test]
    fn dropping_a_selection_onto_a_tag_node_assigns_the_tag() {
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::{FileOperationController, OpLabel};
        use windows::Win32::Foundation::HWND;

        const SENTINEL: &str = "not-submitted";
        // (drop y, dropped effect, expected tag, description). Row 1 = red (y=2) / row 2 = blue
        // (y=4).
        let cases: &[(i32, DropEffectKind, &str, &str)] = &[
            (2, DropEffectKind::Default, "red", "no modifier"),
            (2, DropEffectKind::Copy, "red", "Ctrl (copy) assigns too"),
            (2, DropEffectKind::Move, "red", "Shift (move) assigns too"),
            (
                2,
                DropEffectKind::Link,
                "red",
                "assigns with Ctrl+Shift (shortcut) too",
            ),
            (
                4,
                DropEffectKind::Default,
                "blue",
                "the second tag node gives the second tag",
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
                "the allowed/denied cursor is link: {why}"
            );
            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, true, true),
                Some(DropEffectKind::Link),
                "modifier keys do not change the allowed/denied result: {why}"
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
                        "assignment to {name} (round {round}): {why}"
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
                "no transfer is submitted: {why}"
            );
        }
    }

    /// The **heading** of the "Tags" section (`tag://`) is not a destination (#1770). Which tag to
    /// assign is undecided, so the cursor is denied and dropping does nothing.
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
            "the heading gets the denied cursor"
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
            "dropping onto the heading assigns nothing"
        );
        assert!(
            !FileOperationController::drop_assigns_tag(&mut state, target),
            "the heading is not an assignment in the right-drag decision either"
        );
    }

    /// Dropping `CF_HDROP` local paths (an OLE drag from Explorer / from this instance) onto a
    /// tag node assigns using the canonical URL of the path itself as the key (#1770).
    ///
    /// **A drag of local files does not go through `handle_internal_drop`** (the same as #1899).
    /// This is the most common route in the default configuration, so fixing only the internal
    /// D&D would never be exercised even once. When it is taken it returns `true` (=
    /// `DROPEFFECT_COPY` to the drag source), and the source files are not removed.
    #[test]
    fn an_external_drop_onto_a_tag_node_tags_the_local_paths() {
        use crate::presentation::components::specs::{DropDestination, DropEffectKind};
        use crate::presentation::windows::window_state::FileOperationController;

        let paths = vec![
            PathBuf::from("C:\\other\\x.txt"),
            PathBuf::from("C:\\other\\y.txt"),
        ];
        // (drop y, Ctrl, Shift, whether it is taken, description)
        let cases: &[(i32, bool, bool, bool, &str)] = &[
            (2, false, false, true, "onto a tag node with no modifier"),
            (
                2,
                true,
                true,
                true,
                "assigns with Ctrl+Shift too (modifier keys are not looked at)",
            ),
            (0, false, false, false, "a heading is not taken"),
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
                "allowed/denied cursor: {why}"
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
            assert_eq!(handled, *accepted, "whether it is taken: {why}");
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
                "no transfer is submitted: {why}"
            );
        }
    }

    /// If there is a source frozen by a spring transition (#902), the assignment reads it too
    /// (#1770).
    ///
    /// The list after the transition is rebuilt and has no selection, so reading the live
    /// selection gives "the cursor is denied and dropping does nothing" — if the transfer side
    /// reads the freeze but only the assignment does not, the same drag succeeds or fails
    /// depending on whether the destination is a folder or a tag.
    #[test]
    fn a_frozen_drag_source_is_what_gets_tagged() {
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::FileOperationController;
        use windows::Win32::Foundation::HWND;

        // (whether to freeze, expected allowed/denied result, whether it is assigned, description)
        let cases: &[(bool, Option<DropEffectKind>, bool, &str)] = &[
            (
                true,
                Some(DropEffectKind::Link),
                true,
                "even if the selection vanishes after the freeze, it is assigned to the frozen items",
            ),
            (false, None, false, "no freeze, no selection: no target"),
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
                "allowed/denied cursor: {why}"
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
                "assignment: {why}"
            );
        }
    }

    /// Items inside the Recycle Bin cannot be dropped onto a tag node (#1770). They are meant to
    /// return to their original location, so a tag attached to the current path would not survive
    /// the restore (the same decision as not showing "Tags" in the right-click menu).
    ///
    /// It is rejected not by an explicit guard but because no identity key can be derived from a
    /// `Shell` list (`child_location_of` returns `None` for anything under a shell list).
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
            "the denied cursor from inside the Recycle Bin"
        );
        FileOperationController::handle_internal_drop(
            &mut state,
            HWND::default(),
            PendingDrop {
                target,
                effect: DropEffectKind::Default,
            },
        );
        assert!(store.assigned_keys().is_empty(), "no assignment happens");
    }

    /// The decision on whether to show the menu on a right-button-drag drop (#1770). It is true
    /// for a tag node (no menu is shown and the tag is assigned as it is), and false for a node
    /// of a real folder and for a heading (the copy / move / shortcut menu as before, or denied).
    #[test]
    fn a_right_drag_onto_a_tag_node_skips_the_menu() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        // (drop y, expected, description).
        // The visible rows are `0:heading 1:作業中 2:あとで読む 3:C:\work`.
        let cases: &[(i32, bool, &str)] = &[
            (2, true, "a tag node"),
            (4, true, "the second tag node"),
            (6, false, "the node of a real folder"),
            (0, false, "the tag heading"),
            (99, false, "blank area with no node"),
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

    /// The assignment key is derived from **the value before it is lowered to the FS boundary
    /// form** (#1770, PR#2068 review P2).
    ///
    /// The item list of a transfer (`TransferSource::path`) holds boundary paths: a Google Drive
    /// node in the tree is just the trailing ID, and a connection-file-system row in a
    /// cross-cutting aggregate list becomes `/home/alice/a.txt` and loses its scheme. Looking up
    /// `identity_key_of` from that attaches to a key like `file:///…` that nobody points to, so
    /// the drop is accepted yet appears in neither the badges nor the aggregate view. In an
    /// ordinary local list the boundary form and the canonical form coincide, so measuring only
    /// there cannot detect it.
    ///
    /// It is pinned with 2 examples: a flat-ID cloud in the tree, and an SFTP row listed in a
    /// `tag://{id}` list.
    #[test]
    fn drop_keys_come_from_the_location_not_the_boundary_path() {
        use crate::presentation::components::specs::{
            DropDestination, DropEffectKind, PendingDrop,
        };
        use crate::presentation::windows::window_state::{FileOperationController, FocusedPane};
        use windows::Win32::Foundation::HWND;

        /// Arrangement of the state (replaces the drag source from the fixture's default).
        type Arrange = fn(&mut WindowState);

        let sftp_row = "sftp://host/home/alice/a.txt";
        // (description, arrangement of the state, expected key)
        let cases: &[(&str, Arrange, String)] = &[
            (
                "a Google Drive node in the tree is the canonical form of the trailing ID (ancestors and display names are not included)",
                |state| {
                    // Hang a GD node under the real folder `C:\work` (visible row 3) and select it.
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
                "an SFTP row listed in the tag aggregate list is the canonical URL of the row itself",
                |state| {
                    let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                    tab.navigator
                        .set_current_path_for_test(VirtualPath::from_string("tag://t1"));
                    // Replace the fixture's list (`a.txt` / `b.txt`) with a single SFTP row.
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
                "precondition of the expected key: {expected_key}"
            );
            let view = state.ui.tree_view_state.view.as_ref().unwrap().get_handle();
            let target = DropDestination::View { view, x: 0, y: 2 };

            assert_eq!(
                FileOperationController::drop_effect_at(&mut state, target, false, false),
                Some(DropEffectKind::Link),
                "allowed/denied cursor: {why}"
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
                "the attached key (it did not flow to a boundary-form `file:///…`): {why}"
            );
            assert_eq!(
                store.assigned_ids(expected_key),
                vec![red.clone()],
                "the attached tag: {why}"
            );
        }
    }

    /// The frozen source (#902) holds the keys themselves (#1770). Re-deriving them after the
    /// transition from the boundary-form `sources` would give a different key for a flat-ID
    /// cloud, for the same reason as above.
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
            "the canonical-form keys are fixed and held at the time of the freeze"
        );
    }

    /// Declining the confirmation of an external drop (#1484) returns that **the drop was not
    /// taken**.
    ///
    /// The return value becomes the `DROPEFFECT` that `IDropTarget::Drop` returns to the drag
    /// source (true = `COPY` = accepted / false = `NONE`). Returning accepted when not a single
    /// job was submitted tells the drag source's app that "the copy was established" (PR#1914
    /// review finding).
    ///
    /// **Only this route does not post the confirmation** (#1957; the reason is in the doc of
    /// `handle_external_drop`). Posting and returning would conversely run later an operation
    /// that was reported as "not accepted", and if the drag source sees the refusal and cleans up
    /// temporary data, or the user drags again, the source is lost or the operation is submitted
    /// twice (PR#1963 review finding). What this measures is that **the return value follows the
    /// answer**.
    ///
    /// **The accepting side is measured too** — for a regression that always returns false,
    /// looking only at the declining side stays green. The presence of a submission is also
    /// checked because the return value alone cannot be told apart from "the confirmation was not
    /// shown at all".
    #[test]
    fn a_refused_external_drop_confirmation_is_not_accepted() {
        use crate::presentation::components::specs::DropDestination;
        use crate::presentation::windows::window_state::FileOperationController;

        for (answer, submitted, why) in [
            (false, false, "declining means no transfer is submitted"),
            (true, true, "accepting submits as before"),
        ] {
            let (mut state, _mgr, _section, _pins, _real) = pinned_reorder_tree();
            state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
                state.services.file_operation_notifier.clone(),
            ));
            // Make both copy and move subject to confirmation — the direction of an external drop
            // is decided by `default_is_move` from whether it is the same FS, so with only one of
            // them "the confirmation was not shown at all" could be read as "accepted".
            let config = crate::tests::temp_files::TempConfig::new();
            std::fs::write(
                config.path(),
                "[confirmations]\nbefore_copy = true\nbefore_move = true\n",
            )
            .expect("the config file should be writable");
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
                "the confirmation dialog was not shown (the setting did not arrive): {why}"
            );
            // **The return value follows the answer** (#1957). Only this route waits
            // synchronously instead of posting the confirmation, because the return value becomes
            // the `DROPEFFECT` returned to the drag source as it is.
            assert_eq!(handled, submitted, "whether the drop is taken: {why}");
            assert_eq!(
                !state.ui.pending_transfer_report.is_empty(),
                submitted,
                "presence of a submission: {why}"
            );
        }
    }

    /// The reorder targets are **only the rows directly under the Pinned section** (#1899).
    ///
    /// The section heading itself and the rows of folders in the real hierarchy are destinations
    /// of a transfer as before. The decision is made by structure (`is_pinned_section_node`)
    /// rather than by vpath, so the same folder is not mixed up even when it also appears in the
    /// real hierarchy. The insertion line (drawing) and the insertion position (submission) go
    /// through the same predicate, so "the line appears but nothing happens" cannot occur either.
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

        // The expected insertion line = `(display index at which the line is drawn, whether it is
        // the bottom edge of the row)`.
        type Insertion = Option<(usize, bool)>;
        // (y, expected insertion line, description). The visible rows are
        // `0:heading 1:c 2:a 3:b 4:C:\pin 5:C:\pin\a`.
        let cases: &[(i32, Insertion, &str)] = &[
            (4, Some((2, false)), "upper half of a pin row"),
            (5, Some((2, true)), "lower half of a pin row"),
            (1, None, "a section heading is not a pin"),
            (8, None, "a root of the real hierarchy is not a target"),
            (
                10,
                None,
                "the same folder that appeared in the real hierarchy is not a target either (rejected by structure even if the URL matches)",
            ),
            (99, None, "blank area with no row"),
        ];

        for (y, expected, why) in cases {
            assert_eq!(
                FileOperationController::pinned_insertion_row(&state, view, 0, *y),
                *expected,
                "{why}"
            );
        }
    }

    // ---- Role-resolve submission for the visible viewport (#1104) -----------

    /// The viewport-equipped version of [`install_view`] (#1104). Sets up a tree view in which
    /// only the first `rows` rows are visible and returns the root handles and the window's
    /// observation handle (so the window's movement can be peeked at even after it is put into a
    /// `Box`).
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

    /// Prepares a tree that has `count` children under `C:\p` and in which only the first `rows`
    /// rows are visible. Returns `(state, root, child handles, viewport observation handle)`.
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

    /// The submission targets are limited to **the rows inside the viewport**, not "all nodes on
    /// the visible tree". Submitting beyond the window would run useless resolutions on a large
    /// tree (the visible-range-based premise of #477).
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
            "only the 3 visible rows (the parent + the first 2 children) are targeted; children outside the window are not submitted"
        );
    }

    /// #1104: A submission also happens when a collapse pulls a lower row up into the viewport.
    /// Re-expanding or collapsing a loaded node runs neither `ILVN_EXPAND_NEEDED` nor lazy
    /// populate, so the expansion-state-change notification (`on_tree_expansion_changed`) is the
    /// only chance to submit.
    #[test]
    fn expansion_changed_submits_role_resolves_for_rows_pulled_up() {
        let (mut state, _fs) = create_test_state();
        // There are 2 roots. The window covers only the first 3 rows.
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
        // Pushed down by the 8 children of C:\p, C:\q is at display index 9 (outside the window
        // [0,3)).
        TreeController::submit_role_resolves_for_visible_tree_nodes(&mut state);
        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .contains_key(&roots[1]),
            "precondition: the pushed-down C:\\q is outside the window and not submitted"
        );

        // Collapse C:\p → C:\q moves up to display index 1 and enters the window.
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
            "role resolution is also submitted for the rows moved up by the collapse (#1104)"
        );
    }

    /// #1104: Role resolution is also submitted for rows that enter the viewport for the first
    /// time through the expansion of ancestors and the scroll of `select_node`. `select_node`
    /// does not send `ILVN_VIEWPORT_CHANGED` to the parent, so unless the submission is made at
    /// the end of tree following, the provisional icons remain until the user scrolls by hand.
    #[test]
    fn sync_tree_submits_role_resolves_for_rows_revealed_by_scroll() {
        let (mut state, _parent, kids, viewport) = tree_with_viewport(8, 3);
        let target = *kids.last().unwrap();
        // Make the following destination the last child (display index 8 = outside the window
        // [0,3)).
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_string("C:\\p\\d7"));

        TreeController::sync_tree_with_current_path(&mut state, HWND(std::ptr::null_mut()));

        assert_eq!(
            *viewport.lock().unwrap(),
            Some((6, 9)),
            "the window moves until the last child is visible (equivalent to offset_to_reveal of the real view)"
        );
        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_role_jobs
                .contains_key(&target),
            "role resolution is also submitted for rows that first became visible by scrolling (#1104)"
        );
    }

    // ─── Tree following on a FS with no watch (#1306) ───────────────────────
    //
    // For local, directory watching (#537 / #549) feeds creations, deletions and renames into the
    // tree as diffs. Cloud and connection file systems have no watch, and there are only two
    // routes for following:
    //
    // 1. On navigation, the completion of the ancestor chain re-fetches a loaded parent
    // 2. After a file operation completes, the current folder is re-fetched
    //
    // Both collide head-on with the guard "do not fetch if already loaded" (preventing a double
    // load of ▶), so both directions are pinned — re-fetch when it should be re-fetched / do not
    // add round trips when it need not be.

    // Nodes in the `gdrive://{id}` form of Google Drive (the flat-ID kind) are built with
    // `pane_test_support::gd_path` (shared in #1310).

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

    /// A Dropbox URL-chain node (the control on the side that is not a flat ID).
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

    /// Builds a tree with a single service root under the "Cloud Drives" heading. Returns the
    /// node handle of the service root.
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

    /// Syncs the tree as if navigated to `current` and returns `children` to the expansion job
    /// submitted for `node`. It panics if nothing was submitted (so that it does not go green
    /// with the premise broken).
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
            .unwrap_or_else(|| panic!("an expansion job should be submitted for node {node}"));
        TreeController::handle_tree_expansion_complete(
            state,
            hwnd,
            node as isize,
            job,
            Ok(children),
        );
    }

    /// Prepares the state where Google Drive has been traversed "root → Folder1 →
    /// Folder1/Folder2". At this point the Folder1 node is **loaded** (its only child is
    /// Folder2).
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
            TreeController::find_tree_item_by_virtual_path(&state, &f1).expect("Folder1 appears");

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
            "precondition: navigating to an existing folder is reflected in the tree"
        );
        assert!(
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .unwrap()
                .is_node_loaded(f1_node),
            "precondition: Folder1 has been loaded"
        );
        (state, f1_node)
    }

    /// When navigating to a folder **created later** under a loaded parent, the parent is
    /// re-fetched and that node is shown (real-machine reproduction of #1306: create `Folder3` in
    /// `Folder1` and open it).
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
            "the newly created Folder3 should appear in the tree too (#1306)"
        );
    }

    /// The same shape also occurs with the URL-chain kind (Dropbox). The cause is not the FS's
    /// path representation but "there is no watch", so this is not treated as an issue confined
    /// to the flat-ID kind (GD/Box).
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
            TreeController::find_tree_item_by_virtual_path(&state, &f1).expect("Folder1 appears");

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
            "a new folder should appear in the tree for Dropbox too (#1306)"
        );
    }

    /// With a child that does not appear even after the re-fetch (a hidden folder under a
    /// hide setting, etc.), the round trip of re-fetch → re-sync → re-fetch must not become
    /// endless. For the same destination it is limited to once per node.
    #[test]
    fn a_loaded_ancestor_is_reloaded_at_most_once_per_navigation_target() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());

        // Navigate to a child that does not appear even after a re-fetch.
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
            .expect("the 1st time it re-fetches");
        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            job,
            Ok(vec![gd_child_item("id2", "Folder2")]),
        );

        // After the re-sync that runs on completion, a 2nd re-fetch is not submitted.
        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f1_node),
            "the re-fetch for the same destination happens only once (infinite-loop stop, #1306)"
        );

        // Moving to a different place invalidates the record, and it can be re-fetched again.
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
            "the re-fetch record should be invalidated when the destination changes"
        );
    }

    /// A change of the always-hidden patterns (#1457) re-fetches **only the current-folder node of
    /// each pane**.
    ///
    /// Re-fetching "all visible and expanded nodes" makes the `set_children` of an ancestor such
    /// as `C:\` replace the whole expansion beneath it, and the tree collapses up to the top level
    /// (observed on a real machine). This pins that even when the current folder is under a
    /// loaded ancestor, nothing is submitted to that ancestor.
    #[test]
    fn a_global_hide_change_reloads_only_the_current_folder_node() {
        let (mut state, _fs, parent, kids) =
            parent_with_children(vec![dir_item(r"C:\p\a"), dir_item(r"C:\p\b")]);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let hwnd = HWND(std::ptr::null_mut());

        // The current folder `C:\p\a` is unloaded (its children have not been read). The expanded
        // ancestor `C:\p` is not re-fetched, i.e. nothing is submitted.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::from_string(r"C:\p\a"));
        TreeController::reload_current_folder_nodes(&mut state, hwnd);
        assert!(
            state.ui.tree_view_state.in_flight_expansions.is_empty(),
            "re-fetching the ancestor collapses the tree; nothing is submitted for the unloaded current folder"
        );
        assert_eq!(
            child_names(&state, parent),
            vec!["a", "b"],
            "the tree is left untouched"
        );

        // If the current folder is the loaded `C:\p`, only that node is re-fetched.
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
            "only the current-folder node is re-fetched"
        );
        assert!(!in_flight.iter().any(|n| kids.contains(n)));
    }

    /// When a file operation completes, the current folder of a FS with no watch is re-fetched
    /// (#1306). It checks all the way to following a deletion (the child disappears) — a
    /// direction that navigation cannot pick up.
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
            "precondition: before the operation only Folder2 is there"
        );

        TreeController::reload_unwatched_current_folders(&mut state, hwnd, None);
        let job = *state
            .ui
            .tree_view_state
            .in_flight_expansions
            .get(&f1_node)
            .expect("the current folder should be re-fetched when the operation completes (#1306)");
        // Return the result that Folder2 was deleted and Folder3 was created.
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
            "the deleted Folder2 should be gone and the created Folder3 should be in"
        );
    }

    // ─── Cleanup of operations originating from the tree (#1306 review finding) ─
    //
    // "Was the operation's source the tree" can be known **only at submission time** (the focus
    // at completion time may already have moved). "Is it an operation that replaces the selected
    // node itself" can be known **only at completion time** (the kind is carried by the
    // completion notification). The material is taken at different moments, so both directions
    // are pinned.

    /// Submits an operation targeting the selected node of the tree through the real submission
    /// funnel (`with_job_manager_history`). It puts `Folder2` in the selected state and aligns the
    /// current location to it (because a tree selection triggers navigation).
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

    /// Marks a node as loaded through the same route as the lazy load of ▶.
    /// `sync_tree_with_current_path` follows the contract (#659) of not populating the current
    /// node itself, so it cannot be loaded that way.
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
            .expect("the lazy load of ▶ is submitted");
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

    /// When a tree node is selected and deleted, that node becomes **the current folder itself**
    /// (because selection triggers navigation). Re-fetching the current one would only be an
    /// enumeration of the vanished folder and fail, so the **parent** noted at submission time is
    /// re-fetched and the node is removed (#1306 real machine).
    #[test]
    fn a_delete_from_the_tree_reloads_the_parent_of_the_selected_node() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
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
            .expect("the parent (Folder1) of the selected node should be re-fetched (#1306)");
        // Return the result that Folder2 has vanished.
        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            reload,
            Ok(vec![]),
        );
        assert!(
            TreeController::find_tree_item_by_virtual_path(&state, &f2).is_none(),
            "the node of the deleted Folder2 should disappear from the tree"
        );
    }

    /// When a node selected in the tree is deleted while locked (#1898), the node vanishes
    /// through the parent's re-fetch (an asynchronous child re-fetch). The lock target is gone, so
    /// the lock is released.
    ///
    /// **Fails when**: the completion side of the asynchronous child re-fetch does not notice the
    /// vanished selection (only "Tree locked" remains on a tree with no selection, and the tree
    /// does not follow even when the pane moves).
    #[test]
    fn a_locked_selection_deleted_through_a_cloud_reload_releases_the_lock() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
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
            .expect("re-fetch the parent (Folder1)");

        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            reload,
            Ok(vec![]),
        );

        assert!(
            !TreeController::is_locked(&state),
            "the lock should be released when the locked Folder2 vanishes"
        );
    }

    /// Control: if the selected node survives the parent's re-fetch (the handle is reassigned),
    /// the new node is selected again while the lock is kept.
    #[test]
    fn a_locked_selection_surviving_a_cloud_reload_stays_locked_and_selected() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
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
            .expect("re-fetch the parent (Folder1)");

        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            f1_node as isize,
            reload,
            Ok(vec![gd_child_item("id2", "Folder2")]),
        );

        assert!(
            TreeController::is_locked(&state),
            "if the target remains, the lock remains too"
        );
        let new_f2 =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 remains");
        assert_eq!(
            state
                .ui
                .tree_view_state
                .view
                .as_ref()
                .and_then(|tv| tv.selected_node()),
            Some(new_f2),
            "the replaced Folder2 should be selected again"
        );
    }

    /// The parent is re-fetched even when the focus moves to the list **after** submission. File
    /// operations are asynchronous, so if the operation source were decided by the focus at
    /// completion time, merely moving the focus in the meantime would leave the deleted node
    /// behind (review finding).
    #[test]
    fn moving_focus_after_submitting_still_reloads_the_parent() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
        submit_from_tree_selection(&mut state, f2_node, &f2);
        // After the submission the user moved the focus to the list.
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
            "the operation source is fixed at submission time, so a later focus move does not make it miss"
        );
    }

    /// The parent is not re-fetched for an operation submitted while the list has the focus.
    /// Re-fetching would rebuild the current-folder node, and the expanded subtree would collapse
    /// every time.
    #[test]
    fn an_operation_submitted_from_the_list_does_not_reload_the_parent() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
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
            "a submission from the list side leaves no tree-originated note"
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
            "an operation from the list side does not re-fetch even the parent (the subtree would collapse)"
        );
    }

    /// An operation that does not replace the selected node **itself** (creating a new item inside
    /// the folder selected in the tree) does not re-fetch the parent. Re-fetching would make the
    /// parent's `set_children` rebuild the current node, and the completion of the current-side
    /// re-fetch would be discarded as addressed to a stale handle (the race raised in review).
    #[test]
    fn creating_inside_the_selected_node_reloads_only_that_node() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
        // Make Folder2 loaded (the condition for becoming a target of the current-side re-fetch).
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
            "creation does not change the parent's set of children — re-fetching would race with the current side"
        );
        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&f2_node),
            "the creation destination (= current = the selected node) itself is re-fetched"
        );
    }

    /// When the parent is re-fetched, the current one, which is its child, is not re-fetched a
    /// second time. If both were submitted, the completion of the current side would arrive after
    /// the parent's `set_children` rebuilt the current node, and be discarded as addressed to a
    /// stale handle (the race raised in review).
    #[test]
    fn reloading_the_parent_does_not_also_reload_the_current_child() {
        let (mut state, _f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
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
            "nothing is submitted for the current one that is included in the parent's re-fetch (it would race and the completion would be discarded)"
        );
    }

    /// **The real submission route of deletion** (`submit_delete`) leaves the tree-originated
    /// note.
    ///
    /// `submit_delete` / `submit_transfer` / `submit_batch_rename` wrote their post-submission
    /// cleanup themselves and did not go through the shared funnel. As a result the note was
    /// never taken, and "a node deleted from the tree remains" recurred on a real machine. After
    /// unifying the funnel into one, this pins that the note remains **through the actual
    /// submission function** (a unit test of the funnel alone would pass straight through).
    #[test]
    fn the_real_delete_submission_records_the_tree_source() {
        let (mut state, _f1_node) = gdrive_tree_with_loaded_folder1();
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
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
            .expect("a submitted deletion should leave the tree-originated note (recurrence after the #1306 review)");
        assert_eq!(
            parent.to_canonical_url(),
            folder1_path().to_canonical_url(),
            "what is noted is the parent of the selected node (Folder1)"
        );
    }

    /// Operations run concurrently. **Submitting another job before an earlier tree operation
    /// completes does not lose the note** (raised in the review re-check: a single slot would be
    /// overwritten).
    #[test]
    fn a_later_submission_does_not_overwrite_an_earlier_tree_sources_record() {
        use crate::presentation::windows::file_operation_notifier::CompletePayload;
        use crate::presentation::windows::window_state::FileOperationController;

        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
        let job_a = submit_from_tree_selection_as(&mut state, f2_node, &f2, 4242);

        // While it has not completed yet, add an operation originating from the list to the queue.
        state.ui.layout_state.last_focused_pane =
            crate::presentation::windows::window_state::FocusedPane::ListView;
        let job_b = crate::application::job_manager::JobId::from_raw(777);
        FileOperationController::with_job_manager_history(&mut state, None, |_jm| Some(job_b));

        // The tree operation submitted first completes.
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
            "a later submission must not lose the note of the earlier tree operation (#1306 review re-check)"
        );
    }

    /// A completion consumes **only its own note**, and does not leave it once consumed (it does
    /// not accumulate).
    #[test]
    fn each_completion_consumes_only_its_own_record() {
        use crate::presentation::windows::file_operation_notifier::CompletePayload;
        use crate::presentation::windows::window_state::FileOperationController;

        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let f2 = folder2_path();
        let f2_node =
            TreeController::find_tree_item_by_virtual_path(&state, &f2).expect("Folder2 exists");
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
            "another job's completion does not erase the note"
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
            "its own completion re-fetches the parent"
        );
        assert!(
            state.ui.tree_view_state.pending_parent_reloads.is_empty(),
            "a consumed note is not left behind (it does not accumulate)"
        );
    }

    /// When the tree model is rebuilt, the re-fetch record is discarded too (review finding). The
    /// record is held by **NodeHandle** (an arena index), so reassigning the model gives the same
    /// number to a different node. If the cloud configuration is rebuilt while the current URL
    /// stays the same, `reload_target` matches and is not cleared here, and the reused handle is
    /// mistaken for "already re-fetched", which stops a Reload that is needed.
    #[test]
    fn rebuilding_the_tree_model_drops_the_reload_ledger() {
        let (mut state, f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());

        // Make Folder1 "already re-fetched for this destination".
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
            "precondition: the re-fetch is recorded"
        );

        // Rebuild the tree (the same as the ledger cleanup that `build_tree_roots` does).
        crate::presentation::windows::main_window_initializer::MainWindowInitializer::rebuild_tree_roots(
            &mut state,
        );

        assert!(
            state.ui.tree_view_state.reloaded_ancestors.is_empty()
                && state.ui.tree_view_state.reload_target.is_none(),
            "a model rebuild should discard handle-dependent records (handles are reused)"
        );
    }

    /// Section headings are not re-fetched. Their children come from the config and are attached
    /// in a **fixed order** (`set_children_ordered`, #656 / #657), and re-fetching through an
    /// expansion job would re-sort them by name. This is hit when the opposite pane operates with
    /// a section heading left open.
    #[test]
    fn a_file_operation_does_not_reload_section_headers() {
        let (mut state, _f1_node) = gdrive_tree_with_loaded_folder1();
        let hwnd = HWND(std::ptr::null_mut());
        let cloud = VirtualPath::from_string("cloud://");
        let cloud_node = TreeController::find_tree_item_by_virtual_path(&state, &cloud)
            .expect("the Cloud Drives heading exists");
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
            "precondition: the heading has its children attached"
        );

        TreeController::reload_unwatched_current_folders(&mut state, hwnd, None);

        assert!(
            !state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&cloud_node),
            "not re-fetched, so that the fixed order of the section heading is not broken"
        );
    }

    /// Wiring: the completion notification of a file operation is actually connected to this
    /// re-fetch. Even if the re-fetch implementation is correct, nothing happens on a real
    /// machine unless it is called from the completion route (lesson of #708: a test of the
    /// implementation and a test of the wiring are different things).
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
                // An operation that has a `Generic` (= re-enumerate) completion route. Creating a
                // folder is exactly the real-machine reproduction of #1306.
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
            "the completion of a file operation should be wired to the re-fetch of the current folder (#1306)"
        );
    }

    /// A FS with a watch (local) is not re-fetched. The watch feeds the same update in as a diff,
    /// so re-enumerating here would double the round trip and also collapse the expanded subtree
    /// again.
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
            "a FS with a watch is not re-fetched (it would double the diff application)"
        );
    }

    /// Even if the re-fetch fails, the children that are already visible are not removed.
    /// Subtrees vanishing all at once on every connection loss or expired authentication is a
    /// worse real harm than failing to follow.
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
            .expect("the re-fetch is submitted");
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
            "a failed re-fetch must not remove the existing children (#1306)"
        );
    }

    /// The lazy load of ▶ remains "only when unloaded" as before. Re-expanding a loaded node does
    /// not re-enumerate (on the cloud the round trip is felt directly).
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
            "re-expanding ▶ does not re-enumerate (the guard of the lazy load stays)"
        );
    }

    // ---- Collapse everything except the current path (#1468) ---------------

    /// Prepares a tree in which `drives:// > C:\ > {C:\Work, C:\Other > C:\Other\Deep}` and
    /// another section `pinned://` are **all expanded**, and places the active pane at
    /// `C:\Work`.
    ///
    /// Returns the node handles `(drives, pinned, c_drive, work, other, deep)`.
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
        // Expand the target node itself too. `reveal_current_path` does not expand its target, so
        // this can measure that it stays collapsed as the result of "collapsed and then reopened".
        expand_and_load(&mut state, work, vec![dir_item("C:\\Work\\Sub")]);
        // Open the Pinned section too (it is not a branch of the current path, so it is on the
        // side to be collapsed).
        expand_and_load(&mut state, pinned, vec![dir_item("C:\\Pinned")]);

        // Place only the current location (no enumeration is needed — all that
        // `sync_tree_to_current` reads is `get_current_path()`). `NavigationController::set_path`
        // goes all the way to enumerating the destination, so it would fail for `C:\Work`, which
        // this FS does not have.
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
            .expect("the tree is set up")
            .is_node_expanded(node)
    }

    /// Only the branch leading to the current path stays open, and the other branches and the
    /// section heading are collapsed (#1468).
    ///
    /// **It also checks that the section heading (`drives://`) is reopened.** If it stays
    /// collapsed, then even when the expansion mark is set on the ancestor `C:\` nothing happens
    /// on screen (the shape confirmed on a real machine in #1752).
    #[test]
    fn collapsing_others_keeps_only_the_branch_to_the_current_folder() {
        let (mut state, (drives, pinned, c_drive, work, other, deep)) =
            expanded_tree_with_current_at_work();
        let hwnd = HWND(std::ptr::null_mut());

        TreeController::collapse_to_current_path(&mut state, hwnd);

        assert!(
            is_expanded(&state, drives),
            "the section of the current location is reopened"
        );
        assert!(is_expanded(&state, c_drive), "the ancestor C:\\ stays open");
        assert!(
            !is_expanded(&state, other),
            "branches outside the current path are collapsed"
        );
        assert!(
            !is_expanded(&state, deep),
            "the grandchild below it is collapsed too"
        );
        assert!(
            !is_expanded(&state, pinned),
            "another section is collapsed too"
        );
        assert!(
            !is_expanded(&state, work),
            "the target node itself is not expanded (the same contract as `reveal_current_path`)"
        );
    }

    /// The node of the current location is selected. The reopening restores the selection, which
    /// the post-collapse cleanup (`restore_selection_to_node`) had dropped to the nearest visible
    /// ancestor, back to the current location.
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
            "the current folder should be selected"
        );
    }

    /// Making duplicate vpaths deterministic (#1508): the real-hierarchy side is preferred over
    /// nodes under a section (Pinned / synced folders). If the one under the synced section were
    /// preferred, the selection sync would jump to a child of the section.
    #[test]
    fn pick_preferring_outside_prefers_real_hierarchy_over_section_children() {
        let excluded: std::collections::HashSet<NodeHandle> = [3, 5].into_iter().collect();
        // 3 is a child of the synced section (the smallest handle) and 9 is the real hierarchy.
        // The real hierarchy wins.
        assert_eq!(
            TreeController::pick_preferring_outside(&[3, 9], &excluded),
            Some(9)
        );
        // If there are several in the real hierarchy, the smallest handle.
        assert_eq!(
            TreeController::pick_preferring_outside(&[12, 9, 5], &excluded),
            Some(9)
        );
        // If every candidate is under a section, the smallest among them.
        assert_eq!(
            TreeController::pick_preferring_outside(&[5, 3], &excluded),
            Some(3)
        );
        assert_eq!(
            TreeController::pick_preferring_outside(&[], &excluded),
            None
        );
    }

    /// Builds a tree in which the same folder (`C:\dir\sub`) appears in all three of the "Synced
    /// Folders" section, the "Pinned" section and the real hierarchy (#1508). Returns `(state,
    /// synced section heading, child of the synced section, child of the Pinned section,
    /// real-hierarchy node)`.
    ///
    /// The children are attached in the order synced section → Pinned section → real hierarchy.
    /// Handles increase in attachment order, so the child of the synced section gets the
    /// **smallest handle** — if duplicate resolution regresses to an implementation that does not
    /// exclude sections, the child of the synced section wins and the test fails.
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

    /// The decision for a child of the Synced folders section is made by **structure** (is it
    /// directly under `sync://`) (#1508). The same folder in the real hierarchy, a child of the
    /// Pinned section and the heading itself are false.
    #[test]
    fn is_synced_section_node_distinguishes_section_child_from_real_folder() {
        let (state, section, synced, pinned, real) = synced_pinned_and_real_tree();

        // (node, whether it is a child of the synced section, description)
        let cases: &[(NodeHandle, bool, &str)] = &[
            (synced, true, "directly under Synced folders: target"),
            (real, false, "same real-hierarchy folder: not target"),
            (pinned, false, "child of the Pinned section: not target"),
            (section, false, "the section heading itself: not target"),
        ];
        for (node, expected, why) in cases {
            assert_eq!(
                TreeController::is_synced_section_node(&state, *node),
                *expected,
                "{why}"
            );
        }
    }

    /// Selects a tree node and puts the focus on the tree (for the tests of #2449).
    fn focus_tree_on(state: &mut WindowState, node: NodeHandle) {
        use crate::presentation::windows::window_state::FocusedPane;
        state.ui.layout_state.last_focused_pane = FocusedPane::TreeView;
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .expect("tree view")
            .select_node(node);
    }

    /// For a node directly under the synced section, the 12 move / delete / cut commands are
    /// grayed out, while for the real hierarchy and the Pinned section all of them are enabled
    /// (deletion in the Pinned section is redirected to unpinning, #2449). Copy is enabled even
    /// for a synced node.
    ///
    /// **Fails when**: `CommandContext::synced_root_target` is not filled / any of the 12
    /// predicates ignores it / the Pinned section or the real hierarchy is dragged in. In each
    /// case `has_target` is checked to be true first, so that the test does not pass through a
    /// false grayed-out state caused by "no target".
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
        assert!(ctx.has_target, "precondition: a synced node is a target");
        assert!(ctx.synced_root_target);
        for id in gated {
            assert!(!enabled(id, &ctx), "id={id} is enabled on a synced node");
        }
        for id in [menu::IDM_EDIT_COPY, menu::IDM_CLIPBOARD_COPY] {
            assert!(
                enabled(id, &ctx),
                "copy id={id} is enabled even on a synced node"
            );
        }

        focus_tree_on(&mut state, real);
        let ctx = StatusUiController::command_context(&state);
        assert!(
            ctx.has_target,
            "precondition: a real-hierarchy node is a target"
        );
        assert!(!ctx.synced_root_target);
        for id in gated {
            assert!(
                enabled(id, &ctx),
                "id={id} is grayed out on a real-hierarchy node"
            );
        }

        focus_tree_on(&mut state, pinned);
        let ctx = StatusUiController::command_context(&state);
        assert!(ctx.has_target, "precondition: a pin node is a target");
        assert!(
            !ctx.synced_root_target,
            "a node of the Pinned section is not a synced folder"
        );
        // The Pinned section is not blocked in this PR (deletion is redirected to unpinning;
        // move and the like stay as before).
        for id in gated {
            assert!(enabled(id, &ctx), "id={id} is grayed out on a pin node");
        }
    }

    /// Rename and batch rename are grayed out directly under the synced section and the Pinned
    /// section and on the section headings, and enabled for a child in the real hierarchy
    /// (#2461).
    ///
    /// **Fails when**: `CommandContext::unrenamable_tree_target` is not filled / the real
    /// hierarchy is dragged in. In each case `has_target` is checked to be true first, so that
    /// the test does not pass through a false grayed-out state caused by "no target".
    #[test]
    fn pseudo_tree_nodes_gray_out_rename_but_real_folder_keeps_it() {
        use crate::presentation::command_registry::enabled;
        use crate::presentation::components::menu;
        use crate::presentation::windows::window_state::StatusUiController;

        let (mut state, section, synced, pinned, real) = synced_pinned_and_real_tree();
        // (node, whether it can be renamed, description)
        let cases: &[(NodeHandle, bool, &str)] = &[
            (section, false, "a section heading"),
            (synced, false, "directly under the Synced folders section"),
            (pinned, false, "directly under the Pinned section"),
            (real, true, "a child folder in the real hierarchy"),
        ];
        for (node, renamable, why) in cases {
            focus_tree_on(&mut state, *node);
            let ctx = StatusUiController::command_context(&state);
            assert!(ctx.has_target, "precondition: {why} is a target");
            assert_eq!(ctx.unrenamable_tree_target, !renamable, "{why}");
            for id in [menu::IDM_EDIT_RENAME, menu::IDM_BATCH_RENAME] {
                assert_eq!(enabled(id, &ctx), *renamable, "{why}: id={id}");
            }
        }
    }

    /// `command_context().synced_root_target` always agrees with the gatekeeper
    /// `synced_root_selection` (#2449). Covers the synced / real / pinned nodes of the tree, and
    /// the list-focus case where the current location is `sync://` and where it is an ordinary
    /// path.
    ///
    /// **Fails when**: the material is assembled by a rule different from the gatekeeper's (the
    /// condition changes on only one side).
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
            assert_eq!(ctx.synced_root_target, gate, "tree node={node}");
            saw_true |= gate;
        }
        assert!(
            saw_true,
            "precondition: there is at least one case that is true"
        );

        use crate::presentation::windows::window_state::FocusedPane;
        state.ui.layout_state.last_focused_pane = FocusedPane::ListView;
        for (path, expected) in [(SYNCED_ROOT_PATH, true), (r"C:\dir", false)] {
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(VirtualPath::Physical(PathBuf::from(path)));
            let ctx = StatusUiController::command_context(&state);
            let gate = FileOperationController::synced_root_selection(&state);
            assert_eq!(
                gate, expected,
                "precondition: the gatekeeper's answer path={path}"
            );
            assert_eq!(ctx.synced_root_target, gate, "list path={path}");
        }
    }

    /// When the same vpath is lined up as a child of the synced section, a child of the Pinned
    /// section and in the real hierarchy, the real hierarchy is chosen if nothing is selected
    /// (#1508). Jumping to a child of a section would move the selection sync to a row of the
    /// synced section.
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
            "precondition: nothing is selected"
        );
        let vpath = VirtualPath::Physical(PathBuf::from("C:\\dir\\sub"));
        assert_eq!(
            TreeController::find_tree_item_by_virtual_path(&state, &vpath),
            Some(real)
        );
    }

    /// The state where `devices` are lined up under the "Devices" heading in the same shape as
    /// `build_tree_roots` (#2758).
    fn devices_section_state(
        devices: &[crate::infrastructure::wpd_filesystem::WpdDeviceEntry],
    ) -> (WindowState, NodeHandle) {
        let (state, _fs) = create_test_state();
        devices_section_in(state, devices)
    }

    /// [`devices_section_state`] on a given state (one that observes its dialogs, for example).
    fn devices_section_in(
        mut state: WindowState,
        devices: &[crate::infrastructure::wpd_filesystem::WpdDeviceEntry],
    ) -> (WindowState, NodeHandle) {
        use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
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

    /// When a device with the same name is added and the name of an existing device shifts, the
    /// node with the old name is removed, and the 2 devices are lined up in the order of the
    /// current enumeration (PnP ID order). The destination also points to the new name. Matching
    /// by name would leave the old node "Pixel" and show another device's expanded contents as the
    /// row of the new device.
    #[test]
    fn devices_section_follows_name_shift_by_pnp_id() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        let old = vec![device("usb#2", "Pixel")];
        let (mut state, section) = devices_section_state(&old);
        let before = device_children(&state, section)[0].0;

        let new = vec![device("usb#1", "Pixel"), device("usb#2", "Pixel (2)")];
        let changes = diff_device_snapshots(&old, &new);
        TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &new);

        let after = device_children(&state, section);
        let names: Vec<&str> = after.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(names, vec!["Pixel", "Pixel (2)"]);
        assert!(
            after.iter().all(|(node, _)| *node != before),
            "the node with the old name remains: {after:?}"
        );
        assert!(!state.ui.tree_view_state.item_map.contains_key(&before));
        for (node, name) in &after {
            assert_eq!(
                state.ui.tree_view_state.item_map.get(node),
                Some(&TreeController::device_root_vpath(name))
            );
        }
    }

    /// Nodes of devices that did not change are not rebuilt (the expanded contents are not
    /// collapsed). Only the device that was unplugged is removed.
    #[test]
    fn devices_section_keeps_unchanged_nodes() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        let old = vec![device("a", "Cam"), device("b", "Phone")];
        let (mut state, section) = devices_section_state(&old);
        let phone = device_children(&state, section)[1].0;

        let new = vec![device("b", "Phone")];
        let changes = diff_device_snapshots(&old, &new);
        TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &new);

        assert_eq!(
            device_children(&state, section),
            vec![(phone, "Phone".to_string())]
        );
    }

    /// A tree of `[Drives, Network, Recycle Bin]` without the Devices section (0 devices).
    fn tree_without_devices_section() -> (WindowState, Vec<NodeHandle>) {
        use crate::infrastructure::drives_root_filesystem::DRIVES_ROOT_PATH;
        let (mut state, _fs) = create_test_state();
        let view = Box::new(MockTreeView::new(vec![
            dir_item(DRIVES_ROOT_PATH),
            dir_item("Network"),
            dir_item("Recycle"),
        ]));
        let roots = view.root_nodes();
        let map = &mut state.ui.tree_view_state.item_map;
        map.insert(
            roots[0],
            VirtualPath::Physical(PathBuf::from(DRIVES_ROOT_PATH)),
        );
        map.insert(
            roots[1],
            VirtualPath::Shell(crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME.to_string()),
        );
        map.insert(roots[2], VirtualPath::Shell("Recycle".to_string()));
        state.ui.tree_view_state.view = Some(view);
        (state, roots)
    }

    /// 0 -> 1: the heading is inserted immediately before Network with the device under it.
    ///
    /// **Fails when**: no heading is inserted, it lands elsewhere than before Network, the child
    /// is missing, the bookkeeping is not registered, or the heading is not expanded.
    #[test]
    fn devices_section_appears_on_first_device() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        let (mut state, roots) = tree_without_devices_section();
        let new = vec![device("a", "Cam")];
        let changes = diff_device_snapshots(&[], &new);
        TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &new);

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        let now = tv.root_nodes();
        assert_eq!(now.len(), 4);
        assert_eq!(now[0], roots[0]);
        assert_eq!(now[2], roots[1], "Network must follow the heading");
        let section = now[1];
        assert_eq!(
            state.ui.tree_view_state.item_map.get(&section),
            Some(&TreeController::devices_section_vpath())
        );
        assert!(
            state
                .ui
                .tree_view_state
                .resolved_role_handles
                .contains(&section)
        );
        assert!(tv.is_node_expanded(section));
        let kids = device_children(&state, section);
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0].1, "Cam");
        assert_eq!(
            state.ui.tree_view_state.item_map.get(&kids[0].0),
            Some(&TreeController::device_root_vpath("Cam"))
        );
        assert!(
            state
                .ui
                .tree_view_state
                .resolved_role_handles
                .contains(&kids[0].0)
        );
    }

    /// The section comes back collapsed when the user had collapsed it.
    #[test]
    fn devices_section_returns_collapsed_if_it_was_collapsed() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        let (mut state, _roots) = tree_without_devices_section();
        state.ui.tree_view_state.devices_collapsed = true;
        let new = vec![device("a", "Cam")];
        let changes = diff_device_snapshots(&[], &new);
        TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &new);

        let section = TreeController::find_tree_item_by_virtual_path(
            &state,
            &TreeController::devices_section_vpath(),
        )
        .expect("the heading is inserted");
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(!tv.is_node_expanded(section));
    }

    /// N -> 0: the heading and its bookkeeping go away, and the node's expansion is recorded.
    /// (The selection re-landing is `remove_root`'s own contract; `MockTreeView` does not model
    /// it, so it is not asserted here.)
    ///
    /// **Fails when**: the heading or an `item_map` entry remains, or `devices_collapsed` does
    /// not follow the node.
    #[test]
    fn devices_section_is_removed_with_last_device() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        for collapse in [false, true] {
            let old = vec![device("a", "Cam")];
            let (mut state, section) = devices_section_state(&old);
            let child = device_children(&state, section)[0].0;
            {
                let tv = state.ui.tree_view_state.view.as_ref().unwrap();
                if collapse {
                    tv.collapse_node(section);
                } else {
                    tv.expand_node(section);
                }
            }
            let changes = diff_device_snapshots(&old, &[]);
            TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &[]);

            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            assert!(tv.root_nodes().is_empty());
            assert!(state.ui.tree_view_state.item_map.is_empty());
            assert!(!state.ui.tree_view_state.item_map.contains_key(&child));
            assert_eq!(state.ui.tree_view_state.devices_collapsed, collapse);
        }
    }

    /// N -> 0 while the selection is on the heading's child: the tree lock (#1898) is released
    /// because its target is gone. A selection on another root keeps the lock.
    ///
    /// **Fails when**: the lock stays on after its target was removed, or it is released although
    /// the selection was elsewhere.
    #[test]
    fn removing_devices_section_releases_a_lock_on_it() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        let old = vec![device("a", "Cam")];
        let (mut state, section) = devices_section_state(&old);
        let child = device_children(&state, section)[0].0;
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .select_node(child);
        state.ui.tree_view_state.locked = true;
        let changes = diff_device_snapshots(&old, &[]);
        TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &[]);
        assert!(!state.ui.tree_view_state.locked);
    }

    /// N -> 0 with the selection on another root: the lock stays.
    #[test]
    fn removing_devices_section_keeps_a_lock_elsewhere() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        let (mut state, roots) = tree_without_devices_section();
        let new = vec![device("a", "Cam")];
        let changes = diff_device_snapshots(&[], &new);
        TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &new);
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .select_node(roots[0]);
        state.ui.tree_view_state.locked = true;
        let changes = diff_device_snapshots(&new, &[]);
        TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &[]);
        assert!(state.ui.tree_view_state.locked);
    }

    /// A section hidden in settings is not created when a device is connected (#2999 wins).
    #[test]
    fn hidden_devices_section_stays_absent_on_connect() {
        use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        let (mut state, roots) = tree_without_devices_section();
        state.ui.tree_view_state.hidden_sections = vec![DEVICES_ROOT_PATH];
        let new = vec![device("a", "Cam")];
        let changes = diff_device_snapshots(&[], &new);
        TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &new);

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert_eq!(tv.root_nodes(), roots);
        assert!(
            !state
                .ui
                .tree_view_state
                .item_map
                .values()
                .any(|v| *v == TreeController::devices_section_vpath())
        );
    }

    /// While the section has no node, its collapsed state is saved from `devices_collapsed`.
    #[test]
    fn collapsed_sections_to_save_keeps_devices_while_absent() {
        use crate::infrastructure::devices_root_filesystem::DEVICES_ROOT_PATH;
        let (mut state, _roots) = tree_without_devices_section();
        state.ui.tree_view_state.devices_collapsed = true;
        assert!(
            TreeController::collapsed_sections_to_save(&state, None)
                .iter()
                .any(|c| c == DEVICES_ROOT_PATH)
        );
        state.ui.tree_view_state.devices_collapsed = false;
        assert!(
            !TreeController::collapsed_sections_to_save(&state, None)
                .iter()
                .any(|c| c == DEVICES_ROOT_PATH)
        );
    }

    /// When the device the active pane is on comes back, the tree selects it again (#3323, found
    /// on a real machine): the pane is only re-read, so the URL-driven following does not run.
    /// While the tree is locked (#1898) the selection is left alone.
    ///
    /// **Fails when**: the arrival leaves the tree with no selection while the pane is inside the
    /// returned device, or the re-selection overrides a locked tree.
    #[test]
    fn returning_device_of_the_pane_is_selected_in_the_tree() {
        use crate::infrastructure::wpd_filesystem::diff_device_snapshots;
        for locked in [false, true] {
            let (mut state, _roots) = tree_without_devices_section();
            let pane = state.ui.pane_manager.active_pane_index();
            state.ui.pane_manager.panes[pane]
                .active_tab_mut()
                .navigator
                .set_current_path_for_test(TreeController::device_root_vpath("Cam"));
            state.ui.tree_view_state.locked = locked;
            let new = vec![device("a", "Cam")];
            let changes = diff_device_snapshots(&[], &new);
            TreeController::refresh_devices_section(&mut state, HWND::default(), &changes, &new);
            TreeController::follow_pane_after_device_change(&mut state, HWND::default());

            let section = TreeController::find_tree_item_by_virtual_path(
                &state,
                &TreeController::devices_section_vpath(),
            )
            .expect("the heading is inserted");
            let child = device_children(&state, section)[0].0;
            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            if locked {
                assert_ne!(
                    tv.selected_node(),
                    Some(child),
                    "a locked tree must not move"
                );
            } else {
                assert_eq!(tv.selected_node(), Some(child));
            }
        }
    }

    /// Expanding a device that is not connected submits no listing (#3326).
    ///
    /// **Fails when**: a `wpd://` node falls through to the local/shell fallback again — that
    /// submits a listing of `wpd://…` against the local FS, whose failure is applied as "no
    /// children", so a connected device could never be expanded either.
    #[test]
    fn expanding_a_device_that_is_not_connected_submits_no_local_listing() {
        let name = "NoSuchDevice-3326";
        let (mut state, section) = devices_section_state(&[device("usb#x", name)]);
        // Without a job manager every submission is a no-op, and the assertion would hold even
        // with the fallback in place.
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let node = device_children(&state, section)[0].0;
        let hwnd = HWND(std::ptr::null_mut());

        TreeController::populate_tree_children(
            &mut state,
            hwnd,
            node,
            &TreeController::device_root_vpath(name).to_path_buf(),
        );

        assert!(
            state.ui.tree_view_state.in_flight_expansions.is_empty(),
            "an unconnected device submits nothing (and never a local listing)"
        );
    }

    /// Expanding a connected device lists the device root `/` on that device's FS (#3326).
    ///
    /// **Fails when**: the listing goes to another FS (the local fallback), or the path handed to
    /// it is the URL (`wpd://Phone/`) instead of the in-device path the WPD FS expects.
    #[test]
    fn expanding_a_connected_device_lists_its_root_on_the_device_fs() {
        let (mut state, section) = devices_section_state(&[device("usb#1", "Phone")]);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let device_fs = Arc::new(MockFileSystem::new(vec![]));
        let devices = crate::infrastructure::wpd_filesystem::WpdDevices::for_test();
        devices.set_connected_for_test(&[("usb#1", "Phone")]);
        devices.insert_for_test("usb#1", "Phone", device_fs.clone());
        state.services.wpd_devices = devices;
        let node = device_children(&state, section)[0].0;
        let hwnd = HWND(std::ptr::null_mut());

        TreeController::populate_tree_children(
            &mut state,
            hwnd,
            node,
            &TreeController::device_root_vpath("Phone").to_path_buf(),
        );

        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&node),
            "the listing of the device is submitted"
        );
        // The job runs on the job manager's thread.
        let listed = |fs: &MockFileSystem| {
            fs.get_calls().into_iter().any(|c| {
                matches!(c, crate::tests::mocks::file_system_mock::CallLog::ListDirectory(p)
                    if p == Path::new("/"))
            })
        };
        crate::tests::wait::until(
            || listed(&device_fs),
            "the device FS to list the device root `/`",
        );
    }

    /// A failed listing of a device leaves the node unloaded, so it can be read again (#3326).
    ///
    /// **Fails when**: the failure is applied as "no children" — the node becomes loaded and
    /// empty, and re-expanding it after the device answers (busy, "Allow access" not yet given)
    /// never lists it again.
    #[test]
    fn a_failed_device_listing_leaves_the_node_unloaded() {
        let (mut state, section) = devices_section_state(&[device("usb#1", "Phone")]);
        let node = device_children(&state, section)[0].0;
        let hwnd = HWND(std::ptr::null_mut());
        let job = crate::application::job_manager::JobId::from_raw(3326);
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(node, job);

        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            node as isize,
            job,
            Err(crate::domain::error::AppError::Io(std::io::Error::other(
                "device busy",
            ))),
        );

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(
            !tv.is_node_loaded(node),
            "the node stays unloaded so that the next expansion lists it again"
        );
    }

    /// A device expansion the user asked for that fails with the device guidance tells the user,
    /// and other failures stay in the log (#3330).
    ///
    /// **Fails when**: the failure only reaches the log — expanding a storage of a locked phone
    /// with ▶ ends a two-minute wait with nothing visible (found on a real device) — when every
    /// failure is announced (a server that is down would raise a notification on each expansion),
    /// or when a load that follows the list's location is announced too (a second toast for the
    /// list's own failure).
    /// The test state has no toast manager, so the notification falls back to the observed
    /// dialog (`ErrorPresenter::notify_parts`).
    #[test]
    fn a_device_failure_in_the_tree_is_announced() {
        use crate::domain::error::AppError;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;
        use crate::tests::modal_pump::with_modal_pump;

        // (error, expanded by the user, announced)
        let cases: [(AppError, bool, bool); 6] = [
            (AppError::DeviceUnresponsive("Phone".into()), true, true),
            (AppError::DeviceBusy("Phone".into()), true, true),
            (
                AppError::DeviceStorageUnavailable("Phone".into()),
                true,
                true,
            ),
            (AppError::DeviceNotConnected("Phone".into()), true, true),
            (
                AppError::Io(std::io::Error::other("server down")),
                true,
                false,
            ),
            // A load that follows the list's location: the list announces its own failure.
            (AppError::DeviceUnresponsive("Phone".into()), false, false),
        ];
        for (error, by_user, announced) in cases {
            let what = format!("{error:?}");
            let (state, dialogs) =
                create_test_state_observing_dialogs(Arc::new(MockFileSystem::new(vec![])));
            let (mut state, section) = devices_section_in(state, &[device("usb#1", "Phone")]);
            let node = device_children(&state, section)[0].0;
            let job = crate::application::job_manager::JobId::from_raw(3330);
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .insert(node, job);
            if by_user {
                TreeController::note_user_expansion(&mut state, node);
            }

            with_modal_pump(&mut state, |state, window| {
                TreeController::handle_tree_expansion_complete(
                    state,
                    window,
                    node as isize,
                    job,
                    Err(error),
                )
            });

            let shown = dialogs.error_calls.lock().unwrap().len();
            assert_eq!(shown, usize::from(announced), "{what} (by user: {by_user})");
            assert!(
                state.ui.tree_view_state.user_expansions.is_empty(),
                "the mark is consumed at completion"
            );
        }
    }

    /// An expansion the user asked for on a device is noted as a device wait, so a long wait is
    /// announced (#3330).
    ///
    /// **Fails when**: the expansion is not noted — expanding a folder of a locked phone with ▶
    /// shows nothing for two minutes.
    #[test]
    fn a_user_expansion_on_a_device_is_noted_as_a_wait() {
        let (mut state, section) = devices_section_state(&[device("usb#1", "Phone")]);
        let node = device_children(&state, section)[0].0;
        let job = crate::application::job_manager::JobId::from_raw(3330);
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(node, job);

        TreeController::note_user_expansion(&mut state, node);

        let noted: Vec<_> = state
            .ui
            .wpd_device_watch
            .waits
            .iter()
            .map(|w| (w.job, w.device.clone()))
            .collect();
        assert_eq!(noted, vec![(job, "Phone".to_string())]);
    }

    /// A device root that enumerates no storage at all is reported as an error (#3326), the same
    /// "storage not visible" error the list gives a folder below it (#3341).
    ///
    /// **Fails when**: the error is another device error (the tree's toast would give different
    /// guidance from the list for the same state, e.g. "not responding" on "Charge only"), or the
    /// empty enumeration is returned as an empty result — the completion
    /// would mark the device node loaded and empty, and after unlocking neither re-expanding it
    /// nor F5 in the list (which does not touch the tree) reads it again. (That an error leaves
    /// the node unloaded is pinned by `a_failed_device_listing_leaves_the_node_unloaded`.)
    #[test]
    fn a_device_root_with_no_storage_is_an_error() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(PathBuf::from("/"), Vec::new());

        let result = super::device_root_children(&fs, "Phone", &Default::default());

        assert!(
            matches!(
                result,
                Err(crate::domain::error::AppError::DeviceStorageUnavailable(ref d)) if d == "Phone"
            ),
            "{result:?}"
        );
    }

    /// Storages that exist but are all hidden by a pattern are an ordinary empty result (#3326).
    ///
    /// **Fails when**: the "no storage" check looks at the filtered result — the reload of an
    /// expanded device would then keep the storages the list no longer shows.
    #[test]
    fn storages_hidden_by_a_pattern_are_an_empty_result() {
        let fs = MockFileSystem::new(vec![]);
        fs.set_directory_listing(
            PathBuf::from("/"),
            vec![FileItem::new(
                "内部共有ストレージ".to_string(),
                PathBuf::from("/内部共有ストレージ"),
                FileType::Directory,
                0,
                None,
                0,
            )],
        );
        let visibility = crate::application::visibility_filter::VisibilityFilter {
            show_hidden: false,
            hide: crate::domain::name_matcher::NameMatcher::parse("内部共有ストレージ")
                .map(Arc::new),
        };

        let result = super::device_root_children(&fs, "Phone", &visibility);

        assert!(
            matches!(result, Ok(ref dirs) if dirs.is_empty()),
            "{result:?}"
        );
    }

    /// An empty result on a device root that already shows storages removes them (#3326).
    ///
    /// **Fails when**: an empty result on a device root is discarded — storages the list hides
    /// now (an always-hidden pattern) stay in the tree.
    #[test]
    fn an_empty_result_removes_the_stale_storages_of_a_device() {
        let (mut state, section) = devices_section_state(&[device("usb#1", "Phone")]);
        let node = device_children(&state, section)[0].0;
        expand_and_load(&mut state, node, vec![dir_item("/内部共有ストレージ")]);
        let hwnd = HWND(std::ptr::null_mut());
        let job = crate::application::job_manager::JobId::from_raw(3326);
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(node, job);

        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            node as isize,
            job,
            Ok(Vec::new()),
        );

        assert!(child_names(&state, node).is_empty());
    }

    /// The children of a device are registered as locations on that device (#3326).
    ///
    /// **Fails when**: the in-device path the WPD FS returns (`/DCIM`) is read with
    /// `from_string` again — the child would point at the local `\DCIM`, so selecting it opens
    /// the wrong place and following the current location never finds it.
    #[test]
    fn device_children_are_registered_as_device_locations() {
        let (mut state, section) = devices_section_state(&[device("usb#1", "Phone")]);
        let node = device_children(&state, section)[0].0;
        let hwnd = HWND(std::ptr::null_mut());
        let job = crate::application::job_manager::JobId::from_raw(3326);
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(node, job);

        TreeController::handle_tree_expansion_complete(
            &mut state,
            hwnd,
            node as isize,
            job,
            Ok(vec![FileItem::new(
                "DCIM".to_string(),
                PathBuf::from("/DCIM"),
                FileType::Directory,
                0,
                None,
                0,
            )]),
        );

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        let child = tv.node_children(node)[0];
        assert_eq!(
            state.ui.tree_view_state.item_map.get(&child),
            Some(&VirtualPath::Wpd {
                device: "Phone".to_string(),
                path: "/DCIM".to_string(),
            })
        );
    }

    /// A tree with the "Pinned" section holding one pin at `pin`, of any scheme (#3327 / #3336).
    /// Returns the state, the pin's node, and a job manager is installed so that a submission is
    /// observable.
    fn pinned_folder_state(pin: &VirtualPath) -> (WindowState, NodeHandle) {
        use crate::infrastructure::pinned_root_filesystem::PINNED_ROOT_PATH;
        let (mut state, _fs) = create_test_state();
        // Without a job manager every submission is a no-op, and "nothing was submitted" would
        // hold whatever the code did.
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        let view = Box::new(MockTreeView::new(vec![dir_item(PINNED_ROOT_PATH)]));
        let section = view.root_nodes()[0];
        let item = FileItem::new(
            "pin".to_string(),
            PathBuf::from(pin.to_canonical_url()),
            FileType::Directory,
            0,
            None,
            0,
        );
        let node = view.set_children_ordered(section, vec![item])[0];
        let map = &mut state.ui.tree_view_state.item_map;
        map.insert(
            section,
            VirtualPath::Physical(PathBuf::from(PINNED_ROOT_PATH)),
        );
        map.insert(node, pin.clone());
        state.ui.tree_view_state.view = Some(view);
        (state, node)
    }

    fn sftp_pin(path: &str) -> VirtualPath {
        VirtualPath::Sftp {
            host: "host-3327".to_string(),
            port: 22,
            user: "alice".to_string(),
            path: path.to_string(),
        }
    }

    /// Expanding a pinned SFTP folder lists its server path on that connection's FS (#3327).
    ///
    /// **Fails when**: a connection-type node falls through to the local/shell fallback again (the
    /// listing of the URL fails on the local FS, so a pin could never be expanded), or the path
    /// handed to the connection FS is the URL instead of the server-side path.
    #[test]
    fn expanding_a_pinned_connection_folder_lists_it_on_the_connection_fs() {
        let pin = sftp_pin("/home/alice");
        let (mut state, node) = pinned_folder_state(&pin);
        let sftp_fs = Arc::new(MockFileSystem::new(vec![]));
        let pane = state.ui.pane_manager.active_pane_index();
        state.ui.pane_manager.panes[pane]
            .sftp_connections
            .inject_for_test("host-3327", 22, sftp_fs.clone());

        TreeController::populate_tree_children(
            &mut state,
            HWND(std::ptr::null_mut()),
            node,
            &pin.to_path_buf(),
        );

        assert!(
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .contains_key(&node),
            "the listing of the pin is submitted"
        );
        let listed = |fs: &MockFileSystem| {
            fs.get_calls().into_iter().any(|c| {
                matches!(c, crate::tests::mocks::file_system_mock::CallLog::ListDirectory(p)
                    if p == Path::new("/home/alice"))
            })
        };
        crate::tests::wait::until(
            || listed(&sftp_fs),
            "the SFTP FS to list the server path `/home/alice`",
        );
    }

    /// Expanding a pinned connection that is not registered submits nothing (#3327).
    ///
    /// **Fails when**: the node falls through to the local fallback again — that submits a
    /// listing of the URL against the local FS, whose failure was applied as "no children", so the
    /// pin stayed empty even after connecting.
    #[test]
    fn expanding_an_unregistered_connection_submits_nothing() {
        let pin = sftp_pin("/home/alice");
        let (mut state, node) = pinned_folder_state(&pin);
        // The view marks the node expanded before asking for its children.
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .expand_node(node);

        TreeController::populate_tree_children(
            &mut state,
            HWND(std::ptr::null_mut()),
            node,
            &pin.to_path_buf(),
        );

        assert!(
            state.ui.tree_view_state.in_flight_expansions.is_empty(),
            "an unregistered connection submits nothing (and never a local listing)"
        );
        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(!tv.is_node_loaded(node), "the pin stays unloaded");
        assert!(
            !tv.is_node_expanded(node),
            "the pin is collapsed, so its arrow points right again"
        );
    }

    /// The children of a connection-type folder keep its scheme and are built from the row's
    /// server path (#3327).
    ///
    /// **Fails when**: the child location is read with `from_string` (a local `Physical` path, so
    /// selecting the child opens a local folder), or built by joining the display name — for
    /// Seafile directly under the root (the segment is the repo ID) and for MEGA (the segment is a
    /// node handle) the name points elsewhere.
    #[test]
    fn connection_children_keep_the_scheme_and_use_the_row_path() {
        let seafile_root = VirtualPath::Seafile {
            host: "sea.example".to_string(),
            port: 443,
            user: "bob@example.com".to_string(),
            path: "/".to_string(),
            secure: true,
        };
        let mega_root = VirtualPath::Mega {
            user: "carol@example.com".to_string(),
            path: "/h0".to_string(),
        };
        let cases = [
            (sftp_pin("/home/alice"), "sub", "/home/alice/sub"),
            (seafile_root, "Library", "/repo-id-1"),
            (mega_root, "Photos", "/h0/h1"),
        ];
        for (parent, name, row_path) in cases {
            let (mut state, node) = pinned_folder_state(&parent);
            let job = crate::application::job_manager::JobId::from_raw(3327);
            state
                .ui
                .tree_view_state
                .in_flight_expansions
                .insert(node, job);

            TreeController::handle_tree_expansion_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                node as isize,
                job,
                Ok(vec![FileItem::new(
                    name.to_string(),
                    PathBuf::from(row_path),
                    FileType::Directory,
                    0,
                    None,
                    0,
                )]),
            );

            let tv = state.ui.tree_view_state.view.as_ref().unwrap();
            let child = tv.node_children(node)[0];
            assert_eq!(
                state.ui.tree_view_state.item_map.get(&child),
                Some(&parent.sibling_from_fs_path(Path::new(row_path))),
                "{parent:?}"
            );
            assert_eq!(
                state
                    .ui
                    .tree_view_state
                    .item_map
                    .get(&child)
                    .map(|vp| vp.to_fs_path()),
                Some(PathBuf::from(row_path)),
                "{parent:?}"
            );
        }
    }

    /// The log of a failed connection expansion names only the scheme (#3327 review).
    ///
    /// **Fails when**: the URL is logged — for S3 it carries the access key ID, and for every
    /// connection the host and the folder names, into a log users attach to bug reports.
    #[test]
    fn a_failed_connection_expansion_logs_only_the_scheme() {
        let s3 = VirtualPath::S3 {
            host: "minio.internal".to_string(),
            port: 9000,
            user: "AKIAEXAMPLEKEY".to_string(),
            path: "/private-bucket/secret".to_string(),
            secure: false,
        };
        for (location, scheme) in [(s3, "s3http"), (sftp_pin("/home/alice"), "sftp")] {
            let logged = TreeController::scheme_for_log(&location);
            assert_eq!(logged, scheme, "{location:?}");
        }
    }

    /// The listing filter of an expansion is the one saved for that folder, for every scheme
    /// family the tree expands through a path that is not an address (#3327 / #3336).
    ///
    /// **Fails when**: the filter is looked up from the path handed to the FS — the server path
    /// (`/home/alice`), the in-device path (`/Internal/DCIM`) or a bare file ID (`id1`), each read
    /// as a local path — so a per-folder "show hidden files" saved for the folder never applies in
    /// the tree, and the tree disagrees with the list of the same folder.
    #[test]
    fn expansion_filters_with_the_folders_own_settings_for_every_scheme() {
        let segments = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(id, name)| (id.to_string(), name.to_string()))
                .collect::<Vec<_>>()
        };
        let folders = [
            sftp_pin("/home/alice"),
            VirtualPath::GoogleDrive {
                segments: segments(&[("root", "Google Drive"), ("id1", "Folder1")]),
            },
            VirtualPath::Box {
                segments: segments(&[("0", "Box"), ("123", "Folder1")]),
            },
            VirtualPath::PCloud {
                segments: segments(&[("d0", "pCloud"), ("d123", "Folder1")]),
            },
            VirtualPath::Dropbox {
                url: "https://www.dropbox.com/home/Work".to_string(),
            },
            VirtualPath::OneDrive {
                url: "https://onedrive.live.com/Documents/Work".to_string(),
            },
            VirtualPath::SharePoint {
                url: "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Work"
                    .to_string(),
            },
            VirtualPath::Wpd {
                device: "Pixel 8".to_string(),
                path: "/Internal/DCIM".to_string(),
            },
        ];
        for folder in folders {
            let (mut state, node) = pinned_folder_state(&folder);
            let mut config = crate::domain::config::AppConfig::default();
            config.set_folder_show_hidden(folder.to_canonical_url(), true);
            state.services.config_repository = Some(Arc::new(
                crate::presentation::windows::window_state::pane_test_support::FixedConfigStore(
                    config,
                ),
            ));

            // The path `load_tree_children` hands to the FS for these families.
            let location = TreeController::visibility_location(&state, node, &folder.to_fs_path());

            assert_eq!(location, folder);
            assert!(
                DirectoryListingController::resolve_visibility(&state, &location).show_hidden,
                "the per-folder setting reaches the tree's listing: {folder:?}"
            );
        }
    }

    /// A local node keeps reading the path handed to the FS (#3336): the widened lookup is scoped
    /// to cloud and connection-type nodes and leaves local and shell nodes as they were.
    ///
    /// **Fails when**: the node's own location is used for every node — a change of behavior for
    /// local and shell nodes that #3336 did not ask for (the node and the path are made to differ
    /// here only so the two sources can be told apart).
    #[test]
    fn a_local_expansion_reads_the_listed_path() {
        let section = VirtualPath::Physical(PathBuf::from(r"C:\Section"));
        let (state, node) = pinned_folder_state(&section);

        let location = TreeController::visibility_location(&state, node, Path::new(r"C:\Data"));

        assert_eq!(location, VirtualPath::Physical(PathBuf::from(r"C:\Data")));
    }

    /// A failed listing of a connection-type folder leaves the node unloaded, so it can be read
    /// again (#3327, the owner's choice A).
    ///
    /// **Fails when**: the failure is applied as "no children" — the arrow disappears and
    /// expanding it again after the server is back (or after connecting) never lists it.
    #[test]
    fn a_failed_connection_listing_leaves_the_node_unloaded() {
        let pin = sftp_pin("/home/alice");
        let (mut state, node) = pinned_folder_state(&pin);
        state
            .ui
            .tree_view_state
            .view
            .as_ref()
            .unwrap()
            .expand_node(node);
        let job = crate::application::job_manager::JobId::from_raw(3327);
        state
            .ui
            .tree_view_state
            .in_flight_expansions
            .insert(node, job);

        TreeController::handle_tree_expansion_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            node as isize,
            job,
            Err(crate::domain::error::AppError::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "connection reset",
            ))),
        );

        let tv = state.ui.tree_view_state.view.as_ref().unwrap();
        assert!(
            !tv.is_node_loaded(node),
            "the node stays unloaded so that the next expansion lists it again"
        );
        assert!(
            !tv.is_node_expanded(node),
            "the node is collapsed, so its arrow points right again instead of an empty expanded node"
        );
    }
}
