//! The foundation that consolidates every WM_APP custom message into a single typed enum and a
//! single dispatch (#685).
//!
//! Notifications between the UI thread and background threads used to be sent as individual
//! `WM_APP + offset` messages scattered across offset constants, alias `pub const`s and local
//! variables inside the receiving functions. This module wraps them in the variants of
//! [`AppMessage`] and carries them all through the single [`WM_APP_DISPATCH`].
//!
//! Transport convention: the `LPARAM` of `WM_APP_DISPATCH` is always the raw pointer of
//! `Box::into_raw(Box<AppMessage>)`, and `WPARAM` is unused (`0`). Sending is done with
//! [`post_app_message`] (`PostMessageW`, asynchronous) or [`send_app_message`] (`SendMessageW`,
//! synchronous), and the receiving side `app_messages::handle` takes the ownership back with
//! [`from_lparam`] exactly once. Because everything carried is the single type
//! `Box<AppMessage>`, the self-reclaim on a failed send needs just one monomorphic function, and
//! the danger of type-erasing casts disappears.

use crate::application::job_manager::{
    DuplicateNameResolvedPayload, FolderSizeUpdate, InfoLinksPayload, InfoMetadataPayload, JobId,
    ListDirCompletion, ListDirPartial, MetadataScanCompletion, PreviewReadyPayload,
    RoleResolvedPayload, ShortcutResolvedPayload, SortDoneCompletion, TreeExpansionCompletion,
};
use crate::domain::auth::ServiceType;
use crate::domain::error::AppError;
use crate::presentation::itemviews::virtual_data_object::VirtualMoveDeletePayload;
use crate::presentation::keyboard::handlers::KeyboardStateProvider;
use crate::presentation::windows::file_operation_notifier::{CompletePayload, ProgressPayload};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SendMessageW, WM_APP};

/// The only custom message ID after consolidation. The old offsets 1 to 44 are all abolished and
/// folded into this one. `WM_APP + 0` does not collide with the old definitions (their offsets
/// were 1 or more) nor with the `WM_APP + 99` dedicated to `AuthWaitDialog`.
pub const WM_APP_DISPATCH: u32 = WM_APP;

/// Every application message the UI thread handles. One variant = one notification kind, and the
/// payload is wrapped in the variant. Adding a message needs only a new variant in this enum, and
/// the `match` exhaustiveness check of `app_messages::handle` turns a missed handler into a
/// compile error.
pub enum AppMessage {
    // --- Jobs / notifications (background worker -> UI, PostMessageW, payload wrapped) ---
    // The payload is boxed to close the size gap with the other variants (in #2531
    // `TransferUndoInfo` came to hold the landings under it and exceeded the threshold of
    // `clippy::large_enum_variant`).
    FileOpComplete(Box<CompletePayload>),
    FileOpProgress(ProgressPayload),
    FileOpCancel {
        job_id: JobId,
    },
    ListDirComplete(ListDirCompletion),
    ListDirPartial(ListDirPartial),
    RoleResolved(RoleResolvedPayload),
    SortDone(SortDoneCompletion),
    /// The full metadata scan (#1385) has finished. It arrives exactly once, on completion. One
    /// whose JobId does not match `Tab.metadata_scan` (after a navigation, a tab close or a model
    /// swap) is dropped.
    MetadataScanned(MetadataScanCompletion),
    /// The preview of the selected file has been generated (#795). It is adopted only when the
    /// generation of `target` matches the current selection.
    PreviewReady(PreviewReadyPayload),
    /// The metadata of the selected item for the Details tab has been read (#1507). It is adopted
    /// only when the generation of `target` matches the current one.
    InfoMetadataReady(InfoMetadataPayload),
    /// The link information of the selected item for the Details tab (#3373). It arrives up to
    /// twice per job, and is adopted only when the generation of `target` matches the current one.
    InfoLinksReady(InfoLinksPayload),
    /// The target of a link file (`.lnk` / `.url`) has been resolved (#1054 / #1055 / #1062). A
    /// folder or a cloud location is navigated to within the pane, and a broken link is
    /// reported. A file target is handled by kind: for a `.lnk` the link itself is handed to the
    /// shell to keep its arguments and working directory (on a remote FS it cannot be handed to
    /// the shell, so the resolved local path is run, #1062). For a `.url`, a file on a cloud is
    /// opened through an Office URI (#1063) and an ordinary Web URL is handed to the browser.
    /// If the user has navigated away during the resolution, the result is dropped.
    ShortcutResolved(ShortcutResolvedPayload),
    /// The unique name for a duplicate has been resolved (#1087). Once received, the input dialog
    /// of the duplicate is opened. If the user has navigated away during the resolution, the
    /// result is dropped (a dialog unrelated to where the user is now is not opened).
    DuplicateNameResolved(DuplicateNameResolvedPayload),
    /// Progress, completion and abort of the folder size calculation (#39). The scan can take tens
    /// of seconds, so progress arrives through the same variant as completion (told apart by
    /// `phase`). One that does not match the in-flight `JobId` is the leftover of an old request
    /// and is dropped.
    FolderSizeUpdate(FolderSizeUpdate),
    /// A row where the mtime obtained by a direct stat disagrees with the record, found by the
    /// staleness check (#2327) of the folder size cache (#1415). A stat can block for tens of
    /// seconds on SMB, so it is taken in the background and returned to the UI here. The cache is
    /// invalidated even if the tab it was submitted from has navigated away (only the display is
    /// narrowed by matching).
    FolderSizeCacheChecked(
        crate::presentation::windows::window_state::folder_size_controller::FolderSizeCheckResult,
    ),
    /// The keys (`location_match_key`) of the locations that the staleness check (#2327) of
    /// another window invalidated. This window removes the display and the comparison key of the
    /// rows that show the same record with `≈` (the cache is shared within the process).
    FolderSizeCacheDiscarded(Vec<String>),
    TreeExpandComplete(TreeExpansionCompletion),
    VirtualMoveDelete(VirtualMoveDeletePayload),

    /// The collection of virtual entries (external D&D / clipboard copy) failed (#1521).
    ///
    /// The collection runs on a background thread, so that is the only place where the failure
    /// can be seen. In the synchronous implementation the caller looked at the `Err` on the spot
    /// and showed a warning toast, so this message returns the failure to show the same warning.
    /// It is not sent on a cancel (such as a drag that ended without a drop).
    VirtualEntriesFailed,

    /// The collection of virtual entries (external D&D / clipboard copy) left out items because
    /// their name cannot be one segment of a dropped path (#3211 / #3235). Posted once per
    /// collection; `count` is how many, `example` the first one by its location within the drag.
    VirtualEntriesOmitted {
        count: usize,
        example: String,
    },

    /// The scan for the item-state overlay (#479) has finished. `dir_key` is the scanned folder
    /// ([`dir_key`](crate::presentation::itemviews::overlay_badges::dir_key)), and if the user
    /// has navigated away during the scan the result is dropped (nobody looks at the state of a
    /// folder that no tab is showing now).
    ///
    /// The content is carried in a `Box`. The state table of one folder can be larger than the
    /// other variants (it would drag up the size of the whole enum).
    OverlayStatesScanned {
        dir_key: String,
        states: Box<crate::application::overlay_provider::OverlayStates>,
    },

    /// The query for the free disk space of the status bar has finished (#1192).
    /// `GetDiskFreeSpaceExW` measured 5.8 seconds on a cold mapped network drive, so it runs on a
    /// background thread and the result is received here. `query` is the path that was queried,
    /// and the result is adopted only when it matches the current path at receipt (dropped if the
    /// user has navigated away during the query). If nothing could be obtained, `value` is
    /// `None`.
    DiskSpaceProbed {
        query: std::path::PathBuf,
        value: Option<(u64, u64)>,
    },

    /// The collection of the content of the Home screen (#681) has finished. Drive enumeration,
    /// resolving the display names of pins, resolving the `.lnk` files of Recent, resolving icons
    /// and getting capacities can all block, so they are gathered on a background thread and the
    /// result is received here. If that pane is not showing Home at receipt, it is dropped (content
    /// unrelated to where the pane went is not swapped in behind its back).
    ///
    /// The content is carried in a `Box`. It holds the strings of dozens of cards and becomes
    /// larger than the other variants of [`AppMessage`] (it would drag up the size of the whole
    /// enum).
    HomeContentLoaded {
        pane_index: usize,
        content: Box<crate::presentation::components::home_view::HomeContent>,
    },

    /// The existence check of the displayed folder (#552) has finished (#1198 / #1310). It runs on
    /// a background thread and the result is received here. `path` is the location that was
    /// checked, and the result is adopted only when that pane is still showing the same location
    /// at receipt (dropped if the user has navigated away during the check).
    ///
    /// There are two ways to trigger it, depending on whether the FS is watched. For local it is a
    /// timer with a 1-second period; for an FS without a watch (cloud, connection FS, archive)
    /// it is once, right after the enumeration ends (#1310). The judgment and the ancestor search
    /// both go through the same route and return by this message.
    ///
    /// `fallback` is `Some` only when "it is certainly gone and an ancestor that can be climbed
    /// to was found", and only then does it fall back to the ancestor. Alive, undecidable
    /// (such as a network outage) and even every ancestor lost are all `None` = do nothing.
    FolderExistenceProbed {
        pane_index: usize,
        path: crate::domain::virtual_path::VirtualPath,
        fallback: Option<crate::domain::virtual_path::VirtualPath>,
    },

    /// The destination of a drive cycle (`Ctrl+←` / `Ctrl+→`, #3046) has been decided on a worker
    /// thread: asking a removable / optical drive whether media is present is a synchronous device
    /// query that a hung driver can hold for seconds, so it does not run on the UI thread.
    /// `target` is the drive root to enter. It is adopted only when `seq` is still the pending
    /// request and the pane, the tab and the location it was made from are still the active ones
    /// (dropped if the user pressed again, switched pane or tab, or moved during the query; the
    /// request itself is kept on the UI side, `UiState::drive_cycle_pending`).
    DriveCycleResolved {
        seq: u64,
        target: String,
    },

    // --- Local folder watching (infra -> UI, PostMessageW) ---
    FsChanged {
        pane_index: usize,
    },
    TreeFsChanged,

    /// Re-applies the current policy to all watches (#1495). When the drives under removal are
    /// excluded or restored, it is handed to the windows other than the requesting one. The
    /// receiving side is `DirWatcherController::reapply_watch_policy`. If `resync` is true, the
    /// changes made while the watch was stopped are also taken in again (when the exclusion is
    /// restored because the removal failed).
    ReapplyWatchPolicy {
        resync: bool,
    },

    /// Requests the safe removal of **the drive that was clicked** from the drive bar or the tree
    /// (#1495). `drive` is a root in the `E:\` form. The receiving side is
    /// `EjectController::start`. `WM_COMMAND` can carry only an id and would target the current
    /// drive of the active pane, so this one, which carries the target, is used.
    EjectDriveRequested {
        drive: std::path::PathBuf,
    },

    /// Mounts a folder to a drive letter (equivalent to `subst`, #1414). The only entry point of
    /// mounting (the receiving side is `DriveMountController::mount`). Both the choice in the
    /// command popup and the right-click in the list merge into this, because `WM_COMMAND`
    /// cannot carry the target folder.
    MountFolderRequested {
        folder: std::path::PathBuf,
        letter: char,
    },

    /// Unmounts `letter:` (#1414). The only entry point of unmounting (the receiving side is
    /// `DriveMountController::unmount`). The drive bar and the tree carry the letter of the
    /// target that was clicked.
    UnmountDriveRequested {
        letter: char,
    },

    /// Disconnects the network drive (an OS network connection) `letter:` (#1378). The only entry
    /// point of disconnecting (the receiving side is `NetworkDriveController::disconnect`). The
    /// command, the confirmation of a forced disconnect (`force = true`) and the right-click on
    /// the drive bar or the tree all merge into this.
    DisconnectNetworkDriveRequested {
        letter: char,
        /// Disconnects even if there are open files (true only after the confirmation).
        force: bool,
        /// The connection target the user confirmed (`Some` only after the confirmation of a
        /// forced disconnect). If the current target differs from it, nothing is disconnected —
        /// if the same letter is reassigned to another share while the confirmation is shown, a
        /// share the user did not consent to would be disconnected by force.
        expected: Option<String>,
    },

    /// The result of the disconnection of a network drive (#1378). It is returned from the
    /// background thread (`nf-net-disconnect`) to the requesting window (a surviving window if it
    /// has been closed). `remote` is the share name noted before the disconnection.
    NetworkDriveDisconnectFinished {
        letter: char,
        remote: String,
        force: bool,
        result: Result<(), crate::infrastructure::network_drive::DisconnectError>,
    },

    /// Resyncs the tree, the drive bar and Home to the increase or decrease of drives (#1414). It
    /// is handed from the window that set up or removed a `subst` to the other windows. The
    /// receiving side is `main_window::lifecycle::refresh_drive_views` (the same function as for
    /// `WM_DEVICECHANGE`).
    DrivesChanged,

    /// The `subst` of `letter:` was removed (#1414). It is handed from the window that removed it
    /// to the other windows. In addition to the same resync as
    /// [`DrivesChanged`](Self::DrivesChanged), the receiving side re-seats the tabs that had that
    /// drive open at the same location on the side of the real folder `target`
    /// (`FsInvalidation::UnmountedDrive`).
    DriveUnmounted {
        letter: char,
        target: std::path::PathBuf,
    },

    /// Another window disconnected / deleted / re-registered a connection or signed out of a cloud
    /// service (#3058). The holders are shared by all windows, so the receiving side sweeps or
    /// rebinds its own tabs the same way (`FsInvalidationController::apply`). A sign-in and a
    /// session lost to a failed token refresh come the same way and only refresh the cloud status
    /// icons; a sign-out refreshes them too (#3141).
    HeldFsChanged {
        change: crate::presentation::windows::window_state::HeldFsChange,
    },

    /// Opens the popup that chooses a free letter for the mount (#1414). `folder` is the folder to
    /// mount.
    ///
    /// It is posted for the **same reason** as [`ShowPopupMenu`](Self::ShowPopupMenu) (the
    /// command route holds `&mut WindowState`). `PopupMenuKind` is `Copy` and cannot carry a
    /// folder, so this is a separate variant (the same as `ShowOpenWithMenu`).
    ShowMountLetterMenu {
        folder: std::path::PathBuf,
    },

    /// The result of the removal request of a drive (#1495). It is returned from the background
    /// thread (`nf-eject`) to the requesting window (a surviving window if it has been closed).
    /// `drive` is a root in the `E:\` form.
    DriveEjectFinished {
        drive: std::path::PathBuf,
        /// The name the toast calls the drive, read by the eject thread just before the request (#3061) — by the
        /// time this arrives the drive may already have vanished.
        label: String,
        /// The letters that were marked as being removed at the start (all letters of the same
        /// device). They are cleared on failure.
        letters: Vec<char>,
        result: Result<(), crate::infrastructure::device_eject::EjectError>,
    },

    /// The per-item stat of a watch event (#548) that is applied to the list as a differential
    /// update has finished (#1206). `get_item` measured 12 to 20 seconds of blocking on a network
    /// drive, so the stats are taken together on a background thread and only the judgment logic
    /// runs on the UI thread.
    ///
    /// If the pane navigated or the tab switched during the stat, the result is dropped as a whole
    /// (a difference unrelated to where the user is now is not applied). The claim ticket that the
    /// payload carries is itself the mark "a stat of this pane is in progress", and **the
    /// receiving side drops it after it finishes applying the difference**. If the worker side
    /// drops it, the stat of the next batch starts in the gap between the drop and the post, and
    /// if that one completes first the order of the events is swapped.
    FsEventsStatted(crate::presentation::windows::window_state::fs_event_stat::ListStatResult),

    /// The background re-matching of the following (#2250) of a search result list (`search://`)
    /// has finished. Instead of `get_item`,
    /// [`LiveSearchFileSystem::rematch`](crate::domain::live_search::LiveSearchFileSystem::rematch)
    /// runs on a background thread, and only the judgment logic (whether to apply it, whether a
    /// full re-enumeration is needed) runs on the UI thread (the same form as
    /// [`FsEventsStatted`](Self::FsEventsStatted)).
    SearchEventsRematched(
        crate::presentation::windows::window_state::fs_event_stat::SearchRematchResult,
    ),

    /// The per-item stat of a watch event (#549) that is applied to the tree as a differential
    /// update has finished (#1206). The tree version of [`AppMessage::FsEventsStatted`];
    /// `batches` is the sequence of events per parent directory.
    ///
    /// The applying side looks up again each time whether the parent node exists and whether it
    /// is expanded / loaded, so if the tree moved during the stat the corresponding batch
    /// naturally becomes a no-op (the explicit matching of the list is not needed).
    TreeFsEventsStatted(crate::presentation::windows::window_state::fs_event_stat::TreeStatResult),

    // --- Authentication (background -> UI, PostMessageW). The service kind `ServiceType` is
    //     wrapped in the payload, and the four lines of sign-in success / failure and token
    //     refresh success / failure are each handled by one variant (#687). It used to be
    //     copied out into separate variants per service (22 in total). ---
    LoginSuccess(ServiceType),
    LoginError(ServiceType, AppError),
    TokenRefreshed(ServiceType),
    TokenRefreshFailed(ServiceType, AppError),
    /// An **on-demand** token refresh inside a file system failed and dropped the session (#3151).
    /// Kept apart from [`TokenRefreshFailed`](Self::TokenRefreshFailed) because it can arrive
    /// stale — a new sign-in may land between the drop and its handling — and is then dropped
    /// instead of tearing down a live session.
    OnDemandSessionLost(ServiceType),

    // --- Synchronous messages (SendMessageW) ---
    KeyEvent {
        vkey: u16,
    },
    CloseTab {
        pane_index: usize,
        tab_index: usize,
    },
    TabSelected {
        pane_index: usize,
        tab_index: usize,
    },
    /// An operation chosen in the right-click menu of a tab (#1734) that **takes the tab that was
    /// clicked as its target**.
    ///
    /// It is not routed through `WM_COMMAND` because that can carry only an id — the receiving
    /// side would have to decide the target by itself, and every existing entry point of
    /// [`tab_ops`] takes the "active tab" as its reference. The tab that was clicked is not
    /// necessarily the active one, so the neighbor of a tab the user did not point at would be
    /// closed (a hole of the same kind as the one closed for user commands in #1440). The
    /// reference is carried here.
    ///
    /// "New Tab" and "Close Tab" in the menu merge into [`NewTab`](Self::NewTab) /
    /// [`CloseTab`](Self::CloseTab), which already carry the same target.
    ///
    /// [`tab_ops`]: crate::presentation::keyboard::tab_ops
    TabMenuCommand {
        pane_index: usize,
        tab_index: usize,
        action: TabMenuAction,
    },
    /// The new tab (+) button at the right end of the tab bar was pressed (#679). The location to
    /// open is the current path of the pane of the bar that was pressed, and it merges into the
    /// same route as `Ctrl+Insert` ([`tab_ops::open_new_tab`]).
    ///
    /// [`tab_ops::open_new_tab`]: crate::presentation::keyboard::tab_ops::open_new_tab
    NewTab {
        pane_index: usize,
    },
    /// "Reopen Closed Tab" was chosen in the right-click menu of the tab bar (#1343). As with
    /// [`NewTab`](Self::NewTab), it **carries only the pane, regardless of the tab that was
    /// clicked** — when the band of the inactive side (including its margin) is clicked, the
    /// action must not go back to the active pane. The receiving side hands it to
    /// [`tab_ops::reopen_closed_tab`] (the command `reopen-closed-tab` merges into the same
    /// function through the active-pane version
    /// [`tab_ops::reopen_closed_tab_in_active_pane`]).
    ///
    /// [`tab_ops::reopen_closed_tab`]: crate::presentation::keyboard::tab_ops::reopen_closed_tab
    /// [`tab_ops::reopen_closed_tab_in_active_pane`]:
    ///     crate::presentation::keyboard::tab_ops::reopen_closed_tab_in_active_pane
    ReopenClosedTab {
        pane_index: usize,
    },
    /// A file drag lingered over a tab (#1498). It switches to that tab so that the item can be
    /// dropped, still being dragged, into the folder switched to.
    ///
    /// **The active pane is not moved.** A drag of a selection-derived source (#597 / manual
    /// internal D&D) reads the selection of the active pane as the source at the drop, so
    /// switching here would transfer the selection of another pane (the same reason as the
    /// spring-loaded navigation of the list, #902). The receiving side freezes the drag source
    /// before the switch.
    TabDragHoverSwitch {
        pane_index: usize,
        tab_index: usize,
    },
    /// A tab was reordered by dragging (#901). The bar only reports the drop destination, and the
    /// side that receives it swaps the real order (`Pane::tabs`) and the order in the bar at once.
    ///
    /// `to_index` is the insertion position in **the sequence after `from_index` is removed**.
    TabReordered {
        pane_index: usize,
        from_index: usize,
        to_index: usize,
    },
    /// A tab of the tab bar was released over **the band of the opposite pane** (#1417).
    ///
    /// `target` is the drop destination that the other band answered from its own hit test: a
    /// duplicate for the + button, a move to that slot for a slot. [`tab_ops::transfer_tab`] does
    /// the actual work.
    ///
    /// [`tab_ops::transfer_tab`]: crate::presentation::keyboard::tab_ops::transfer_tab
    TabDroppedOnPane {
        from_pane: usize,
        tab_index: usize,
        to_pane: usize,
        target: crate::presentation::components::tab_control::TabDropTarget,
    },
    /// A tab of the tab bar is being carried outside the band (over the list) (#1497). `screen_pt`
    /// is in screen coordinates.
    ///
    /// If it is over the drop destination for splitting into two panes (in a single pane, the
    /// right quarter of the list), the parent shows a mark (`split_drop_overlay`) over the range
    /// of the new pane and returns `LRESULT(1)`; otherwise it removes the mark and returns
    /// `LRESULT(0)`. The judgment is in one place, [`tab_ops::split_drop_preview`].
    ///
    /// [`tab_ops::split_drop_preview`]: crate::presentation::keyboard::tab_ops::split_drop_preview
    TabSplitHover {
        screen_pt: windows::Win32::Foundation::POINT,
    },
    /// A tab of the tab bar was released at the right end of the list (the drop destination for
    /// splitting into two panes) (#1497).
    ///
    /// The parent judges the drop destination again by `screen_pt`, and if it hits, creates the
    /// second pane with [`tab_ops::split_tab_to_new_pane`] and carries the tab there.
    ///
    /// [`tab_ops::split_tab_to_new_pane`]:
    ///     crate::presentation::keyboard::tab_ops::split_tab_to_new_pane
    TabDroppedToSplit {
        from_pane: usize,
        tab_index: usize,
        screen_pt: windows::Win32::Foundation::POINT,
    },
    /// The "…" of the command bar was pressed (#677). `(x, y)` are the screen coordinates where
    /// the menu is shown. Building the menu needs i18n and whether commands are available, so it
    /// is assembled on the parent side rather than in the bar.
    ShowCommandOverflow {
        x: i32,
        y: i32,
    },
    /// Opens a popup requested from a command (`WM_COMMAND`) (#1725).
    ///
    /// Because it **cannot be opened directly from the command dispatch route**, it is posted once
    /// to cut the borrow. `command_chain!` / `dispatch_commands!` pass `&mut WindowState` to each
    /// handler, so running the modal loop of a popup inside a handler would overlap the
    /// `&mut WindowState` that the re-entered `wnd_proc` builds from the same `GWLP_USERDATA`.
    /// If it is posted, the popup opens after the processing of the command has finished, and at
    /// that point no borrow is alive.
    ShowPopupMenu(PopupMenuKind),
    /// Opens a modal dialog requested while `WindowState` is borrowed (#1940).
    ///
    /// It is posted for the **same reason** as [`ShowPopupMenu`](Self::ShowPopupMenu). The
    /// `run_modal_loop` of a dialog also dispatches the messages it does not consume itself, just
    /// like a popup, so if it is opened while still holding the `&mut WindowState` that
    /// `dispatch_commands!` or a controller holds, it overlaps the `&mut WindowState` that the
    /// re-entered `wnd_proc` builds from `GWLP_USERDATA`. **Copying the content into a value
    /// leaves the outer mutable reference alive**, so a copy does not close the hole.
    ShowModalDialog(ModalDialogKind),
    /// A notification that came to be shown while `WindowState` is borrowed (#1957).
    ///
    /// It is posted for the **same reason** as [`ShowModalDialog`](Self::ShowModalDialog).
    /// `MessageBoxW` is not a `run_modal_loop` of our own, but inside the OS it **dispatches the
    /// already posted `AppMessage` to the `wnd_proc` of the same thread**, so the way borrows
    /// overlap does not change.
    ///
    /// **Only the side that does not use the return value** comes here (a confirmation is carried
    /// by each variant of [`ModalDialogKind`], because its answer drives what follows). The caller
    /// does not have to wait for an answer, so it does not need the rework of control flow of
    /// #1942 — instead **the notification appears one message later**. Only the exit right after
    /// the notification (a `return`) or at the end of a function was moved, so it does not cross
    /// any processing whose order matters.
    NotifyUser(UserNotification),
    /// The row matched assigns several "open with" applications to the same name, so the user is
    /// asked which one to open with (#1919). It arrives from both `X` / Enter / double-click and
    /// `V`.
    ///
    /// **The candidates are fixed at the moment of activation and loaded here.** If the receiving
    /// side looked up the settings again, a setting that changed while the popup was open would
    /// launch something other than what was chosen. That is why this is a variant separate from
    /// [`ShowPopupMenu`](Self::ShowPopupMenu) — that one carries only the kind, and the opening
    /// side rebuilds the content on the spot.
    ShowOpenWithMenu(crate::presentation::windows::window_state::open_with_menu::OpenWithRequest),
    /// Opens the popup that chooses a named preset of pattern marks (#1487).
    ///
    /// For the same reason as [`ShowOpenWithMenu`](Self::ShowOpenWithMenu), the candidates are
    /// carried by value (if the receiving side looked up the settings again, a setting that
    /// changed while the popup was open would run the marking with a pattern other than the one
    /// chosen). The post is interposed because the originator (`FileOpsHandler`) is called while
    /// still holding `&mut WindowState` (#1725).
    ShowMarkPresetMenu(
        crate::presentation::windows::window_state::mark_preset_menu::MarkPresetRequest,
    ),
    /// A segment of the breadcrumb was clicked (#676). `segment_index` is passed to
    /// `BreadcrumbBarOperation::segment_target` to look up the navigation destination.
    BreadcrumbSegmentClicked {
        segment_index: usize,
    },
    /// The blank part of the breadcrumb was clicked (#676). It switches to edit mode (COMBOBOX).
    BreadcrumbEditRequested,
    /// The enumeration request and its cancellation for the subfolder completion, from the input
    /// field of the move / destination dialog (#2317).
    ///
    /// The dialog is modal (stage 2 of the opening side, where zero borrows are held) and does
    /// not hold the state of the main window. The main window resolves the FS and submits the
    /// enumeration with the same function as the completion of the address bar (#1377), and the
    /// result is forwarded to the dialog by [`WM_NF_PATH_COMPLETION_LISTING`]. It arrives by a
    /// synchronous send ([`send_app_message`]).
    DialogPathCompletion(DialogPathCompletionRequest),
    /// A request to enumerate the child folders of the submenu `key` of the cascade destination
    /// menu (#1359).
    ///
    /// What posts it is the inbox of the popup (`cascade_dest_menu::CascadeInbox`), and the modal
    /// loop of the popup hands it to the main window. The main window resolves the FS, submits
    /// the enumeration and puts the completion into the inbox.
    CascadeDestListing {
        key: usize,
    },
    /// A chevron of the breadcrumb (or the "…") was pressed (#825). The child folders of that
    /// level are shown in a flyout.
    ///
    /// If `segment_index` is `Some(i)`, it is the chevron right after segment `i` (it shows the
    /// children under `i`; at the end, the children of the current folder, and one before the
    /// end, the siblings of the current folder); `None` is the "…" of the ancestors folded for
    /// lack of width. `(x, y)` are the screen coordinates where the menu is shown.
    ///
    /// Getting the child list involves I/O to the FS, so the parent side submits it as an
    /// asynchronous job (the bar only reports where it was pressed). Building the menu needs
    /// i18n, icons and FS resolution, for the same reason as `ShowCommandOverflow`.
    BreadcrumbFlyoutRequested {
        segment_index: Option<usize>,
        x: i32,
        y: i32,
    },
    /// A segment of the breadcrumb was **right-clicked** (#1714). A context menu (New Tab / Other
    /// Pane) targeting the folder that segment points to is shown.
    ///
    /// `segment_index` is passed to `BreadcrumbBarOperation::segment_target` to look up the target
    /// (the same lookup as `BreadcrumbSegmentClicked`). `(x, y)` are the screen coordinates of the
    /// click position, and the menu opens from there.
    ///
    /// It is **posted**, as with `BreadcrumbFlyoutRequested`. `TrackPopupMenu` is a modal loop that
    /// does not return until it is closed, so a synchronous send would open it inside the
    /// `wnd_proc` of the bar.
    BreadcrumbContextMenuRequested {
        segment_index: usize,
        x: i32,
        y: i32,
    },

    /// A button of the folder bar (#1431) was pressed. It opens the bookmark `index` (in a new
    /// tab if `new_tab`). `generation` is the generation of the bookmarks when the index was
    /// counted, and a mismatch is dropped (`FolderBarController::resolve`). It is **posted** so
    /// that it runs outside the `wnd_proc` of the bar.
    FolderBarActivated {
        index: usize,
        generation: u64,
        new_tab: bool,
    },
    /// A button of the folder bar was right-clicked (#1431). `(x, y)` are screen coordinates. It
    /// is posted (for the same reason as `BreadcrumbContextMenuRequested`).
    FolderBarContextMenuRequested {
        index: usize,
        generation: u64,
        x: i32,
        y: i32,
    },
    /// The "»" of the folder bar was pressed (#1431). It opens the list of the bookmarks that did
    /// not fit from `(x, y)` (screen coordinates). It is posted.
    FolderBarOverflowRequested {
        generation: u64,
        x: i32,
        y: i32,
    },
    /// The list of bookmarks changed (#1431). The side that changed it broadcasts to all windows,
    /// and each window checks the folder bar against the generation and rebuilds it
    /// (`FolderBarController::sync`).
    RegisteredFoldersChanged,

    /// The cloud bookmarks were changed through *Manage Cloud Connections* (#2947). Broadcast to
    /// all windows, and each window resets the cloud roots of its tree
    /// (`TreeController::refresh_cloud_roots`) so that the next expansion lists the new bookmarks.
    /// Kept apart from [`Self::RegisteredFoldersChanged`], which every bookmark change sends and
    /// which must not collapse the cloud roots.
    CloudBookmarksChanged,

    /// A new release was found (#803). The background thread that ran the update check at startup
    /// posts it with `post_app_message`. The UI side shows a toast that opens the release page on
    /// click.
    UpdateAvailable(crate::domain::update_check::ReleaseInfo),

    /// The temporary copy of a remote edit (#1458) was saved. The watcher thread takes the hash
    /// of the content and posts it (the hash of a large file is not taken on the UI thread).
    RemoteEditSaved {
        id: crate::presentation::windows::window_state::remote_edit_controller::RemoteEditId,
        hash: crate::application::remote_edit::ContentHash,
    },
    /// The editor process of a remote edit (#1458) has ended. `hash` is the content of the
    /// temporary copy at the moment of exit (`None` if it could not be read) — a save right
    /// before the exit can arrive earlier than the notification of a save that is waiting to be
    /// coalesced, so the exit side also carries the content.
    RemoteEditProcessExited {
        id: crate::presentation::windows::window_state::remote_edit_controller::RemoteEditId,
        hash: Option<crate::application::remote_edit::ContentHash>,
    },

    /// The scan for tag assignments whose real entity cannot be found has finished (#1319). The
    /// content is the **keys that may be dropped**.
    ///
    /// The scan (`FileSystem::exists`) is sent to a background thread because one item can block
    /// for tens of seconds on an unreachable NAS (#881 / #1192). Running it on the UI thread would
    /// freeze the window just because cleanup was chosen. The count is shown and confirmed only
    /// after receipt.
    TagSweepFinished(Vec<String>),

    /// The settings file could not be read and the **whole** settings fell back to the default
    /// (#1290). `main` loads it from the result of the read at startup (the `ToastManager` that
    /// shows toasts is already initialized at window creation, so it may be queued before the
    /// message loop starts, as with `ApplyTheme`).
    ///
    /// `backup_dir` is the folder where the set-aside `config.toml.invalid` was placed. It is used
    /// as the place to open on click. If it could not be set aside, it is `None` (the click only
    /// closes the toast).
    ConfigLoadFailed {
        failure: crate::domain::config::ConfigLoadFailure,
        backup_dir: Option<String>,
    },

    /// The items that could not be applied in the startup application of resident operation
    /// (`resident::apply`, #1441). `main` queues it before the message loop starts (in the same
    /// style as `ConfigLoadFailed`). A failure at a settings change is turned into a toast by
    /// `on_settings_changed` with the same function, so this variant is only for startup.
    ResidentApplyFailed(Vec<crate::presentation::windows::resident::ApplyFailure>),

    /// The main window came back on screen (#2200 / #2206). The signal for the `ToastManager` to
    /// show the notifications it held back while it was not on screen.
    ///
    /// It is **posted** from two places of the main window: `WM_SHOWWINDOW(wParam != 0)` (return
    /// from hidden) and `WM_SIZE(SIZE_RESTORED | SIZE_MAXIMIZED)` (return from minimized;
    /// `WS_VISIBLE` does not change, so `WM_SHOWWINDOW` does not come). Only one arm receives it.
    /// `WM_SHOWWINDOW` posts because it arrives synchronously inside `ShowWindow`, and the
    /// callers of `resident::bring_to_front` that call that `ShowWindow` (the 4 arms of IPC) hold
    /// `&mut WindowState`, so borrowing again from `state_ptr` there would overlap the borrows
    /// (the family of #1940). The `WM_SIZE` arm has already made `&mut *state_ptr` (#1896), so
    /// that one posts to line up the receiving point.
    ToastsFlushRequested,

    /// A request to store the main window in the tray (#2192). The global hotkey was pressed while
    /// the main window was in front (`resident::on_hotkey` -> `hide_all`).
    ///
    /// It is **posted** because the wnd_proc of the host window (`resident::host`) does not hold
    /// the `WindowState` of the main window, and `WM_HOTKEY` can arrive during the modal loop of a
    /// popup menu — sending it synchronously to the main window would overlap the
    /// `&mut WindowState` held by the arm running that loop (the family of #1940; the same reason
    /// as `resident::quit_all` posting `WM_CLOSE`).
    ///
    /// The receiving side **looks up again** `CloseDisposition::current()` before calling
    /// `hide_to_tray`, and does nothing unless it is `Hide`. If the window were hidden when the
    /// icon disappeared between the post and the delivery (for example, it could not be put out
    /// again on `TaskbarCreated`), it would create a window with no way to bring it back. A post of
    /// `WM_CLOSE` is not used as a substitute because falling to `Destroy` in the same gap would
    /// **destroy every window and end the process**.
    HideToTrayRequested,

    /// Opens the job list (#2019).
    ///
    /// The list is **modeless** (the module comment of `job_list_dialog`), so merely opening it
    /// would not overlap borrows, but **it is posted to line up the route of opening in this one
    /// place**. The arms of `dispatch_commands!` still hold `&mut WindowState`, so opening
    /// directly from there would bring the "side effect of creating a window" inside the borrow,
    /// and adding something later would bring it back to the family of #1940.
    ShowJobList,
    /// Rebuilds the rows of the job list and pushes them in (#2019).
    ///
    /// What posts it is **the list window itself** (`WM_TIMER`), closed within the UI thread.
    /// The `Queued -> Running` transition happens on a worker thread and is not notified to the
    /// UI, so the list fetches it by itself at a fixed interval only while it is open. It is posted
    /// to the list's owner, and the rows go back only to that window's list (#2938).
    RefreshJobList,

    // --- One-off ---
    SyncTree,
    ApplyTheme,
    /// Publishes the Jump List of the taskbar once right after startup (#799).
    ///
    /// The history and the pin list of the last exit are already restored by `WindowState::new`,
    /// so it can be published without waiting for the first navigation. To have it processed
    /// after the message loop starts rather than during window creation (`WM_CREATE`), it is
    /// queued as with `ApplyTheme`.
    PublishJumpList,
    /// The creation of the IPreviewHandler of the preview has settled (shown, failed or not
    /// responding, #1363).
    ///
    /// The creation proceeds on a worker thread, and `set_content` returns with "Loading" without
    /// waiting, so nothing is displayed yet at the time of `handle_preview_ready`. The interval of
    /// the slideshow is counted again from this point when the actual content is displayed. What
    /// posts it is the preview host (which does not hold a `WindowState`).
    PreviewHandlerSettled,
    /// An operation in the Details pane (the tab band of the side pane, the Details tab) (#1507).
    /// What posts it is the preview host (which does not hold a `WindowState`), and the main
    /// window does the actual processing with the `PreviewController`.
    InfoPaneAction(InfoPaneAction),
    /// A notice from the floating preview window (#1443). What posts it is a separate window
    /// (which does not hold a `WindowState`), and the main window does the actual processing with
    /// the `PreviewController`.
    PreviewWindow(PreviewWindowEvent),
    SettingsChanged,
    /// Runs the user command named in the `[keybindings]` family, from a mouse gesture or a
    /// double-click (#1344 / #1409).
    ///
    /// It carries **the alias resolved at the time of the post**, not the id (slot) of the
    /// naming band. A gesture defers the execution by a post, so if it were carried by id, then
    /// when the OK of the settings in another window rebuilds the table before it is received,
    /// the same slot would point to another alias and **a different external process would be
    /// launched** (PR#2370 review P2).
    RunUserCommandAlias {
        alias: String,
    },
    /// Reviews the sequence of built-in commands (#1536). If the current step has settled, it
    /// advances to the next, and otherwise does nothing.
    ///
    /// The next step is **posted instead of being called on the spot** because the points where
    /// it becomes known that things have settled (the completion handling of a job, the exit of
    /// the delivery of a modal) are all in the middle of other processing. If the next command ran
    /// there, the next step would run before the rest of the completion handling (such as
    /// submitting a re-enumeration). The judgment and the execution are held by
    /// [`CommandSequenceController`].
    ///
    /// [`CommandSequenceController`]: crate::presentation::windows::window_state::CommandSequenceController
    AdvanceCommandSequence,
    /// The jobs of all windows have settled, so the reservation of the completion action (#1460)
    /// is reviewed.
    ///
    /// The points where it becomes known that things have settled (the completion handling, the
    /// end of a sequence) are all in the middle of other processing, so the judgment is not made
    /// there but posted. It is checked once more at the delivery destination, and if there is a
    /// reservation and all windows have settled, the countdown window is opened. The judgment is
    /// held by [`finish_action`].
    ///
    /// [`finish_action`]: crate::presentation::windows::finish_action
    CheckFinishAction,
    /// Calling attention (#2669). It flashes the taskbar according to the settings and restores
    /// the window from minimized. The posting sources are the transition where the window settled
    /// (UI thread) and a job waiting for input (worker thread). The judgment and the application
    /// are held by [`attention`].
    ///
    /// [`attention`]: crate::presentation::windows::attention
    RequestAttention(crate::presentation::windows::attention::AttentionReason),
    /// Notifies about the completion action (#1460) (a failure of execution, the cancellation of
    /// a reservation). The body is shown in a toast.
    FinishActionNotice {
        message: String,
    },
    /// The whole settings were imported from outside (#1504).
    ///
    /// Unlike [`SettingsChanged`](Self::SettingsChanged), **the settings file has been replaced
    /// wholesale by something else**. `LayoutController::save_config` reads again the history,
    /// bookmarks, pins and tags that it writes back with the values in memory, and then goes
    /// through the same application processing as `SettingsChanged` (without reading again, the
    /// next save would revert the imported content).
    SettingsImported,
    /// The color coding and custom name of tabs (#1437) were changed in another window.
    ///
    /// The decorations (`TabDecorationManager`) share the single one in `SharedServices` across
    /// all windows, so windows other than the one that changed can also have tabs open at the
    /// same location. The window that received it rebuilds only the tabs that match `keys`
    /// (canonical URLs) (`tab_ops::apply_decorations_here`). If `text_changed` is false, only
    /// the color.
    TabDecorationsChanged {
        keys: Vec<String>,
        text_changed: bool,
    },
    AuthDialogClosed,

    /// The loading of the migemo dictionary has finished (#864). The loading thread posts it with
    /// `post_app_message`.
    ///
    /// If a search is in progress, the query is evaluated again with migemo on the spot and the
    /// cursor jumps. The loading can take several hundred ms (more for a dictionary on a network),
    /// and a user who finished typing in the meantime is waiting doing nothing — without picking
    /// it up here, no result appears until the next key press.
    MigemoDictionaryLoaded,

    /// A request from an external application / the command line / a second launch (#487). Besides
    /// the IPC receiving thread (background) posting it with `post_app_message`, the startup
    /// arguments of the first instance itself are also processed through this route.
    IpcCommand(crate::infrastructure::single_instance::IpcCommand),

    /// Builds a new top-level window (#798). The "New Window" command and the `--new-window` of
    /// IPC post it. **It is received by a post because of borrowing** — `CreateWindowExW` moves
    /// the focus inside the `WM_CREATE` of the new window, and `WM_KILLFOCUS` -> `WM_NOTIFY`
    /// arrives synchronously at the child controls of the original window. Building it directly
    /// from a command handler that holds `&mut WindowState` would overlap the `&mut WindowState`
    /// made by that delivery (the same family as `popup_host`). The receiving side takes out the
    /// `Arc` of the shared services by value, closes the borrow, and then builds.
    OpenWindow(crate::presentation::windows::window_state::WindowOpen),
}

impl AppMessage {
    /// Whether the delivery destination runs a modal loop (a dialog, a popup menu, `MessageBoxW`)
    /// (#1536).
    ///
    /// A sequence of built-in commands does not advance to the next step **until** the ones that
    /// a step posted **are closed** ([`CommandSequenceController`]). The delivery destination has
    /// no means to report that they closed, so it is measured by matching the numbers of posts and
    /// deliveries.
    ///
    /// **It is an exhaustive `match`.** When a variant is added, it does not compile unless
    /// "whether it opens one" is decided here — with `_ => false`, a variant that opens a new
    /// dialog would silently fall to the "does not open" side, and the sequence would advance to
    /// the next step (such as a deletion) without waiting for the answer of the dialog.
    ///
    /// [`CommandSequenceController`]: crate::presentation::windows::window_state::CommandSequenceController
    pub fn opens_modal_loop(&self) -> bool {
        match self {
            AppMessage::ShowMountLetterMenu { .. }
            | AppMessage::ShowCommandOverflow { .. }
            | AppMessage::ShowPopupMenu { .. }
            | AppMessage::ShowModalDialog { .. }
            | AppMessage::NotifyUser { .. }
            | AppMessage::ShowOpenWithMenu { .. }
            | AppMessage::ShowMarkPresetMenu { .. }
            | AppMessage::BreadcrumbFlyoutRequested { .. }
            | AppMessage::BreadcrumbContextMenuRequested { .. }
            | AppMessage::FolderBarContextMenuRequested { .. }
            | AppMessage::FolderBarOverflowRequested { .. } => true,
            AppMessage::FileOpComplete { .. }
            | AppMessage::FileOpProgress { .. }
            | AppMessage::FileOpCancel { .. }
            | AppMessage::ListDirComplete { .. }
            | AppMessage::ListDirPartial { .. }
            | AppMessage::RoleResolved { .. }
            | AppMessage::SortDone { .. }
            | AppMessage::MetadataScanned { .. }
            | AppMessage::PreviewReady { .. }
            | AppMessage::InfoMetadataReady { .. }
            | AppMessage::InfoLinksReady { .. }
            | AppMessage::ShortcutResolved { .. }
            | AppMessage::DuplicateNameResolved { .. }
            | AppMessage::FolderSizeUpdate { .. }
            | AppMessage::FolderSizeCacheChecked { .. }
            | AppMessage::FolderSizeCacheDiscarded { .. }
            | AppMessage::TreeExpandComplete { .. }
            | AppMessage::VirtualMoveDelete { .. }
            | AppMessage::VirtualEntriesFailed
            | AppMessage::VirtualEntriesOmitted { .. }
            | AppMessage::OverlayStatesScanned { .. }
            | AppMessage::DiskSpaceProbed { .. }
            | AppMessage::HomeContentLoaded { .. }
            | AppMessage::FolderExistenceProbed { .. }
            | AppMessage::DriveCycleResolved { .. }
            | AppMessage::FsChanged { .. }
            | AppMessage::TreeFsChanged
            | AppMessage::ReapplyWatchPolicy { .. }
            | AppMessage::EjectDriveRequested { .. }
            | AppMessage::MountFolderRequested { .. }
            | AppMessage::UnmountDriveRequested { .. }
            | AppMessage::DisconnectNetworkDriveRequested { .. }
            | AppMessage::NetworkDriveDisconnectFinished { .. }
            | AppMessage::DrivesChanged
            | AppMessage::DriveUnmounted { .. }
            | AppMessage::HeldFsChanged { .. }
            | AppMessage::DriveEjectFinished { .. }
            | AppMessage::FsEventsStatted { .. }
            | AppMessage::SearchEventsRematched { .. }
            | AppMessage::TreeFsEventsStatted { .. }
            | AppMessage::LoginSuccess { .. }
            | AppMessage::LoginError { .. }
            | AppMessage::TokenRefreshed { .. }
            | AppMessage::TokenRefreshFailed { .. }
            | AppMessage::OnDemandSessionLost { .. }
            | AppMessage::KeyEvent { .. }
            | AppMessage::CloseTab { .. }
            | AppMessage::TabSelected { .. }
            | AppMessage::TabMenuCommand { .. }
            | AppMessage::NewTab { .. }
            | AppMessage::ReopenClosedTab { .. }
            | AppMessage::TabDragHoverSwitch { .. }
            | AppMessage::TabReordered { .. }
            | AppMessage::TabDroppedOnPane { .. }
            // The mark during a tab drag and the drop (#1497). Neither a menu nor a dialog opens.
            | AppMessage::TabSplitHover { .. }
            | AppMessage::TabDroppedToSplit { .. }
            | AppMessage::BreadcrumbSegmentClicked { .. }
            | AppMessage::BreadcrumbEditRequested
            // The navigation of the folder bar (#1431) and the rebuilding of its list. No menu
            // opens.
            | AppMessage::FolderBarActivated { .. }
            | AppMessage::RegisteredFoldersChanged
            // Only collapses tree nodes (#2947).
            | AppMessage::CloudBookmarksChanged
            | AppMessage::DialogPathCompletion { .. }
            | AppMessage::CascadeDestListing { .. }
            | AppMessage::UpdateAvailable { .. }
            | AppMessage::RemoteEditSaved { .. }
            | AppMessage::RemoteEditProcessExited { .. }
            | AppMessage::TagSweepFinished { .. }
            | AppMessage::ConfigLoadFailed { .. }
            | AppMessage::ResidentApplyFailed { .. }
            | AppMessage::ToastsFlushRequested
            | AppMessage::HideToTrayRequested
            // The job list is a modeless window (other operations are possible while it is open).
            | AppMessage::ShowJobList
            | AppMessage::RefreshJobList
            | AppMessage::SyncTree
            | AppMessage::ApplyTheme
            | AppMessage::PublishJumpList
            | AppMessage::PreviewHandlerSettled
            | AppMessage::InfoPaneAction { .. }
            | AppMessage::PreviewWindow(_)
            | AppMessage::SettingsChanged
            | AppMessage::RunUserCommandAlias { .. }
            | AppMessage::AdvanceCommandSequence
            // The countdown is a modeless window (#1460).
            | AppMessage::CheckFinishAction
            // Only flashing and restoring from minimized; no window opens (#2669).
            | AppMessage::RequestAttention(_)
            | AppMessage::FinishActionNotice { .. }
            | AppMessage::SettingsImported
            | AppMessage::TabDecorationsChanged { .. }
            | AppMessage::AuthDialogClosed
            | AppMessage::MigemoDictionaryLoaded
            | AppMessage::IpcCommand { .. }
            | AppMessage::OpenWindow { .. } => false,
        }
    }
}

/// The request that [`ModalDialogKind::CloudLoginConfirm`] carries (#1957).
///
/// The copies of "unauthenticated -> confirm -> set a mark and `run_login`" that were scattered
/// over the four routes of tree expansion, the address bar, history and commands are gathered into
/// one form. **Only the mark differs**, so it is carried by [`PendingAfterLogin`], and how to
/// trigger the confirmation and the authentication is placed in one location at the delivery
/// destination.
pub struct CloudLoginRequest {
    /// The key to look up the `AuthService`. The `Arc` looked up before the post is not carried —
    /// `AppMessage`s are delivered during a modal too, so it can be swapped before it closes.
    pub auth_service: ServiceType,
    /// The kind passed to [`AuthenticationOrchestrator::run_login`] (= the destination of the
    /// result notification).
    ///
    /// It is held **separately** from [`auth_service`](Self::auth_service). OneDrive Business
    /// looks up the `AuthService` with the key `OneDriveBusiness`, but runs the authentication
    /// itself as SharePoint (this pairs with the premise on the `app_messages.rs` side that
    /// `AppMessage::LoginSuccess(OneDriveBusiness)` never comes).
    ///
    /// [`AuthenticationOrchestrator::run_login`]: crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator::run_login
    pub login_service: ServiceType,
    /// The name shown in the body of the confirmation dialog. The single source of display
    /// (`service_display_label`), or a proper name that the route holds (such as "OneDrive
    /// Personal").
    pub label: String,
    /// The log name of the authentication dialog. `AuthenticationOrchestrator::run_login`
    /// requires `'static`.
    ///
    /// It cannot be derived from [`service`](Self::service) — **the route decides it**: OneDrive
    /// Business authenticates as `ServiceType::SharePoint` while the log name becomes
    /// "SharePoint/OneDrive Business".
    pub log_name: &'static str,
    /// The mark to set when consent is given.
    pub pending: PendingAfterLogin,
}

/// The mark to set when the sign-in is consented to (#1957).
///
/// All of them are reservations for "continue once the authentication goes through", and the place
/// they are set is `tree_view_state`. The authentication runs on another thread, so the
/// continuation runs after `AppMessage::LoginSuccess` is received.
pub enum PendingAfterLogin {
    /// Sets nothing (the route that leaves the dummy child of the tree as it is and loads on the
    /// next expansion).
    None,
    /// Expands the SharePoint root again after the authentication.
    SharepointRootExpand,
    /// Navigates to the corresponding OneDrive root after the authentication.
    OneDrive(crate::presentation::windows::window_state::tree_view_state::OneDrivePending),
    /// Navigates to the specified path after the authentication (the route that opened an
    /// ID-based cloud directly).
    CloudNav(crate::domain::virtual_path::VirtualPath),
}

/// The notification that [`AppMessage::NotifyUser`] carries (#1957).
///
/// **The wording is resolved on the posting side.** `AppError` contains an `io::Error`, so it is
/// neither `Clone` nor `Send`, but neither `ErrorPresenter::localize` nor `AppError::severity`
/// needs a `WindowState`, so it can be lowered to this form before the borrow is closed. Not
/// looking it up again on the receiving side is the same practice as
/// [`ModalDialogKind::DuplicateName`] and others — the content at the moment it was decided to be
/// shown is carried as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserNotification {
    pub title: String,
    pub message: String,
    /// The severity used for the same route selection as `ErrorPresenter::notify_parts`.
    ///
    /// `None` is **always modal** (the site that called `DialogHelper::show_error_message`
    /// directly). A notification without an `AppError` has no basis for judging whether a toast
    /// would do, so only the post is interposed without changing how it is shown.
    pub severity: Option<crate::domain::error::ErrorSeverity>,
}

/// The operation that [`AppMessage::InfoPaneAction`] carries (#1507).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfoPaneAction {
    /// A tab of the tab band was clicked.
    SelectTab(crate::domain::config::SidePaneTab),
    /// The chip body of a tag in the Details tab was clicked (navigates to the aggregate
    /// `tag://{id}` of that tag).
    OpenTag(crate::domain::tag::TagId),
    /// The "×" of a chip was clicked (removes the manual assignment from the target of the Details
    /// tab).
    RemoveTag(crate::domain::tag::TagId),
    /// The "+" was clicked. The screen coordinates used for the upper left of the popup (the
    /// lower left of the "+").
    AddTag { screen_x: i32, screen_y: i32 },
}

/// The notice that [`AppMessage::PreviewWindow`] carries (#1443).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewWindowEvent {
    /// `×` was pressed. It is **"close", not a toggle**, so it does not reopen even if two arrive.
    Close,
    /// The separate window moved to a monitor with a different DPI. The font and margins of the
    /// host are rebuilt with the DPI of the separate window.
    DpiChanged,
    /// The main window was shown (startup, return from the tray). What posts it is the
    /// `WM_SHOWWINDOW` of the main window. While the main window is not visible, the separate
    /// window waits without opening, so it is opened / shown again here.
    OwnerShown,
}

/// The operation that [`AppMessage::TabMenuCommand`] carries (#1734). The reference tab is carried
/// separately by the same message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabMenuAction {
    /// Opens the same location as that tab in a new tab ([`tab_ops::duplicate_tab`]).
    ///
    /// [`tab_ops::duplicate_tab`]: crate::presentation::keyboard::tab_ops::duplicate_tab
    Duplicate,
    /// Closes tabs together by range, taking that tab as the reference
    /// ([`tab_ops::close_tabs_in_range`]).
    ///
    /// [`tab_ops::close_tabs_in_range`]: crate::presentation::keyboard::tab_ops::close_tabs_in_range
    Close(crate::presentation::keyboard::tab_ops::CloseRange),
    /// Toggles the lock of that tab ([`tab_ops::toggle_tab_lock`], #1395).
    ///
    /// [`tab_ops::toggle_tab_lock`]: crate::presentation::keyboard::tab_ops::toggle_tab_lock
    ToggleLock,
    /// Moves / duplicates that tab to the other pane ([`tab_ops::transfer_tab`], #1417).
    ///
    /// [`tab_ops::transfer_tab`]: crate::presentation::keyboard::tab_ops::transfer_tab
    Transfer(crate::presentation::keyboard::tab_ops::TransferMode),
    /// Changes the custom name of that tab (#1437). The dialog is not opened directly here;
    /// the path at the time of the press is loaded into [`ModalDialogKind::TabRename`] and posted
    /// (#1940).
    Rename,
    /// Changes the color band of that tab ([`tab_ops::set_tab_color`], #1437). `None` clears it.
    ///
    /// [`tab_ops::set_tab_color`]: crate::presentation::keyboard::tab_ops::set_tab_color
    SetColor(Option<crate::domain::tag::TagColor>),
}

/// The popups that can be opened with [`AppMessage::ShowPopupMenu`] (#1725).
///
/// All of them have the form "build the menu from the state at the time of the press and execute
/// after it closes", and the command id does not decide the target (it is decided by looking at
/// the selection, the content of the preview and the settings). So they are left in the dispatch
/// table of `WM_COMMAND` and only the place where they are opened is moved out of the borrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupMenuKind {
    /// The character encoding specification of the text being previewed (#1361).
    PreviewEncoding,
    /// The right-click menu of the preview body (#2002). "Load the Whole Text" together with the
    /// existing [`Self::PreviewEncoding`] hung as a submenu.
    ///
    /// **It is a separate entry point rather than a replacement of `PreviewEncoding`.** That one
    /// is also opened from the command (`preview-encoding`) and the menu bar, and it makes no
    /// sense for "Load the Whole Text" to sit alongside it when it is opened from there.
    PreviewContext,
    /// The specification of the file name encoding of an archive (#1502).
    ArchiveEncoding,
    /// The launcher of user-defined external commands (#867).
    UserCommandLauncher,
    /// Quick assignment of tags (#1410). A list of tags with number keys.
    TagQuickAssign,
    /// The list of the navigation history (#1389).
    NavHistory,
    /// The list of the clipboard history (#1433). Choosing one puts that generation back and pastes
    /// it into the current folder.
    ClipboardHistory,
    /// The presets of the instant filter (#1356). They are built-in fixed candidates, so nothing is
    /// carried by value (dates are resolved when it is opened).
    FilterPreset,
    /// The sort key and direction (#1480).
    Sort,
    /// The key of the group display (#2570).
    Group,
    /// A popup that shows only the saved filters (#1451). It carries the purpose of each caller.
    SavedFilter(crate::presentation::windows::window_state::saved_filter_menu::SavedFilterPurpose),
    /// A popup that shows only the saved tab sets (#1396). It carries the purpose of each caller.
    TabSet(crate::presentation::windows::window_state::tab_set_menu::TabSetPurpose),
}

/// The content of [`AppMessage::DialogPathCompletion`] (#2317).
pub enum DialogPathCompletionRequest {
    /// Enumerates the child folders of `parent_text` (the spelling of the parent as typed in the
    /// dialog). If there is an enumeration in progress, it is canceled before the new one is
    /// submitted (only one modal exists at a time, so there is one note).
    ///
    /// `location_aliases` is whether to expand and enumerate when the parent is a folder alias
    /// (`/name\`, `~\`, #1461). Only the entry points that expand aliases on confirmation (the
    /// move / destination dialogs, #2706) send it as true.
    Start {
        dialog: HWND,
        parent_text: String,
        location_aliases: bool,
    },
    /// Cancels the enumeration in progress of `dialog` (the input is no longer subject to
    /// completion, or the dialog is closing). The notes of other dialogs are not touched.
    Cancel { dialog: HWND },
}

/// Main window -> dialog: the enumeration result of the subfolder completion (#2317).
///
/// It is a synchronous send by `SendMessageW`, and `LPARAM` is a pointer to the
/// [`DialogPathListing`] on the stack of the sending side (the ownership does not move; the
/// receiving side finishes reading it during the send). Because it is synchronous, if the dialog
/// has closed first the send merely fails and nothing is left — with a post, the payload addressed
/// to a closed window would leak without being reclaimed.
///
/// The value has meaning only within the class of the receiving dialog (the `WM_APP` band is a
/// namespace per window).
pub const WM_NF_PATH_COMPLETION_LISTING: u32 = WM_APP + 0x2317;

/// The payload of [`WM_NF_PATH_COMPLETION_LISTING`].
pub struct DialogPathListing {
    /// The spelling of the parent that was enumerated. The dialog checks it against the parent of
    /// the current input and drops it if they differ.
    pub parent_text: String,
    /// The child folder names (`.` / `..` already removed; empty on failure).
    pub names: Vec<String>,
}

/// The modal dialogs that can be opened with [`AppMessage::ShowModalDialog`] (#1940).
///
/// **What can be taken again from `WindowState` is not loaded here.** Only "the target decided at
/// the time of the press" is loaded — the selection and the nodes of the tree can change before
/// the dialog opens, so unless they are brought along by value they would act on something else.
/// Conversely, the content of lists (the notification history, registered sites) may be the
/// latest at the time of opening (a decision since the days of
/// [`AppMessage::ShowNotificationHistory`]; this is the opposite of `ShowOpenWithMenu` fixing the
/// candidates at the moment of activation).
///
/// [`AppMessage::ShowNotificationHistory`]: AppMessage::ShowModalDialog
pub enum ModalDialogKind {
    /// Settings (#670 and others).
    Settings,
    /// The list of keyboard shortcuts (#906).
    ShortcutHelp,
    /// About (#1183).
    About,
    /// The list of the notification history (#1411).
    NotificationHistory,
    /// The operation log (#1449). **The records are carried by value after being read.** The read
    /// is done on the writer thread (`OperationLogWriter::snapshot_with`) and posted with this
    /// kind when finished — reading on the UI thread would stall the main window when the exe is
    /// on SMB or the retained count is large (self-review).
    OperationLog {
        entries: Vec<crate::application::operation_log::OperationLogEntry>,
    },
    /// The list of the undo history (#1463). The content may be the latest at the time of opening
    /// — it is looked up again by id and judged again at confirmation, so it is not carried by
    /// value.
    UndoHistory,
    /// The restore screen of the Virtual Trash (#2714). The content is read from the set-aside
    /// folder at the time of opening — there is no reason to carry a copy from the time of the
    /// press (the set-aside folder does not change outside the screen).
    VirtualTrash,
    /// The file type summary (#1467).
    ///
    /// **The aggregation is done on the posting side and carried by value.** The promise is that
    /// the list and selection at the time of the press are the target, so even if the completion
    /// of an enumeration (`ListingComplete`) comes in before delivery and the model is swapped,
    /// the numbers shown are those of the time of the press (the same practice as
    /// `ApplyViewPropsConfirm`).
    ///
    /// `selected` is the aggregation of the selected items only, and is `None` if there is no
    /// countable selection (the dialog's "Selected items only" becomes disabled).
    FileTypeSummary {
        all: Box<crate::application::file_type_summary::FileTypeSummary>,
        selected: Option<Box<crate::application::file_type_summary::FileTypeSummary>>,
    },
    /// The OS standard "Map Network Drive" dialog (#1378).
    ///
    /// `prefill` is the share name (`\\srv\share`) when the current location is UNC. The dialog is
    /// a modal shown by the OS, so it is opened by a post (it is not opened while still holding
    /// `&mut WindowState`).
    MapNetworkDrive {
        prefill: Option<String>,
    },
    /// A Recycle Bin operation that the shell carries out with its own dialog — permanent deletion
    /// of the selection, restoring the selection, emptying the Recycle Bin (#3047).
    ///
    /// The shell's confirmation (and the conflict dialog of a restore) runs a nested message loop
    /// on the calling thread, in which `WM_CLOSE` is processed and `WM_DESTROY` frees the
    /// `WindowState`. Run while the command still held `&mut WindowState`, the follow-up wrote to
    /// the freed state and the process died with heap corruption (`0xC0000374`). So it is posted,
    /// and the delivery target calls the shell with zero borrows.
    ///
    /// **The target is fixed at the time of the press** (the same practice as `UnblockConfirm`).
    RecycleBinShellOp(
        crate::presentation::windows::window_state::file_operation_controller::RecycleBinShellOp,
    ),
    /// The confirmation of a forced disconnect of a network drive (#1378). It is shown after a
    /// normal disconnect was refused because of open files. On consent, the disconnect is
    /// requested again with `force = true`.
    ///
    /// The target (the letter and the share name) is fixed at the time of the refusal and
    /// carried.
    ConfirmForceDisconnect {
        letter: char,
        remote: String,
    },
    /// Export / import of the whole settings (#1504, post since #1957).
    ///
    /// `IFileDialog::Show` also dispatches already posted `AppMessage`s inside the OS, so opening
    /// it directly from an arm of `dispatch_commands!` overlaps borrows.
    /// **[`Settings`](Self::Settings) just above was turned into a post in #1940, but only these
    /// two were left**.
    SettingsExport,
    SettingsImport,
    /// The exit confirmation (`Esc` in the address bar / the list, post since #1957).
    ///
    /// `restore_focus_to_address_bar` is whether to return the focus to the address bar on "No"
    /// — it is decided by where `Esc` was pressed, so it is fixed at the time of the post.
    ExitConfirm {
        restore_focus_to_address_bar: bool,
    },
    /// The confirmation of applying the view settings to a subtree (#485, post since #1957).
    ///
    /// **The target is fixed at the time of the press** (the same practice as `DuplicateName`).
    /// Navigation is delivered during a modal too, so looking up the current folder again after it
    /// closes would apply it to another folder.
    ApplyViewPropsConfirm {
        current: crate::domain::virtual_path::VirtualPath,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    },
    /// The confirmation of unblock (bulk deletion of `Zone.Identifier`, #1373). It is posted only
    /// when the selection contains a folder (it asks about recursing under it; with only files it
    /// is submitted without confirmation).
    ///
    /// **The target is fixed at the time of the press** (the same practice as
    /// `ApplyViewPropsConfirm`). Re-enumeration of the list is delivered during a modal too, so
    /// looking up the selection again after it closes would unblock a different item.
    UnblockConfirm {
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<crate::domain::FileItem>,
    },
    /// The confirmation when opening several items together in the editor (the catcher of #1371,
    /// post since #1957).
    ///
    /// The launch plan was already fixed at the time of the press. The delivery destination only
    /// asks and launches, and does not need `WindowState`.
    BulkEditConfirm {
        plan: Box<crate::presentation::windows::window_state::file_execute_controller::EditPlan>,
    },
    /// Handing an item to the shell to open or edit it (#3073).
    ///
    /// For a file with the Mark of the Web, `ShellExecuteExW` shows the shell's "Open File -
    /// Security Warning" and waits for the answer in **a nested message loop on the calling
    /// thread** (measured for the default verb and for `edit`). `WM_CLOSE` is processed inside it,
    /// and `WM_DESTROY` frees the `WindowState` while the call is still on the stack. Called while
    /// the command held `&mut WindowState`, the follow-up ran on the freed state — the same family
    /// as the Recycle Bin dialogs of #3047. So it is posted, and the delivery target calls the
    /// shell with zero borrows.
    ///
    /// **The target is fixed at the time of the press.**
    ShellLaunch(crate::presentation::windows::window_state::file_execute_controller::ShellLaunch),
    /// The confirmation of the write-back of a remote edit (#1458). `hash` is the content being
    /// asked about (it matches the content the judgment waits for).
    RemoteEditUpload {
        id: crate::presentation::windows::window_state::remote_edit_controller::RemoteEditId,
        hash: crate::application::remote_edit::ContentHash,
    },
    /// The query before launching a user command — the input of `$I` (#1537) and the confirmation
    /// of the count of per-item repetition (#1345). Post since #1957.
    ///
    /// The launch plan was already fixed at the time of the press. The delivery destination only
    /// asks and launches, and does not need `WindowState`. It is a slot separate from
    /// [`BulkEditConfirm`](Self::BulkEditConfirm) because what is counted differs — that one is
    /// the count of files to open, this one is **the number of processes to start**.
    UserCommandPrompt {
        plan: Box<
            crate::presentation::windows::window_state::user_command_controller::LaunchPlan,
        >,
    },
    /// Tag management (create, rename, change color, delete, #1317).
    TagManage,
    /// Editing the auto-assignment rules of tags (#1455).
    TagRules,
    /// The destination (Goto) dialog (#878). The receiving side continues through the connection
    /// check and the reverse resolution after the input.
    GoTo,
    /// An SMB connection (`\\server\share`). `initial` is the initial value of the dialog: the
    /// server / share when it fell down from a failed automatic connection in the address bar or
    /// the destination dialog, the input after rewriting and the username when reopening after a
    /// failed connection (#2503), and empty when launched from the menu.
    ///
    /// If `navigate_to` is `Some`, it navigates to that path after the connection succeeds (the
    /// route that came from Enter / the destination dialog; a launch from the menu navigates to
    /// the connection target itself, so it is `None`). Even when reopened, it is carried as the
    /// first input (whether the connection target was rewritten is looked at just before the
    /// navigation).
    SmbConnect {
        initial: crate::presentation::dialogs::smb_connect_dialog::SmbConnectInitial,
        navigate_to: Option<String>,
    },
    /// The list of SMB connections.
    SmbConnections,
    /// An SFTP connection (#539). `initial_*` are the initial values for the fallback launch from
    /// the address bar.
    SftpConnect {
        host: Option<String>,
        port: Option<u16>,
        user: Option<String>,
    },
    /// An FTP / FTPS connection (#871).
    FtpConnect {
        host: Option<String>,
        port: Option<u16>,
        user: Option<String>,
        secure: Option<bool>,
    },
    /// A WebDAV connection (#870).
    WebDavConnect {
        host: Option<String>,
        port: Option<u16>,
        path: Option<String>,
        user: Option<String>,
        secure: Option<bool>,
    },
    /// An S3 / S3-compatible storage connection (#407).
    S3Connect {
        host: Option<String>,
        port: Option<u16>,
        path: Option<String>,
        access_key_id: Option<String>,
        secure: Option<bool>,
    },
    /// A Seafile connection (#2537).
    SeafileConnect {
        host: Option<String>,
        port: Option<u16>,
        user: Option<String>,
        secure: Option<bool>,
    },
    /// A MEGA connection (#2536). The connection target is fixed, so it holds only the sign-in
    /// name.
    MegaConnect { user: Option<String> },
    /// The sign-in confirmation for a cloud service that is not authenticated (#1957).
    ///
    /// It is a single `MessageBoxW`, but on consent, "set the mark, **then** start the
    /// authentication" is one set, so cutting out only the confirmation would leave the form "I
    /// answered yes but nothing follows". The delivery destination splits the borrow and does
    /// both.
    ///
    /// **The judgment of whether it is unauthenticated stays before the post** (#1942's "the
    /// judgment of the gatekeeper and the approval go before the post"). What came this far has
    /// been "decided to be asked", and the delivery destination only asks and continues.
    CloudLoginConfirm(CloudLoginRequest),
    /// Connection management (#1329).
    ConnectionsManage,
    /// Management of the registered cloud destinations.
    CloudManage,
    /// The input of the SharePoint site URL (the tree expansion when there are 0 registered
    /// sites).
    ///
    /// **The node that was about to be expanded is not loaded.** `NodeHandle` is an index of the
    /// arena, and is invalidated and reused by refetching the parent or rebuilding the tree (the
    /// convention of `pending_parent_reloads` in `tree_view_state.rs`). Watch events and
    /// navigation are delivered during a modal, so after it closes the same index can point to a
    /// different node. The delivery destination looks it up again from `SHAREPOINT_ROOT_PATH`.
    SharepointSite,
    /// The list of transfer results (#1904). To route the chosen sources to a retry, it takes the
    /// information at submission along with it.
    TransferReport {
        pending: Box<crate::presentation::windows::window_state::PendingTransferReport>,
        report: Box<crate::application::job_manager::TransferReport>,
    },
    /// Compress (#866 / #1454 / #1478 / #1650, the post of the dialog since #1942).
    ///
    /// The targets, the parent of the destination and the FS are fixed at the time of the press.
    Compress {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::CompressRequest,
        >,
    },
    /// Split (#868, the post of the dialog since #1942).
    Split {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::SplitRequest,
        >,
    },
    /// Join (#868, the post of the dialog since #1942).
    Join {
        /// The name of the part that was chosen. The job follows `.001` from here.
        first_part: String,
        /// The default of the output name (the base name with the sequence number dropped).
        default_name: String,
        /// The output destination (in the FS boundary form).
        dest_dir: std::path::PathBuf,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
    },
    /// Extract (#1275 / #1364, the post of the dialog since #1942).
    ///
    /// The dialog shown changes depending on where the target is (an archive file / inside an
    /// archive).
    Extract {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::ExtractRequest,
        >,
    },
    /// The input of the duplicate name (#1427 / #1924, the post of the dialog since #1942).
    ///
    /// It is shown only when there is one target (with several, the resolved names are used as
    /// they are). This input **doubles as the approval**, so the confirmation of `before_copy` is
    /// not stacked on it.
    DuplicateName {
        /// The duplicate destination (= the same folder as the target) is held by `item.dest_dir`
        /// (#2261).
        item: Box<crate::application::job_manager::DuplicateItem>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        /// The pane it was submitted from. The source for the tag following (#1319) is looked up
        /// from here.
        pane_index: usize,
    },
    /// The confirmation of whether the duplicates may be started together (#1924, post since
    /// #1957).
    ///
    /// For one item the name input of [`DuplicateName`](Self::DuplicateName) doubles as the
    /// approval, so only several items come here. The place that issues the approval remains the
    /// single place `FileOperationController::confirm_duplicate`, and **only the branch that runs
    /// the modal** goes to a post.
    DuplicateConfirm {
        /// The duplicate destination (per item) is held by the `dest_dir` of each element (#2261).
        items: Vec<crate::application::job_manager::DuplicateItem>,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        pane_index: usize,
    },
    /// The confirmation of whether tag assignments with no real entity may be cleaned up (#1319,
    /// post since #1957).
    ///
    /// **The result of the scan is fixed at the time of the post.** The count becomes the wording
    /// as it is, so looking it up again after the modal closes would make the number answered with
    /// "N items will be removed" differ from the number actually removed.
    TagSweepConfirm {
        changes: Vec<crate::application::tag_follow::TagKeyChange>,
    },
    /// The confirmation of whether a copy / move may be started (#1484, post since #1957).
    ///
    /// It is posted from the merge point of transfers (`submit_transfer_with_policy`, #1916). The
    /// gatekeepers — the root, the source FS, read-only and the validity of the destination — are
    /// all finished before the post, and what remains here is only "ask, and connect the answer to
    /// the submission".
    ///
    /// **After a post the caller cannot obtain a `JobId`.** For that reason the cleanup after a
    /// paste (#873 / #874) entrusts its note to the merge point (`PasteFollowUp`).
    ///
    /// **An external drop (`IDropTarget::Drop`) does not use this variant.** Its return value
    /// becomes the `DROPEFFECT` returned to the drag source as it is, so returning without waiting
    /// for the answer would later execute an operation that was reported as "not accepted". That
    /// one is not inside the borrow of `wnd_proc`, so it splits the borrow into 3 stages and asks
    /// on the spot (`FileOperationController::handle_external_drop`).
    TransferConfirm {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::TransferConfirmRequest,
        >,
    },
    /// The input of the copy / move destination (post of the dialog since #1942).
    ///
    /// With one pane it is always shown, and with two panes only when the setting `[confirmations]
    /// ask_transfer_destination` (#1403) is on (when off, it is submitted to the opposite pane at
    /// once, so it does not come here). Copy / move under another name (#1473) always comes here
    /// regardless of the number of panes or the setting. **The `sources` that passed the
    /// gatekeepers are loaded as they are** — the judgments of the root, the source FS and
    /// read-only are finished before the post.
    TransferDestination {
        is_move: bool,
        /// The pane used to resolve the destination FS (the source pane itself with one pane, the
        /// opposite pane with two). If it has expired at delivery (for example, it had already
        /// gone back to one pane), the delivery destination returns without doing anything.
        dest_pane_index: usize,
        /// The initial value of the input field (the current folder of the pane `dest_pane_index`
        /// at the time of the press). It is not read again at delivery because another key can be
        /// processed first between the post and the delivery.
        initial: String,
        sources: Vec<crate::domain::file_system::TransferSource>,
        /// For copy / move under another name (#1473), the item name of the source (the initial
        /// value of the name field). A plain `C` / `M` is `None`, and then the dialog shows no
        /// name field. The reason it is fixed at the time of the press is the same as for
        /// `initial`.
        rename_from: Option<String>,
        /// The table of source keys for transfer following. It is fixed at the time of the post
        /// and brought along (#2069).
        tag_keys: crate::application::tag_follow::TagSourceKeys,
    },
    /// The destination input for link creation (#1342, the post of the dialog has the same form as
    /// #1942).
    ///
    /// The kind (symbolic / hard or junction) has to be asked, so it **always** comes here
    /// regardless of the number of panes or `ask_transfer_destination`. **The `sources` that
    /// passed the gatekeepers are loaded as they are** — the judgments of an empty selection, the
    /// root, the resolution of the source FS and that the source is a local real entity are
    /// finished before the post, and the delivery destination only asks for the destination,
    /// resolves it and submits.
    CreateLinks {
        /// The pane used to resolve the destination FS (the same role as
        /// `TransferDestination::dest_pane_index`).
        dest_pane_index: usize,
        /// The initial value of the input field (the current folder of the pane `dest_pane_index`
        /// at the time of the press).
        initial: String,
        sources: Vec<crate::domain::file_system::TransferSource>,
    },
    /// Renaming a single item (post of the dialog since #1942).
    ///
    /// The target and the FS are fixed at the time of the press (it brings along as it is the
    /// "decide as one set" of #1545).
    RenameItem {
        /// The path in the FS boundary form.
        path: std::path::PathBuf,
        current_name: String,
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        /// The source key for rename following (#1319). It is fixed at the time of the post and
        /// brought along (#2069 / #2114).
        old_key: Option<String>,
    },
    /// Batch rename (#935 / parent #43, post of the dialog since #1942).
    ///
    /// `items` are the targets with `..` already excluded, and `active_fs` is the FS of those
    /// targets themselves (#1545).
    BatchRename {
        items: Vec<(std::path::PathBuf, String)>,
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        /// The FS boundary path of the source -> the identity key of that item. It is fixed at the
        /// time of the post and brought along (#2069 / #2114).
        tag_keys: std::collections::HashMap<std::path::PathBuf, String>,
    },
    /// The confirmation of deletion (#862 / #1484, post of the dialog since #1942).
    ///
    /// It loads the form **after all the gatekeepers have been passed** — the exclusion of `..`,
    /// the refusal of read-only, the downgrade on an FS that cannot guarantee permanent deletion
    /// and the exclusion of items that cannot be sent to the Recycle Bin are finished before the
    /// post, and the delivery destination only asks and connects to the execution.
    DeleteConfirm {
        sources: Vec<crate::domain::file_system::TransferSource>,
        /// The display names listed in the dialog (in the same order as `sources`).
        names: Vec<String>,
        permanent: bool,
        /// The table of source keys for transfer following. It is fixed at the time of the post
        /// and brought along (#2069).
        tag_keys: crate::application::tag_follow::TagSourceKeys,
        /// The heading of a conditional deletion (#2240). If `Some`, it is shown instead of the
        /// default heading.
        summary: Option<String>,
    },
    /// The list of bookmarks (opened as a destination. Post of the dialog since #1942).
    ///
    /// The content of the list may be the latest at the time of opening, so the delivery
    /// destination looks it up from the manager object.
    RegisteredFolders,
    /// Opens the list of bookmarks as the **transfer destination** (post of the dialog since
    /// #1942).
    ///
    /// The transfer targets are fixed by the selection at the time of the press (the selection can
    /// change while the list is open). The target and the source FS are loaded as **one set per
    /// item** (#1545 / #2079) — for a tree node, the FS of the node and the boundary path; for a
    /// row of a cross-FS aggregated listing (`pinned://` / `tag://{id}`), the real FS of each
    /// row. Formerly the list of `(path, display name)` and the current FS of the active pane were
    /// loaded separately, and when the tree pointed to another location a path in the lossy form
    /// was submitted to the FS of the pane.
    TransferToRegisteredFolder {
        is_move: bool,
        /// The pane that resolves the destination FS (the same role as
        /// `TransferDestination::dest_pane_index`).
        active_index: usize,
        /// The `(boundary path, display name, source FS)` per item. The display name is for
        /// showing the real name in the progress dialog (#467). The gatekeeper (resolving the
        /// target FS) is finished on the posting side.
        sources: Vec<crate::domain::file_system::TransferSource>,
        /// The table of source keys for transfer following. It is fixed at the time of the post
        /// and brought along (#2069).
        tag_keys: crate::application::tag_follow::TagSourceKeys,
    },
    /// Opens the hierarchical popup of bookmarks (the cascade destination menu, #1359) as the
    /// transfer destination.
    ///
    /// The payload is the same as [`TransferToRegisteredFolder`](Self::TransferToRegisteredFolder);
    /// only how the destination is chosen differs. It runs the modal loop of a popup of its own
    /// instead of a dialog.
    TransferCascadeMenu {
        is_move: bool,
        active_index: usize,
        sources: Vec<crate::domain::file_system::TransferSource>,
        tag_keys: crate::application::tag_follow::TagSourceKeys,
    },
    /// The input of the key of an encrypted archive (#1397, post of the dialog since #1942).
    ///
    /// It brings along the error of the failed enumeration — so that, if it is aborted, the
    /// failure is shown in the same way as "when it was not asked".
    ArchivePassword {
        request: Box<
            crate::presentation::windows::window_state::directory_listing_controller::ArchivePasswordRequest,
        >,
    },
    /// Deposits the password of an archive with an explicit command (#2177). The delivery
    /// destination is `ArchivePasswordController::open_entry`. Whereas `ArchivePassword` comes from
    /// the failure of an enumeration, this one carries the target at the time the user pressed.
    ArchivePasswordEntry {
        archive: crate::domain::archive_identity::ArchiveIdentity,
    },
    /// The pre-execution preview of the folder sync (#940, post of the dialog since #1942).
    ///
    /// The result of the scan is fixed at the time of completion, so it is brought along together
    /// with `pending` (reading it again from the pane after completion could sync a folder other
    /// than the one that was scanned).
    SyncPreview {
        pending: Box<crate::presentation::windows::window_state::folder_sync_controller::PendingSync>,
    },
    /// The result of the file verification (#643, post of the dialog since #1942). It only closes
    /// and brings back no result.
    FileVerify {
        pending:
            Box<crate::presentation::windows::window_state::file_verify_controller::PendingVerify>,
    },
    /// Creating a checksum file (#1391). Options dialog -> submission.
    ///
    /// **The targets and the write destination are fixed on the posting side and carried by
    /// value** (the same practice as `ExportList`).
    ChecksumCreate {
        request: Box<
            crate::presentation::windows::window_state::checksum_controller::ChecksumCreateModal,
        >,
    },
    /// Bulk creation of files (#2678). Dialog -> submission.
    ///
    /// **The destination, the list of kinds and the names that already exist are fixed on the
    /// posting side and carried by value** (the same practice as `ChecksumCreate`).
    BulkCreateFiles {
        request: Box<
            crate::presentation::windows::window_state::bulk_create_controller::BulkCreateModal,
        >,
    },
    /// The result of verifying with a checksum file (#1391). It only closes and brings back no
    /// result.
    ChecksumVerify {
        pending: Box<
            crate::presentation::windows::window_state::checksum_controller::PendingVerifyChecksum,
        >,
    },
    /// In the rotation of an image (#2016), the confirmation of whether to re-encode and rotate a
    /// JPEG that could not be rotated losslessly.
    ///
    /// The targets are those fixed by the first job. The delivery destination only asks and
    /// submits.
    ImageReencodeConfirm {
        fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<crate::application::job_manager::RotateTarget>,
        turn: crate::application::image_rotate::QuarterTurn,
    },
    /// Converting the character encoding and line endings of text (#1369). The dialog of the
    /// detection result -> submission of the conversion.
    TextConvert {
        pending: Box<
            crate::presentation::windows::window_state::text_convert_controller::PendingAnalyzeText,
        >,
    },
    /// The result of the duplicate file search (#879, post of the dialog since #1942).
    ///
    /// The delivery destination hands the chosen targets to the existing deletion route (the
    /// confirmation, the Recycle Bin and Undo are not rebuilt there).
    DuplicateResult {
        pending: Box<
            crate::presentation::windows::window_state::duplicate_finder_controller::PendingDuplicateScan,
        >,
    },
    /// The pre-scan options of the duplicate file search (#1466).
    ///
    /// The origin, the reference and the opposite pane are taken again by the delivery destination
    /// from `WindowState` (the same form as the folder comparison).
    DuplicateOptions,
    /// The CSV/TSV export of the list (#1366). Options dialog -> choosing the save destination ->
    /// submission.
    ///
    /// **The target is fixed on the posting side and carried by value** (the same practice as
    /// `FileTypeSummary`). Even if the completion of an enumeration comes in before delivery and
    /// the model is swapped, what is written out is the list and the checks at the time of the
    /// press.
    ExportList {
        request: Box<
            crate::presentation::windows::window_state::list_export_controller::ExportRequest,
        >,
    },
    /// The condition choice of the folder comparison marks (#861, post of the dialog since #1942).
    ///
    /// The delivery destination takes again both the 2 panes to compare and the index that the
    /// opposite pane is folded into.
    FolderCompare,
    /// Creating a new folder (#1412 / #1483, post of the dialog since #1942).
    ///
    /// `prefer_move` is the initial value of "Move the selected items into it" (true only
    /// when opened from the dedicated command). The place to create it is the current folder of
    /// the active pane, and the delivery destination takes it again.
    CreateDir { prefer_move: bool },
    /// Copy / move with exclusion (#1406, post of the dialog since #1725 / #1942).
    ///
    /// The target is the selection of the active pane at the time of the press. The delivery
    /// destination takes `WindowState` again, opens the dialog for entering exclusion patterns, and
    /// on confirmation carries the items to the opposite pane.
    ExcludeTransfer { is_move: bool },
    /// Automatic sorting into folders with similar names (#1368). The targets, the candidates and
    /// the destinations are fixed at the time of the press and brought along. The delivery
    /// destination opens the preview and, on confirmation, hands it to the merge point of ordinary
    /// transfers.
    SimilarSort {
        request: Box<
            crate::presentation::windows::window_state::file_operation_controller::SimilarSortModal,
        >,
    },
    /// Attribute change (#1620). The targets are fixed by the selection at the time of the press.
    AttributeChange {
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<crate::domain::FileItem>,
    },
    /// Timestamp change (#1465). `focused` is the row from which the initial value of the dialog
    /// is taken.
    TimestampChange {
        active_fs: std::sync::Arc<dyn crate::domain::FileSystem>,
        items: Vec<crate::domain::FileItem>,
        focused: Option<crate::domain::FileItem>,
    },
    /// Saving a tab set (#1396). The delivery destination does everything through the name input,
    /// the overwrite confirmation and the save. The tab layout to be saved is taken again from
    /// `WindowState` at the time of opening (unlike `DuplicateName`, there is no value to fix at
    /// the time of the press).
    TabSetSave,
    /// The deletion confirmation of a tab set (#1396). `name` is the one at the time it was chosen
    /// in the popup of saved tab sets — even if the content of the file read again after the
    /// confirmation is posted and closed has changed, the deletion is kept consistent with the name
    /// that was chosen.
    TabSetDelete(String),
    /// Changing the custom name of a tab (#1437). `path` is the path of the tab that was pressed /
    /// was active — it is carried by path rather than by the position of the tab
    /// (pane_index/tab_index) because the key of the `TabDecorationManager` is per path (the same
    /// name takes effect on all tabs that open the same location), and the delivery destination's
    /// [`tab_ops::rename_tab`] also looks it up again from the path.
    ///
    /// [`tab_ops::rename_tab`]: crate::presentation::keyboard::tab_ops::rename_tab
    TabRename { path: crate::domain::virtual_path::VirtualPath },
}

/// Boxes an `AppMessage` and sends it to the UI thread with `PostMessageW` (asynchronous).
///
/// On success the ownership passes to the message queue, and the receiving side [`from_lparam`]
/// reclaims it. Only when `PostMessageW` fails is the ownership reclaimed here by
/// `Box::from_raw` to prevent a leak. The return value is whether the post succeeded.
pub fn post_app_message(hwnd: HWND, msg: AppMessage) -> bool {
    try_post_app_message(hwnd, msg).is_ok()
}

/// The same post as [`post_app_message`], but on failure it **returns what was loaded**.
///
/// The entry point for routes that need a substitute measure when the post could not be made. A
/// process that intended to show the failure at the destination of the post (the archive password
/// of #1942) cannot show anything even if it receives `false`, because the material has already
/// been released inside [`post_app_message`] — it stays stuck at "Loading" (the form that #897
/// closed). If it is given back, the failure can be shown in the same way as "when it was not
/// asked".
// `AppMessage` is large, but wrapping it in a `Box` adds one extra allocation to the **successful
// side** — almost every post. What is returned is "the original value that could not be posted",
// and it is received only on failure, so the cost of carrying the size around is cheaper than
// reallocating the payload.
#[allow(clippy::result_large_err)]
pub fn try_post_app_message(hwnd: HWND, msg: AppMessage) -> Result<(), AppMessage> {
    // Counts the modals posted while a sequence of built-in commands (#1536) is running. A
    // counted post is marked in `WPARAM`, and the exit of delivery (`app_messages::handle`) looks
    // at the mark and gives the count back — if a post that was not counted (from outside a
    // sequence, or from a background thread) were decremented at delivery, it would cancel even
    // the share of the modal that the sequence is waiting for.
    let counted = crate::presentation::windows::window_state::command_sequence_controller::modal_track::note_posting(hwnd, &msg);
    // Tests run with `HWND(null)`, so the post of a modal fails here. It is caught and run through
    // to delivery (#1942, the module comment of `crate::tests::modal_pump`). Only two are caught,
    // `ShowModalDialog` and `NotifyUser` (#1957); other messages are as before, including whether
    // their post succeeds. If no foothold is loaded, `capture` returns the value it received as it
    // is, so in the product it falls to the `PostMessageW` below.
    let msg = match crate::tests::modal_pump::capture(msg, counted) {
        Ok(()) => return Ok(()),
        Err(msg) => msg,
    };
    let ptr = Box::into_raw(Box::new(msg));
    // SAFETY: ptr is a valid non-null pointer obtained from the Box::into_raw just above.
    unsafe {
        if let Err(e) = PostMessageW(
            Some(hwnd),
            WM_APP_DISPATCH,
            WPARAM(if counted { WPARAM_COUNTED_MODAL } else { 0 }),
            LPARAM(ptr as isize),
        ) {
            log::warn!("post_app_message failed for {hwnd:?}: {e:?}");
            if counted {
                // It never arrives, so it does not pass the exit of delivery either. The count is
                // given back here.
                crate::presentation::windows::window_state::command_sequence_controller::modal_track::note_delivered(hwnd);
            }
            // When the post fails it has not been handed to the queue, so it is reclaimed here and
            // returned to the caller.
            Err(*Box::from_raw(ptr))
        } else {
            Ok(())
        }
    }
}

/// The `WPARAM` value that [`try_post_app_message`] attaches to the post of "a modal that the
/// sequence counted" (#1536). The exit of delivery looks at it and gives the count back. A post
/// that was not counted is `0`.
pub const WPARAM_COUNTED_MODAL: usize = 1;

/// Boxes an `AppMessage` and sends it to the UI thread with `SendMessageW` (synchronous).
///
/// Because delivery is synchronous, the receiving wnd_proc reclaims it with a single
/// `from_lparam`. It is dedicated to the synchronous messages that originate from child windows
/// whose destination (the parent window) is always valid (CloseTab / TabSelected / NewTab /
/// TabReordered / TabDroppedOnPane / TabSplitHover / TabDroppedToSplit /
/// TabDragHoverSwitch /
/// ShowCommandOverflow / BreadcrumbSegmentClicked / BreadcrumbEditRequested).
/// The breadcrumb's `BreadcrumbFlyoutRequested` (#825) and `BreadcrumbContextMenuRequested`
/// (#1714) originate from a child window but are **posted** (because the processing of the parent
/// rewrites the state of the bar / runs a modal loop; see the description of each variant).
/// `ShowPopupMenu` (#1725) originates from the dispatch of a command, and it too is post-only (if
/// sent synchronously, it would open while still holding the caller's `&mut WindowState`).
/// KeyEvent is also delivered synchronously, but so that it can be swapped for a mock in tests,
/// [`send_key_event_via`] calls `send_message` directly, so it does not pass through here.
pub fn send_app_message(hwnd: HWND, msg: AppMessage) -> LRESULT {
    let ptr = Box::into_raw(Box::new(msg));
    // SAFETY: ptr is a valid non-null pointer obtained from the Box::into_raw just above.
    // SendMessageW delivers synchronously, so from_lparam in the receiving handler reclaims it
    // exactly once.
    unsafe {
        SendMessageW(
            hwnd,
            WM_APP_DISPATCH,
            Some(WPARAM(0)),
            Some(LPARAM(ptr as isize)),
        )
    }
}

/// Sends a key event through the [`KeyboardStateProvider`] abstraction. So that the mock's
/// `send_message` can record it in tests, it is boxed and funneled into the existing trait method
/// (synchronous, single delivery).
pub fn send_key_event_via(provider: &dyn KeyboardStateProvider, hwnd: HWND, vkey: u16) -> LRESULT {
    let ptr = Box::into_raw(Box::new(AppMessage::KeyEvent { vkey }));
    provider.send_message(hwnd, WM_APP_DISPATCH, WPARAM(0), LPARAM(ptr as isize))
}

/// Reclaims the ownership of the `AppMessage` from the `LPARAM` of `WM_APP_DISPATCH`.
///
/// # Safety
/// `lparam` must be the raw pointer that [`post_app_message`] / [`send_app_message`] /
/// [`send_key_event_via`] loaded with `Box::into_raw(Box<AppMessage>)`. It may be called exactly
/// once per transported message (at the start of the receiving `app_messages::handle`).
pub unsafe fn from_lparam(lparam: LPARAM) -> AppMessage {
    *unsafe { Box::from_raw(lparam.0 as *mut AppMessage) }
}
