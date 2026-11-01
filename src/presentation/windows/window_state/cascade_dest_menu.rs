//! Cascade destination menu (#1359). Walks down below a bookmark through hierarchical popups and
//! copies / moves the selected items to the chosen folder (`copy-to-folder-menu` /
//! `move-to-folder-menu`, and [Browse Tree…] in the bookmarks dialog).
//!
//! # Shape
//!
//! - The bookmarks are listed at the root. Those with `cascade = true` are lazy submenus
//!   ([`PopupItemKind::LazySubmenu`]); the others are command items that commit on the spot.
//! - The head of a submenu is always "This Folder". Below it the child folders are listed as lazy
//!   submenus (whether a child has children is unknown until it is opened, so all of them get an
//!   arrow — the same as DIRECTORY in As/R).
//!
//! # The main window owns the listing of child folders
//!
//! A listing can take tens of seconds on a slow FS (NAS, cloud), so it cannot be awaited inside the
//! modal loop (#1087). As with the breadcrumb flyout (#825) and the dialog path completion (#2317),
//! it is thrown to a `TreeExpansionJob`, and the completion reaches the main window as
//! `AppMessage::TreeExpandComplete`. The round trip goes as follows:
//!
//! 1. Opening a submenu → the session calls [`CascadeInbox::request`] → posts
//!    [`AppMessage::CascadeDestListing`] to the main window (the popup's modal loop dispatches it
//!    to the main window).
//! 2. The main window ([`CascadeDestController::on_listing_request`]) resolves the FS, submits the
//!    listing and pushes the job id into the note ([`CascadeDestSlot`]).
//! 3. On completion ([`CascadeDestController::on_ready`]) it checks against the note, puts the
//!    result into the shared inbox ([`CascadeInbox`]) and posts [`WM_POPUP_LAZY_READY`] to the root
//!    of the popup. The session reopens that level.
//!
//! The inbox is an `Rc` held by both the main window's note and the popup. Both are on the UI
//! thread, and the main-window side's processing runs inside a message that the popup's modal loop
//! dispatched (the borrow is 0 in section 2).
//!
//! # Destination id
//!
//! Items grow later, as many as have been opened, so ids cannot be assigned by display-order index.
//! Every time the inbox creates an item it hands out ids in order from
//! [`menu::CASCADE_DEST_CMD_FIRST`] and pairs each with the destination path. Right after the menu
//! closes the id is pulled back on the spot (it is not routed into `WM_COMMAND`).
//!
//! [`AppMessage::CascadeDestListing`]: crate::presentation::windows::main_window::app_message::AppMessage::CascadeDestListing

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, PostMessageW};

use super::popup_host::{self, PopupRequest};
use super::{DirectoryListingController, FileOperationController, WindowState};
use crate::application::job_manager::{ExpansionTarget, JobId};
use crate::application::tag_follow::TagSourceKeys;
use crate::domain::FileItem;
use crate::domain::config::RegisteredFolder;
use crate::domain::error::AppError;
use crate::domain::file_system::TransferSource;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::breadcrumb::{FLYOUT_ITEM_LIMIT, FlyoutChildren, flyout_children};
use crate::presentation::components::menu;
use crate::presentation::components::menu_builder::{MenuBuilder, numbered_label};
use crate::presentation::components::popup_menu::window::WM_POPUP_LAZY_READY;
use crate::presentation::components::popup_menu::{
    LazySubmenuSource, MenuPopupStyle, PopupItem, PopupItemKind,
};
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// The transfer content carried in when opening (the payload of
/// `ModalDialogKind::TransferCascadeMenu`).
pub struct CascadeTransfer {
    pub is_move: bool,
    /// The pane that resolves the destination FS.
    pub active_index: usize,
    /// The source of each item (fixed on the posting side, #2079).
    pub sources: Vec<TransferSource>,
    /// The source-key table for transfer following (#2069).
    pub tag_keys: TagSourceKeys,
}

/// The note of [`UIComponents::cascade_dest`](super::ui_components::UIComponents::cascade_dest).
/// It lives only while the menu is shown.
pub struct CascadeDestSlot {
    /// The inbox shared with the popup.
    pub inbox: Rc<CascadeInbox>,
    /// The pane that resolves the FS of the child folders (the active pane when it was opened).
    pub active_index: usize,
    /// The listings in flight (job id, node key). Several submenus can be opened in succession, so
    /// there can be several.
    pub pending: Vec<(JobId, usize)>,
}

/// One folder (a bookmark at the root, or a child found by a listing). The key is the index into
/// `nodes`.
struct Node {
    path: VirtualPath,
    /// The destination id of "This Folder". Handed out when opened (so children that are never
    /// opened do not use up the band).
    here: HereId,
    listing: Listing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HereId {
    Unassigned,
    Assigned(usize),
    /// The band is used up. The item is shown in an unselectable form.
    Exhausted,
}

enum Listing {
    NotRequested,
    Loading,
    /// The node keys and display names of the children, and the count not listed because of the
    /// limit.
    Ready {
        children: Vec<(usize, String)>,
        dropped: usize,
    },
    Failed,
}

#[derive(Default)]
struct Inner {
    nodes: Vec<Node>,
    /// The table that hands out destination ids. `CASCADE_DEST_CMD_FIRST + index` is the id.
    dests: Vec<VirtualPath>,
    /// Where to notify that the listing is ready (the root of the popup). Learned at the first
    /// request.
    notify: Option<HWND>,
}

impl Inner {
    fn alloc_dest(&mut self, path: VirtualPath) -> Option<usize> {
        if self.dests.len() >= menu::CASCADE_DEST_CMD_CAPACITY {
            return None;
        }
        self.dests.push(path);
        Some(menu::CASCADE_DEST_CMD_FIRST + self.dests.len() - 1)
    }

    fn add_node(&mut self, path: VirtualPath, here: HereId) -> usize {
        self.nodes.push(Node {
            path,
            here,
            listing: Listing::NotRequested,
        });
        self.nodes.len() - 1
    }

    fn dest_for(&self, cmd: usize) -> Option<VirtualPath> {
        self.dests.get(menu::cascade_dest_cmd_index(cmd)?).cloned()
    }

    /// The current contents of the submenu `key`. The id of "This Folder" is handed out here.
    fn level_items(&mut self, key: usize) -> Vec<PopupItem> {
        let Some(node) = self.nodes.get(key) else {
            return Vec::new();
        };
        let here = match node.here {
            HereId::Unassigned => {
                let path = node.path.clone();
                let here = self
                    .alloc_dest(path)
                    .map_or(HereId::Exhausted, HereId::Assigned);
                self.nodes[key].here = here;
                here
            }
            here => here,
        };

        let mut items = vec![match here {
            HereId::Assigned(id) => command(&crate::fl!("cascade-dest-here"), id),
            _ => disabled(&crate::fl!("cascade-dest-here")),
        }];
        items.push(separator());
        match &self.nodes[key].listing {
            Listing::NotRequested | Listing::Loading => {
                items.push(disabled(&crate::fl!("cascade-dest-loading")));
            }
            Listing::Failed => items.push(disabled(&crate::fl!("cascade-dest-error"))),
            Listing::Ready { children, dropped } => {
                if children.is_empty() && *dropped == 0 {
                    items.push(disabled(&crate::fl!("breadcrumb-flyout-empty")));
                }
                for (child, label) in children {
                    items.push(PopupItem {
                        label: escape_mnemonic(label),
                        glyph: None,
                        enabled: true,
                        checked: false,
                        kind: PopupItemKind::LazySubmenu { key: *child },
                    });
                }
                let count = *dropped;
                if count > 0 {
                    items.push(separator());
                    items.push(disabled(&crate::fl!(
                        "breadcrumb-flyout-truncated",
                        count = count
                    )));
                }
            }
        }
        items
    }

    /// Stores the result of a listing. The children of `Ok` are registered as nodes.
    fn store(&mut self, key: usize, result: Result<FlyoutChildren, ()>) {
        let listing = match result {
            Ok(found) => {
                let children = found
                    .entries
                    .into_iter()
                    .map(|entry| {
                        let child = self.add_node(entry.target, HereId::Unassigned);
                        (child, entry.label)
                    })
                    .collect();
                Listing::Ready {
                    children,
                    dropped: found.dropped,
                }
            }
            Err(()) => Listing::Failed,
        };
        if let Some(node) = self.nodes.get_mut(key) {
            node.listing = listing;
        }
    }
}

/// The inbox shared by the popup and the main window's note (UI thread only).
pub struct CascadeInbox {
    /// Where listing requests are posted (the main window).
    main: HWND,
    inner: RefCell<Inner>,
}

impl CascadeInbox {
    pub(super) fn new(main: HWND) -> Self {
        Self {
            main,
            inner: RefCell::new(Inner::default()),
        }
    }

    /// The destination of the chosen id. Outside the band (0 = nothing selected / a disabled item)
    /// it is `None`.
    pub fn dest_for(&self, cmd: usize) -> Option<VirtualPath> {
        self.inner.borrow().dest_for(cmd)
    }

    fn node_path(&self, key: usize) -> Option<VirtualPath> {
        self.inner.borrow().nodes.get(key).map(|n| n.path.clone())
    }

    /// Stores the result of a listing and notifies the popup.
    fn deliver(&self, key: usize, result: Result<FlyoutChildren, ()>) {
        let notify = {
            let mut inner = self.inner.borrow_mut();
            inner.store(key, result);
            inner.notify
        };
        let Some(notify) = notify else {
            return;
        };
        // A completion that arrives after closing is dropped along with the note, so normally it
        // never gets here. Check anyway, so that a miss does not post a private message to a
        // destroyed window (whose value was reused).
        if unsafe { IsWindow(Some(notify)) }.as_bool() {
            unsafe {
                let _ = PostMessageW(Some(notify), WM_POPUP_LAZY_READY, WPARAM(key), LPARAM(0));
            }
        }
    }
}

impl LazySubmenuSource for CascadeInbox {
    fn snapshot(&self, key: usize) -> Vec<PopupItem> {
        self.inner.borrow_mut().level_items(key)
    }

    fn request(&self, key: usize, notify: HWND) {
        let mut inner = self.inner.borrow_mut();
        inner.notify = Some(notify);
        let Some(node) = inner.nodes.get_mut(key) else {
            return;
        };
        // Throw only once per node. If a listing were thrown at every reopen (hovering in and out,
        // or the reopen when it is ready), the Concurrent lane would fill up with the same listing
        // on a slow NAS.
        //
        // **A failure (`Failed`) is not retried either.** When the listing is ready (a failure
        // included) the session reopens the same level and calls `request` again, so throwing again
        // from a failure here would never stop "failure → reopen → throw again → failure". A
        // failure stays until that menu is closed, and reopening reads it afresh (spec:
        // registered_folders.md §3.3).
        if !matches!(node.listing, Listing::NotRequested) {
            return;
        }
        node.listing = Listing::Loading;
        drop(inner);
        if !post_app_message(self.main, AppMessage::CascadeDestListing { key }) {
            self.inner.borrow_mut().store(key, Err(()));
        }
    }
}

/// The main-window side's responsibility (submitting listings and receiving completions).
pub struct CascadeDestController;

impl CascadeDestController {
    /// A listing request from the popup ([`AppMessage::CascadeDestListing`]).
    ///
    /// [`AppMessage::CascadeDestListing`]: crate::presentation::windows::main_window::app_message::AppMessage::CascadeDestListing
    pub fn on_listing_request(state: &mut WindowState, key: usize) {
        let Some((inbox, active_index)) = state
            .ui
            .ui_components
            .cascade_dest
            .as_ref()
            .map(|slot| (slot.inbox.clone(), slot.active_index))
        else {
            return;
        };
        let Some(path) = inbox.node_path(key) else {
            return;
        };
        let Some(job_id) = Self::submit_listing(state, active_index, &path) else {
            // The FS cannot be resolved (a cloud that is not logged in, a connection target that is
            // not connected) or the listing cannot be submitted. A login prompt or an error dialog
            // cannot be shown from inside the menu, so show "Could not read subfolders" in the
            // item.
            inbox.deliver(key, Err(()));
            return;
        };
        // Even when moving on to another submenu, the listing already thrown is **not canceled**
        // (the breadcrumb flyout cancels the previous request, but there it ends with showing one
        // list). Here, being able to use the result as it is when coming back is faster than
        // redoing the same slow listing. The cancellation happens when the menu is closed
        // (`close`).
        if let Some(slot) = state.ui.ui_components.cascade_dest.as_mut() {
            slot.pending.push((job_id, key));
        }
    }

    fn submit_listing(
        state: &mut WindowState,
        active_index: usize,
        path: &VirtualPath,
    ) -> Option<JobId> {
        let fs = state
            .ui
            .pane_manager
            .panes
            .get_mut(active_index)?
            .active_tab_mut()
            .navigator
            .resolve_fs(path)
            .inspect_err(|e| log::warn!("cascade destination menu: unresolvable FS {path:?}: {e}"))
            .ok()?;
        // Hidden folders are handled with the same resolution as the file list, the tree and the
        // flyout (#835 / #1457).
        let visibility = DirectoryListingController::resolve_visibility(state, path);
        state.services.job_manager.as_ref()?.request_tree_expansion(
            fs,
            path.to_fs_path(),
            ExpansionTarget::CascadeDestMenu,
            visibility,
        )
    }

    /// The completion of a listing (addressed to [`ExpansionTarget::CascadeDestMenu`]). If it is a
    /// request in the note, puts the result into the inbox and notifies the popup. A completion
    /// that is not in the note (one that arrived after the menu was closed) is dropped.
    pub fn on_ready(
        state: &mut WindowState,
        job_id: JobId,
        result: Result<Vec<FileItem>, AppError>,
    ) {
        let Some(slot) = state.ui.ui_components.cascade_dest.as_mut() else {
            return;
        };
        let Some(pos) = slot.pending.iter().position(|(id, _)| *id == job_id) else {
            return;
        };
        let (_, key) = slot.pending.remove(pos);
        let inbox = slot.inbox.clone();
        let Some(path) = inbox.node_path(key) else {
            return;
        };
        let listing = match result {
            Ok(dirs) => Ok(flyout_children(
                &path,
                &dirs,
                FLYOUT_ITEM_LIMIT,
                crate::infrastructure::known_folder_names::localized_name,
            )),
            // A cancellation is issued only on closing (the note disappears at the same time).
            Err(AppError::OperationCancelled) => return,
            // Do not show a failure as "No subfolders" (it just could not be read, the same as
            // #825).
            Err(error) => {
                log::warn!("cascade destination menu: listing failed {path:?}: {error}");
                Err(())
            }
        };
        inbox.deliver(key, listing);
    }

    /// The menu was closed. Cancels the listings being fetched and drops the note.
    fn close(state: &mut WindowState) {
        let Some(slot) = state.ui.ui_components.cascade_dest.take() else {
            return;
        };
        if let Some(jm) = state.services.job_manager.as_ref() {
            for (job_id, _) in slot.pending {
                jm.request_cancel(job_id);
            }
        }
    }
}

/// Opens the cascade destination menu and transfers to the chosen folder (the delivery target of
/// `ModalDialogKind::TransferCascadeMenu`).
///
/// # Safety
///
/// Call it from the UI thread. `window` is the main window, and `GWLP_USERDATA` must hold a valid
/// `WindowState` (or null).
pub unsafe fn open(window: HWND, transfer: CascadeTransfer) {
    unsafe {
        popup_host::with_state(
            window,
            move |state| {
                let folders = state.services.registered_folder_manager.get();
                if folders.is_empty() {
                    // The bookmarks became empty between the posting and the delivery. Nothing is
                    // opened (`act` is not called either), so only the focus is returned, the same
                    // as when the dialog route is closed without choosing.
                    super::layout_controller::LayoutController::restore_focus(state);
                    return None;
                }
                // Fold away the previous menu's note if it remains (insurance against a missed
                // close).
                CascadeDestController::close(state);

                let inbox = Rc::new(CascadeInbox::new(window));
                let theme = &state.ui.theme_state.theme;
                let builder = MenuBuilder::new_popup()
                    .ok()?
                    .with_style(MenuPopupStyle::from_theme(theme))
                    .with_lazy_source(inbox.clone());
                let builder = build_roots(builder, &mut inbox.inner.borrow_mut(), &folders);

                state.ui.ui_components.cascade_dest = Some(CascadeDestSlot {
                    inbox: inbox.clone(),
                    active_index: transfer.active_index,
                    pending: Vec::new(),
                });
                let anchor = popup_host::active_list_anchor(state, window);
                Some(PopupRequest::new(builder, window, anchor).with_data((inbox, transfer)))
            },
            move |state, cmd, (inbox, transfer)| {
                CascadeDestController::close(state);
                let dest = inbox.dest_for(cmd);
                // Submitting the transfer is only posting a job and does not re-enter `wnd_proc`
                // (the same as section 3 of the dialog).
                FileOperationController::finish_registered_transfer(
                    state,
                    window,
                    transfer.is_move,
                    transfer.active_index,
                    transfer.sources,
                    transfer.tag_keys,
                    dest,
                );
                || {}
            },
        );
    }
}

/// Adds the root items (the bookmarks). Those with `cascade` are lazy submenus; the others are
/// items that commit on the spot.
fn build_roots(
    mut builder: MenuBuilder,
    inner: &mut Inner,
    folders: &[RegisteredFolder],
) -> MenuBuilder {
    for (index, entry) in root_entries(inner, folders).into_iter().enumerate() {
        let label = numbered_label(index, &entry.label);
        builder = match (entry.lazy_key, entry.id) {
            (Some(key), id) => builder.add_lazy_submenu(key, &label, id.unwrap_or(0)),
            (None, Some(id)) => builder.add_item(id, &label),
            (None, None) => builder.add_disabled_item(0, &label),
        };
    }
    builder
}

/// One root item (the result of [`root_entries`]).
#[derive(Debug, PartialEq)]
struct RootEntry {
    label: String,
    /// The destination id of that bookmark itself (`None` if the band is used up).
    id: Option<usize>,
    /// The key of the lazy submenu (only when `cascade = true`).
    lazy_key: Option<usize>,
}

/// Lowers the bookmarks into root items. For those with `cascade`, a node is registered and its
/// "This Folder" gets the same id as the root item (two ids are not used for the same
/// destination).
fn root_entries(inner: &mut Inner, folders: &[RegisteredFolder]) -> Vec<RootEntry> {
    folders
        .iter()
        .map(|folder| {
            let path = VirtualPath::from_string(&folder.path);
            let id = inner.alloc_dest(path.clone());
            let lazy_key = folder
                .cascade
                .then(|| inner.add_node(path, id.map_or(HereId::Exhausted, HereId::Assigned)));
            RootEntry {
                label: folder.display_label(),
                id,
                lazy_key,
            }
        })
        .collect()
}

/// Escapes the `&` of a folder name into `&&` (otherwise it vanishes under `DT_HIDEPREFIX` and is
/// taken by the accelerator).
fn escape_mnemonic(name: &str) -> String {
    name.replace('&', "&&")
}

fn command(label: &str, id: usize) -> PopupItem {
    PopupItem {
        label: label.to_string(),
        glyph: None,
        enabled: true,
        checked: false,
        kind: PopupItemKind::Command { id },
    }
}

/// An unselectable item. The id is 0, the same as "nothing was chosen".
fn disabled(label: &str) -> PopupItem {
    PopupItem {
        label: label.to_string(),
        glyph: None,
        enabled: false,
        checked: false,
        kind: PopupItemKind::Command { id: 0 },
    }
}

fn separator() -> PopupItem {
    PopupItem {
        label: String::new(),
        glyph: None,
        enabled: false,
        checked: false,
        kind: PopupItemKind::Separator,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::breadcrumb::FlyoutEntry;

    fn folder(path: &str, cascade: bool) -> RegisteredFolder {
        let mut folder = RegisteredFolder::new(path.to_string());
        folder.cascade = cascade;
        folder
    }

    fn summary(items: &[PopupItem]) -> Vec<(String, bool, &'static str)> {
        items
            .iter()
            .map(|item| {
                let kind = match item.kind {
                    PopupItemKind::Command { .. } => "cmd",
                    PopupItemKind::LazySubmenu { .. } => "lazy",
                    PopupItemKind::Separator => "sep",
                    _ => "other",
                };
                (item.label.clone(), item.enabled, kind)
            })
            .collect()
    }

    fn entries(names: &[&str], parent: &str) -> FlyoutChildren {
        FlyoutChildren {
            entries: names
                .iter()
                .map(|name| FlyoutEntry {
                    label: name.to_string(),
                    target: VirtualPath::from_string(&format!("{parent}\\{name}")),
                })
                .collect(),
            dropped: 0,
        }
    }

    /// Only the flagged ones become lazy submenus, and their "This Folder" points at the same
    /// destination id as the root item. If this breaks, either a listing runs at every opening
    /// even for unflagged folders, or the flagged folder itself can no longer be chosen as the
    /// destination.
    #[test]
    fn only_flagged_roots_become_lazy_and_share_their_destination_id() {
        let mut inner = Inner::default();
        let roots = root_entries(
            &mut inner,
            &[folder(r"C:\plain", false), folder(r"D:\tree", true)],
        );
        assert_eq!(roots[0].lazy_key, None);
        let key = roots[1].lazy_key.expect("a flagged root is a lazy submenu");

        let items = inner.level_items(key);
        match items[0].kind {
            PopupItemKind::Command { id } => {
                assert_eq!(
                    Some(id),
                    roots[1].id,
                    "\"This Folder\" has the same id as the root"
                );
                assert_eq!(
                    inner.dest_for(id),
                    Some(VirtualPath::from_string(r"D:\tree"))
                );
            }
            _ => panic!("the head is \"This Folder\""),
        }
        assert_eq!(
            inner.dest_for(roots[0].id.unwrap()),
            Some(VirtualPath::from_string(r"C:\plain"))
        );
    }

    /// "This Folder" is selectable even while loading (on a slow FS it can be committed without
    /// waiting for the listing).
    #[test]
    fn lazy_snapshot_shows_here_item_while_loading() {
        crate::tests::i18n::init_i18n();
        let mut inner = Inner::default();
        let key = inner.add_node(VirtualPath::from_string(r"L:\nas"), HereId::Unassigned);
        inner.nodes[key].listing = Listing::Loading;

        let items = inner.level_items(key);
        assert_eq!(
            summary(&items),
            vec![
                (crate::fl!("cascade-dest-here"), true, "cmd"),
                (String::new(), false, "sep"),
                (crate::fl!("cascade-dest-loading"), false, "cmd"),
            ]
        );
    }

    /// Each child that is ready becomes a lazy submenu and can be opened further. The count
    /// dropped by the limit, having no children, and failing to read are each shown by a separate
    /// disabled item.
    #[test]
    fn level_items_lists_children_and_reports_empty_error_and_truncation() {
        crate::tests::i18n::init_i18n();
        let mut inner = Inner::default();
        let key = inner.add_node(VirtualPath::from_string(r"C:\root"), HereId::Unassigned);
        let mut found = entries(&["a&b", "c"], r"C:\root");
        found.dropped = 20;
        inner.store(key, Ok(found));

        let items = inner.level_items(key);
        assert_eq!(
            summary(&items),
            vec![
                (crate::fl!("cascade-dest-here"), true, "cmd"),
                (String::new(), false, "sep"),
                ("a&&b".to_string(), true, "lazy"),
                ("c".to_string(), true, "lazy"),
                (String::new(), false, "sep"),
                (
                    crate::fl!("breadcrumb-flyout-truncated", count = 20),
                    false,
                    "cmd"
                ),
            ]
        );
        // Opening a child makes that child itself the destination.
        let PopupItemKind::LazySubmenu { key: child } = items[2].kind else {
            unreachable!()
        };
        let PopupItemKind::Command { id } = inner.level_items(child)[0].kind else {
            panic!("the head of a child is also \"This Folder\"")
        };
        assert_eq!(
            inner.dest_for(id),
            Some(VirtualPath::from_string(r"C:\root\a&b"))
        );

        let empty = inner.add_node(VirtualPath::from_string(r"C:\empty"), HereId::Unassigned);
        inner.store(empty, Ok(FlyoutChildren::default()));
        assert_eq!(
            summary(&inner.level_items(empty))[2],
            (crate::fl!("breadcrumb-flyout-empty"), false, "cmd")
        );

        let failed = inner.add_node(VirtualPath::from_string(r"C:\denied"), HereId::Unassigned);
        inner.store(failed, Err(()));
        assert_eq!(
            summary(&inner.level_items(failed))[2],
            (crate::fl!("cascade-dest-error"), false, "cmd")
        );
    }

    /// Once the band is used up, "This Folder" is shown in an unselectable form and does not spill
    /// into other bands. An id outside the band (0, or another band) is not pulled back to a
    /// destination.
    #[test]
    fn cascade_ids_map_back_to_their_paths_and_exhaust_gracefully() {
        let mut inner = Inner::default();
        for i in 0..menu::CASCADE_DEST_CMD_CAPACITY {
            let id = inner
                .alloc_dest(VirtualPath::from_string(&format!(r"C:\{i}")))
                .expect("within the band");
            assert!(id <= menu::CASCADE_DEST_CMD_LAST);
        }
        assert_eq!(inner.alloc_dest(VirtualPath::from_string(r"C:\over")), None);

        let key = inner.add_node(VirtualPath::from_string(r"C:\late"), HereId::Unassigned);
        let items = inner.level_items(key);
        assert!(
            !items[0].enabled,
            "\"This Folder\" after the band is used up must not be selectable"
        );
        assert!(matches!(items[0].kind, PopupItemKind::Command { id: 0 }));

        assert_eq!(inner.dest_for(0), None);
        assert_eq!(inner.dest_for(menu::TAB_SET_CMD_BASE), None);
        assert_eq!(
            inner.dest_for(menu::CASCADE_DEST_CMD_FIRST),
            Some(VirtualPath::from_string(r"C:\0"))
        );
    }

    /// A listing request is thrown only once per node, and if it cannot be posted it falls to the
    /// "Could not read subfolders" side.
    ///
    /// If the former breaks, the same listing is queued at every reopening of a submenu (the
    /// reopening when it is ready included) and the Concurrent lane fills up on a slow NAS. If the
    /// latter breaks, it stays at "Loading…" and never changes again.
    ///
    /// The main window is given a **handle that does not exist** to make the posting fail.
    /// `HWND(null)` cannot be used — `PostMessageW(NULL, …)` succeeds as a post to the thread's
    /// queue.
    #[test]
    fn request_lists_each_node_once_and_fails_when_it_cannot_post() {
        let invalid = HWND(0x7FFF_FFF0usize as *mut _);
        assert!(
            !unsafe { IsWindow(Some(invalid)) }.as_bool(),
            "precondition: not a window"
        );
        let inbox = CascadeInbox::new(invalid);
        let (fresh, loading, ready) = {
            let mut inner = inbox.inner.borrow_mut();
            let fresh = inner.add_node(VirtualPath::from_string(r"C:\a"), HereId::Unassigned);
            let loading = inner.add_node(VirtualPath::from_string(r"C:\b"), HereId::Unassigned);
            let ready = inner.add_node(VirtualPath::from_string(r"C:\c"), HereId::Unassigned);
            inner.nodes[loading].listing = Listing::Loading;
            inner.store(ready, Ok(FlyoutChildren::default()));
            (fresh, loading, ready)
        };

        inbox.request(fresh, HWND::default());
        assert!(
            matches!(inbox.inner.borrow().nodes[fresh].listing, Listing::Failed),
            "if it cannot be posted, it must not be left at loading"
        );

        let ready_children_before = inbox.inner.borrow().nodes.len();
        inbox.request(loading, HWND::default());
        inbox.request(ready, HWND::default());
        inbox.request(fresh, HWND::default());
        let inner = inbox.inner.borrow();
        assert!(matches!(inner.nodes[loading].listing, Listing::Loading));
        assert!(matches!(inner.nodes[ready].listing, Listing::Ready { .. }));
        assert!(
            matches!(inner.nodes[fresh].listing, Listing::Failed),
            "no re-throw from a failure (reopening must not loop forever)"
        );
        assert_eq!(inner.nodes.len(), ready_children_before);
    }

    /// When the main window cannot submit a listing (the FS cannot be resolved, or the job cannot
    /// be thrown), the node must become "Could not read subfolders" and not be pushed into the
    /// note. If pushed, it would wait forever for a completion that never comes.
    #[test]
    fn a_listing_that_cannot_be_submitted_fails_instead_of_waiting() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        state.services.job_manager = None;
        let inbox = Rc::new(CascadeInbox::new(HWND::default()));
        let key = {
            let mut inner = inbox.inner.borrow_mut();
            let key = inner.add_node(VirtualPath::from_string(r"C:\root"), HereId::Unassigned);
            inner.nodes[key].listing = Listing::Loading;
            key
        };
        state.ui.ui_components.cascade_dest = Some(CascadeDestSlot {
            inbox: inbox.clone(),
            active_index: 0,
            pending: Vec::new(),
        });

        CascadeDestController::on_listing_request(&mut state, key);

        assert!(matches!(
            inbox.inner.borrow().nodes[key].listing,
            Listing::Failed
        ));
        assert!(
            state
                .ui
                .ui_components
                .cascade_dest
                .as_ref()
                .is_some_and(|slot| slot.pending.is_empty())
        );
    }

    /// A completion that is not in the note (after closing, or for another request) must not be
    /// put into the inbox. Redrawing the open level with a stale result makes a list appear that
    /// the user does not remember choosing.
    #[test]
    fn on_ready_drops_a_job_that_is_not_pending() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;

        let mut state = create_test_state();
        let inbox = Rc::new(CascadeInbox::new(HWND::default()));
        let key = inbox
            .inner
            .borrow_mut()
            .add_node(VirtualPath::from_string(r"C:\root"), HereId::Unassigned);
        inbox.inner.borrow_mut().nodes[key].listing = Listing::Loading;
        state.ui.ui_components.cascade_dest = Some(CascadeDestSlot {
            inbox: inbox.clone(),
            active_index: 0,
            pending: vec![(JobId::from_raw(7), key)],
        });

        CascadeDestController::on_ready(&mut state, JobId::from_raw(8), Ok(Vec::new()));
        assert!(
            matches!(inbox.inner.borrow().nodes[key].listing, Listing::Loading),
            "must not be rewritten by another job's completion"
        );

        CascadeDestController::on_ready(&mut state, JobId::from_raw(7), Ok(Vec::new()));
        assert!(matches!(
            inbox.inner.borrow().nodes[key].listing,
            Listing::Ready { .. }
        ));
        assert!(
            state
                .ui
                .ui_components
                .cascade_dest
                .as_ref()
                .is_some_and(|slot| slot.pending.is_empty()),
            "a received request is removed from the note"
        );

        // A completion that arrives after closing (no note) does nothing.
        state.ui.ui_components.cascade_dest = None;
        CascadeDestController::on_ready(&mut state, JobId::from_raw(7), Ok(Vec::new()));
    }
}
