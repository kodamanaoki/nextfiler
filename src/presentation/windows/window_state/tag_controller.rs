//! Assigning/removing file tags (#641 / #1317) and launching the dialog that manages tag
//! definitions.
//!
//! The assignment itself is done by [`TagManager`](crate::application::tag_manager::TagManager),
//! and the storage is `tags.toml`
//! ([`TagRepository`](crate::infrastructure::tag_repository::TagRepository)). This module is
//! responsible for only three things: "selected items -> canonical URL", "the meaning of the
//! toggle", and "saving and redrawing".
//!
//! # Toggle with multiple selection
//!
//! If the tag is on **all** of the selection, remove it; otherwise assign it to all. From the
//! "only some have it" state it falls to the assigning side — falling to the removing side would
//! leave the user, who pressed to assign, with nothing assigned and, worse, would also erase what
//! was already assigned. The menu check uses the same decision (checked only when all have it),
//! so the state that is seen matches the result of the press.
//!
//! # Quick assign (#1410)
//!
//! [`open_quick_popup`](TagController::open_quick_popup) lines up the same tag list in a popup and
//! gives the first 9 entries number-key accelerators. **The chosen item is returned to the
//! ordinary `WM_COMMAND` dispatch as its band id**, so the semantics of the toggle exist in
//! exactly one place. [`handle_clear_tags`](TagController::handle_clear_tags) is "remove every
//! assigned tag", a one-shot operation in place of repeating individual toggles.
//!
//! # Division of roles with auto-assignment rules (#1455)
//!
//! **Only manual assignments can be moved by assigning/removing**; a tag that a rule hands out
//! ([`tag_rule`](crate::application::tag_rule)) is not in the assignment table, so there is
//! nothing to remove. So the menu shows an item whose press "would not change what is seen" as a
//! **disabled item with a check** ([`menu_state`](TagController::menu_state)). Leaving an item
//! that can be pressed yet does nothing would produce a state that looks broken: "I removed it but
//! the badge does not disappear".
//!
//! "Remove All Tags" likewise drops only manual assignments. If one wants to stop a rule, fixing
//! the rule is the proper way; a form in which a per-item operation could override the condition
//! would make it impossible to trace which one is in effect.

use super::WindowState;
use super::popup_host::{self, PopupRequest};
use crate::application::item_model::MetadataKey;
use crate::application::navigator::{item_identity_key, scope_witness};
use crate::application::tag_manager::TagManager;
use crate::domain::file_system::FileItem;
use crate::domain::fs_resolver::{LocationFileSystemResolver, ScopedLocationResolver};
use crate::domain::tag::{Tag, TagId, TagStore};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::toast_notification::ToastOptions;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONWARNING, MB_YESNO, MESSAGEBOX_RESULT, MessageBoxW,
};
use windows::core::HSTRING;

pub struct TagController;

impl TagController {
    /// The list of defined tags (in display order). Empty if the tag feature is not wired up.
    ///
    /// Because menu construction and the receipt of `WM_COMMAND` pass through **the same
    /// function**, the correspondence between the band index and the actual tag is preserved (the
    /// same practice as the templates of #884 and the user commands of #867).
    pub fn tags(state: &WindowState) -> Vec<Tag> {
        state
            .ui
            .tags
            .store()
            .map(|store| store.tags())
            .unwrap_or_default()
    }

    /// The items selected in the active pane (deduplicated, in selection order).
    ///
    /// The key derivation is the same
    /// [`item_identity_key`](crate::application::navigator::item_identity_key) as the display side
    /// (`TagDecorator`). Items in a location that cannot be remembered (under a section heading,
    /// etc.) are dropped.
    ///
    /// **Call this only once per menu construction.** The keys are rebuilt for each selected
    /// item, so calling it again for every tag would make the derivation selection count × tag
    /// count (selecting everything in a large folder and right-clicking would feel like a freeze).
    ///
    /// It holds the witness and the item itself, not just the key, because the auto-assignment
    /// rule (#1455) decides the location restriction by the ancestor's witness and the kind and
    /// modification time by the item. The key alone cannot look up the tags that rules hand out.
    pub fn selected_targets(state: &WindowState) -> Vec<TagTarget> {
        let idx = state.ui.pane_manager.active_pane_index();
        let pane = &state.ui.pane_manager.panes[idx];
        Self::targets_from_items(
            pane.get_current_path(),
            pane.get_selected_file_items_with_metadata(),
        )
    }

    /// Builds the targets of assigning/removing from a list of items (those showing `current`)
    /// (deduplicated, order kept). The one place so that
    /// [`selected_targets`](Self::selected_targets) and the Details tab
    /// ([`details_targets`](Self::details_targets)) pass through the same derivation.
    fn targets_from_items(
        current: &VirtualPath,
        items: Vec<(FileItem, MetadataKey)>,
    ) -> Vec<TagTarget> {
        let mut targets: Vec<TagTarget> = Vec::new();
        for (item, metadata) in items {
            if let Some(key) = item_identity_key(current, &item)
                && !targets.iter().any(|t| t.key == key)
            {
                let scope = scope_witness(current, &item);
                targets.push(TagTarget {
                    key,
                    scope,
                    item,
                    metadata,
                });
            }
        }
        targets
    }

    /// The target of assigning/removing for one item (the derivation of the key and witness is the
    /// same as [`selected_targets`](Self::selected_targets)). `None` for `..` and for an item in a
    /// location that cannot be remembered.
    ///
    /// `metadata` is the scanned value from the list model (#2578; `Unscanned` if it cannot be
    /// obtained).
    pub fn target_for_item(
        current: &VirtualPath,
        item: &FileItem,
        metadata: MetadataKey,
    ) -> Option<TagTarget> {
        if item.file_type == crate::domain::FileType::ParentDir {
            return None;
        }
        Self::targets_from_items(current, vec![(item.clone(), metadata)])
            .into_iter()
            .next()
    }

    /// The targets for which the Details tab (#1507) shows and operates tags. Same as the target
    /// the Details tab shows — with 2 or more marks, all those marks; otherwise the cursor row
    /// (excluding `..`). Empty if there is nothing (the current folder is being shown), the tag
    /// feature is unavailable, or it is inside the Recycle Bin.
    ///
    /// **It is empty when there is one mark and the cursor is on a different row, and when there
    /// are 2 or more marks and the cursor is on the landing row of a preview advance.** Details
    /// shows the cursor row, but [`selected_targets`](Self::selected_targets), which the "+" popup
    /// targets, is the marked rows, so the row being shown and the row being operated would
    /// disagree.
    pub fn details_targets(state: &WindowState, pane_index: usize) -> Vec<TagTarget> {
        if !state.ui.tags.is_active() {
            return Vec::new();
        }
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return Vec::new();
        };
        let current = pane.get_current_path();
        if current.is_recycle_bin() {
            return Vec::new();
        }
        // While the cursor is on the advance landing row (#2430), Details shows the landing row
        // even if marks remain. Showing the marks' common tags there would make the row being
        // shown and the row that "x" and "+" operate on (the marks) disagree (PR#2610 review P2)
        // — so, as with one mark + the cursor on another row, nothing is shown.
        let on_advanced_row = super::PreviewController::on_advanced_row(state, pane_index);
        let marked = pane.get_marked_file_items_with_metadata();
        if marked.len() >= 2 {
            if on_advanced_row {
                return Vec::new();
            }
            return Self::targets_from_items(current, marked);
        }
        let Some(lv) = pane.active_tab().list_view.as_ref() else {
            return Vec::new();
        };
        let Some(target) = lv
            .get_focused_item_index()
            .and_then(|index| {
                let index = index as usize;
                lv.item_at(index).map(|item| {
                    let metadata = lv.metadata_at(index).unwrap_or(MetadataKey::Unscanned);
                    (item, metadata)
                })
            })
            .and_then(|(item, metadata)| Self::target_for_item(current, &item, metadata))
        else {
            return Vec::new();
        };
        match marked.first() {
            Some(mark)
                if item_identity_key(current, &mark.0).as_deref() != Some(target.key.as_str()) =>
            {
                Vec::new()
            }
            _ => vec![target],
        }
    }

    /// The tags to line up in the Details tab, and whether to show each tag's "x" (#1507).
    ///
    /// For a single target, all assigned tags (manual + rule); for multiple targets, **only the
    /// tags on all targets** (common tags). The "x" uses the same decision as
    /// [`menu_state`](Self::menu_state) — only when checked and pressable. Showing it on a tag
    /// that comes only from a rule would leave the appearance unchanged on press and erase only the
    /// manual assignment (#1455).
    pub fn details_tags(state: &WindowState, targets: &[TagTarget]) -> Vec<(Tag, bool)> {
        let Some(store) = state.ui.tags.store() else {
            return Vec::new();
        };
        let Some((first, rest)) = targets.split_first() else {
            return Vec::new();
        };
        let mut common =
            store.tags_for_item(&first.key, first.scope.as_deref(), &first.item, &|| {
                first.metadata.value().cloned()
            });
        for target in rest {
            if common.is_empty() {
                break;
            }
            let ids: Vec<TagId> = store
                .tags_for_item(&target.key, target.scope.as_deref(), &target.item, &|| {
                    target.metadata.value().cloned()
                })
                .into_iter()
                .map(|t| t.id)
                .collect();
            common.retain(|t| ids.contains(&t.id));
        }
        common
            .into_iter()
            .map(|tag| {
                let menu = menu_state_for(store.as_ref(), targets, &tag.id);
                let removable = menu.checked && menu.enabled;
                (tag, removable)
            })
            .collect()
    }

    /// The "x" on a chip in the Details tab. Removes that tag's manual assignment from **all** of
    /// the Details tab's targets ([`details_targets`](Self::details_targets)). It is not put on
    /// the history (same as the toggle; it can be assigned again).
    ///
    /// Only tags whose "removal changes the appearance" can be pressed
    /// ([`details_tags`](Self::details_tags)), but the state may have moved after the press
    /// (assigned/removed through another route), so for a target that does not have it, `unassign`
    /// returns `false` and nothing happens.
    pub fn handle_unassign_tag(state: &mut WindowState, tag: &TagId) {
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let idx = state.ui.pane_manager.active_pane_index();
        let mut changed = false;
        for TagTarget { key, .. } in Self::details_targets(state, idx) {
            changed |= store.unassign(&key, tag);
        }
        if changed {
            Self::persist_and_refresh(state);
        }
    }

    /// The chip body in the Details tab: moves the active pane to that tag's aggregate
    /// (`tag://{id}`). It is the same [`NavigationController::navigate_to_path`] as the tree's
    /// "Tags" section and the breadcrumbs (a locked tab diverts to a new tab).
    ///
    /// [`NavigationController::navigate_to_path`]: super::NavigationController::navigate_to_path
    pub fn open_tag(state: &mut WindowState, window: HWND, tag: &TagId) {
        let idx = state.ui.pane_manager.active_pane_index();
        super::NavigationController::navigate_to_path(
            state,
            window,
            idx,
            VirtualPath::TagQuery {
                id: tag.as_str().to_string(),
            },
            None,
        );
    }

    /// How one tag lined up in the menu looks (#1455).
    ///
    /// - The **check** is "the state that is seen" — whether the tag is on all of the selection.
    ///   Whether it is a manual assignment or comes from a rule does not matter. If a badge is
    ///   shown but the menu is blank, what is seen and the menu disagree.
    /// - The **enabled state** is "whether pressing it **changes what is seen**".
    ///
    /// There are only two outcomes of a press ([`handle_toggle_tag`](Self::handle_toggle_tag)). If
    /// all have it, the manual assignment is removed; otherwise it is assigned to all. The latter
    /// presupposes "there is a target that does not have it", so it always changes something. The
    /// former changes something only when there is a target that **has it manually and that no
    /// rule hands out** — for a target that a rule also hands out, the badge remains even if the
    /// manual assignment is dropped.
    ///
    /// So it cannot be pressed either when there are only targets where the manual assignment and
    /// the rule **overlap**. If it could be pressed there, only the manual assignment would vanish
    /// with no change in appearance, and from then on that tag would be "rule-derived only" and
    /// could not be restored from the menu (it would also silently drop out of the cross-folder
    /// aggregate view). To drop a duplicated manual assignment, use "Remove All Tags" — that one
    /// decides the enabled state by looking only at manual assignments.
    ///
    /// If `targets` is empty, it is "unchecked and not pressable". Making empty checked would make
    /// every item look assigned although nothing is selected.
    pub fn menu_state(state: &WindowState, targets: &[TagTarget], tag: &TagId) -> TagMenuState {
        let Some(store) = state.ui.tags.store() else {
            return TagMenuState::default();
        };
        menu_state_for(store.as_ref(), targets, tag)
    }

    /// Handling when an item of the tag band
    /// ([`TAG_CMD_FIRST`](crate::presentation::components::menu::TAG_CMD_FIRST)) is chosen.
    /// `index` is the order of [`tags`](Self::tags).
    pub fn handle_toggle_tag(state: &mut WindowState, index: usize) {
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let Some(tag) = Self::tags(state).into_iter().nth(index) else {
            // The case where the tag disappeared after the menu was built. Doing nothing is
            // correct (closing up the index and falling to another tag would assign a tag
            // different from the one chosen).
            return;
        };
        let targets = Self::selected_targets(state);
        if targets.is_empty() {
            return;
        }
        // Whether to fall to the removing side is decided by **the same decision as the menu
        // check** (the effective assignment including rule-derived ones). If decided by manual
        // assignments alone, a tag that is seen as assigned by a rule would be checked, yet
        // pressing it would fall to "the assigning side" and change nothing (#1455).
        let remove = targets.iter().all(|t| {
            store
                .tags_for_item(&t.key, t.scope.as_deref(), &t.item, &|| {
                    t.metadata.value().cloned()
                })
                .iter()
                .any(|x| x.id == tag.id)
        });
        let mut changed = false;
        for TagTarget { key, .. } in &targets {
            changed |= if remove {
                store.unassign(key, &tag.id)
            } else {
                store.assign(key, &tag.id)
            };
        }
        if changed {
            Self::persist_and_refresh(state);
        }
    }

    /// The **identity key** of the drag source (the focused selection) (#1770). A drop onto a tag
    /// node is where the tag gets assigned, and both the allowed/denied cursor and the submission
    /// pass through here.
    ///
    /// **It is derived from the value before it is lowered to the FS boundary form.** The item
    /// list of a transfer (`TransferSource::path`) holds boundary paths, so it cannot be restored
    /// from there — a Google Drive / Box node in the tree becomes just the trailing ID, and a row
    /// of a connection file system in a cross-folder aggregate listing (`tag://{id}` /
    /// `pinned://`) becomes `/home/alice/a.txt` and loses its scheme. Looking up `identity_key_of`
    /// from a boundary path attaches to **a key nobody points at** — `file:///…/abc123` for the
    /// former and `file:///home/…` for the latter — so the drop is accepted yet appears in
    /// neither the badge nor the aggregate view (PR#2068 review P2).
    ///
    /// - Listing: the same [`selected_targets`](Self::selected_targets) as the right-click "Tags"
    ///   (`item_identity_key`). A row of a synthetic listing passes through as-is, since
    ///   `item.path` itself is the canonical URL.
    /// - Tree: from the `VirtualPath` of the node's `item_map`, via
    ///   [`location_identity_key`](crate::application::navigator::location_identity_key) (the same
    ///   derivation as the in-place rename of #1050; a flat-ID cloud falls to the canonical form
    ///   of the trailing ID).
    ///
    /// Locations whose key cannot be derived (inside the Recycle Bin, section headings, the
    /// synthetic container itself) are dropped, and if empty, "the target to assign is not
    /// decided" = the cursor is denied and dropping does nothing.
    pub fn drag_source_keys(state: &WindowState) -> Vec<String> {
        if state.ui.layout_state.last_focused_pane == super::FocusedPane::TreeView {
            return super::TreeController::get_tree_selected_vpath(state)
                .and_then(|vp| crate::application::navigator::location_identity_key(&vp))
                .into_iter()
                .collect();
        }
        Self::selected_targets(state)
            .into_iter()
            .map(|t| t.key)
            .collect()
    }

    /// The table "path handed to the transfer -> identity key" attached to the item list of a
    /// transfer / deletion (#2069 / #2073).
    ///
    /// `entries` is `(the listing row's value = the path before it is lowered to the boundary
    /// form, display name, the FS handed to the transfer, the path handed to the transfer)`. The
    /// key is built from the first and second, and the table's key from the third (FS) and fourth
    /// (path). The key derivation rule has the same two branches as
    /// [`drag_source_keys`](Self::drag_source_keys) — the tree uses `location_identity_key` from
    /// the selected node's `VirtualPath`, and the listing uses
    /// `identity_key_of(current, name, row value)` (the same as `item_identity_key`). **It must not
    /// be derived again from the transfer's item list (`TransferSource::path`)** — that is in the
    /// FS boundary form: a row of a connection file system in a cross-folder aggregate listing
    /// becomes `/home/alice/a.txt` and a Google Drive / Box node in the tree becomes just the
    /// trailing ID, flowing to a key nobody points at, `file:///…` (an existing defect found when
    /// fixing the D&D assignment of #1770).
    ///
    /// For a user who does not use tags (no store / empty), it returns an empty table without
    /// spending the derivation cost. Items whose key cannot be derived (under section headings,
    /// etc.) are dropped.
    ///
    /// # The key is `(source FS, boundary path)`
    ///
    /// The completion results (`TransferUndoInfo::item_src_fs` / `deleted_src_fs`) carry the
    /// source FS in the same order and number as `items` / `deleted_paths`, so even when **the
    /// same boundary path on different connection targets** (`sftp://host-a/home/a.txt` and
    /// `sftp://host-b/home/a.txt` are both `/home/a.txt`) is selected at the same time in a
    /// cross-folder aggregate listing, they can be told apart by looking up with the results' FS
    /// (#2073).
    pub fn transfer_tag_keys<'a>(
        state: &WindowState,
        entries: impl IntoIterator<
            Item = (
                &'a Path,
                &'a str,
                &'a std::sync::Arc<dyn crate::domain::FileSystem>,
                PathBuf,
            ),
        >,
    ) -> crate::application::tag_follow::TagSourceKeys {
        if !state.ui.tags.store().is_some_and(|s| !s.is_empty()) {
            return Default::default();
        }
        let mut table = crate::application::tag_follow::TagSourceKeys::default();
        for (item_path, name, fs, transfer_path) in entries {
            let Some(key) = Self::selection_item_key(state, name, item_path) else {
                continue;
            };
            table.insert(fs, transfer_path, key);
        }
        table
    }

    /// The identity key of one selected item. For the tree it comes from the selected node's
    /// `VirtualPath` (the selection is one item, so the arguments are not looked at); for the
    /// listing, from the current location and the row's value.
    fn selection_item_key(state: &WindowState, name: &str, item_path: &Path) -> Option<String> {
        if state.ui.layout_state.last_focused_pane == super::FocusedPane::TreeView {
            return super::TreeController::get_tree_selected_vpath(state)
                .and_then(|vp| crate::application::navigator::location_identity_key(&vp));
        }
        let idx = state.ui.pane_manager.active_pane_index();
        let current = state.ui.pane_manager.panes[idx].get_current_path();
        crate::application::navigator::identity_key_of(current, name, item_path)
    }

    /// Assigns the tag to the items drag-and-dropped onto a tag node in the tree (#1770).
    ///
    /// It is **assign-only**, not a toggle. As with Files' "drop onto a tag in the sidebar",
    /// dropping onto an item that already has it does not remove it (a drop carries no intent to
    /// "remove"). Removing is the job of the right-click "Tags" submenu / quick assign.
    ///
    /// `keys` are derived by the caller (`FileOperationController`) from the same material as the
    /// transfer by the rule of `item_identity_key`. For a tag with no definition (a node that
    /// vanished before the tree was rebuilt), `assign` returns `false` so nothing happens. If even
    /// one item changes, it saves and makes the badge and the cross-folder aggregate view follow
    /// (the same cleanup as a right-click assignment). Returns `true` if something changed.
    pub fn assign_dropped(state: &mut WindowState, tag: &TagId, keys: &[String]) -> bool {
        let Some(store) = state.ui.tags.store().cloned() else {
            return false;
        };
        let mut changed = false;
        for key in keys {
            changed |= store.assign(key, tag);
        }
        if changed {
            Self::persist_and_refresh(state);
        }
        changed
    }

    /// Whether **any one of the targets has a manually assigned tag** (the enabled state of
    /// "Remove All Tags").
    ///
    /// As with [`menu_state`](Self::menu_state), the targets are those the caller computed only
    /// once and passed in.
    ///
    /// **Rule-derived ones (#1455) are not counted.** What "Remove All Tags" can drop is only
    /// manual assignments, so making it pressable for a selection whose tags come only from rules
    /// would erase nothing on press.
    pub fn any_tagged(state: &WindowState, targets: &[TagTarget]) -> bool {
        let Some(store) = state.ui.tags.store() else {
            return false;
        };
        targets
            .iter()
            .any(|t| !store.assigned_ids(&t.key).is_empty())
    }

    /// The label of one tag shown in a popup / submenu (#1410).
    ///
    /// The numbering and the escaping of `&` are **common to popups lined up dynamically**, so
    /// [`numbered_label`](crate::presentation::components::menu_builder::numbered_label) holds
    /// them alone (lined up by the same convention as the open-with app selection menu of #1919).
    pub fn menu_label(index: usize, name: &str) -> String {
        crate::presentation::components::menu_builder::numbered_label(index, name)
    }

    /// Opens the tag quick-assign popup (#1410).
    ///
    /// The items are assigned in exactly the same band (`TAG_CMD_FIRST`) as the right-click "Tags"
    /// submenu, and the chosen id is returned to the ordinary dispatch with
    /// [`popup_host::forward_as_command`]. This is so as **not to copy the semantics of the
    /// toggle here**; the decision to assign / remove stays in one place,
    /// [`handle_toggle_tag`](Self::handle_toggle_tag).
    ///
    /// It matters that the forwarding is a synchronous send (`SendMessageW`) — no message gets in
    /// between the popup closing and `WM_COMMAND` being handled, so the tag list that the
    /// receiving side fetches again is the same as the one lined up (the condition of #1440 that
    /// puts the order index on the band).
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub unsafe fn open_quick_popup(window: HWND) {
        unsafe { Self::open_quick_popup_at(window, None) }
    }

    /// The body of [`open_quick_popup`](Self::open_quick_popup). `anchor` is the screen coordinate
    /// of the popup's top-left, and if `None` it is near the active listing
    /// (`popup_host::active_list_anchor`). The "+" of the Details tab (#1507) passes its own
    /// bottom-left. The target is always [`selected_targets`](Self::selected_targets) (the same as
    /// the right-click "Tags").
    ///
    /// # Safety
    ///
    /// Same as [`open_quick_popup`](Self::open_quick_popup). **Do not call it while holding
    /// `&mut WindowState`** (#1725) — the caller calls it from the handling of a posted message.
    pub unsafe fn open_quick_popup_at(window: HWND, anchor: Option<(i32, i32)>) {
        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let targets = match Self::targets(state) {
                        Ok(targets) => targets,
                        Err(reason) => {
                            Self::warn(state, reason);
                            return None;
                        }
                    };
                    let anchor =
                        anchor.unwrap_or_else(|| popup_host::active_list_anchor(state, window));
                    let builder = Self::build_quick_menu(state, &targets)?;
                    Some(PopupRequest::new(builder, window, anchor))
                },
                // The host runs the forwarding after closing the borrow (sending from inside `act`
                // would make the synchronous send re-enter `wnd_proc` again and overlap
                // `&mut WindowState`). `unsafe` is covered by the outer block — the body of the
                // closure lies lexically inside it.
                |_state, cmd, ()| move || popup_host::forward_as_command(window, cmd),
            );
        }
    }

    /// Stacks the items of the quick-assign popup.
    ///
    /// The rules for order and checks are the same as the right-click "Tags" submenu
    /// (`tags_submenu`). "Group into New Temporary Tag"
    /// ([`add_temporary_item`](Self::add_temporary_item)) and "Remove All Tags"
    /// ([`add_clear_item`](Self::add_clear_item)) are held in common by both. The tag items
    /// themselves (including numbering and the overflow display) are also stacked by both with
    /// [`add_tag_items`](Self::add_tag_items). The only difference is that there is **no** "Sweep
    /// Missing Assignments" (`IDM_TAGS_SWEEP`) at the end — that is a maintenance operation
    /// involving a scan, so it is not placed in a one-shot list like quick assign.
    /// **The targets are those the caller computed only once and passed in** (the doc of
    /// [`selected_targets`](Self::selected_targets)). Computing them again here would derive them
    /// twice per opening, together with the part for the enabled-state decision.
    fn build_quick_menu(
        state: &WindowState,
        targets: &[TagTarget],
    ) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;

        let theme = &state.ui.theme_state.theme;
        let builder = MenuBuilder::new_popup()
            .ok()?
            .with_icon_style(MenuIconStyle::from_tokens(theme.colors(), theme.scale(16)))
            .with_style(MenuPopupStyle::from_theme(theme));

        // Open even with 0 tags. "Manage Tags..." is in the same popup, so tags can be created
        // from here.
        let builder = Self::add_tag_items(builder, state, targets);
        let builder = Self::add_temporary_item(builder.add_separator(), targets);
        let builder = Self::add_clear_item(builder, state, targets);
        Some(
            builder
                .add_item(
                    crate::presentation::components::menu::IDM_TAGS_MANAGE,
                    &crate::fl!("menu-tags-manage"),
                )
                .add_item(
                    crate::presentation::components::menu::IDM_TAGS_RULES,
                    &crate::fl!("menu-tags-rules"),
                ),
        )
    }

    /// Stacks the tag items in the band (`TAG_CMD_FIRST + index`) (#1317 / #1410 / #2251).
    ///
    /// **Both** the right-click "Tags" submenu and the quick-assign popup pass through here.
    /// Writing the order, check, enabled state, numbering, and overflow handling in two places
    /// would make only one of them drift in its limit or display.
    ///
    /// - With 0 tags, "No tags" is shown as a disabled item (an empty menu gives no reason).
    /// - What does not fit in the band
    ///   ([`TAG_CMD_CAPACITY`](crate::presentation::components::menu::TAG_CMD_CAPACITY)) is not
    ///   stacked, and the count is shown as a disabled item ([`band_split`]). Dropping silently
    ///   would leave tags that were surely created (above all the temporary tag that comes last in
    ///   creation order, #1769) nowhere to be found.
    ///
    /// **The targets are those the caller computed only once and passed in**
    /// (the doc of [`selected_targets`](Self::selected_targets)).
    pub fn add_tag_items(
        mut builder: crate::presentation::components::menu_builder::MenuBuilder,
        state: &WindowState,
        targets: &[TagTarget],
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        use crate::presentation::components::menu::TAG_CMD_FIRST;

        let (shown, dropped) = band_split(Self::tags(state));
        if shown.is_empty() {
            return builder.add_disabled_item(0, &crate::fl!("menu-tags-empty"));
        }
        for (index, tag) in shown.iter().enumerate() {
            // The check and the enabled state pass through the same decision in either menu
            // (#1455).
            let shape = Self::menu_state(state, targets, &tag.id);
            let label = crate::infrastructure::tag_aggregate_filesystem::tag_label(tag);
            builder = builder.add_check_item(
                TAG_CMD_FIRST + index,
                &Self::menu_label(index, &label),
                shape.checked,
                shape.enabled,
            );
        }
        if dropped > 0 {
            // The id of a disabled item is 0, the same as "nothing was chosen" (the same practice
            // as the user-command launcher of #867).
            builder =
                builder.add_disabled_item(0, &crate::fl!("tags-menu-truncated", count = dropped));
        }
        builder
    }

    /// The enabled-state decision of [`add_temporary_item`](Self::add_temporary_item) (#1769).
    /// Disabled if there is not a single target — only the decision is carved out so that it can
    /// be tested alone without going through `MenuBuilder`.
    fn temporary_item_enabled(targets: &[TagTarget]) -> bool {
        !targets.is_empty()
    }

    /// Stacks "Group into New Temporary Tag" (#1769). A disabled item if there is not a single
    /// target.
    ///
    /// **Both** the quick-assign popup and the right-click "Tags" submenu pass through here.
    /// Writing the enabled-state decision in two places would produce a state where only one of
    /// them can be pressed.
    pub fn add_temporary_item(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        targets: &[TagTarget],
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        use crate::presentation::components::menu::IDM_TAGS_NEW_TEMPORARY;

        let label = crate::fl!("menu-tags-new-temporary");
        if Self::temporary_item_enabled(targets) {
            builder.add_item(IDM_TAGS_NEW_TEMPORARY, &label)
        } else {
            builder.add_disabled_item(IDM_TAGS_NEW_TEMPORARY, &label)
        }
    }

    /// Stacks "Remove All Tags" (#1410). A disabled item if no tag is assigned at all.
    ///
    /// **Both** the quick-assign popup and the right-click "Tags" submenu pass through here.
    /// Writing the enabled-state decision in two places would produce a state where only one of
    /// them can be pressed.
    pub fn add_clear_item(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        state: &WindowState,
        targets: &[TagTarget],
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        use crate::presentation::components::menu::IDM_TAGS_CLEAR;

        let label = crate::fl!("menu-tags-clear");
        if Self::any_tagged(state, targets) {
            builder.add_item(IDM_TAGS_CLEAR, &label)
        } else {
            builder.add_disabled_item(IDM_TAGS_CLEAR, &label)
        }
    }

    /// Removes **all** tags assigned to the selected items (#1410).
    ///
    /// Like assigning/removing, it is a kind of toggle, so no confirmation is inserted and it is
    /// not put on the history (it can be assigned again). The target is exactly the same "active
    /// pane's selection" as the tag band's toggle.
    pub fn handle_clear_tags(state: &mut WindowState) {
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let targets = match Self::targets(state) {
            Ok(targets) => targets,
            Err(reason) => {
                Self::warn(state, reason);
                return;
            }
        };
        let mut changed = false;
        for TagTarget { key, .. } in targets {
            let ids = store.assigned_ids(&key);
            if ids.is_empty() {
                continue;
            }
            changed |= store.unassign_all(&key, &ids);
        }
        if changed {
            Self::persist_and_refresh(state);
        }
    }

    /// Groups the selected items into a new temporary tag (#1769).
    ///
    /// Saving goes through [`persist_and_refresh`](Self::persist_and_refresh), but `snapshot()`
    /// excludes temporary tags, so it does not land in `tags.toml` — it is still passed through
    /// to save `next_id` (the numbering counter) and to make the tree / aggregate view follow the
    /// new tag.
    pub fn handle_new_temporary_tag(state: &mut WindowState) {
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let targets = match Self::targets(state) {
            Ok(targets) => targets,
            Err(reason) => {
                Self::warn(state, reason);
                return;
            }
        };
        let keys: Vec<String> = targets.into_iter().map(|t| t.key).collect();
        let Some(tag) = store.create_temporary(&keys) else {
            return;
        };
        Self::persist_and_refresh(state);
        let name = crate::infrastructure::tag_aggregate_filesystem::tag_label(&tag);
        Self::toast(
            state,
            ToastOptions::info(crate::fl!(
                "toast-tag-temporary-created",
                name = name,
                count = keys.len()
            )),
        );
    }

    /// The target keys of assigning/removing. When it cannot be done, returns the reason (#1410).
    ///
    /// The key point is that it **returns whether it is allowed and the keys in one call**. If it
    /// returned only whether it is allowed, the caller would have to compute the keys again,
    /// making the derivation selection count × 2 per opening (the doc of
    /// [`selected_targets`](Self::selected_targets)).
    ///
    /// **It does not silently drop from places where it can be pressed (the command palette,
    /// `[keybindings]`).** The right-click submenu **does not appear** unless the conditions are
    /// met, so no reason is needed there, but a key or the palette can be launched at any time,
    /// and if nothing happens it looks like "a key that does not work".
    fn targets(state: &WindowState) -> Result<Vec<TagTarget>, TagBlocked> {
        if !state.ui.tags.is_active() {
            return Err(TagBlocked::Disabled);
        }
        let idx = state.ui.pane_manager.active_pane_index();
        // Items inside the Recycle Bin are meant to return to their original location, so a tag
        // assigned to the current path would not remain after restoration (the same decision as
        // not showing the right-click "Tags" submenu).
        if state.ui.pane_manager.panes[idx]
            .get_current_path()
            .is_recycle_bin()
        {
            return Err(TagBlocked::RecycleBin);
        }
        let targets = Self::selected_targets(state);
        if targets.is_empty() {
            return Err(TagBlocked::NoTarget);
        }
        Ok(targets)
    }

    fn warn(state: &mut WindowState, reason: TagBlocked) {
        let message = match reason {
            TagBlocked::Disabled => crate::fl!("toast-tags-disabled"),
            TagBlocked::RecycleBin => crate::fl!("toast-tags-recycle-bin"),
            TagBlocked::NoTarget => crate::fl!("toast-tags-no-target"),
        };
        Self::toast(state, ToastOptions::warning(message));
    }

    /// Requests the tag management dialog (create, rename, recolor, delete).
    ///
    /// **It does not open it here but posts** (#1940). This function holds `&mut WindowState`,
    /// and the dialog's modal loop would overlap that borrow. What opens it is
    /// [`Self::open_manage`]. If tags are disabled, nothing is posted (there would be nothing in
    /// it even if opened).
    pub fn handle_manage_tags(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, ModalDialogKind, post_app_message,
        };

        if state.ui.tags.store().is_none() {
            return;
        }
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::TagManage),
        );
    }

    /// Opens the tag management dialog (the destination of [`ModalDialogKind::TagManage`], #1940).
    ///
    /// The borrow has 3 stages (the same form as `popup_host`):
    /// 1. **Before opening** — take the store (a copy of the `Rc`/`Arc`) and the font **by value**.
    /// 2. **During the modal** — zero borrows.
    /// 3. **After closing** — re-take it and, if there was a change, save and redraw.
    ///
    /// [`ModalDialogKind::TagManage`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TagManage
    ///
    /// # Safety
    ///
    /// `window` must be the main window, and this must be called from the UI thread.
    pub unsafe fn open_manage(window: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // Stage 1.
        let Some((store, h_font)) = (unsafe { popup_host::state_of(window) }).and_then(|state| {
            Some((
                state.ui.tags.store().cloned()?,
                state.ui.theme_state.h_font.unwrap_or_default(),
            ))
        }) else {
            return;
        };
        // Stage 2.
        let changed = crate::presentation::dialogs::tag_manage_dialog::show(window, &store, h_font);
        if !changed {
            return;
        }
        // Stage 3. If the window has been destroyed, it stops at the re-take.
        if let Some(state) = unsafe { popup_host::state_of(window) } {
            Self::persist_and_refresh(state);
        }
    }

    /// Requests the edit dialog for auto-assignment rules (#1455).
    ///
    /// **It does not open it here but posts** (#1940 / #1948). For the same reason as
    /// [`Self::handle_manage_tags`], this function holds `&mut WindowState`, and the dialog's modal
    /// loop would overlap that borrow. What opens it is [`Self::open_rules`]. If tags are disabled,
    /// nothing is posted.
    pub fn handle_tag_rules(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, ModalDialogKind, post_app_message,
        };

        if state.ui.tags.store().is_none() {
            return;
        }
        post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::TagRules),
        );
    }

    /// Opens the edit dialog for auto-assignment rules (the destination of
    /// [`ModalDialogKind::TagRules`], #1948).
    ///
    /// The way the borrow is split is the same 3 stages as [`Self::open_manage`]. Applying the
    /// rules has already been done by the dialog side with
    /// [`TagManager::set_rules`](crate::application::tag_manager::TagManager::set_rules), so
    /// stage 3 is responsible only for saving and redrawing — it passes through the same
    /// [`persist_and_refresh`](Self::persist_and_refresh) as assigning/removing. Rules change how
    /// rows look, so everything up to redrawing the listing is gathered in one place.
    ///
    /// [`ModalDialogKind::TagRules`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TagRules
    ///
    /// # Safety
    ///
    /// `window` must be the main window, and this must be called from the UI thread.
    pub unsafe fn open_rules(window: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // Stage 1.
        let Some((store, h_font)) = (unsafe { popup_host::state_of(window) }).and_then(|state| {
            Some((
                state.ui.tags.store().cloned()?,
                state.ui.theme_state.h_font.unwrap_or_default(),
            ))
        }) else {
            return;
        };
        // Stage 2.
        let changed = crate::presentation::dialogs::tag_rules_dialog::show(window, &store, h_font);
        if !changed {
            return;
        }
        // Stage 3. If the window has been destroyed, it stops at the re-take.
        if let Some(state) = unsafe { popup_host::state_of(window) } {
            Self::persist_and_refresh(state);
        }
    }

    /// Sweeps assignments whose real entity cannot be found (#1319).
    ///
    /// Moves, renames, and permanent deletions are followed by the app ([`TagFollowPlan`]), but
    /// the keys of items deleted or moved outside the app remain. **It does not take the form of
    /// dropping them automatically on every listing** — for a disconnected drive or a cloud not
    /// logged in, the existence of the real entity cannot be checked, and reading that as "absent"
    /// would make the tags of that location vanish all at once. It runs only when the user starts
    /// it explicitly.
    ///
    /// **What is taken on the UI thread is only the key list and the resolution entrance; both the
    /// key -> FS resolution and the check of the real entity are done on a background thread**
    /// ([`collect_missing_keys`], #2138). `exists` can block for tens of seconds per item on an
    /// unreachable NAS (#881 / #1192), but resolution is not harmless either — resolving
    /// `archive://` opens the archive and reads inside it, and for a nested archive it writes the
    /// inner one out from the parent to a temporary file. It used to run `resolve_fs` on the UI
    /// thread on the grounds that "resolution involves no I/O", but that did not hold for archive
    /// keys. A sweep that freezes the window just by being chosen is no sweep.
    ///
    /// [`TagFollowPlan`]: crate::application::tag_follow::TagFollowPlan
    pub fn handle_sweep_missing(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };

        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let keys = store.assigned_keys();
        if keys.is_empty() {
            Self::finish_sweep(state, window, Vec::new());
            return;
        }
        let idx = state.ui.pane_manager.active_pane_index();
        let resolver = state.ui.pane_manager.panes[idx]
            .active_tab()
            .navigator
            .location_resolver();
        let hwnd_val = window.0 as isize;
        std::thread::spawn(move || {
            let missing = collect_missing_keys(keys, resolver.as_ref());
            let hwnd = HWND(hwnd_val as *mut std::ffi::c_void);
            post_app_message(hwnd, AppMessage::TagSweepFinished(missing));
        });
    }

    /// Receives the scan result of the sweep and drops the entries **after showing the count and
    /// confirming** (#1319).
    ///
    /// It is not put on the history (`undo_stack`). Like assigning/removing, it is an edit of the
    /// tag assignments themselves, not a kind of change to be mixed into the strict reverse order
    /// of file operations. It cannot be taken back, which is why a confirmation is inserted.
    pub fn finish_sweep(state: &mut WindowState, window: HWND, keys: Vec<String>) {
        use crate::application::tag_follow::TagKeyChange;

        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        let changes: Vec<TagKeyChange> = keys
            .into_iter()
            .filter_map(|key| {
                let tags = store.assigned_ids(&key);
                (!tags.is_empty()).then_some(TagKeyChange::Forgotten { key, tags })
            })
            .collect();
        if changes.is_empty() {
            Self::toast(
                state,
                ToastOptions::info(crate::fl!("toast-tags-sweep-none")),
            );
            return;
        }
        // The confirmation is **posted and then opened** (#1957). This is a context holding
        // `&mut WindowState`, and `MessageBoxW` too dispatches an already posted `AppMessage`
        // inside the OS to the `wnd_proc` of the same thread. **The scan result is settled at the
        // time of posting and carried along** — the count becomes the wording as-is, so fetching it
        // again after closing would make the number answered and the number actually erased
        // differ.
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowModalDialog(
                crate::presentation::windows::main_window::app_message::ModalDialogKind::TagSweepConfirm {
                    changes,
                },
            ),
        );
    }

    /// Confirms the sweep and, if approved, applies it
    /// (the destination of [`ModalDialogKind::TagSweepConfirm`], #1957).
    ///
    /// The borrow has 3 stages (the same form as `popup_host`). The gatekeeper (the scan; if 0
    /// items, tell the user and finish) is already done in [`Self::finish_sweep`], and all that
    /// remains here is "ask, and connect the answer to execution". **The tag container (`store`)
    /// is re-taken after closing** — assigning/removing tags is still dispatched during the modal,
    /// so applying to the copy from the time of posting would erase the changes in between.
    ///
    /// [`ModalDialogKind::TagSweepConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::TagSweepConfirm
    ///
    /// # Safety
    ///
    /// Call from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn confirm_sweep_and_apply(
        window: HWND,
        changes: Vec<crate::application::tag_follow::TagKeyChange>,
    ) {
        use crate::application::tag_follow;
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. Before opening --- take no borrow (the count is carried in the request).
        // --- 2. During the modal: zero borrows ---
        if !confirm_sweep(window, changes.len()) {
            return;
        }
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Some(store) = state.ui.tags.store().cloned() else {
            return;
        };
        if tag_follow::apply_all(&store, &changes) {
            Self::persist_and_refresh(state);
        }
        Self::toast(
            state,
            ToastOptions::info(crate::fl!("toast-tags-sweep-done", count = changes.len())),
        );
    }

    fn toast(state: &mut WindowState, options: ToastOptions) {
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(options);
        }
    }

    /// Saves to `tags.toml` and makes the places showing tags follow.
    ///
    /// An ordinary listing does not rebuild its model. The decorator looks at the same store
    /// through an `Arc`, so merely redrawing shows the new assignments (the same reasoning as the
    /// color table updates of #865 / #479).
    ///
    /// **Only the cross-folder aggregate view (`tag://`, #1318) is not satisfied by redrawing.**
    /// There the assignments themselves are the set of rows, so without re-listing, an item just
    /// assigned does not appear and an item just removed remains. The listing under the "Tags"
    /// heading (`tag://`) and the tree's children also change order on tag creation, rename, and
    /// deletion. Synthetic views are outside file watching (pseudo paths are not put on the
    /// watcher), so, as with pins, the side that made the change makes them follow explicitly
    /// (`refresh_pinned_listings` of #657).
    ///
    /// **A save failure is shown to the user, not just dropped into the log.** The change has
    /// already entered memory, so continuing silently would leave the screen showing success while
    /// that session's tags vanish at the next launch (this happens when the area next to the exe is
    /// not writable, the disk is exhausted, or setting aside failed and stopped the save). Noticing
    /// "it vanished" only at the next launch is too late.
    pub(super) fn persist_and_refresh(state: &mut WindowState) {
        let failure = match (state.ui.tags.store(), &state.services.tag_repository) {
            (Some(store), Some(repo)) => repo.save(&store.snapshot()).err(),
            // No store or no repository = the tag feature is not wired up (tests, etc.).
            _ => None,
        };
        if let Some(e) = failure {
            log::warn!("Failed to save tags: {e:?}");
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::error(crate::fl!("toast-tags-save-failed")));
            }
        }
        super::FileOperationController::invalidate_all_list_views(state);
        Self::ensure_rule_metadata_scans(state);
        Self::refresh_tag_views(state);
    }

    /// Applies the metadata whole-list scan to **every tab** of all panes (#2578). When a rule
    /// with a metadata condition appears / disappears through editing rules (confirming the rules
    /// dialog also passes through `persist_and_refresh`), the demand for the scan changes, so the
    /// entrance (`ensure_metadata_scan`) is told. If there is no demand, the entrance cancels the
    /// scan in flight.
    ///
    /// Background tabs are covered too. Switching tabs triggers neither re-listing nor a scan, so
    /// with only the displayed tab, the badges of the tab switched to would not appear until the
    /// next listing or watch diff.
    pub(crate) fn ensure_rule_metadata_scans(state: &mut WindowState) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            for tab_index in 0..state.ui.pane_manager.panes[pane_index].tabs.len() {
                super::MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
            }
        }
    }

    /// Makes the places that show tags **as a set of rows** follow (#1318 / #1455).
    ///
    /// There are 3 targets — panes that have the "Tags" heading and what is under it (`tag://` /
    /// `tag://{id}`) open, panes that have **a search result with a `tag:` condition**
    /// (`search://…&tag=…`) open, and the children of the tree's "Tags" section. All of them are
    /// synthetic views, where file watching does not work.
    ///
    /// **Leaving the search results out would keep the row set stale.** The `tag:` match is decided
    /// **at listing time** in `SearchFileSystem`, so even if `invalidate_all_list_views` redraws,
    /// the rows are not replaced — in an open `tag:要整理`, newly matching items do not appear and
    /// items that no longer match remain. The auto-assignment rule (#1455) causes this on many
    /// rows at once, so it is visible, but the same happens with manual assigning/removing (both
    /// pass through the same [`persist_and_refresh`](Self::persist_and_refresh)).
    fn refresh_tag_views(state: &mut WindowState) {
        let targets: Vec<usize> = (0..state.ui.pane_manager.panes.len())
            .filter(|&i| {
                let current = state.ui.pane_manager.panes[i].get_current_path();
                current.is_tag_query()
                    || crate::presentation::utils::is_tag_root(current)
                    || is_tag_filtered_search(current)
            })
            .collect();
        for i in targets {
            let _ = super::NavigationController::refresh_pane(state, i, None);
        }
        super::TreeController::refresh_tag_section(state);
        // Make the chips of the Details tab (#1507) follow too. All assigning/removing passes
        // through here.
        super::PreviewController::refresh_info(state);
    }
}

/// Whether the location is a search result with a `tag:` condition (#1455).
///
/// A search with no tag condition (`search://…?q=報告`) is out of scope. Assigning/removing does
/// not change its row set, so re-listing would be only a wasted scan, and with a large subtree
/// open it would freeze on every assign/remove.
fn is_tag_filtered_search(location: &VirtualPath) -> bool {
    matches!(location, VirtualPath::Search { query, .. } if !query.tags.is_empty())
}

/// The decision of [`TagController::menu_state`] itself.
///
/// It is carved out in a form that does not need `WindowState` because this is the core of the
/// rule that **makes the result of a press and the state that is seen agree**. It can be tested
/// directly without building a window.
fn menu_state_for(store: &TagManager, targets: &[TagTarget], tag: &TagId) -> TagMenuState {
    if targets.is_empty() {
        return TagMenuState::default();
    }
    // If even one item lacks it, it is settled on "the assigning side", so cut off there. A
    // right-click scans tag count × selection count, and a route that opens with 10,000 items
    // all selected really exists (the doc of [`TagController::selected_targets`]).
    let mut removable = false;
    for target in targets {
        let manual = store.assigned_ids(&target.key).contains(tag);
        if manual && removable {
            // It is effectively assigned, and a target whose display would change on removal has
            // already been found. Looking up the rules again would not move the conclusion.
            continue;
        }
        let by_rule = store
            .rule_ids_for_item(target.scope.as_deref(), &target.item, &|| {
                target.metadata.value().cloned()
            })
            .contains(tag);
        if !manual && !by_rule {
            return TagMenuState {
                checked: false,
                enabled: true,
            };
        }
        removable |= manual && !by_rule;
    }
    TagMenuState {
        checked: true,
        enabled: removable,
    }
}

/// One target of assigning/removing and menu display.
///
/// The key and the item are held as a pair because evaluating the auto-assignment rule (#1455)
/// needs both — the location restriction is decided by the key (the canonical URL), and the name,
/// kind, and modification time by the item.
#[derive(Clone)]
pub struct TagTarget {
    /// The same identity key (canonical URL) as the assignment table. Manual assignments are
    /// looked up with this.
    pub key: String,
    /// The **ancestor's witness** (`scope_witness`) that decides the rule's "location"
    /// restriction. The identity key of Google Drive / Box is an opaque ID with no ancestors, so
    /// walking ancestors with that would make every rule with a location restriction miss. For an
    /// FS with hierarchical paths it is the same value as [`key`](Self::key). `None` in a location
    /// with nothing to decide with.
    pub scope: Option<String>,
    /// The row itself.
    pub item: FileItem,
    /// The metadata the list model put on during the whole-list scan (#2578). A rule with a
    /// metadata condition is evaluated with this scanned value (unscanned or no value is a
    /// non-match). So as not to disagree with the badge and the "Tags" column, the menu and the
    /// Details tab pass the same value too.
    pub metadata: MetadataKey,
}

/// How one tag lined up in the menu looks ([`TagController::menu_state`]).
///
/// The default is "unchecked and not pressable". It is how it falls when the selection is empty
/// or the tag feature is not wired up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TagMenuState {
    /// Whether to check it (whether the tag is on all of the selection).
    pub checked: bool,
    /// Whether it can be pressed (whether pressing changes what is seen).
    pub enabled: bool,
}

/// Why tags cannot be assigned/removed (#1410).
///
/// The right-click "Tags" submenu does not appear unless the conditions are met, so no reason is
/// needed there, but the command palette and `[keybindings]` can be launched at any time. If
/// nothing silently happens there it looks like "a key that does not work", so the reason is
/// returned in a toast.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TagBlocked {
    /// `[tags] enabled = false` (the user's own opt-out), or the tag feature is not wired up.
    Disabled,
    /// Inside the Recycle Bin. A tag assigned to the current path would not remain after
    /// restoration.
    RecycleBin,
    /// There is no selection, or only items in locations that cannot be remembered are selected.
    NoTarget,
}

/// The body of the sweep scan (background thread, #1319 / #2138). Returns the assignment keys
/// that are **confirmed missing**.
///
/// Keys are dropped in 3 stages per key. In every case, "unknown" falls to the keep side — a
/// sweep cannot be taken back.
///
/// - A location with no real entity (`tag://…` etc. in a hand-edited `tags.toml`) cannot be
///   checked.
/// - **A key whose FS cannot be resolved is excluded from the targets.** Reading a cloud not
///   logged in or a connection target not configured as "absent" would make the tags of that
///   location vanish all at once (the same decision as the aggregate view silently dropping that
///   key, #1318).
/// - Resolution is done with [`resolve_location_unverified`], which has no gatekeeper. The
///   gatekeeper-equipped `resolve_location` (= `resolve_fs`) returns `PathNotFound` for a
///   confirmed-missing key inside an archive, and reading that as "cannot be resolved" would mean
///   **only the confirmed-missing keys are never swept** (#2138). The existence of the real
///   entity is checked once, in [`is_confirmed_missing`].
/// - Keys of the same archive (`archive_path`) share the archive FS within one scan
///   ([`ScopedLocationResolver`], #2146). A sweep scans the assignment keys of all tags at once,
///   so it pays off for tags assigned in bulk to files inside an archive.
///
/// [`resolve_location_unverified`]: LocationFileSystemResolver::resolve_location_unverified
pub(crate) fn collect_missing_keys(
    keys: Vec<String>,
    resolver: &dyn LocationFileSystemResolver,
) -> Vec<String> {
    let mut scope = ScopedLocationResolver::new(resolver);
    keys.into_iter()
        .filter(|key| {
            let vpath = VirtualPath::from_string(key);
            if vpath.is_synthetic_view() {
                return false;
            }
            let Ok(fs) = scope.resolve_unverified(&vpath) else {
                return false;
            };
            is_confirmed_missing(fs.as_ref(), &vpath.fs_boundary_path())
        })
        .collect()
}

/// Whether it is fine to make this a sweep target = a key for which **the FS answered "confirmed
/// missing"** (#2127).
///
/// `Err` (a reader failure, a key being required) is "unknown", not "absent". A sweep cannot be
/// taken back, so, as with the disappearance decision for the displayed folder (`PathPresence` of
/// #1310), it falls to the present side. With the `bool` `exists`, an archive key that hit a
/// momentary drop of the NAS was counted as "no real entity".
///
/// **A key on a drive (or share) whose root is not confirmed present is "unknown" too** (#3032).
/// A drive letter that is not assigned — an unplugged USB stick, a released mapping — answers
/// `ERROR_PATH_NOT_FOUND` (measured: `GetFileAttributesW("F:\a\b.txt")` on a free letter gives 3,
/// and so does `F:\` itself), which the local FS folds into `Ok(false)` on purpose for the
/// displayed-folder disappearance check. For the sweep that would drop the tags of every item on
/// a drive that is merely not plugged in, so the root itself must answer `Ok(true)` before a key
/// under it counts as missing. Paths with no Windows prefix (inside an archive, on a cloud) have
/// no drive root to ask and keep the plain check.
pub(crate) fn is_confirmed_missing(fs: &dyn crate::domain::FileSystem, path: &Path) -> bool {
    if !matches!(fs.try_exists(path), Ok(false)) {
        return false;
    }
    match drive_root(path) {
        Some(root) => matches!(fs.try_exists(root), Ok(true)),
        None => true,
    }
}

/// The drive root (`C:\`, `\\server\share\`, `\\?\C:\`) of a path that starts with a Windows
/// prefix, or `None` for a path without one (#3032).
fn drive_root(path: &Path) -> Option<&Path> {
    if !matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(_))
    ) {
        return None;
    }
    path.ancestors().last()
}

/// Confirmation of the sweep. The count is shown because the decision differs between 1 item and
/// 200 (the same form as the confirmation for deleting a tag).
fn confirm_sweep(window: HWND, count: usize) -> bool {
    let text = crate::fl!("dialog-tags-sweep-confirm", count = count);
    let title = crate::fl!("dialog-tags-sweep-confirm-title");
    let result = unsafe {
        MessageBoxW(
            Some(window),
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_YESNO | MB_ICONWARNING,
        )
    };
    result == MESSAGEBOX_RESULT(6) // IDYES
}

/// Splits the tag list into the part that fits in the band
/// ([`TAG_CMD_CAPACITY`](crate::presentation::components::menu::TAG_CMD_CAPACITY)) and the count
/// that did not fit (#2251).
///
/// The part that fits is taken **from the front**. The band id is the order index, so it must
/// match the head of [`TagController::tags`] that the receiving side
/// ([`TagController::handle_toggle_tag`]) fetches again — thinning out the middle or reordering
/// would assign a tag different from the one chosen.
fn band_split(mut tags: Vec<Tag>) -> (Vec<Tag>, usize) {
    use crate::presentation::components::menu::TAG_CMD_CAPACITY;

    let dropped = tags.len().saturating_sub(TAG_CMD_CAPACITY);
    tags.truncate(TAG_CMD_CAPACITY);
    (tags, dropped)
}

#[cfg(test)]
mod tests {
    use super::{
        TagController, TagTarget, band_split, collect_missing_keys, is_confirmed_missing,
        menu_state_for,
    };
    use crate::application::tag_manager::TagManager;
    use crate::application::tag_rule::TagRule;
    use crate::domain::error::AppError;
    use crate::domain::file_system::{FileItem, FileSystem, FileType, ListingSink};
    use crate::domain::fs_resolver::LocationFileSystemResolver;
    use crate::domain::tag::{TagColor, TagId, TagStore};
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::components::popup_menu::layout;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    fn target(name: &str) -> TagTarget {
        let path = PathBuf::from(format!(r"C:\work\{name}"));
        let key = VirtualPath::Physical(path.clone()).to_canonical_url();
        TagTarget {
            // For an FS with hierarchical paths, the witness and the identity key are the same
            // value.
            scope: Some(key.clone()),
            key,
            item: FileItem::new(name.to_string(), path, FileType::File, 0, None, 0),
            metadata: crate::application::item_model::MetadataKey::Unscanned,
        }
    }

    /// A store with one tag.
    fn store_with_a_tag() -> (TagManager, TagId) {
        let store = TagManager::new();
        let red = store.create("作業中", TagColor::Red).id;
        (store, red)
    }

    /// Only the first 9 can be chosen with the number keys (#1410).
    ///
    /// What is examined is not the output of `menu_label` itself but the character returned by
    /// **the reader that the popup actually consults** (`layout::mnemonic`). This is to measure
    /// whether "pressing 1 selects this item" holds even if the spelling of the label (`&1 name`
    /// or `name(&1)`) is changed.
    #[test]
    fn the_first_nine_tags_answer_to_the_number_keys() {
        for index in 0..9 {
            let label = TagController::menu_label(index, "作業中");
            let want = char::from_digit(index as u32 + 1, 10);
            assert_eq!(
                layout::mnemonic(&label),
                want,
                "the label {label:?} at index={index} does not respond to a number key"
            );
        }
    }

    /// From the 10th on, there is no number, and as before the first letter of the name becomes
    /// the accelerator.
    ///
    /// Writing `&10` would make the first keystroke `1`, contending with the 1st item.
    #[test]
    fn the_tenth_tag_onward_falls_back_to_the_first_letter() {
        let label = TagController::menu_label(9, "resume");
        assert!(!label.contains('&'), "the 10th has a number: {label:?}");
        assert_eq!(layout::mnemonic(&label), Some('r'));
    }

    /// The `&` in a tag name does not vanish from the screen and does not steal the accelerator.
    ///
    /// Without escaping, `A&B` would be drawn as "AB" and `B` would become the accelerator of that
    /// item — even for a numbered item, `mnemonic` reads the **first** `&`, so the number would be
    /// disabled.
    #[test]
    fn an_ampersand_in_a_tag_name_is_escaped() {
        let numbered = TagController::menu_label(0, "A&B");
        assert_eq!(numbered, "&1 A&&B");
        assert_eq!(layout::mnemonic(&numbered), Some('1'));

        // The side with no number is the same. If escaping is forgotten here, `B` gets picked up.
        let plain = TagController::menu_label(9, "A&B");
        assert_eq!(plain, "A&&B");
        assert_eq!(layout::mnemonic(&plain), Some('A'));
    }

    // ---- Places to re-list after a change (#1455) ----

    /// A search with a `tag:` condition is a re-listing target. The `tag:` match is decided at
    /// listing time, so leaving it out would keep the row set of an open search stale (newly
    /// matching items do not appear and items that no longer match remain).
    #[test]
    fn a_tag_filtered_search_is_refreshed() {
        let query = crate::domain::virtual_path::SearchQuery {
            tags: vec![vec!["作業中".to_string()]],
            ..Default::default()
        };
        let location = VirtualPath::Search {
            base: Box::new(VirtualPath::from_string(r"C:\work")),
            query: Box::new(query),
        };
        assert!(super::is_tag_filtered_search(&location));
    }

    /// A search with no tag condition is out of scope. Assigning/removing does not change its row
    /// set, so re-listing would be only a wasted scan — with a large subtree open it would freeze
    /// on every assign/remove.
    #[test]
    fn a_plain_search_is_not_refreshed() {
        let location = VirtualPath::Search {
            base: Box::new(VirtualPath::from_string(r"C:\work")),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("報告")),
        };
        assert!(!super::is_tag_filtered_search(&location));
    }

    /// An ordinary folder is out of scope too (places where file watching works are not re-listed).
    #[test]
    fn a_plain_folder_is_not_refreshed() {
        assert!(!super::is_tag_filtered_search(&VirtualPath::from_string(
            r"C:\work"
        )));
    }

    // ---- How the menu looks and auto-assignment rules (#1455) ----

    /// An empty selection is "unchecked and not pressable". Making empty checked would make every
    /// item look assigned although nothing is selected.
    #[test]
    fn an_empty_selection_is_unchecked_and_disabled() {
        let (store, red) = store_with_a_tag();
        let shape = menu_state_for(&store, &[], &red);
        assert!(!shape.checked);
        assert!(!shape.enabled);
    }

    /// A manually assigned tag is checked and **pressable**, as before.
    #[test]
    fn a_manually_assigned_tag_stays_togglable() {
        let (store, red) = store_with_a_tag();
        let t = target("a.txt");
        store.assign(&t.key, &red);

        let shape = menu_state_for(&store, std::slice::from_ref(&t), &red);
        assert!(shape.checked);
        assert!(shape.enabled);
    }

    /// A tag assigned only by a rule is a **disabled item with a check**. Leaving something that
    /// does not come off when pressed pressable would produce a state that looks broken: "I
    /// removed it but the badge does not disappear".
    #[test]
    fn a_tag_that_only_a_rule_grants_is_checked_but_disabled() {
        let (store, red) = store_with_a_tag();
        store.set_rules(vec![TagRule::new(red.clone(), "*.txt", "", true)]);
        let t = target("a.txt");

        let shape = menu_state_for(&store, std::slice::from_ref(&t), &red);
        assert!(
            shape.checked,
            "it should match the state where the badge is shown"
        );
        assert!(!shape.enabled);
    }

    /// If only some of the items are rule-derived, it **stays pressable**. An item the rule does
    /// not hit can have its manual assignment removed, so pressing it is not a no-op.
    #[test]
    fn a_partly_rule_granted_tag_is_still_togglable() {
        let (store, red) = store_with_a_tag();
        store.set_rules(vec![TagRule::new(red.clone(), "*.bak", "", true)]);
        let by_rule = target("a.bak");
        let by_hand = target("b.txt");
        store.assign(&by_hand.key, &red);

        let shape = menu_state_for(&store, &[by_rule, by_hand], &red);
        assert!(shape.checked);
        assert!(shape.enabled);
    }

    /// An item where the manual assignment and the rule **overlap** is not pressable either. If it
    /// could be pressed, only the manual assignment would vanish with no change in appearance, and
    /// from then on that tag would be "rule-derived only" and could not be restored from the menu
    /// (it would also silently drop out of the cross-folder aggregate view).
    #[test]
    fn a_tag_granted_both_ways_is_not_togglable() {
        let (store, red) = store_with_a_tag();
        store.set_rules(vec![TagRule::new(red.clone(), "*.txt", "", true)]);
        let t = target("a.txt");
        store.assign(&t.key, &red);

        let shape = menu_state_for(&store, std::slice::from_ref(&t), &red);
        assert!(
            shape.checked,
            "it should match the state where the badge is shown"
        );
        assert!(!shape.enabled);
        // The manual assignment itself remains (an escape hatch that "Remove All Tags" can drop).
        assert!(store.assigned_ids(&t.key).contains(&red));
    }

    /// If even one item that no rule hands out is manually assigned, it is pressable (that item's
    /// display changes).
    #[test]
    fn a_manual_assignment_outside_the_rule_keeps_the_item_togglable() {
        let (store, red) = store_with_a_tag();
        store.set_rules(vec![TagRule::new(red.clone(), "*.bak", "", true)]);
        let overlapped = target("a.bak");
        let manual_only = target("b.txt");
        store.assign(&overlapped.key, &red);
        store.assign(&manual_only.key, &red);

        let shape = menu_state_for(&store, &[overlapped, manual_only], &red);
        assert!(shape.checked);
        assert!(shape.enabled);
    }

    /// A tag on only some of the selection is not checked (the toggle falls to the assigning side,
    /// #1317). Adding a rule does not change this rule.
    #[test]
    fn a_tag_on_only_some_of_the_selection_is_unchecked() {
        let (store, red) = store_with_a_tag();
        let tagged = target("a.txt");
        let untagged = target("b.txt");
        store.assign(&tagged.key, &red);

        let shape = menu_state_for(&store, &[tagged, untagged], &red);
        assert!(!shape.checked);
        assert!(shape.enabled);
    }

    /// **The sweep counts only "confirmed missing" and keeps "unknown"** (#2127).
    /// It fails under the mutation that reverts `try_exists` to `exists` (`Err` is collapsed into
    /// `false` = absent).
    /// The minimal FS whose `try_exists` answer alone can be swapped (for the sweep decision).
    struct ProbeFs(fn() -> Result<bool, AppError>);
    impl FileSystem for ProbeFs {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, path: &Path) -> bool {
            self.try_exists(path).unwrap_or(false)
        }
        fn try_exists(&self, _: &Path) -> Result<bool, AppError> {
            (self.0)()
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    #[test]
    fn sweep_keeps_keys_whose_existence_is_unknown() {
        let path = Path::new("sub/a.txt");
        assert!(
            !is_confirmed_missing(
                &ProbeFs(|| Err(AppError::Io(std::io::Error::from_raw_os_error(59)))),
                path
            ),
            "a reader failure must not be counted as absent"
        );
        assert!(
            !is_confirmed_missing(
                &ProbeFs(|| Err(AppError::ArchivePasswordRequired("a.7z".into()))),
                path
            ),
            "contents of an archive that merely needs a key must not be counted as absent"
        );
        assert!(!is_confirmed_missing(&ProbeFs(|| Ok(true)), path));
        assert!(
            is_confirmed_missing(&ProbeFs(|| Ok(false)), path),
            "a confirmed-missing key is a sweep target"
        );
    }

    /// **A key on a drive whose root is not confirmed present is kept** (#3032).
    ///
    /// An unassigned drive letter answers "missing" for every path on it, so without asking the
    /// root an unplugged stick's tags were all swept. It fails under the mutation that drops the
    /// root check (the first two cases become sweep targets).
    #[test]
    fn sweep_keeps_keys_whose_drive_root_is_missing() {
        fn missing() -> Result<bool, AppError> {
            Ok(false)
        }
        fn present() -> Result<bool, AppError> {
            Ok(true)
        }
        fn unreachable_root() -> Result<bool, AppError> {
            Err(AppError::Io(std::io::Error::from_raw_os_error(21)))
        }
        let key = Path::new("X:\\dir\\a.txt");
        let with_root = |root: PathProbeAnswer| {
            PathProbeFs(vec![
                (PathBuf::from("X:\\dir\\a.txt"), missing as PathProbeAnswer),
                (PathBuf::from("X:\\"), root),
            ])
        };

        assert!(
            !is_confirmed_missing(&with_root(missing), key),
            "a key on a drive letter that is not assigned must not be swept"
        );
        assert!(
            !is_confirmed_missing(&with_root(unreachable_root), key),
            "a key on a drive whose root cannot be read must not be swept"
        );
        assert!(
            is_confirmed_missing(&with_root(present), key),
            "a missing key on a present drive is still a sweep target"
        );

        let share_key = Path::new(r"\\server\share\a.txt");
        let share = PathProbeFs(vec![
            (
                PathBuf::from(r"\\server\share\a.txt"),
                missing as PathProbeAnswer,
            ),
            (
                PathBuf::from(r"\\server\share\"),
                missing as PathProbeAnswer,
            ),
        ]);
        assert!(
            !is_confirmed_missing(&share, share_key),
            "a key on a share that is gone must not be swept"
        );
    }

    /// The same on the real local FS: a key on a drive letter that is free on this machine is
    /// kept, and a missing file on an existing drive is still swept (#3032).
    ///
    /// The second half guards the over-fix that makes every local key "unknown".
    ///
    /// The letter is taken from the low end, outside `Q..=Z`: other tests in this binary (and
    /// `cargo test` in other worktrees — DOS devices are per logon session) really assign free
    /// letters with `DefineDosDeviceW`, `dos_device::Mounted` from the highest free one and
    /// `resource_key`'s `TempSubst` from `Q..=Z`. A letter taken by one of them between the pick
    /// and the probe would have a present root, so the result is only asserted when the letter is
    /// still free afterwards.
    #[test]
    fn sweep_keeps_keys_on_an_unassigned_drive_letter_on_the_real_fs() {
        use crate::infrastructure::dos_device::{free_drive_letters, is_letter_free};
        use crate::infrastructure::local_filesystem::LocalFileSystem;

        let fs = LocalFileSystem::new();
        let Some(letter) = free_drive_letters()
            .into_iter()
            .find(|c| ('E'..'Q').contains(c))
        else {
            eprintln!("no free drive letter in E..=P on this machine; skipping");
            return;
        };
        let on_free_letter = PathBuf::from(format!("{letter}:\\nextfiler_3032\\a.txt"));
        let swept = is_confirmed_missing(&fs, &on_free_letter);
        if is_letter_free(letter) {
            assert!(
                !swept,
                "a key on the free letter {letter}: must not be swept"
            );
        } else {
            eprintln!("{letter}: was assigned while probing; skipping the first half");
        }

        let dir = tempfile::tempdir().expect("a temporary directory should be creatable");
        let gone = dir.path().join("gone.txt");
        assert!(
            is_confirmed_missing(&fs, &gone),
            "a missing file on an existing drive must still be swept"
        );
    }

    /// An FS whose answer is fixed per path (for the sweep scan, #2146 / #3032).
    ///
    /// `ScopedLocationResolver` returns the same FS for keys of the same archive, so `try_exists`
    /// must choose its answer by the internal path at call time (`ProbeFs` ignores the path and
    /// has a single fixed answer, so it cannot distinguish two keys of the same archive). The
    /// drive-root check of #3032 likewise asks a key and its root separately. A path that matches
    /// nothing `panic!`s.
    type PathProbeAnswer = fn() -> Result<bool, AppError>;
    struct PathProbeFs(Vec<(PathBuf, PathProbeAnswer)>);
    impl FileSystem for PathProbeFs {
        fn list_directory(
            &self,
            _: &Path,
            _: &mut dyn ListingSink,
            _: Option<&std::sync::atomic::AtomicBool>,
        ) -> Result<(), AppError> {
            unimplemented!()
        }
        fn exists(&self, path: &Path) -> bool {
            self.try_exists(path).unwrap_or(false)
        }
        fn try_exists(&self, path: &Path) -> Result<bool, AppError> {
            match self.0.iter().find(|(p, _)| p == path) {
                Some((_, answer)) => answer(),
                None => panic!("a path with no answer was probed: {}", path.display()),
            }
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(vec![])
        }
        fn get_item(&self, _: &Path) -> Result<FileItem, AppError> {
            unimplemented!()
        }
    }

    /// A resolution entrance whose answer is fixed per assignment key (for the sweep scan).
    ///
    /// **`resolve_location` always returns `PathNotFound` as a stand-in for the gatekeeper** — the
    /// same form as the real `ArchiveSchemeProvider::resolve` returns for a "confirmed missing"
    /// key inside an archive. If the scan called this one, a confirmed-missing key would turn into
    /// "cannot be resolved" and be left out of the sweep (#2138). The fact of being called is
    /// recorded in `verified_calls`.
    type SweepAnswer = Result<Arc<dyn FileSystem>, AppError>;

    #[derive(Default)]
    struct SweepResolver {
        by_key: Vec<(String, SweepAnswer)>,
        verified_calls: Mutex<Vec<String>>,
        unverified_calls: Mutex<Vec<String>>,
    }

    impl SweepResolver {
        fn with(mut self, key: &str, answer: SweepAnswer) -> Self {
            self.by_key.push((key.to_string(), answer));
            self
        }
        fn answer_for(&self, location: &VirtualPath) -> SweepAnswer {
            let url = location.to_canonical_url();
            match self.by_key.iter().find(|(key, _)| *key == url) {
                Some((_, Ok(fs))) => Ok(fs.clone()),
                Some((_, Err(AppError::CredentialsNotConfigured(m)))) => {
                    Err(AppError::CredentialsNotConfigured(m.clone()))
                }
                Some((_, Err(other))) => panic!("an unsupported answer: {other:?}"),
                None => panic!("a key with no answer was resolved: {url}"),
            }
        }
    }

    impl LocationFileSystemResolver for SweepResolver {
        fn resolve_location(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            self.verified_calls
                .lock()
                .unwrap()
                .push(location.to_canonical_url());
            Err(AppError::PathNotFound(location.to_canonical_url()))
        }
        fn resolve_location_unverified(
            &self,
            location: &VirtualPath,
        ) -> Result<Arc<dyn FileSystem>, AppError> {
            self.unverified_calls
                .lock()
                .unwrap()
                .push(location.to_canonical_url());
            self.answer_for(location)
        }
    }

    fn probe(answer: fn() -> Result<bool, AppError>) -> SweepAnswer {
        Ok(Arc::new(ProbeFs(answer)))
    }

    /// **A confirmed-missing key inside an archive becomes a sweep target, and everything else
    /// remains** (#2138).
    ///
    /// It fails under the mutation that reverts the scan to the gatekeeper-equipped
    /// `resolve_location` (= the old `resolve_fs`) — `gone.txt` turns from `PathNotFound` into
    /// "cannot be resolved" and disappears from the result. The keep side for "reader failure",
    /// "key required", "cannot be resolved", and "synthetic view" fails under mutations that flip
    /// each branch to `true`.
    ///
    /// Two keys of the same archive (`GONE` / `PRESENT`, both `a.zip`) become one resolution
    /// (#2146). It fails under the mutation where the sweep does not pass through
    /// `ScopedLocationResolver`, which makes it 5 times.
    #[test]
    fn sweep_counts_confirmed_missing_archive_entry_and_keeps_the_rest() {
        const GONE: &str = "archive:///C:/x/a.zip!/gone.txt";
        const PRESENT: &str = "archive:///C:/x/a.zip!/x.txt";
        const UNREADABLE: &str = "archive:///L:/nas/b.zip!/y.txt";
        const LOCKED: &str = "archive:///C:/x/c.7z!/z.txt";
        const NOT_LOGGED_IN: &str = "gdrive://abc";
        const SYNTHETIC: &str = "tag://t1";

        // a.zip shares one FS that answers per internal path (registered for both GONE and
        // PRESENT). ScopedLocationResolver shares the archive FS, so for the second key it is the
        // try_exists of the FS already returned that is consulted, not the resolver.
        let a_zip_fs: Arc<dyn FileSystem> = Arc::new(PathProbeFs(vec![
            (PathBuf::from("gone.txt"), || Ok(false)),
            (PathBuf::from("x.txt"), || Ok(true)),
        ]));
        let resolver = SweepResolver::default()
            .with(GONE, Ok(a_zip_fs.clone()))
            .with(PRESENT, Ok(a_zip_fs))
            .with(
                UNREADABLE,
                probe(|| Err(AppError::Io(std::io::Error::from_raw_os_error(59)))),
            )
            .with(
                LOCKED,
                probe(|| Err(AppError::ArchivePasswordRequired("c.7z".into()))),
            )
            .with(
                NOT_LOGGED_IN,
                Err(AppError::CredentialsNotConfigured("gdrive".into())),
            );
        let keys: Vec<String> = [GONE, PRESENT, UNREADABLE, LOCKED, NOT_LOGGED_IN, SYNTHETIC]
            .iter()
            .map(|k| k.to_string())
            .collect();

        let missing = collect_missing_keys(keys, &resolver);

        assert_eq!(
            missing,
            vec![GONE.to_string()],
            "only confirmed-missing keys are sweep targets"
        );
        assert!(
            resolver.verified_calls.lock().unwrap().is_empty(),
            "the scan must not pass through the gatekeeper-equipped resolve_location: {:?}",
            resolver.verified_calls.lock().unwrap()
        );
        let unverified = resolver.unverified_calls.lock().unwrap();
        assert!(
            !unverified.iter().any(|k| k == SYNTHETIC),
            "the key of a synthetic view is not resolved: {unverified:?}"
        );
        assert_eq!(
            unverified.len(),
            4,
            "two keys of the same archive resolve once, and each of the other 3 keys once"
        );
    }

    /// Whether "Group into New Temporary Tag" is enabled is decided only by whether the targets are
    /// empty or not (#1769).
    #[test]
    fn new_temporary_item_is_disabled_without_targets() {
        assert!(!TagController::temporary_item_enabled(&[]));
        assert!(TagController::temporary_item_enabled(&[target("a")]));
    }

    /// `handle_new_temporary_tag` passes through `persist_and_refresh`, so `next_id` (the numbering
    /// counter) is saved, but the temporary tag itself is excluded by `snapshot()` and does not
    /// land in `tags.toml` (#1769).
    ///
    /// Confirmed that (b) fails when it is removed and run, then restored (remove
    /// `Self::persist_and_refresh(state);`, the test goes red -> restore it).
    #[test]
    fn new_temporary_tag_saves_the_id_counter_but_not_the_tag() {
        use crate::domain::config::AppConfig;
        use crate::domain::file_system::FileType;
        use crate::infrastructure::tag_repository::TagRepository;
        use crate::presentation::itemviews::tag_badges::TagState;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_with_fs;
        use crate::tests::mocks::MockListView;

        let fs = crate::tests::mocks::MockFileSystem::new(Vec::new());
        let mut state = create_test_state_with_fs(Arc::new(fs));

        let store = Arc::new(TagManager::new());
        state.ui.tags = TagState::new(store.clone());
        state.ui.tags.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );

        let dir = tempfile::tempdir().expect("a temporary directory should be creatable");
        let repo = Arc::new(TagRepository::new(dir.path().join("tags.toml")));
        state.services.tag_repository = Some(repo.clone());

        // Put just one item in the active pane's listing and select it.
        let item = FileItem::new(
            "a.txt".to_string(),
            PathBuf::from(r"C:\a.txt"),
            FileType::File,
            0,
            None,
            0,
        );
        let lv = MockListView::new();
        *lv.model_items.lock().unwrap() = vec![item];
        *lv.item_count.lock().unwrap() = 1;
        lv.checked_indices.lock().unwrap().push(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        TagController::handle_new_temporary_tag(&mut state);

        let (loaded, failure) = repo.load();
        assert!(
            failure.is_none(),
            "the saved tags.toml cannot be read: {failure:?}"
        );
        assert!(
            loaded.tags.is_empty(),
            "a temporary tag does not land in tags.toml: {:?}",
            loaded.tags
        );
        // It must exceed the number (`t{n}`) of the temporary tag that was created. If it does
        // not, an ordinary tag created at the next launch would reuse the same number.
        let temp_number: u32 = store.tags()[0]
            .id
            .as_str()
            .trim_start_matches('t')
            .parse()
            .expect("a temporary tag is numbered in the form t{n}");
        assert!(
            loaded.next_id > temp_number,
            "next_id (the numbering counter) is saved beyond the temporary tag's number: {} <= {temp_number}",
            loaded.next_id
        );
    }

    /// `n` tags (in creation order).
    fn tags_of(n: usize) -> Vec<crate::domain::tag::Tag> {
        let store = TagManager::new();
        for i in 0..n {
            store.create(&format!("tag{i}"), TagColor::Red);
        }
        store.tags()
    }

    /// The 65th item, beyond the old 64 slots, also fits in the band (#2251).
    ///
    /// With 64 slots, the 65th — a just-created temporary tag (#1769) always lands here in
    /// creation order — could be assigned/removed neither from the right-click "Tags" nor from
    /// quick assign.
    #[test]
    fn band_split_keeps_65th_tag() {
        let tags = tags_of(65);
        let last = tags.last().map(|t| t.id.clone());
        let (shown, dropped) = band_split(tags);
        assert_eq!(shown.len(), 65);
        assert_eq!(dropped, 0);
        assert_eq!(shown.last().map(|t| t.id.clone()), last);
    }

    /// What does not fit in the band is stacked **from the front**, and the overflow count is
    /// returned (#2251).
    ///
    /// The band id is the order index, so the part stacked must match the head of the list that
    /// the receiving side fetches again. The last stacked item hits the band's last id.
    #[test]
    fn band_split_reports_overflow_beyond_capacity() {
        use crate::presentation::components::menu::{
            TAG_CMD_CAPACITY, TAG_CMD_FIRST, TAG_CMD_LAST,
        };

        let tags = tags_of(TAG_CMD_CAPACITY + 3);
        let head: Vec<TagId> = tags[..TAG_CMD_CAPACITY]
            .iter()
            .map(|t| t.id.clone())
            .collect();
        let (shown, dropped) = band_split(tags);
        assert_eq!(dropped, 3);
        assert_eq!(
            shown.iter().map(|t| t.id.clone()).collect::<Vec<_>>(),
            head,
            "the stacked part is exactly the head of the list"
        );
        assert_eq!(TAG_CMD_FIRST + shown.len() - 1, TAG_CMD_LAST);
    }
}
