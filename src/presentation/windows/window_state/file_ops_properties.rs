use super::WindowState;
use crate::domain::FileItem;
use crate::domain::FileSystem;
use crate::domain::error::AppError;
use crate::domain::file_system::{FileTimestamps, TimestampKinds, TimestampSupport};
use crate::domain::timestamp_shift::TimestampShift;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::property_dialog::PropertyDialog;
use crate::presentation::dialogs::timestamp_dialog::{TimestampChangeSpec, TimestampDialog};
use crate::presentation::windows::window_state::file_execute_controller::ShellLaunch;
use crate::presentation::windows::window_state::layout_controller::LayoutController;
use crate::presentation::windows::window_state::undo_controller::{
    AttrChangeItem, JobHistoryContext, OperationRecord, TimestampChangeItem,
};
use crate::presentation::windows::window_state::{
    FileOperationController, NavigationController, OpLabel, TreeController,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

/// Posts a request for a modal dialog (#1940).
///
/// Every entry point of this controller holds `&mut WindowState`, so the dialog must not be opened
/// there.
fn post_modal(
    window: HWND,
    kind: crate::presentation::windows::main_window::app_message::ModalDialogKind,
) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    post_app_message(window, AppMessage::ShowModalDialog(kind));
}

use crate::presentation::windows::main_window::app_message::ModalDialogKind;

/// Names a property sheet waiting in [`QueuedProperties`] for its posted delivery (#3170).
pub type PropertiesId = u64;

/// The property sheets posted but not yet delivered (`state.ui.queued_properties`, #3170).
///
/// The post ([`ShellLaunch::Properties`]) carries only the id. A message still queued when the
/// window is destroyed is discarded by the system, and a payload the post owned would never be
/// dropped (PR #3175 review P3); held here, the FS and the path go with the window state.
#[derive(Default)]
pub struct QueuedProperties {
    next_id: PropertiesId,
    queued: std::collections::HashMap<PropertiesId, (Arc<dyn FileSystem>, PathBuf)>,
}

impl QueuedProperties {
    /// Takes a queued request out for its delivery. `None` when it is not there.
    pub(crate) fn take(&mut self, id: PropertiesId) -> Option<(Arc<dyn FileSystem>, PathBuf)> {
        self.queued.remove(&id)
    }

    /// How many requests are waiting (for tests).
    pub fn len(&self) -> usize {
        self.queued.len()
    }

    /// Whether no request is waiting.
    pub fn is_empty(&self) -> bool {
        self.queued.is_empty()
    }
}

pub struct FilePropertiesController;

impl FilePropertiesController {
    /// Opens the property sheet of the cursor row (`I` / `IDM_FILE_INFO`).
    ///
    /// **Does nothing when the cursor is on `..` (`ParentDir`)** (#1113). The `FileItem` of `..`
    /// has **a path that is the parent folder itself** (synthesized in
    /// `local_filesystem/query.rs`), so passing it as is would open **the properties of the
    /// current folder's parent**, not "the properties of `..`". It is read-only and does no data
    /// damage, but it is dropped at the entry point, like inline rename (`start_inline_rename_at`),
    /// batch rename (#935), attributes/timestamps ([`Self::collect_targets`]), delete (#862) and
    /// duplicate (#1103).
    ///
    /// The entry points that take a path (the tree's `IDM_TREE_INFO` =
    /// [`Self::handle_show_tree_properties`] / IPC's `ShowItemProperties` =
    /// [`Self::handle_show_arg_properties`]) do not go through `..`, so the guard is needed only
    /// at this entry point.
    ///
    /// The FS it opens with is **that pane's current FS** (it used to be `services.file_system`,
    /// i.e. fixed to local, regardless of the pane, #1123).
    pub fn handle_show_file_properties(state: &mut WindowState, pane_index: usize, window: HWND) {
        let path = NavigationController::get_focused_item(state, pane_index)
            .filter(|item| item.file_type != crate::domain::FileType::ParentDir)
            .map(|item| item.path.clone());
        let fs = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|pane| pane.get_current_fs());

        if let (Some(path), Some(fs)) = (path, fs) {
            Self::show_path_properties(state, &fs, path, window);
        }
    }

    /// Opens the property sheet of the node selected in the tree (`I` / `IDM_TREE_INFO`).
    ///
    /// The tree can point at a node on another FS independently of the pane's current location,
    /// so the FS is **resolved from that node's `VirtualPath`**, not taken from the active pane's
    /// current FS (#1123).
    pub fn handle_show_tree_properties(state: &mut WindowState, window: HWND) {
        let Some(vpath) = TreeController::get_tree_selected_vpath(state) else {
            return;
        };
        Self::show_vpath_properties(state, vpath, window);
    }

    /// Opens the property sheet of a path passed from outside (IPC `ShowItemProperties`).
    ///
    /// `IpcCommand` uses `PathBuf` as its transport form, but its content is not necessarily a
    /// local physical path, so, like the other IPC commands, it resolves the scheme-qualified path
    /// with
    /// [`virtual_path_from_arg`](crate::infrastructure::single_instance::virtual_path_from_arg)
    /// before deciding the FS (#1078 / #1123).
    ///
    /// The archive-component check (#1199) looks at the real entity, so a predicate going through
    /// the active pane's router is passed. The borrow is closed first, and only then does it go on
    /// to `show_vpath_properties` (`&mut WindowState`).
    pub fn handle_show_arg_properties(state: &mut WindowState, path: &Path, window: HWND) {
        let vpath = {
            let active_idx = state.ui.pane_manager.active_pane_index();
            let nav = &state.ui.pane_manager.panes[active_idx]
                .active_tab()
                .navigator;
            crate::infrastructure::single_instance::virtual_path_from_arg(path, |vp| {
                nav.is_archive_file(vp)
            })
        };
        Self::show_vpath_properties(state, vpath, window);
    }

    /// Resolves the FS of the place a `VirtualPath` points at, then opens the property sheet.
    ///
    /// The resolution is delegated to the active pane's `Navigator` (= `FileSystemRouter`). The
    /// router picks the FS by the path's scheme alone, so the result does not change wherever the
    /// pane's current location is.
    fn show_vpath_properties(state: &mut WindowState, vpath: VirtualPath, window: HWND) {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let resolved = state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&vpath);
        match resolved {
            // What is passed to the FS is the boundary form (the internal path for an archive, the
            // raw URL for SharePoint, etc.). #963
            Ok(fs) => Self::show_path_properties(state, &fs, vpath.fs_boundary_path(), window),
            Err(e) => Self::notify_error(window, &e),
        }
    }

    /// Opens the OS property sheet with the capability of the given FS (the merge point of the 3
    /// entry points).
    ///
    /// For an FS without shell capability (cloud / connection / inside an archive) it **does not
    /// stay unresponsive** but reports "unsupported" in a toast, and it also reports a failed
    /// launch instead of swallowing it (#1123).
    ///
    /// **The shell is not called here** (#3170). Every caller holds `&mut WindowState`, and
    /// `ShellExecuteExW` dispatches the messages posted to this thread during the *Properties*
    /// verb even though it shows nothing modal (measured on 2026-11-21: 1,242 to 23,179 deliveries
    /// in a 7 to 67 ms call), so a posted `WM_CLOSE` would free the state under the borrow. The
    /// call is posted ([`ShellLaunch::Properties`]) and made with no borrow; the capability is
    /// checked here first because the "unsupported" toast needs the state.
    fn show_path_properties(
        state: &mut WindowState,
        fs: &Arc<dyn FileSystem>,
        path: PathBuf,
        window: HWND,
    ) {
        if fs.as_shell_actionable().is_none() {
            Self::toast_warn(state, crate::fl!("toast-properties-unsupported"));
            return;
        }
        // The request waits in the window state and the post carries only its id (see
        // [`QueuedProperties`]).
        let queue = &mut state.ui.queued_properties;
        let id = queue.next_id;
        queue.next_id += 1;
        queue.queued.insert(id, (fs.clone(), path));
        if !super::FileExecuteController::post_shell_launch(window, ShellLaunch::Properties(id)) {
            // Nothing will come for it (a full queue): drop it now rather than keep it until the
            // window closes. The key then does nothing, as for the other posted launches.
            log::warn!("cannot post the property sheet; dropping it: id={id}");
            state.ui.queued_properties.queued.remove(&id);
        }
    }

    /// The attribute-change dialog (`A` key, #939). Changes in bulk, with 3 states, the attributes
    /// (read-only / hidden / system / archive / not content-indexed / compressed / encrypted,
    /// #1464) of the local items selected. For an FS without attributes (cloud / archive) it
    /// reports in a toast and does not open.
    pub fn handle_show_properties(state: &mut WindowState, pane_index: usize, window: HWND) {
        let Some((active_fs, items)) = Self::collect_targets(state, pane_index) else {
            LayoutController::restore_focus(state);
            return;
        };
        Self::apply_attribute_change(state, active_fs, items, window);
    }

    /// Opens the attribute-change dialog for the node selected in the tree (`A` /
    /// `IDM_TREE_ATTRIBUTES`, #1620). The handler used to be an empty stub, and the key was
    /// consumed with nothing happening (the same kind of hole as #1527).
    ///
    /// The only difference from the list version ([`Self::handle_show_properties`]) is **how the
    /// target is decided**; the capability check, the dialog, the job submission and the Undo
    /// record all go through the same [`Self::apply_attribute_change`].
    ///
    /// The dialog does not take the current attributes as initial values (the initial state of
    /// the 3-state checkboxes is always "leave unchanged"), so what [`Self::tree_old_attributes`]
    /// queries is **the old attributes for the Undo** only.
    ///
    /// Exclusion has 2 tiers. Pseudo nodes (section headings, cloud pseudo roots) are dropped by
    /// [`Self::tree_target`], and the **root of a real drive** (`C:\`) is dropped by this function.
    /// Both are returned with a warning toast.
    pub fn handle_show_tree_attributes(state: &mut WindowState, window: HWND) {
        let Some((fs, path)) =
            Self::tree_target(state, window, crate::fl!("toast-attr-unsupported"))
        else {
            return;
        };
        // A root (directly under a drive, like `C:\`) is not a target. The tree lines up the nodes
        // of real drives, so the pseudo-root guard alone lets it through. There are 2 reasons, both
        // measured:
        //
        // - **The old attributes cannot be obtained.** `FindFirstFileW(r"C:\")` is specified to
        //   return `ERROR_FILE_NOT_FOUND`, and a root cannot be searched (pinned by
        //   `local_filesystem::tests::get_item_cannot_read_a_drive_root`). Since the only source
        //   of the old attributes drops out, this entry point cannot start.
        // - **Even if it could write, it must not.** `GetFileAttributesW(r"C:\")` returns `0x16`
        //   = `HIDDEN | SYSTEM | DIRECTORY`. Letting the user edit this would rewrite the drive's
        //   own hidden/system attributes, which goes against the policy decided in #1571 that "the
        //   drive's real attributes are not passed through" (using `0x16` as is makes the drive
        //   vanish from the list).
        //
        // It is returned with an "unsupported" toast, not an error notification, because this is
        // not a "failure" but a target excluded by specification. "`file_name()` is absent" and
        // "it is a root" are equivalent, so it is decided at the same single place as getting the
        // dialog's target label (writing them separately would let only one of the conditions
        // drift).
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
            Self::toast_warn(state, crate::fl!("toast-attr-unsupported"));
            return;
        };
        let attributes = match Self::tree_old_attributes(&fs, &path) {
            Ok(a) => a,
            Err(e) => {
                Self::notify_error(window, &e);
                return;
            }
        };
        // What the tree lines up are folder-like nodes. `file_type` is not used on the routes
        // beyond this point. **The target path is left as the already resolved boundary form** and
        // is not swapped for the form `get_item` returned (#1545 / #963). The attributes are
        // `None` only for an unsupported FS, and in that case the merge point's capability check
        // stops it with a toast, so this value is not used.
        let item = FileItem::new(
            name,
            path,
            crate::domain::file_system::FileType::Directory,
            0,
            None,
            attributes.unwrap_or(0),
        );
        Self::apply_attribute_change(state, fs, vec![item], window);
    }

    /// Obtains the **old attributes** of the tree target (#1620). When they cannot be obtained it
    /// is `Err` = the operation is not started.
    ///
    /// Only an FS that supports attribute change (= the local FS and a search FS based on a local
    /// one) is queried. An unsupported FS just ends in a toast at the capability query further
    /// on, so no needless round trip is issued (communication for the cloud, blocking the UI
    /// thread for SMB).
    ///
    /// **The tree has no `FileItem`, so this is the only source of the old attributes.** If it
    /// went on without them, the only choice would be to push 0 into `old_attributes`, and
    /// [`OperationRecord::is_undoable`] does not look at the old value on the attribute side (the
    /// bit set has no value that represents "empty", #1621), so its `Z` would **write back a
    /// clear of all attributes** — not a silent no-op like on the timestamp side but active
    /// destruction. A failure to obtain them is not swallowed; it is reported and the operation is
    /// aborted.
    fn tree_old_attributes(fs: &Arc<dyn FileSystem>, path: &Path) -> Result<Option<u32>, AppError> {
        let supported = fs
            .as_writable()
            .is_some_and(|w| w.supports_attribute_change());
        if !supported {
            return Ok(None);
        }
        Ok(Some(fs.get_item(path)?.attributes))
    }

    /// The merge point of attribute change. The target (`items`) and the FS are decided by the
    /// list's and the tree's respective entry points, and from here on (capability check, dialog,
    /// job submission, Undo record) it is common (#1620).
    fn apply_attribute_change(
        state: &mut WindowState,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
        window: HWND,
    ) {
        let supported = active_fs
            .as_writable()
            .is_some_and(|w| w.supports_attribute_change());
        if !supported {
            Self::toast_warn(state, crate::fl!("toast-attr-unsupported"));
            return;
        }
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        // **The dialog is posted, not opened here** (#1940). This function holds
        // `&mut WindowState`, and `run_modal_loop` would overlap that borrow. The target
        // (`items`) is fixed at the moment of the key press, so it is carried along as is. It is
        // opened by [`Self::open_attribute_change`].
        post_modal(
            window,
            ModalDialogKind::AttributeChange { active_fs, items },
        );
    }

    /// Opens the attribute-change dialog (the delivery target of
    /// [`ModalDialogKind::AttributeChange`], #1940).
    ///
    /// The borrow has 3 stages (the same shape as `popup_host`):
    /// 1. **Before opening** — take only the font, **by value** (the target was fixed by the
    ///    poster).
    /// 2. **During the modal** — zero borrows.
    /// 3. **After closing** — take the borrow again and go on to job submission and the Undo
    ///    record.
    ///
    /// # Safety
    ///
    /// `window` must be the main window, and this must be called from the UI thread.
    pub unsafe fn open_attribute_change(
        window: HWND,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // Stage 1.
        let target_label = if items.len() == 1 {
            items[0].name.clone()
        } else {
            crate::fl!("dialog-attr-target-multiple", count = items.len())
        };
        let Some(h_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };

        // Stage 2.
        let dialog = PropertyDialog::new(window);
        let result = dialog.show(&target_label, h_font);

        // Stage 3.
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Ok(Some(change)) = result else {
            LayoutController::restore_focus(state);
            return;
        };
        if change.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // Each item's new attributes are obtained by applying the set/clear masks to its current
        // attributes. The old attributes are used for the Undo. The job is also given the mask of
        // the changed bits, and merges it with the real attributes at apply time (#1464).
        let mut undo_items = Vec::with_capacity(items.len());
        let mut entries: Vec<(PathBuf, u32, u32)> = Vec::with_capacity(items.len());
        let mask = change.set_mask | change.clear_mask;
        for item in &items {
            let old = item.attributes;
            let new = (old | change.set_mask) & !change.clear_mask;
            undo_items.push(AttrChangeItem {
                path: item.path.clone(),
                old_attributes: old,
                new_attributes: new,
            });
            entries.push((item.path.clone(), new, mask));
        }

        // It is registered in the dedicated ForwardBulkChange context so that, even with a
        // mid-run cancel or a partial failure, only "the part that was actually applied" goes into
        // the history (#939).
        let record = OperationRecord::SetAttributes {
            fs: active_fs.clone(),
            items: undo_items,
        };
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-change-attributes")));
        FileOperationController::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardBulkChange(record)),
            |jm| jm.request_change_attributes(entries, active_fs),
        );
        LayoutController::restore_focus(state);
    }

    /// The timestamp-change dialog (`T` key, #939). Changes in bulk the created / modified /
    /// accessed timestamps of the items selected, with each one individually specified as
    /// "change / do not change". The timestamp fields are disabled according to the FS's range of
    /// support (local = 3 kinds, GD = modified only, others = unsupported).
    pub fn handle_update_timestamp(state: &mut WindowState, pane_index: usize, window: HWND) {
        let Some((active_fs, items)) = Self::collect_targets(state, pane_index) else {
            LayoutController::restore_focus(state);
            return;
        };
        let focused = NavigationController::get_focused_item(state, pane_index);
        Self::apply_timestamp_change(state, active_fs, items, focused, window);
    }

    /// Opens the timestamp-change dialog for the node selected in the tree (`T` /
    /// `IDM_TREE_TIMESTAMP`, #1527). The arm used to be empty, and the key was consumed with
    /// nothing happening.
    ///
    /// The only difference from the list version ([`Self::handle_update_timestamp`]) is **how the
    /// target is decided**; the capability check, the dialog, the job submission and the Undo
    /// record all go through the same [`Self::apply_timestamp_change`]. The guard that treats a
    /// reparse point as the link itself (#1402) is also at the FS-side convergence point
    /// (`FILE_FLAG_OPEN_REPARSE_POINT` in `local_filesystem::crud::update_timestamps`), so it keeps
    /// working even though there is one more entry point (#1274).
    pub fn handle_update_tree_timestamp(state: &mut WindowState, window: HWND) {
        let Some((fs, path)) =
            Self::tree_target(state, window, crate::fl!("toast-timestamp-unsupported"))
        else {
            return;
        };
        // The tree has no `FileItem`, so the `last_modified` used for the dialog's initial values
        // and the Undo's old value is taken from the FS. **The target path is left as the already
        // resolved boundary form** and is not swapped for the form `get_item` returned
        // (#1545 / #963).
        let last_modified = match Self::tree_old_modified(&fs, &path) {
            Ok(t) => t,
            Err(e) => {
                Self::notify_error(window, &e);
                return;
            }
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        // What the tree lines up are folder-like nodes. `name` / `file_type` are not used on the
        // routes beyond this point (dialog, job, Undo record).
        let item = FileItem::new(
            name,
            path,
            crate::domain::file_system::FileType::Directory,
            0,
            last_modified,
            0,
        );
        Self::apply_timestamp_change(state, fs, vec![item.clone()], Some(item), window);
    }

    /// Obtains the **old modified timestamp** of the tree target (#1527). When it cannot be
    /// obtained it is `Err` = the operation is not started.
    ///
    /// Only an FS that supports "modified only" (Google Drive) is queried. For a 3-kind FS (local)
    /// it is unnecessary because [`Self::prefill_timestamps`] / [`Self::capture_old_timestamps`]
    /// read the real values with `read_timestamps`, and an unsupported FS just ends in a toast at
    /// the capability query further on, so in neither case is a needless round trip issued
    /// (communication for the cloud, blocking the UI thread for SMB).
    ///
    /// **For a `ModifiedOnly` FS, this is the only source of the old value** — only the local FS
    /// implements `read_timestamps`, so the fallback of `capture_old_timestamps`
    /// (`item.last_modified`) is also this value. If it went on without it, an `UpdateTimestamps`
    /// record with no old timestamp would be pushed. [`OperationRecord::is_undoable`] judges that
    /// to be irreversible (#1621), so it does not become a silent no-op, but **the tree's target
    /// is a single item, so going on would only produce "an operation that was applied but cannot
    /// be undone"**. Being refused by `Z` after the change is worse than reporting and aborting
    /// before starting, so it is not swallowed. The list version has several targets, and stopping
    /// everything, dragging in even the items whose old value could be obtained, would go too far,
    /// so it keeps the record and drops only the reversibility (#541, "record everything in the
    /// unified history, Undo only what is reversible").
    fn tree_old_modified(
        fs: &Arc<dyn FileSystem>,
        path: &Path,
    ) -> Result<Option<std::time::SystemTime>, AppError> {
        let support = fs
            .as_writable()
            .map(|w| w.timestamp_change_support())
            .unwrap_or(TimestampSupport::None);
        if !matches!(support, TimestampSupport::ModifiedOnly) {
            return Ok(None);
        }
        let item = fs.get_item(path)?;
        match item.last_modified {
            Some(t) => Ok(Some(t)),
            // An FS that declares it can change the modified timestamp yet returns no current
            // value. It cannot produce an old value, so it cannot proceed.
            None => Err(AppError::Unsupported),
        }
    }

    /// Returns the (FS, **FS boundary-form** path) of the tree's selected node as a pair (#1545).
    /// `None` when there is no target, it is a pseudo node, or the FS cannot be resolved.
    ///
    /// The target, the FS and the path form are always decided as a set. That is why **both are
    /// derived from a single `VirtualPath`** — if the selection were read twice and taken
    /// separately, the path and the FS would disagree should the selection move in between. The
    /// `to_path_buf()` returned by `TreeController::get_tree_selected_path` is a lossy form for
    /// display and logs, and becomes a canonical URL for a connection file system and
    /// `archive.zip\internal-path` for an archive. Passing it to the FS as is would be the mix-up
    /// of #870, and for a connection file system `debug_assert_server_path` (#963) would fire, so
    /// only [`VirtualPath::fs_boundary_path`] may be passed to the FS. The FS is also resolved
    /// from the node's `VirtualPath`, not from the active pane's current one (the tree can point
    /// at a place different from the pane, #1123).
    ///
    /// Section headings (`drives://` / `cloud://` / `pinned://`) and cloud pseudo roots have no
    /// real entity, so they are dropped before the FS capability check. If they were not rejected
    /// here they would be resolved to the local FS, and the dialog would open for a string such as
    /// `pinned://`. The Recycle Bin, inside an archive, search results and unsupported clouds are
    /// dropped by the FS capability query (`timestamp_change_support` /
    /// `supports_attribute_change`), so the check at the merge point
    /// ([`Self::apply_timestamp_change`] / [`Self::apply_attribute_change`]) picks them up with the
    /// same toast.
    ///
    /// `unsupported_message` is the toast wording used when a pseudo node is rejected. This is the
    /// only thing that differs per entry point; how the target is decided is shared (#1620).
    fn tree_target(
        state: &mut WindowState,
        window: HWND,
        unsupported_message: String,
    ) -> Option<(Arc<dyn FileSystem>, PathBuf)> {
        let vpath = TreeController::get_tree_selected_vpath(state)?;
        if crate::presentation::windows::window_state::tree_controller::is_pseudo_root_vpath(&vpath)
        {
            Self::toast_warn(state, unsupported_message);
            return None;
        }

        let active_idx = state.ui.pane_manager.active_pane_index();
        let resolved = state.ui.pane_manager.panes[active_idx]
            .active_tab_mut()
            .navigator
            .resolve_fs(&vpath);
        match resolved {
            Ok(fs) => Some((fs, vpath.fs_boundary_path())),
            Err(e) => {
                Self::notify_error(window, &e);
                None
            }
        }
    }

    /// The merge point of timestamp change. The target (`items`) and the FS are decided by the
    /// list's and the tree's respective entry points, and from here on (capability check, dialog,
    /// job submission, Undo record) it is common.
    ///
    /// `focused` is where the dialog's initial values come from (the cursor row for the list, the
    /// selected node itself for the tree).
    fn apply_timestamp_change(
        state: &mut WindowState,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
        focused: Option<FileItem>,
        window: HWND,
    ) {
        let support = active_fs
            .as_writable()
            .map(|w| w.timestamp_change_support())
            .unwrap_or(TimestampSupport::None);
        if matches!(support, TimestampSupport::None) {
            Self::toast_warn(state, crate::fl!("toast-timestamp-unsupported"));
            return;
        }
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // **The dialog is posted, not opened here** (#1940; the same reason as attribute change).
        post_modal(
            window,
            ModalDialogKind::TimestampChange {
                active_fs,
                items,
                focused,
            },
        );
    }

    /// Opens the timestamp-change dialog (the delivery target of
    /// [`ModalDialogKind::TimestampChange`], #1940).
    ///
    /// The capability check and the fixing of the target were done by the poster
    /// ([`Self::apply_timestamp_change`]), so this has only the 3 stages "build the initial
    /// values → open → submit".
    ///
    /// # Safety
    ///
    /// `window` must be the main window, and this must be called from the UI thread.
    pub unsafe fn open_timestamp_change(
        window: HWND,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
        focused: Option<FileItem>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        let support = active_fs
            .as_writable()
            .map(|w| w.timestamp_change_support())
            .unwrap_or(TimestampSupport::None);
        // Stage 1.
        let initial = Self::prefill_timestamps(&active_fs, focused.as_ref(), support);
        let Some(h_font) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.ui.theme_state.ui_font.unwrap_or_default())
        else {
            return;
        };

        // Stage 2.
        let dialog = TimestampDialog::new(window);
        let result = dialog.show(initial, support, h_font);

        // Stage 3.
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let Ok(Some(spec)) = result else {
            LayoutController::restore_focus(state);
            return;
        };
        Self::submit_timestamp_change(state, active_fs, items, spec, window);
    }

    /// Expands the specification confirmed in the dialog into the new timestamps of each target and
    /// submits them to the job (#1465).
    ///
    /// It is separated from what comes before opening the dialog (capability check, deciding the
    /// target) because **what differs by mode is only how the new timestamps are made**; capturing
    /// the old timestamps, registering in the history and submitting are all common. Calling just
    /// this directly lets the expansion be measured without opening the modal.
    fn submit_timestamp_change(
        state: &mut WindowState,
        active_fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
        spec: TimestampChangeSpec,
        window: HWND,
    ) {
        if spec.is_no_change() {
            LayoutController::restore_focus(state);
            return;
        }
        let kinds = spec.kinds();

        // The old timestamps are captured only for the kinds being changed. Their use for the Undo
        // is the same in both modes, and in a relative shift they are **the basis of the new
        // timestamps** itself.
        let mut undo_items = Vec::with_capacity(items.len());
        let mut entries: Vec<(PathBuf, FileTimestamps)> = Vec::with_capacity(items.len());
        let mut names: Vec<String> = Vec::with_capacity(items.len());
        let mut skipped = 0usize;
        for item in &items {
            let old = Self::capture_old_timestamps(&active_fs, item, kinds);
            let new = match spec {
                TimestampChangeSpec::Absolute(ts) => ts,
                // An item whose original timestamp cannot be obtained is dropped from the targets
                // **as a whole item**. Dropping per kind would silently leave a timestamp that was
                // checked but did not move (the same form that #1621 disliked).
                TimestampChangeSpec::Relative { shift, .. } => {
                    match Self::shifted_timestamps(&old, kinds, &shift) {
                        Some(new) => new,
                        None => {
                            skipped += 1;
                            continue;
                        }
                    }
                }
            };
            undo_items.push(TimestampChangeItem {
                path: item.path.clone(),
                name: item.name.clone(),
                old,
                new,
            });
            entries.push((item.path.clone(), new));
            names.push(item.name.clone());
        }

        if skipped > 0 {
            Self::toast_warn(
                state,
                crate::fl!("toast-timestamp-shift-skipped", count = skipped),
            );
        }
        if entries.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }

        // As with attribute change, only the subset that was actually applied goes into the
        // history (#939).
        let record = OperationRecord::UpdateTimestamps {
            fs: active_fs.clone(),
            items: undo_items,
        };
        state.ui.current_op_label = Some(OpLabel::new(crate::fl!("op-update-timestamps")));
        FileOperationController::with_job_manager_history(
            state,
            Some(JobHistoryContext::ForwardBulkChange(record)),
            |jm| jm.request_update_timestamps(entries, names, active_fs, Some(window.into())),
        );
        LayoutController::restore_focus(state);
    }

    /// Unblocks the selected items (`IDM_FILE_UNBLOCK`, #1373) — bulk deletion of the
    /// `Zone.Identifier` (Mark of the Web) stream. The bulk version of the "Unblock" that
    /// Explorer's properties performs one item at a time.
    ///
    /// - The targets are [`Self::collect_targets`] (the list's mark set, or the cursor row if
    ///   there is none; `..` is excluded).
    /// - The capability check is `WritableFileSystem::supports_zone_identifier_removal` (only the
    ///   local FS and search results based on a local one support it). Unsupported ends in a
    ///   toast.
    /// - **A confirmation is shown only when a folder is included.** A folder is always recursed
    ///   into, so it touches more items than the number selected — that is what is asked about.
    ///   With files only it is submitted without confirmation (a harmless operation; Explorer's
    ///   "Unblock" does not confirm either).
    /// - Not subject to Undo. A reverse operation that recreates the stream is meaningless.
    ///
    /// **The dialog is posted, not opened here** (#1940). Entering `MessageBoxW` while holding
    /// `&mut WindowState` would overlap the borrow of the re-entered `wnd_proc`. The target is
    /// fixed at the moment of the key press and carried along (it is opened by
    /// [`Self::confirm_unblock`]).
    pub fn handle_unblock(state: &mut WindowState, pane_index: usize, window: HWND) {
        let Some((fs, items)) = Self::collect_targets(state, pane_index) else {
            LayoutController::restore_focus(state);
            return;
        };
        let supported = fs
            .as_writable()
            .is_some_and(|w| w.supports_zone_identifier_removal());
        if !supported {
            Self::toast_warn(state, crate::fl!("toast-unblock-unsupported"));
            return;
        }
        if items.is_empty() {
            LayoutController::restore_focus(state);
            return;
        }
        let has_folder = items.iter().any(|item| item.file_type.is_dir());
        if has_folder {
            post_modal(window, ModalDialogKind::UnblockConfirm { fs, items });
        } else {
            Self::start_unblock(state, fs, items);
        }
    }

    /// Confirms the unblock and, if approved, submits the job (the delivery target of
    /// [`ModalDialogKind::UnblockConfirm`], #1373).
    ///
    /// The borrow has 3 stages (the same shape as `popup_host`). The gatekeeper (capability
    /// check, fixing the target) has already run in [`Self::handle_unblock`].
    ///
    /// # Safety
    ///
    /// Call it from the UI thread. `window` must be the main window.
    pub(crate) unsafe fn confirm_unblock(
        window: HWND,
        fs: Arc<dyn FileSystem>,
        items: Vec<FileItem>,
    ) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. Before opening ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. During the modal: zero borrows ---
        let title = crate::fl!("confirm-unblock-title");
        let message = crate::fl!("confirm-unblock-message", count = items.len());
        let confirmed = dialog_service.show_confirm_dialog(Some(window), &title, &message);
        // --- 3. After closing ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        if !confirmed {
            LayoutController::restore_focus(state);
            return;
        }
        Self::start_unblock(state, fs, items);
    }

    /// Submits an unblock that is approved (or needs no confirmation) (#1373).
    ///
    /// The number actually removed accumulates in a counter shared with the job, and on the
    /// completion notification it is looked up from `pending_unblock` and shown in the toast (the
    /// completion handling of `FileOperationController`). No Undo context is registered
    /// (irreversible).
    fn start_unblock(state: &mut WindowState, fs: Arc<dyn FileSystem>, items: Vec<FileItem>) {
        let target = if items.len() == 1 {
            items[0].name.clone()
        } else {
            crate::fl!("dialog-attr-target-multiple", count = items.len())
        };
        let roots: Vec<PathBuf> = items.into_iter().map(|item| item.path).collect();
        let removed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let removed_for_job = removed.clone();
        state.ui.current_op_label =
            Some(OpLabel::new(crate::fl!("progress-operation-unblock")).with_target(target));
        let job_id = FileOperationController::with_job_manager_history(state, None, |jm| {
            jm.request_unblock_items(roots, fs, removed_for_job)
        });
        if let Some(id) = job_id {
            state.ui.pending_unblock.insert(id, removed);
        }
        LayoutController::restore_focus(state);
    }

    /// Takes out together the target pane's current FS and the selected items (including the
    /// focus-row fallback).
    ///
    /// The parent-directory pseudo entry (`..`) is excluded from the targets. The `FileItem` of
    /// `..` has a path that points at the parent directory itself, so picking it up through the
    /// focus fallback would change the attributes/timestamps of the current folder's parent (the
    /// same entry guard as batch_rename, #939).
    ///
    /// An out-of-range `pane_index` is `None` (the same rule as
    /// `NavigationController::get_focused_item`, #2181). Indexing would panic, but the caller only
    /// has to fold it into "no target".
    fn collect_targets(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(Arc<dyn FileSystem>, Vec<FileItem>)> {
        use crate::domain::file_system::FileType;
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let items = pane
            .get_selected_file_items()
            .into_iter()
            .filter(|item| item.file_type != FileType::ParentDir)
            .collect();
        Some((pane.get_current_fs(), items))
    }

    /// The dialog's initial values. The modified timestamp is the focused item's `last_modified`,
    /// and the created/accessed timestamps are read from the real file only for a 3-kind FS
    /// (local).
    fn prefill_timestamps(
        fs: &Arc<dyn FileSystem>,
        focused: Option<&FileItem>,
        support: TimestampSupport,
    ) -> FileTimestamps {
        let mut ft = FileTimestamps::default();
        let Some(item) = focused else {
            return ft;
        };
        ft.modified = item.last_modified;
        if matches!(support, TimestampSupport::All)
            && let Some(w) = fs.as_writable()
            && let Ok(read) = w.read_timestamps(&item.path)
        {
            ft.created = read.created;
            ft.accessed = read.accessed;
            if read.modified.is_some() {
                ft.modified = read.modified;
            }
        }
        ft
    }

    /// Captures the old timestamps for the Undo, only for the kinds being changed. Local reads the
    /// 3 kinds from the real file, and a kind that cannot be read (GD's modified timestamp, etc.)
    /// falls back to the `last_modified` equivalent to the focused item.
    fn capture_old_timestamps(
        fs: &Arc<dyn FileSystem>,
        item: &FileItem,
        kinds: TimestampKinds,
    ) -> FileTimestamps {
        let read = fs
            .as_writable()
            .and_then(|w| w.read_timestamps(&item.path).ok());
        let mut old = FileTimestamps::default();
        if kinds.created {
            old.created = read.and_then(|r| r.created);
        }
        if kinds.modified {
            old.modified = read.and_then(|r| r.modified).or(item.last_modified);
        }
        if kinds.accessed {
            old.accessed = read.and_then(|r| r.accessed);
        }
        old
    }

    /// Makes the new timestamps by shifting the old ones (#1465). If **even one** of the kinds
    /// being changed has no basis, or the shifted result falls outside the representable range, it
    /// is `None` = this item is dropped from the targets.
    ///
    /// It is all-or-nothing because dropping per kind would silently leave a half-done result such
    /// as "only the created timestamp shifted and the modified one is as it was". The caller
    /// reports the count in a toast.
    fn shifted_timestamps(
        old: &FileTimestamps,
        kinds: TimestampKinds,
        shift: &TimestampShift,
    ) -> Option<FileTimestamps> {
        let mut new = FileTimestamps::default();
        for (wanted, base, slot) in [
            (kinds.created, old.created, &mut new.created),
            (kinds.modified, old.modified, &mut new.modified),
            (kinds.accessed, old.accessed, &mut new.accessed),
        ] {
            if !wanted {
                continue;
            }
            *slot = Some(shift.apply(base?)?);
        }
        Some(new)
    }

    fn toast_warn(state: &mut WindowState, message: String) {
        use crate::presentation::components::toast_notification::ToastOptions;
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(message));
        }
        LayoutController::restore_focus(state);
    }

    /// Reports a failure by the route that matches its severity (toast / modal). Even if
    /// `toast_manager` is unset it falls back to a dialog, so the notification is not lost.
    fn notify_error(window: HWND, error: &AppError) {
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::item_model::FileItemModel;
    use crate::domain::file_system::FileType;
    use crate::presentation::components::specs::{ListViewOperation, TreeViewOperation};
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, create_test_state_observing_dialogs, create_test_state_with_fs,
    };
    use crate::tests::mocks::MockFileSystem;
    use crate::tests::mocks::file_system_mock::CallLog;
    use crate::tests::mocks::service_mock::MockDialogService;
    use crate::tests::mocks::ui_mock::{MockListView, MockTreeView};
    // Notifications are now posted as an `AppMessage` too (#1957), so the entry point is run
    // through delivery and observed.
    use crate::tests::modal_pump::with_modal_pump;

    fn null_window() -> HWND {
        HWND(std::ptr::null_mut())
    }

    fn file_item(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// Makes a state in which "the active pane's FS" and "`services.file_system` (fixed to local in
    /// production)" are **different things**. The return value is `(state, local FS, dialog)`.
    ///
    /// `create_test_state_with_fs` puts the same mock in both, so as is, #1123 (always picking the
    /// local FS whichever pane) would slip past the tests. Only once the pane side and the local
    /// side are separated can it be judged by "which FS was called".
    fn state_with_distinct_local_fs(
        pane_fs: Arc<MockFileSystem>,
    ) -> (WindowState, Arc<MockFileSystem>, Arc<MockDialogService>) {
        let (mut state, dialogs) = create_test_state_observing_dialogs(pane_fs);
        let local_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        state.services.file_system = local_fs.clone();
        (state, local_fs, dialogs)
    }

    fn shown_properties(fs: &MockFileSystem) -> Vec<PathBuf> {
        fs.get_calls()
            .into_iter()
            .filter_map(|c| match c {
                CallLog::ShowProperties(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    /// Sets just one node in the tree and selects it (including the node→`VirtualPath`
    /// registration).
    fn select_single_tree_node(state: &mut WindowState, vpath: VirtualPath, item: FileItem) {
        let view = Box::new(MockTreeView::new(vec![item]));
        let node = view.root_nodes()[0];
        view.select_node(node);
        state.ui.tree_view_state.item_map.insert(node, vpath);
        state.ui.tree_view_state.view = Some(view);
    }

    /// Plugs in a list view carrying only the one given item and puts the cursor on its row.
    fn focus_single_item(state: &mut WindowState, item: FileItem) {
        let mock_lv = Box::new(MockListView::new());
        mock_lv.set_model(Box::new(FileItemModel::new(vec![item])));
        mock_lv.selected_index.lock().unwrap().replace(0);
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(mock_lv);
    }

    fn parent_dir_entry() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\parent"),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// #1113: When the cursor is on the parent directory (`..`), the properties are not opened.
    ///
    /// The `FileItem` of `..` has a path that is the parent folder itself, so letting it through
    /// would open **the properties of the current folder's parent**, not "the properties of
    /// `..`". It must be dropped at the entry point, like the other operations (inline rename,
    /// batch rename, `collect_targets` of attributes/timestamps, delete, duplicate #1103).
    #[test]
    fn properties_ignores_parent_dir_entry() {
        let fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(fs.clone());
        focus_single_item(&mut state, parent_dir_entry());

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::ShowProperties(_))),
            "the property sheet must not be opened for `..`: {:?}",
            fs.get_calls()
        );
    }

    /// The `..` guard must not catch ordinary items too (a regression stop against an
    /// over-guard).
    #[test]
    fn properties_opens_for_normal_item() {
        let fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let mut state = create_test_state_with_fs(fs.clone());
        let path = PathBuf::from("C:\\a.txt");
        focus_single_item(
            &mut state,
            FileItem::new(
                "a.txt".to_string(),
                path.clone(),
                FileType::File,
                0,
                None,
                0,
            ),
        );

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert!(
            fs.get_calls().contains(&CallLog::ShowProperties(path)),
            "the properties of an ordinary item must be opened: {:?}",
            fs.get_calls()
        );
    }

    /// #1123: `I` in the list opens the property sheet with **the active pane's FS**.
    ///
    /// It used to get `as_shell_actionable()` from `services.file_system` (fixed to
    /// `LocalFileSystem` in `main.rs`), so even for an item on a cloud, a URL / ID path was passed
    /// to the local `ShellExecuteW`.
    #[test]
    fn properties_uses_active_pane_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        let path = PathBuf::from("C:\\a.txt");
        focus_single_item(&mut state, file_item("a.txt", "C:\\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert_eq!(
            shown_properties(&pane_fs),
            vec![path],
            "the properties must be opened with the pane's FS"
        );
        assert!(
            shown_properties(&local_fs).is_empty(),
            "the local FS must not be picked: {:?}",
            local_fs.get_calls()
        );
    }

    /// #1123: For an FS without shell capability (cloud / connection / inside an archive),
    /// nothing is opened and there is no fallback to the local FS. Resolving the unresponsiveness
    /// is the toast's job (`toast_manager` needs a window, so it is unset in tests).
    #[test]
    fn properties_on_shell_incapable_fs_does_not_fall_back_to_local() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]));
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, file_item("a.txt", "gdrive-file-id"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert!(
            shown_properties(&pane_fs).is_empty() && shown_properties(&local_fs).is_empty(),
            "no FS may open the properties for an FS without shell capability: pane={:?} local={:?}",
            pane_fs.get_calls(),
            local_fs.get_calls()
        );
    }

    /// #3170: the property sheet is opened **after every entry point has returned**, i.e. with no
    /// borrow of `WindowState` alive.
    ///
    /// `ShellExecuteExW` dispatches the messages posted to the calling thread during the
    /// *Properties* verb (measured: over a thousand deliveries in a 7 ms call), so a posted
    /// `WM_CLOSE` would free the state that the entry point still held. The hook runs inside the
    /// shell call and notes whether the entry point had already returned; a synchronous call made
    /// under the borrow, as before #3170, runs it before that.
    #[test]
    fn the_property_sheet_is_opened_after_the_entry_point_returned() {
        use std::sync::atomic::{AtomicBool, Ordering};

        type Entry = fn(&mut WindowState, HWND);
        let entries: [(&str, Entry); 3] = [
            ("list", |s, w| {
                FilePropertiesController::handle_show_file_properties(s, 0, w)
            }),
            ("tree", |s, w| {
                FilePropertiesController::handle_show_tree_properties(s, w)
            }),
            ("ipc", |s, w| {
                FilePropertiesController::handle_show_arg_properties(s, Path::new("C:\\dir"), w)
            }),
        ];
        for (name, entry) in entries {
            let returned = Arc::new(AtomicBool::new(false));
            let seen_inside = Arc::new(std::sync::Mutex::new(None::<bool>));
            let hook = {
                let returned = returned.clone();
                let seen_inside = seen_inside.clone();
                move || *seen_inside.lock().unwrap() = Some(returned.load(Ordering::SeqCst))
            };
            let pane_fs = Arc::new(
                MockFileSystem::new(vec!["C:\\dir"])
                    .shell_actionable()
                    .on_shell_dialog(hook),
            );
            let (mut state, _local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
            focus_single_item(&mut state, file_item("dir", "C:\\dir"));
            select_single_tree_node(
                &mut state,
                VirtualPath::from_physical(PathBuf::from("C:\\dir")),
                file_item("dir", "C:\\dir"),
            );

            with_modal_pump(&mut state, |s, w| {
                entry(s, w);
                returned.store(true, Ordering::SeqCst);
            });

            assert_eq!(
                shown_properties(&pane_fs),
                vec![PathBuf::from("C:\\dir")],
                "{name}: the property sheet was not opened"
            );
            assert_eq!(
                *seen_inside.lock().unwrap(),
                Some(true),
                "{name}: the shell was called before the entry point returned (under its borrow \
                 of `WindowState`)"
            );
        }
    }

    /// #3170 (PR #3175 review P3): the FS and the path of a posted property sheet wait in the
    /// window state, not in the post, and **nothing stays queued** once the post is delivered or
    /// could not be made.
    ///
    /// A message still queued when the window is destroyed is discarded by the system, so a
    /// payload owned by the post would never be dropped; held in the state, it goes with the
    /// window. **Fails when**: the material rides on the post again (the queue stays empty while
    /// the post waits), the delivery does not take it out, or a failed post leaves it queued until
    /// the window closes.
    #[test]
    fn a_property_sheet_request_waits_in_the_state_and_leaves_it() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        let (mut state, _local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, file_item("a.txt", "C:\\a.txt"));

        // Delivered: waiting in the state until the delivery, gone after it.
        let queued_before_delivery = with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w);
            s.ui.queued_properties.len()
        });
        assert_eq!(
            queued_before_delivery, 1,
            "the posted request does not wait in the window state"
        );
        assert_eq!(shown_properties(&pane_fs), vec![PathBuf::from("C:\\a.txt")]);
        assert!(
            state.ui.queued_properties.is_empty(),
            "the delivered request stayed queued"
        );

        // The post failed: dropped at once. A handle that is not a window makes `PostMessageW`
        // fail the same way a full queue does (a null one would post to the thread's queue).
        let not_a_window = HWND(0x7fff_fff0 as *mut _);
        // SAFETY: `IsWindow` only checks the handle.
        assert!(
            !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(not_a_window)) }
                .as_bool()
        );
        FilePropertiesController::handle_show_file_properties(&mut state, 0, not_a_window);
        assert!(
            state.ui.queued_properties.is_empty(),
            "the request stayed queued after its post failed"
        );
        assert_eq!(
            shown_properties(&pane_fs).len(),
            1,
            "a request whose post failed was shown"
        );
    }

    /// #1123: If launching the property sheet fails, it is reported, not swallowed.
    ///
    /// With `toast_manager` unset, `ErrorPresenter` falls back to a dialog, so "whether a
    /// notification appeared" can be observed in the `MockDialogService` record.
    #[test]
    fn properties_failure_is_reported() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![]).shell_actionable());
        pane_fs.set_error(
            PathBuf::from("C:\\a.txt"),
            "ShellExecuteExW failed".to_string(),
        );
        let (mut state, _local_fs, dialogs) = state_with_distinct_local_fs(pane_fs);
        focus_single_item(&mut state, file_item("a.txt", "C:\\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_file_properties(s, 0, w)
        });

        assert!(
            !dialogs.error_calls.lock().unwrap().is_empty(),
            "a failure to launch the property sheet must be reported"
        );
    }

    /// #1123: `I` in the tree opens with **the FS resolved from the selected node's
    /// `VirtualPath`**.
    ///
    /// In the test state the router's local FS is the pane FS, so a node with a physical path is
    /// resolved to the pane FS. If `services.file_system` were picked, this assert would fail.
    #[test]
    fn tree_properties_uses_resolved_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]).shell_actionable());
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        select_single_tree_node(
            &mut state,
            VirtualPath::from_physical(PathBuf::from("C:\\dir")),
            file_item("dir", "C:\\dir"),
        );

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_tree_properties(s, w)
        });

        assert_eq!(
            shown_properties(&pane_fs),
            vec![PathBuf::from("C:\\dir")],
            "the properties must be opened with the tree node's FS"
        );
        assert!(
            shown_properties(&local_fs).is_empty(),
            "the local FS must not be picked: {:?}",
            local_fs.get_calls()
        );
    }

    /// Sets the selected node into a tree of just the one `path` (resolved with
    /// `VirtualPath::from_string`).
    fn select_tree_node_at(state: &mut WindowState, path: &str, name: &str) {
        select_single_tree_node(state, VirtualPath::from_string(path), file_item(name, path));
    }

    /// Only the toast wording used when a pseudo node is rejected differs per entry point, so the
    /// distinction between entry points is made expressible from tests too (#1620).
    fn timestamp_target(
        state: &mut WindowState,
        window: HWND,
    ) -> Option<(Arc<dyn FileSystem>, PathBuf)> {
        FilePropertiesController::tree_target(
            state,
            window,
            crate::fl!("toast-timestamp-unsupported"),
        )
    }

    /// #1527 / #1620: `T` / `A` in the tree target **the FS resolved from the node's
    /// `VirtualPath`**.
    ///
    /// Even if the pane's current FS is swapped for another instance, the resolution result of a
    /// local node stays the FS held by the router's local provider, so the two can be told apart
    /// by pointer (the same pattern as #1545). Picking the pane side would throw the path the tree
    /// points at to a different FS.
    #[test]
    fn tree_target_resolves_fs_from_the_node() {
        let mut state = create_test_state();
        let pane_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(pane_fs.clone());
        select_tree_node_at(&mut state, "C:\\dir\\sub", "sub");

        let (fs, path) =
            timestamp_target(&mut state, null_window()).expect("a local node must be a target");

        assert!(
            !Arc::ptr_eq(&fs, &pane_fs),
            "the tree's target FS comes from the node; the pane's current one must not be used (#1545)"
        );
        assert_eq!(
            path,
            PathBuf::from("C:\\dir\\sub"),
            "for local, the boundary form and the lossy form are the same (non-regression of the old route)"
        );
    }

    /// #1527 / #1545 / #1620: For a node whose FS cannot be resolved, no target is returned = the
    /// dialog is not opened.
    ///
    /// A connection file system or an archive fails to resolve (in a test without connection info
    /// or a real entity). If this route went on with only the path instead of returning `None`, a
    /// canonical URL or `archive.zip\internal-path` would be thrown at something equivalent to an
    /// FS that has not been resolved (#870 / #963).
    ///
    /// As for "passing the boundary-form path" itself, it is guaranteed by the structure that
    /// derives the target path with `fs_boundary_path()` from **the same `VirtualPath`** as the FS
    /// resolution (this function no longer has a route that takes the lossy form). An FS whose
    /// boundary form and lossy form differ cannot be resolved in-process, so that branch is
    /// confirmed by in-app verification.
    #[test]
    fn tree_target_is_none_when_fs_cannot_be_resolved() {
        for path in [
            "sftp://user@host:22/upload/sub",
            "webdav://user@host:8080/dav/docs",
            "archive:///C:/a.zip!/inner/leaf",
        ] {
            let mut state = create_test_state();
            select_tree_node_at(&mut state, path, "sub");

            assert!(
                timestamp_target(&mut state, null_window()).is_none(),
                "no target may be returned for {path}, whose FS cannot be resolved"
            );
        }
    }

    /// #1527: Section headings and cloud pseudo roots have no real entity, so they are not
    /// targets.
    ///
    /// If they were not rejected, a string such as `pinned://` would be resolved to the local FS,
    /// and merely selecting a heading would open the timestamp-change dialog.
    #[test]
    fn tree_target_rejects_pseudo_root_nodes() {
        for path in [
            "drives://",
            "cloud://",
            "pinned://",
            "onedrive-root://",
            "sharepoint-root://",
        ] {
            let mut state = create_test_state();
            select_tree_node_at(&mut state, path, "見出し");

            assert!(
                timestamp_target(&mut state, null_window()).is_none(),
                "the pseudo node {path} must not be a target"
            );
        }
    }

    /// #1527: With nothing selected in the tree (including when there is no tree at all) there is
    /// no target.
    #[test]
    fn tree_target_without_selection_is_none() {
        let mut state = create_test_state();

        assert!(
            timestamp_target(&mut state, null_window()).is_none(),
            "without a selected node no target is decided"
        );
    }

    /// #1527: For a node on an FS that does not support timestamp change, neither the dialog nor
    /// the job appears; it stops at the capability check (`MockFileSystem`'s
    /// `timestamp_change_support` defaults to `None`).
    ///
    /// This confirms that `T` in the tree goes through the same capability check as the list
    /// version = the conditions do not split per entry point.
    #[test]
    fn tree_timestamp_on_unsupported_fs_submits_no_job() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let mut state = create_test_state_with_fs(fs.clone());
        select_tree_node_at(&mut state, "C:\\dir", "dir");

        FilePropertiesController::handle_update_tree_timestamp(&mut state, null_window());

        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::UpdateTimestamps(_))),
            "timestamps must not be rewritten on an unsupported FS: {:?}",
            fs.get_calls()
        );
    }

    /// #1527: For an FS that supports "modified only" (equivalent to Google Drive), the operation
    /// is not started without the old modified timestamp.
    ///
    /// This FS has no `read_timestamps`, so `get_item` is the only source of the old value. If it
    /// went on without it, an `UpdateTimestamps` with no old timestamp would be pushed — since
    /// #1621 that is judged irreversible, so it does not become a silent no-op, but **the tree's
    /// target is a single item, so it would only produce "an operation that was applied but cannot
    /// be undone"**. Both a failure to obtain it and a missing value stop with `Err`.
    #[test]
    fn tree_old_modified_refuses_to_start_without_the_previous_value() {
        let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let path = Path::new("gdrive-file-id");

        // Obtainable: the old value is returned as is
        let ok: Arc<dyn FileSystem> = Arc::new(
            MockFileSystem::new(vec![])
                .timestamp_support(TimestampSupport::ModifiedOnly)
                .item_last_modified(stamp),
        );
        assert_eq!(
            FilePropertiesController::tree_old_modified(&ok, path).unwrap(),
            Some(stamp)
        );

        // Communication / authentication error: the error is returned, not swallowed
        let failing = MockFileSystem::new(vec![])
            .timestamp_support(TimestampSupport::ModifiedOnly)
            .item_last_modified(stamp);
        failing.set_should_fail(true);
        let failing: Arc<dyn FileSystem> = Arc::new(failing);
        assert!(
            FilePropertiesController::tree_old_modified(&failing, path).is_err(),
            "the operation must not start if get_item fails"
        );

        // No value (an FS that says it can change the modified timestamp but returns no current
        // value)
        let no_value: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly));
        assert!(
            FilePropertiesController::tree_old_modified(&no_value, path).is_err(),
            "it must not go on without the old modified timestamp"
        );
    }

    /// #1527: `get_item` is not called for a 3-kind FS (local) or an unsupported FS.
    ///
    /// For the former it is unnecessary because `read_timestamps` reads the real values, and the
    /// latter just stops at the capability query's toast. That `Ok(None)` is returned even for an
    /// FS with `should_fail` set is the evidence that "it was not queried" (had it been called,
    /// the result would be `Err`). For a cloud it would be needless communication, and for SMB
    /// blocking the UI thread.
    #[test]
    fn tree_old_modified_does_not_query_when_the_value_is_not_needed() {
        for support in [TimestampSupport::All, TimestampSupport::None] {
            let fs = MockFileSystem::new(vec![]).timestamp_support(support);
            fs.set_should_fail(true);
            let fs: Arc<dyn FileSystem> = Arc::new(fs);

            assert_eq!(
                FilePropertiesController::tree_old_modified(&fs, Path::new("C:\\dir")).unwrap(),
                None,
                "get_item is not called for {support:?}"
            );
        }
    }

    /// #1620: For a node on an FS that does not support attribute change, neither the dialog nor
    /// the job appears; it stops at the capability check (`MockFileSystem`'s
    /// `supports_attribute_change` defaults to `false`).
    ///
    /// This confirms that `A` in the tree goes through the same capability check as the list
    /// version = the conditions do not split per entry point.
    #[test]
    fn tree_attributes_on_unsupported_fs_submits_no_job() {
        let fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let mut state = create_test_state_with_fs(fs.clone());
        select_tree_node_at(&mut state, "C:\\dir", "dir");

        FilePropertiesController::handle_show_tree_attributes(&mut state, null_window());

        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::SetAttributes(_, _))),
            "attributes must not be rewritten on an unsupported FS: {:?}",
            fs.get_calls()
        );
    }

    /// #1620 / #1545: `A` in the tree queries **the FS derived from the node** (not the pane's
    /// current one).
    ///
    /// This is also the observation point that this entry point goes through
    /// [`FilePropertiesController::tree_target`] (the pseudo-node guard is measured in its shared
    /// part, `tree_target_rejects_pseudo_root_nodes`; in the test state a pseudo node is resolved
    /// to an FS with `as_writable() == None`, so the entry point cannot tell whether the guard is
    /// present).
    ///
    /// The node-derived FS does not support attributes, so if it is resolved correctly it stops at
    /// the merge point's toast and queries nothing. Picking the pane side would query the old
    /// attributes from an FS that declares attribute support yet always fails, leaving an error
    /// notification.
    #[test]
    fn tree_attributes_resolve_fs_from_the_node_not_the_pane() {
        let node_fs = Arc::new(MockFileSystem::new(vec!["C:\\dir"]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(node_fs);
        let pane_fs = MockFileSystem::new(vec![]).attribute_change();
        pane_fs.set_should_fail(true);
        let pane_fs: Arc<dyn FileSystem> = Arc::new(pane_fs);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(pane_fs);
        select_tree_node_at(&mut state, "C:\\dir", "dir");

        FilePropertiesController::handle_show_tree_attributes(&mut state, null_window());

        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "the tree's target FS comes from the node; the pane's current one must not be picked (#1545)"
        );
    }

    /// #1620: The root of a real drive (`C:\`) is not a target of attribute change.
    ///
    /// It gets through the pseudo-root guard (`C:\` is a real local path), so this entry point
    /// drops it itself. The observation point is "nothing is queried from the FS and no error
    /// notification appears" — an FS that supports attribute change and always fails when queried
    /// is set up. Without the guard, `get_item(r"C:\")` would run, and in production too
    /// `FindFirstFileW` cannot search a root and an error modal would appear (measurement pinned
    /// by `local_filesystem::tests::get_item_cannot_read_a_drive_root`).
    #[test]
    fn tree_attributes_on_a_drive_root_queries_nothing() {
        let fs = MockFileSystem::new(vec!["C:\\"]).attribute_change();
        fs.set_should_fail(true);
        let fs = Arc::new(fs);
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs.clone());
        select_tree_node_at(&mut state, "C:\\", "C:");

        FilePropertiesController::handle_show_tree_attributes(&mut state, null_window());

        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "a drive root is dropped before the FS is queried (an unsupported toast, not an error)"
        );
        assert!(
            !fs.get_calls()
                .iter()
                .any(|c| matches!(c, CallLog::SetAttributes(_, _))),
            "the attributes of a drive root must not be rewritten: {:?}",
            fs.get_calls()
        );
    }

    /// #1620: The tree's old attributes are the FS's measured values. When they cannot be
    /// obtained, the operation is not started.
    ///
    /// The tree has no `FileItem`, so `get_item` is the only source. If this were swallowed and 0
    /// pushed, `is_undoable` does not look at the old value on the attribute side (#1621), so `Z`
    /// would **write back a clear of all attributes**. That is active destruction, not a silent
    /// no-op like on the timestamp side, so a failure to obtain them is reported and the
    /// operation is aborted.
    #[test]
    fn tree_old_attributes_refuses_to_start_without_the_previous_value() {
        const READONLY_HIDDEN: u32 = 0x1 | 0x2;
        let path = Path::new("C:\\dir");

        // Obtainable: the measured value is returned as is (not filled with 0)
        let ok: Arc<dyn FileSystem> = Arc::new(
            MockFileSystem::new(vec!["C:\\dir"])
                .attribute_change()
                .item_attributes(READONLY_HIDDEN),
        );
        assert_eq!(
            FilePropertiesController::tree_old_attributes(&ok, path).unwrap(),
            Some(READONLY_HIDDEN)
        );

        // Retrieval error: the error is returned, not swallowed
        let failing = MockFileSystem::new(vec!["C:\\dir"])
            .attribute_change()
            .item_attributes(READONLY_HIDDEN);
        failing.set_should_fail(true);
        let failing: Arc<dyn FileSystem> = Arc::new(failing);
        assert!(
            FilePropertiesController::tree_old_attributes(&failing, path).is_err(),
            "the operation must not start if get_item fails"
        );
    }

    /// #1620: `get_item` is not called for an FS that does not support attribute change.
    ///
    /// It just stops at the capability query's toast, so the old attributes are not needed. That
    /// `Ok(None)` is returned even for an FS with `should_fail` set is the evidence that "it was
    /// not queried" (had it been called, `Err`). For a cloud it would be needless communication,
    /// and for SMB blocking the UI thread.
    #[test]
    fn tree_old_attributes_does_not_query_when_the_value_is_not_needed() {
        let fs = MockFileSystem::new(vec!["C:\\dir"]);
        fs.set_should_fail(true);
        let fs: Arc<dyn FileSystem> = Arc::new(fs);

        assert_eq!(
            FilePropertiesController::tree_old_attributes(&fs, Path::new("C:\\dir")).unwrap(),
            None,
            "get_item is not called for an FS without attribute support"
        );
    }

    /// #1621: A record containing an item whose old value could not be captured is not reversible.
    ///
    /// The list entry point has several targets, so unlike the tree (#1527) it does not "refuse to
    /// start" but **keeps the record and drops only the reversibility** (#541, "record everything
    /// in the unified history, Undo only what is reversible"). What is measured here is the value
    /// that `capture_old_timestamps` actually produces — for an FS that does not implement
    /// `read_timestamps` (a `MockFileSystem` equivalent to GD), `item.last_modified` is the only
    /// source, and without it the old value is empty. Treating this state as reversible would make
    /// the Undo a no-op that counts as success, `update_timestamps(None, None, None)`.
    #[test]
    fn list_record_is_not_undoable_when_the_old_value_cannot_be_captured() {
        let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let fs: Arc<dyn FileSystem> =
            Arc::new(MockFileSystem::new(vec![]).timestamp_support(TimestampSupport::ModifiedOnly));
        let spec = FileTimestamps {
            modified: Some(stamp + std::time::Duration::from_secs(60)),
            ..Default::default()
        };

        let mut without_old = file_item("a.txt", "gdrive://1");
        without_old.last_modified = None;
        let mut with_old = file_item("b.txt", "gdrive://2");
        with_old.last_modified = Some(stamp);

        let record = |item: &FileItem| {
            let old = FilePropertiesController::capture_old_timestamps(&fs, item, spec.kinds());
            OperationRecord::UpdateTimestamps {
                fs: fs.clone(),
                items: vec![TimestampChangeItem {
                    path: item.path.clone(),
                    name: item.name.clone(),
                    old,
                    new: spec,
                }],
            }
        };

        assert_eq!(
            FilePropertiesController::capture_old_timestamps(&fs, &without_old, spec.kinds())
                .modified,
            None,
            "there is no source of the old value (read_timestamps unsupported and last_modified empty)"
        );
        assert!(
            !record(&without_old).is_undoable(),
            "an operation on an item whose old value could not be captured must not count as undoable"
        );
        assert!(
            record(&with_old).is_undoable(),
            "if the old value could be captured from last_modified, it is reversible as before"
        );
    }

    /// #1123: IPC `ShowItemProperties` also opens with the FS resolved from the argument path.
    #[test]
    fn arg_properties_uses_resolved_fs() {
        let pane_fs = Arc::new(MockFileSystem::new(vec!["C:\\a.txt"]).shell_actionable());
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_show_arg_properties(s, Path::new("C:\\a.txt"), w)
        });

        assert_eq!(
            shown_properties(&pane_fs),
            vec![PathBuf::from("C:\\a.txt")],
            "the properties must be opened with the FS resolved from the argument path"
        );
        assert!(
            shown_properties(&local_fs).is_empty(),
            "the local FS must not be picked: {:?}",
            local_fs.get_calls()
        );
    }

    // ─── Relative shift (#1465) ──────────────────────────────────────────────

    /// Makes a `SystemTime` from a local time.
    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> std::time::SystemTime {
        use chrono::TimeZone;
        chrono::Local
            .with_ymd_and_hms(y, mo, d, h, mi, s)
            .single()
            .expect("cannot make the reference timestamp")
            .into()
    }

    /// Converts a `SystemTime` back to local year/month/day/hour/minute/second (for comparison).
    fn parts(t: std::time::SystemTime) -> (i32, u32, u32, u32, u32, u32) {
        use chrono::{Datelike, Timelike};
        let dt: chrono::DateTime<chrono::Local> = t.into();
        (
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
        )
    }

    /// An item that has a modified timestamp (for a `ModifiedOnly` FS, this is the only source of
    /// the old timestamp).
    fn item_modified_at(name: &str, path: &str, modified: std::time::SystemTime) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::File,
            0,
            Some(modified),
            0,
        )
    }

    /// A specification that changes only the modified timestamp.
    fn modified_only() -> crate::domain::file_system::TimestampKinds {
        TimestampKinds {
            modified: true,
            ..Default::default()
        }
    }

    /// Makes a state in which a relative shift can be submitted (with a job manager) and an FS.
    fn state_for_shift() -> (WindowState, Arc<MockFileSystem>) {
        let fs = Arc::new(
            MockFileSystem::new(vec!["C:\\dir\\a.txt", "C:\\dir\\b.txt"])
                .timestamp_support(TimestampSupport::ModifiedOnly),
        );
        let mut state = create_test_state_with_fs(fs.clone());
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        (state, fs)
    }

    /// Extracts the breakdown of the bulk change that was submitted (the old timestamps noted for
    /// the Undo, and the new ones).
    fn submitted_timestamp_items(
        state: &WindowState,
    ) -> Vec<(PathBuf, FileTimestamps, FileTimestamps)> {
        state
            .ui
            .undo
            .pending
            .values()
            .find_map(|ctx| match ctx {
                JobHistoryContext::ForwardBulkChange(OperationRecord::UpdateTimestamps {
                    items,
                    ..
                }) => Some(
                    items
                        .iter()
                        .map(|i| (i.path.clone(), i.old, i.new))
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// #1465: The new timestamps of a relative shift are obtained **per item, from that item's
    /// own old timestamp**.
    ///
    /// An absolute specification can hand the same value to every item, but doing the same with a
    /// relative shift (for example handing the focused row's timestamp to everyone) would make the
    /// timestamps of all selected files the same — what a clock-drift correction would break is
    /// exactly the shooting order that is supposed to be preserved.
    #[test]
    fn a_relative_shift_starts_from_each_item_own_timestamp() {
        let (mut state, fs) = state_for_shift();
        let items = vec![
            item_modified_at("a.txt", "C:\\dir\\a.txt", at(2026, 8, 30, 10, 0, 0)),
            item_modified_at("b.txt", "C:\\dir\\b.txt", at(2020, 2, 29, 23, 30, 0)),
        ];

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            items,
            TimestampChangeSpec::Relative {
                kinds: modified_only(),
                shift: TimestampShift::parse("-0:0:1 0:0:0").expect("parseable"),
            },
            null_window(),
        );

        let submitted = submitted_timestamp_items(&state);
        assert_eq!(submitted.len(), 2, "both items must be submitted");
        assert_eq!(
            submitted
                .iter()
                .map(|(path, _, new)| (
                    path.clone(),
                    parts(new.modified.expect("no new timestamp"))
                ))
                .collect::<Vec<_>>(),
            vec![
                (PathBuf::from("C:\\dir\\a.txt"), (2026, 8, 29, 10, 0, 0)),
                (PathBuf::from("C:\\dir\\b.txt"), (2020, 2, 28, 23, 30, 0)),
            ],
            "each item is not the value one day back from its own old timestamp"
        );
        assert_eq!(
            submitted[0].1.modified.map(parts),
            Some((2026, 8, 30, 10, 0, 0)),
            "the old timestamp stays noted (the Undo writes this back)"
        );
    }

    /// #1465: An item whose original timestamp cannot be obtained is dropped **as a whole item**,
    /// and the submission continues with the rest only.
    ///
    /// Dropping per kind would silently leave "a timestamp that was checked but did not move" (the
    /// same form as the silent no-op that #1621 disliked). On the other hand it does not "refuse
    /// to start if even one is missing" as the tree (#1527) does — the list entry point has
    /// several targets, so stopping everything, dragging in even the items whose old timestamp
    /// could be obtained, would go too far (the same apportionment as the reversibility check of
    /// #1621). The count is reported in a toast.
    #[test]
    fn an_item_without_a_readable_timestamp_is_left_out_of_the_shift() {
        let (mut state, fs) = state_for_shift();
        let items = vec![
            item_modified_at("a.txt", "C:\\dir\\a.txt", at(2026, 8, 30, 10, 0, 0)),
            // A `ModifiedOnly` FS has no `read_timestamps`, so an item without `last_modified` has
            // no source of the old timestamp at all.
            file_item("b.txt", "C:\\dir\\b.txt"),
        ];

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            items,
            TimestampChangeSpec::Relative {
                kinds: modified_only(),
                shift: TimestampShift::parse("-0:0:1 0:0:0").expect("parseable"),
            },
            null_window(),
        );

        let submitted = submitted_timestamp_items(&state);
        assert_eq!(
            submitted
                .iter()
                .map(|(p, _, _)| p.clone())
                .collect::<Vec<_>>(),
            vec![PathBuf::from("C:\\dir\\a.txt")],
            "an item whose old timestamp cannot be obtained must not be submitted"
        );
    }

    /// #1465: If not even one reference can be obtained, no job is submitted (and no history is
    /// left either).
    ///
    /// Even if an empty `entries` were thrown, `request_update_timestamps` would return `None`,
    /// but unless it is stopped before that, it would look as if "nothing happened yet an
    /// operation advanced by one".
    #[test]
    fn a_shift_with_no_readable_item_submits_nothing() {
        let (mut state, fs) = state_for_shift();

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            vec![file_item("a.txt", "C:\\dir\\a.txt")],
            TimestampChangeSpec::Relative {
                kinds: modified_only(),
                shift: TimestampShift::parse("-0:0:1 0:0:0").expect("parseable"),
            },
            null_window(),
        );

        assert_eq!(state.ui.processing_tasks_count, 0, "a job was submitted");
        assert!(
            submitted_timestamp_items(&state).is_empty(),
            "nothing may be put into the history"
        );
    }

    /// #1465: A relative shift of amount 0 is treated the same as an absolute specification with
    /// no kind checked.
    #[test]
    fn a_zero_shift_submits_nothing() {
        let (mut state, fs) = state_for_shift();

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            vec![item_modified_at(
                "a.txt",
                "C:\\dir\\a.txt",
                at(2026, 8, 30, 10, 0, 0),
            )],
            TimestampChangeSpec::Relative {
                kinds: modified_only(),
                shift: TimestampShift::parse("0:0:0 0:0:0").expect("parseable"),
            },
            null_window(),
        );

        assert_eq!(state.ui.processing_tasks_count, 0, "a job was submitted");
    }

    /// #1465: An absolute specification still hands **the same new timestamp to every item**, as
    /// before (non-regression).
    #[test]
    fn an_absolute_specification_still_gives_every_item_the_same_value() {
        let (mut state, fs) = state_for_shift();
        let target = at(2000, 1, 1, 0, 0, 0);
        let items = vec![
            item_modified_at("a.txt", "C:\\dir\\a.txt", at(2026, 8, 30, 10, 0, 0)),
            item_modified_at("b.txt", "C:\\dir\\b.txt", at(2020, 2, 29, 23, 30, 0)),
        ];

        FilePropertiesController::submit_timestamp_change(
            &mut state,
            fs.clone(),
            items,
            TimestampChangeSpec::Absolute(FileTimestamps {
                modified: Some(target),
                ..Default::default()
            }),
            null_window(),
        );

        let submitted = submitted_timestamp_items(&state);
        assert_eq!(submitted.len(), 2);
        for (path, _, new) in &submitted {
            assert_eq!(
                new.modified,
                Some(target),
                "a different value was handed to {}",
                path.display()
            );
        }
    }

    /// #1465: A shift is all-or-nothing. If even one of the kinds being changed has no basis, the
    /// whole item is dropped.
    ///
    /// Dropping per kind would silently leave a half-done result such as "only the created
    /// timestamp shifted and the modified one is as it was". A result outside the representable
    /// range is treated the same way, so that no timestamp is made that can be written but not
    /// fixed.
    #[test]
    fn a_shift_is_all_or_nothing_within_one_item() {
        let both = TimestampKinds {
            created: true,
            modified: true,
            ..Default::default()
        };
        let one_day = TimestampShift::parse("0:0:1 0:0:0").expect("parseable");
        let old_both = FileTimestamps {
            created: Some(at(2026, 8, 30, 9, 0, 0)),
            modified: Some(at(2026, 8, 30, 10, 0, 0)),
            ..Default::default()
        };

        let shifted = FilePropertiesController::shifted_timestamps(&old_both, both, &one_day)
            .expect("both have a basis, so it can be obtained");
        assert_eq!(
            (
                shifted.created.map(parts),
                shifted.modified.map(parts),
                shifted.accessed
            ),
            (
                Some((2026, 8, 31, 9, 0, 0)),
                Some((2026, 8, 31, 10, 0, 0)),
                None
            ),
            "only the checked kinds must be shifted"
        );

        let missing_created = FileTimestamps {
            created: None,
            ..old_both
        };
        assert!(
            FilePropertiesController::shifted_timestamps(&missing_created, both, &one_day)
                .is_none(),
            "only the modified timestamp must not be shifted when the created one has no basis"
        );

        let out_of_range = TimestampShift::parse("9999:0:0 0:0:0").expect("parseable");
        assert!(
            FilePropertiesController::shifted_timestamps(&old_both, both, &out_of_range).is_none(),
            "a result outside the representable range must not be submitted"
        );
    }

    // ===== Unblock (#1373) =====

    /// Sets up an FS that supports unblocking and makes a state in which the job submission can be
    /// observed. The return value is `(state, pane FS, dialog)`.
    fn state_for_unblock(
        paths: Vec<&str>,
    ) -> (WindowState, Arc<MockFileSystem>, Arc<MockDialogService>) {
        let fs = Arc::new(MockFileSystem::new(paths).zone_identifier_removal());
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs.clone());
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        (state, fs, dialogs)
    }

    fn dir_item(name: &str, path: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// For an unsupported FS (`supports_zone_identifier_removal() == false`), no job is started
    /// and no confirmation is shown either. It just returns with a toast (silent in a test where
    /// `toast_manager` is unset).
    #[test]
    fn unblock_on_unsupported_fs_submits_no_job_and_asks_nothing() {
        let fs = Arc::new(MockFileSystem::new(vec![r"C:\dir\a.txt"]));
        let (mut state, dialogs) = create_test_state_observing_dialogs(fs);
        state.services.job_manager = Some(crate::application::job_manager::JobManager::new(
            state.services.file_operation_notifier.clone(),
        ));
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert!(
            state.ui.pending_unblock.is_empty(),
            "no job may be started on an unsupported FS"
        );
        assert_eq!(state.ui.processing_tasks_count, 0);
        assert!(dialogs.confirm_calls.lock().unwrap().is_empty());
    }

    /// A selection of only files is submitted **without confirmation** (Explorer's "Unblock" does
    /// not confirm either). The submission bookkeeping (the note in `pending_unblock`, the
    /// processing count) must be complete.
    #[test]
    fn unblock_with_only_files_submits_without_confirm() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![r"C:\dir\a.txt"]);
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert!(
            dialogs.confirm_calls.lock().unwrap().is_empty(),
            "no confirmation may be shown for a selection of only files"
        );
        assert_eq!(
            state.ui.pending_unblock.len(),
            1,
            "the count counter was not noted"
        );
        assert_eq!(state.ui.processing_tasks_count, 1);
        assert!(
            state.ui.undo.pending.is_empty(),
            "it is irreversible, so no Undo context may be registered"
        );
    }

    /// A selection that includes a folder goes through a confirmation, and on "No" nothing is
    /// submitted.
    #[test]
    fn unblock_with_a_folder_asks_first_and_cancel_submits_nothing() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![r"C:\dir\sub"]);
        focus_single_item(&mut state, dir_item("sub", r"C:\dir\sub"));
        dialogs.push_confirm_result(false);

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert_eq!(
            dialogs.confirm_calls.lock().unwrap().len(),
            1,
            "a selection that includes a folder must show the confirmation once"
        );
        assert!(state.ui.pending_unblock.is_empty());
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    /// For a selection that includes a folder, on "Yes" it is submitted after the confirmation.
    #[test]
    fn unblock_with_a_folder_submits_after_confirmation() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![r"C:\dir\sub"]);
        focus_single_item(&mut state, dir_item("sub", r"C:\dir\sub"));
        dialogs.push_confirm_result(true);

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert_eq!(dialogs.confirm_calls.lock().unwrap().len(), 1);
        assert_eq!(state.ui.pending_unblock.len(), 1);
        assert_eq!(state.ui.processing_tasks_count, 1);
    }

    /// When the cursor is on `..` it is not a target (the entry guard of `collect_targets`, the
    /// same kind as #1113). Letting it through would recurse over everything under **the current
    /// folder's parent**.
    #[test]
    fn unblock_ignores_parent_dir_entry() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![]);
        focus_single_item(&mut state, parent_dir_entry());

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 0, w)
        });

        assert!(dialogs.confirm_calls.lock().unwrap().is_empty());
        assert!(state.ui.pending_unblock.is_empty());
        assert_eq!(state.ui.processing_tasks_count, 0);
    }

    // ---- collect_targets (#2181) ----

    /// An out-of-range `pane_index` is `None` (when it was looked up by index, it panicked with
    /// index out of bounds).
    #[test]
    fn collect_targets_is_none_for_an_out_of_range_pane() {
        let fs = Arc::new(MockFileSystem::new(vec![r"C:\dir\a.txt"]));
        let mut state = create_test_state_with_fs(fs);
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));
        assert_eq!(state.ui.pane_manager.panes.len(), 1);

        assert!(FilePropertiesController::collect_targets(&state, 1).is_none());
    }

    /// The `Some` side is as before — that pane's current FS and the selected items (the
    /// focus-row fallback).
    ///
    /// The pane's FS and `services.file_system` are made different things
    /// (`state_with_distinct_local_fs`). With the same `Arc`, even a regression that returns the
    /// fixed local FS (the form of #1123) would pass.
    #[test]
    fn collect_targets_keeps_the_pane_fs_and_targets() {
        let pane_fs = Arc::new(MockFileSystem::new(vec![r"C:\dir\a.txt"]));
        let (mut state, local_fs, _dialogs) = state_with_distinct_local_fs(pane_fs.clone());
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));

        let (got_fs, items) =
            FilePropertiesController::collect_targets(&state, 0).expect("an in-range pane is Some");

        assert!(
            std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&pane_fs)),
            "it must return the pane's current FS"
        );
        assert!(
            !std::ptr::addr_eq(Arc::as_ptr(&got_fs), Arc::as_ptr(&local_fs)),
            "it must not return services.file_system (fixed to local)"
        );
        assert_eq!(
            items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["a.txt"]
        );
    }

    /// The caller folds `None` into "no target" — neither a confirmation nor a job is started.
    /// When it was looked up by index, the whole entry point panicked.
    #[test]
    fn unblock_with_an_out_of_range_pane_does_nothing() {
        let (mut state, _fs, dialogs) = state_for_unblock(vec![r"C:\dir\a.txt"]);
        focus_single_item(&mut state, file_item("a.txt", r"C:\dir\a.txt"));

        with_modal_pump(&mut state, |s, w| {
            FilePropertiesController::handle_unblock(s, 1, w)
        });

        assert!(dialogs.confirm_calls.lock().unwrap().is_empty());
        assert!(state.ui.pending_unblock.is_empty());
        assert_eq!(state.ui.processing_tasks_count, 0);
    }
}
