use crate::application::job_manager::JobId;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::specs::TreeViewOperation;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// The kind of OneDrive to navigate to after sign-in
#[derive(Clone, PartialEq)]
pub enum OneDrivePending {
    Personal,
    Business,
}

/// The node handle of the tree. In `#480` Phase G-3 the production view moved to the unified
/// owner-draw view (`ItemListView` tree mode), and the node identifier changed from the native
/// TreeView's `HTREEITEM` (`isize`) to a **stable arena index** (`usize`) of
/// [`TreeItemModel`](crate::application::tree_item_model::TreeItemModel). It does not change on
/// expand/collapse/sort either.
pub type NodeHandle = usize;

#[derive(Default)]
pub struct TreeViewState {
    pub view: Option<Box<dyn TreeViewOperation>>,
    pub ignore_selection_change: bool,
    /// The tree selection lock (#1898). While raised, the tree's selection is decoupled from
    /// navigation — the selection moves but the active pane does not navigate (navigation is
    /// Enter), and the tree does not follow the pane's navigation either. Session-only and not
    /// saved to the config (if the next launch started in a state of "selecting does not open", it
    /// would be read as broken). Reads and writes go through `is_locked` / `set_locked` /
    /// `toggle_lock` of `TreeController`.
    pub locked: bool,
    /// The section roots (`section_specs()` order) that the current tree model was built with
    /// hidden (#2999). `build_tree_roots` sets it; a settings change rebuilds the tree only when
    /// the config's set differs from this one, and saving keeps the collapsed state of these
    /// sections, which have no node to read it from.
    pub hidden_sections: Vec<&'static str>,
    /// The collapsed state of the Devices section to use while the section has no node (0 devices,
    /// #3323): `refresh_devices_section` records it when the last device goes away and applies it
    /// when the first one comes back, and saving keeps it. While the node exists, the node's own
    /// expansion is the truth. `build_tree_roots` seeds it from `collapsed_tree_sections`, so
    /// a rebuild of the tree (`rebuild_tree_roots`) re-seeds it from the saved config, like the
    /// collapsed state of every other section.
    pub devices_collapsed: bool,
    /// Whether the current tree model was built with `[tags] enabled = false` (#3031), which
    /// leaves the Tags section out. `build_tree_roots` sets it, and a settings change rebuilds
    /// the tree when the config disagrees. Stored negated so that `Default` (`false`) matches an
    /// unset config, where tags are enabled.
    pub tags_disabled: bool,
    pub item_map: HashMap<NodeHandle, VirtualPath>,
    /// The place a tree right-click menu was opened on, handed to the item chosen from it
    /// (#3044). Set by the menu just before it forwards "Open in New Tab", "Open in Other Pane" or
    /// "Remove Pin" as `WM_COMMAND`, and taken by those handlers.
    ///
    /// It is carried as a `VirtualPath` captured when the menu was built, not re-resolved from a
    /// node: the menu's modal loop keeps processing app messages, and a settings change rebuilding
    /// the roots or a watch refresh re-fetching the children replaces the node handles while the
    /// menu is open — a node read after that resolves to nothing, or to the re-synced current
    /// location.
    pub menu_target: Option<VirtualPath>,
    pub pending_selection_path: Option<VirtualPath>,
    /// The navigation target (canonical URL, #1306) that the record "the loaded ancestors were
    /// re-fetched" belongs to. When the target changes,
    /// [`reloaded_ancestors`](Self::reloaded_ancestors) is discarded.
    pub reload_target: Option<String>,
    /// The ancestor nodes whose children have already been re-fetched for the current navigation
    /// target (#1306).
    ///
    /// On an FS with no watching, "a child created after attachment under an already loaded parent"
    /// does not appear in the tree, so it is re-fetched by completing the ancestor chain. But some
    /// children do not appear even after a re-fetch (hidden folders under a hide setting, etc.), so
    /// for the same navigation target it is limited to once per node to cut off an infinite loop of
    /// round trips.
    pub reloaded_ancestors: std::collections::HashSet<NodeHandle>,
    /// Notes the "parent of that node" of an operation submitted on the tree's selected node, per
    /// JobId (#1306).
    ///
    /// The operation source is **known only at submission**, so it is noted at submission. Judging
    /// by the focus at completion would miss it whenever the focus merely moved to the list after
    /// submission. What is held is not a node handle but a `VirtualPath` — because handles are
    /// invalidated and reused by a re-fetch of the parent or a rebuild of the tree.
    ///
    /// **It cannot be a single slot.** Operations run concurrently, so submitting another job
    /// before an earlier tree operation completes would overwrite the record, and the first
    /// completion could no longer re-fetch the parent. The entry is always removed at the
    /// corresponding completion (`handle_file_op_complete`).
    pub pending_parent_reloads: HashMap<JobId, VirtualPath>,
    /// The IDs of running tree expansion jobs. node → JobId.
    /// - Prevents double loading: on a new submission, if an entry already exists, the old job is
    ///   stopped with `request_cancel(old_id)` and overwritten by the new job.
    /// - Discards a stale completion: the receiving side updates the tree only when
    ///   `completion.job_id == self[node]`, and on a mismatch (canceled / overwritten) discards the
    ///   payload.
    pub in_flight_expansions: HashMap<NodeHandle, JobId>,
    /// The expansion jobs the user asked for (▶ / →, `ILVN_EXPAND_NEEDED`), as opposed to those
    /// following the list's location (#3330). Only their failures are announced with the device
    /// guidance: a following load fails together with the list's own listing, which already
    /// announces it. Removed at the job's completion, current or stale.
    pub user_expansions: HashSet<JobId>,
    /// The folder nodes scheduled to be reopened at startup (#1456). In **shallowest-first order**,
    /// consumed one at a time by
    /// [`TreeController::apply_pending_expansions`](super::TreeController::apply_pending_expansions).
    ///
    /// It is narrowed on the pushing side under the same condition by which the save side
    /// (`window.expanded_tree_nodes` of the config) narrows to **local real paths only**. So that
    /// even if a cloud path is written into the config by hand, an OAuth refresh or an SFTP
    /// connection does not run merely by opening the app.
    pub pending_expansions: Vec<VirtualPath>,
    /// The site (url, label) to register after SharePoint sign-in
    pub pending_sharepoint_site: Option<(String, String)>,
    /// The kind to navigate to after OneDrive sign-in
    pub pending_onedrive_nav: Option<OneDrivePending>,
    /// The cloud path to navigate to after sign-in, started from the address bar etc.
    pub pending_cloud_nav: Option<VirtualPath>,
    /// A flag to expand the SP root node after SharePoint sign-in
    pub pending_sharepoint_root_expand: bool,
    /// The set of nodes whose icons are resolved (#477). A flag so that they are not resubmitted on
    /// the next scroll. When the node is deleted, it is cleaned up by `gc_role_bookkeeping`.
    pub resolved_role_handles: HashSet<NodeHandle>,
    /// Role resolution jobs that were submitted and are not complete (node → JobId). Those that
    /// went outside the visible range by scrolling get `request_cancel` and are then removed, and
    /// when they come back into the visible range they are resubmitted.
    pub in_flight_role_jobs: HashMap<NodeHandle, JobId>,
    /// The generation of child node attachment (`set_children`) (#1206). Held **per parent
    /// directory**, and advanced every time that parent's children are replaced. Used to check,
    /// before applying the result of a background stat, whether it matches the value at drain time.
    /// The key is the same real local absolute path as the watch target (clouds etc. are not
    /// watched, so they are not held).
    ///
    /// Merely re-looking up a node's existence and expanded/loaded state would miss the case where
    /// **the same node was collapsed and re-expanded** during the stat. The children after the
    /// re-expansion are authoritative, so putting a stale `Added` into them grows a node that does
    /// not exist, and a stale `Removed` deletes a node that survived (the same point as the list
    /// side's [`sort_generation`](super::tab::Tab::sort_generation)).
    ///
    /// **It must not be one for the whole tree** (PR#1213 re-review finding). With one, even the
    /// expansion completion of a node unrelated to the parents contained in the result would
    /// discard all batches, and drained events would be lost (unless an additional notification
    /// came, that change would never be reflected).
    pub population_generations: HashMap<PathBuf, u64>,
    /// A monotonically increasing token handed out to
    /// [`population_generations`](Self::population_generations) (PR#1213 re-re-review finding).
    ///
    /// **It must not be implemented by counting again from 1 per parent.** The entry of a parent
    /// that left watching is dropped by `reconcile_tree_watchers`, so following "collapse during
    /// the stat → entry vanishes → re-expansion starts from 1" returns to the same value as the
    /// original (ABA). It would miss exactly the case to detect: collapsing and re-expanding during
    /// a stat. If values are handed out from here, the same parent never gets the same value again
    /// even across the life and death of a watcher.
    population_clock: u64,
}

impl TreeViewState {
    pub fn new(_fs: std::sync::Arc<dyn crate::domain::FileSystem>) -> Self {
        Self::default()
    }

    /// Records that the children of `node` were replaced (#1206). Always called on the routes that
    /// call `set_children`.
    ///
    /// A node that cannot be resolved to a real local absolute path (cloud / pseudo file system) is
    /// outside watching = no background stat batch comes either, so it does nothing.
    pub fn bump_population_generation(&mut self, node: NodeHandle) {
        let Some(dir) = self
            .item_map
            .get(&node)
            .and_then(|vp| vp.as_physical_path())
            .filter(|p| p.is_absolute())
            .map(|p| p.to_path_buf())
        else {
            return;
        };
        self.population_clock += 1;
        self.population_generations
            .insert(dir, self.population_clock);
    }

    /// The current child attachment generation of `dir`. Unrecorded (not yet populated, or dropped
    /// after leaving watching) is 0, and the clock is handed out from 1, so it matches no batch's
    /// note.
    pub fn population_generation_of(&self, dir: &std::path::Path) -> u64 {
        self.population_generations.get(dir).copied().unwrap_or(0)
    }
}
