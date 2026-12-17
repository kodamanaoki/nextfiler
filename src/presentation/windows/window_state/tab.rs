use crate::application::auth_services::AuthServices;
use crate::application::item_model::{SortRole, SortSpec};
use crate::application::job_manager::JobId;
use crate::application::navigator::{CloudFileSystems, Navigator};
use crate::application::roles_updater::ViewId;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::virtual_path::VirtualPath;
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use crate::presentation::components::specs::ListViewOperation;
use crate::presentation::itemviews::columns::ColumnId;
use crate::presentation::itemviews::item_list_view::{IconSize, ViewMode};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The state in which a pattern mark with a metadata condition (#2578) is waiting for the full
/// scan to complete.
///
/// The value exists only in the comparison key of the list model, and cannot be evaluated while
/// there are unscanned rows. It is applied exactly once, when the **full scan**
/// ([`awaiting`](Self::awaiting)) issued after the wait was placed completes (rows still unscanned
/// at that point do not match). The completion of a scan that was already in flight before the
/// wait was placed (it may be a scan narrowed to the location of a tag rule) does not trigger the
/// application; the rest is fully scanned again and only then applied. It holds the raw input and
/// re-runs `MarkPatternSpec::parse` at application time (the matcher holds a borrow, so the parse
/// result cannot be carried over).
///
/// It is discarded **when the location changes** and when the tab is closed. It is not discarded
/// when the model is replaced by a re-listing of the same folder (listing completion, F5) — a
/// wait fixed in the middle of a streaming listing is applied by the scan at completion, across
/// the replacement at listing completion. The check of the location is done in both
/// `ensure_metadata_scan` and the application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMetadataMark {
    /// The raw input including switches.
    pub pattern: String,
    /// Whether it is a set toggle (`mark-pattern-toggle`). If false, `mark_by_pattern`.
    pub toggle: bool,
    /// The location when the wait was placed (canonical URL). If it differs from the current
    /// location, the wait is discarded.
    pub location: String,
    /// The full scan being waited for. Only the one issued by `ensure_metadata_scan` after the wait
    /// was placed goes in.
    pub awaiting: Option<JobId>,
}

pub struct Tab {
    pub navigator: Navigator,
    pub list_view: Option<Box<dyn ListViewOperation>>,
    /// The edge to put the cursor on after the next listing (#1408 "continue into the adjacent
    /// folder").
    ///
    /// Crossing the boundary is an asynchronous two-step process, "list the parent, pick the
    /// neighbor, and navigate there", and **the landing point is known only at the moment the
    /// navigation is thrown** (the folder has no contents yet). It is carried over here and used
    /// up exactly once where the listing is fixed (`apply_items_to_pane`).
    ///
    /// It takes priority over `target_name` — the destination of a boundary crossing is not "a
    /// line to look up by name" but "the file at the edge", and a state in which both are
    /// specified is never created.
    pub pending_advance_landing: Option<PendingAdvanceLanding>,
    /// The listing job running in this tab. An identifier so that, when a new navigation is
    /// submitted, the old job gets `request_cancel`, and, at the completion notification, a stale
    /// result is discarded by JobId match.
    pub in_flight_listing: Option<JobId>,
    /// Notes the request path of a listing job as a pair with its `JobId`. When the job panics and
    /// its dedicated completion (`ListDirComplete`) does not arrive, the UI side uses it to build
    /// the failure version (#2646). The receiver decides the destination of the failure display by
    /// "current location == request path", so substituting the current location would overlay the
    /// failure of the navigation target on the folder being displayed. It is a pair so that a
    /// stale value is not misused for another job.
    pub in_flight_listing_path: Option<(JobId, crate::domain::virtual_path::VirtualPath)>,
    /// The file system the listing job runs on, as a pair with its `JobId` (#3058). The rebinding
    /// after a reconnection uses it to tell whether a tab moving into the endpoint is reading the
    /// retired instance (cancel the move) or the current one (leave it alone). Held weakly, so that
    /// a stale note never keeps a released file system alive.
    pub in_flight_listing_fs: Option<(JobId, std::sync::Weak<dyn crate::domain::FileSystem>)>,
    /// The mark of a listing job that continuous path sync (#1432) submitted to this tab. Even on
    /// completion, it is not made the origin of following (making it the origin would let the
    /// followed side chase the opposite side again and go back and forth).
    pub nav_sync_job: Option<NavSyncJob>,
    /// The listing job being displayed progressively (a partial batch is being drawn) (#533). On
    /// receiving a partial, the model is replaced at the first batch whose job_id differs from
    /// this value, and after that items are inserted progressively. Cleared on completion / when a
    /// new navigation is submitted.
    pub streaming_listing: Option<JobId>,
    /// The ID that identifies one tab in visible-range role resolution (RolesUpdater). Issued when
    /// the tab is created.
    pub view_id: ViewId,
    /// The background sort job running (#540 Phase 2b route B). An identifier so that clicking the
    /// column header again does `request_cancel` on the old job, and, at the completion
    /// notification, a stale result is discarded by JobId match.
    pub in_flight_sort: Option<JobId>,
    /// The full metadata scan job running (#1385). When the sort specification includes a metadata
    /// role, it reads the unscanned files of the displayed folder in the background. While one is
    /// in flight, no new scan is submitted (to prevent duplicates), and the completion
    /// notification is adopted only on a JobId match. It is canceled and returned to `None` on the
    /// routes where the list model is replaced by a different one and on the route where the tab
    /// is closed (because a stable ID points to a different item in the new model).
    pub metadata_scan: Option<JobId>,
    /// The pattern mark with a metadata condition that is waiting for the completion of a scan
    /// (#2578). **Its lifetime differs from `metadata_scan`**: it is not discarded by a re-listing
    /// of the same folder (replacement of the model), and is discarded when the location changes,
    /// when the tab is closed, and when another pattern mark is fixed later (see
    /// [`PendingMetadataMark`]).
    pub pending_metadata_mark: Option<PendingMetadataMark>,
    /// The generation of the list (model). Captured when a background sort is submitted, and at
    /// completion staleness is judged by whether it matches. It is incremented when the model
    /// changes during the sort by a file-watch diff or a new listing, so that a stale background
    /// sort result is discarded and falls back to a synchronous re-sort (#540 Phase 2b route B).
    pub sort_generation: u64,
    /// The temporary override of hidden file display (#835) `(canonical_url, show_hidden)`. Search
    /// results (`search://`) cannot be persisted per folder, so the toggle value is held
    /// transiently in this tab. `request_navigation` uses this value only when the canonical URL
    /// of the current path matches this key, and otherwise returns to config resolution (per-folder
    /// → global default → false). Because of the URL key, it automatically expires when navigating
    /// to another folder/another search (no explicit clearing needed). A toggle in an ordinary
    /// folder is persisted to the config, and here it is cleared to `None`.
    pub show_hidden_override: Option<(String, bool)>,
    /// The view settings remembered for the search this tab is showing (#3411). Like
    /// `show_hidden_override` it is keyed by the canonical URL, but it is also discarded
    /// explicitly when a move elsewhere (anything but a refresh) is committed, i.e. when the
    /// listing lands, so that a new search starts with the default view. A move that fails or is
    /// cancelled leaves the tab on the search and keeps it. Never saved to the config.
    pub search_view: Option<SearchViewMemory>,
    /// The name to put the cursor on after the next re-listing (#1049). On a rename commit, the
    /// **name after the rename** is pushed, and the re-listing right after (`navigate_refresh`)
    /// takes it out exactly once and puts it in the restore hint.
    ///
    /// A rename also changes the sort order, so restoring by index would point to a different
    /// file. And the "name after the rename" is known only at the moment the operation is
    /// submitted (the list at completion still shows the old name), so it is carried over here
    /// from submission to the re-listing. A value that remains without being taken out (the
    /// submitted job failed or was canceled, etc.) is consumed by the next re-listing, where the
    /// name is not found and it falls to restoring by index.
    pub select_after_op: Option<String>,
    /// The selection restore hint tied to a submitted listing job (#1049).
    ///
    /// The hint is taken from the display **before the listing is submitted**. The first batch of
    /// streaming (#533) collapses the selection to the first row with `set_model`, so re-reading
    /// from the list at completion would always find the first row.
    pub pending_selection: Option<PendingSelection>,
    /// The name of the row for which in-place editing (#899) should start as soon as it appears in
    /// the list. A pending that only puts the cursor on it without editing
    /// ([`PendingInlineEdit::edit`] is false; smart paste #1367) is also pushed here.
    ///
    /// There are 2 entrances that push, and in both **the target row is not determined until the
    /// submitted asynchronous job lands**:
    ///
    /// - New creation (#884): creation from the "New" template is an asynchronous job, so at
    ///   submission the target row does not exist yet.
    /// - Continuous editing with `Tab` / `Shift+Tab` (#1453): the row already exists, but when the
    ///   committed rename lands, the re-listing / watch diff rebuilds the model, and those routes
    ///   across the board collapse inline editing. Opening it first would be trampled, so the
    ///   neighboring row is pushed here and waits until things settle. Here the row actually
    ///   exists, so **even the real-entity path** is noted (see [`PendingInlineEdit::matches`]).
    ///
    /// In both, at the point where the re-listing after the job completion has finished, the
    /// matching row is selected and editing starts (at the end of
    /// `DirectoryListingController::handle_list_dir_complete`).
    /// [`select_after_op`](Self::select_after_op) cannot substitute: there the real-entity path is
    /// the first candidate, and in creation the original focus row does not disappear, so the
    /// cursor does not move.
    ///
    /// If it does not appear and the navigation moves to another folder, it is discarded
    /// (Push/Back/Forward of `request_navigation`).
    pub pending_inline_rename: Option<PendingInlineEdit>,
    /// Whether the first synchronous listing at startup (`WM_CREATE`) failed (#1956).
    ///
    /// At the time of `WM_CREATE` the destination of the completion notification
    /// (`notifier.set_hwnd`) does not exist yet, and a result thrown to the asynchronous lane is
    /// discarded with `HWND=0`. So only the first listing is done synchronously, but that route has
    /// no [`in_flight_listing`](Self::in_flight_listing), so even on failure it **never reaches**
    /// the `Err` arm of `DirectoryListingController::handle_list_dir_complete` — the password
    /// prompt of an encrypted archive (#1397), the error notification, and the ancestor fallback
    /// of a vanished folder (#552). It used to be swallowed here, so when an archive that needs a
    /// key or an inaccessible folder was specified as the startup location, it looked like an
    /// "empty folder" with neither a prompt nor an error.
    ///
    /// The failure is carried over by this mark, and after the HWND is fixed,
    /// [`NavigationController::retry_failed_initial_listings`] reopens the same location with an
    /// ordinary re-listing (`NavKind::Replace`). It is returned to false once taken out (once at
    /// startup only).
    ///
    /// [`NavigationController::retry_failed_initial_listings`]:
    ///     crate::presentation::windows::window_state::NavigationController::retry_failed_initial_listings
    pub initial_listing_failed: bool,
    /// A background tab (#1418, [`tab_ops::open_path_in_background_tab`]) does not submit a
    /// listing when it is created, so the re-listing at activation
    /// ([`NavigationController::navigate_refresh`]) becomes that tab's first listing. If this mark
    /// is raised, that first listing is submitted with `NavKind::Settle` instead of
    /// `NavKind::Replace`, replacing the staged single history entry of `Tab::new` with the
    /// normalized path, and putting it into the address history, the jump list and the SharePoint
    /// registration (the `Push | Settle` condition of `handle_list_dir_complete`) (#2054). A
    /// `Settle` completion also looks up the remembered cursor position (#1405), which a `Replace`
    /// never does. The tabs restored at startup other than the active one carry the mark too
    /// (`initialization::defer_background_first_listings`, #3054) — without it they landed on `..`
    /// when first shown. It is read in one place,
    /// [`NavigationController::refresh_listing_request`]. **It is lowered only
    /// when the listing succeeds and is fixed** (the `Ok` side of
    /// `DirectoryListingController::handle_list_dir_complete`); both when a Settle request could
    /// not be built (FS unresolved) and when the listing itself failed (NAS outage, permission
    /// error) the mark is left — the next re-listing becomes a retry of the history registration
    /// (PR#2058 review P2).
    ///
    /// [`tab_ops::open_path_in_background_tab`]:
    ///     crate::presentation::keyboard::tab_ops::open_path_in_background_tab
    /// [`NavigationController::navigate_refresh`]:
    ///     crate::presentation::windows::window_state::NavigationController::navigate_refresh
    /// [`NavigationController::refresh_listing_request`]:
    ///     crate::presentation::windows::window_state::NavigationController::refresh_listing_request
    pub deferred_settle: bool,
    /// The location came from a `--new-window` argument whose kind is unknown (#3153,
    /// `StartupTab::file_opens_parent`): it may name a file. Set only together with
    /// [`deferred_settle`](Self::deferred_settle), and its first listing — the `Settle` built by
    /// `NavigationController::refresh_listing_request` — carries
    /// `NavigationRequest::file_opens_parent`, so the worker asks the FS and opens the parent with
    /// the file focused instead. While it is set, the synchronous listing at startup skips the tab
    /// (`DirectoryListingController::apply_initial_listing`): that listing would list a file as a
    /// folder, and a remote one would block `WM_CREATE`. Lowered with `deferred_settle`, only when a
    /// listing succeeds.
    pub file_opens_parent: bool,
    /// The held filter (#1347). A matching word that is kept even when moving to another folder.
    /// If `Some`,
    /// [`OmnibarController::on_model_rebuilt`](crate::presentation::windows::window_state::OmnibarController::on_model_rebuilt)
    /// re-applies it to this list on every rebuild.
    ///
    /// It is not carried over to a new tab ([`Tab::new`]), a duplicate ([`TabSeed`]), the restore
    /// of a closed tab, or a restart (it is temporary state specific to this tab, and outside the
    /// convention of [`TabSeed`] that duplicate/restore carry over only location, history and
    /// display state). It is set only by
    /// [`OmnibarController::hold_current_query`](crate::presentation::windows::window_state::OmnibarController::hold_current_query),
    /// and released only by
    /// [`OmnibarController::release_held_filter`](crate::presentation::windows::window_state::OmnibarController::release_held_filter).
    pub held_filter: Option<String>,
    /// The container of per-tab attributes (#1395). The #1396 tab sets and the #1417 move between
    /// panes carry this struct as a whole. It is not carried over to a duplicate ([`TabSeed`]) —
    /// a lock is a mark meant to "keep this tab from being closed by mistake", and there is no
    /// reason to give the same meaning to a different, duplicated tab.
    pub attrs: TabAttributes,
    /// The mark of the fallback destination to the root, for when a listing that entered the
    /// remembered destination by drive memory (#1350) fails.
    ///
    /// Raised only when [`NavigationController::navigate_to_drive`] submitted a request to the
    /// remembered destination (a location different from `root`). Like
    /// [`pending_advance_landing`](Self::pending_advance_landing), it is checked by job and
    /// discarded on the completion of another job. The `Err` arm of
    /// [`DirectoryListingController::handle_list_dir_complete`] consumes it, and if the memory is
    /// still the value that was tried, deletes it with
    /// [`HistoryManager::forget_drive_dir_if`](crate::application::history_manager::HistoryManager::forget_drive_dir_if)
    /// and then falls back to `root`.
    ///
    /// [`NavigationController::navigate_to_drive`]:
    ///     crate::presentation::windows::window_state::NavigationController::navigate_to_drive
    /// [`DirectoryListingController::handle_list_dir_complete`]:
    ///     crate::presentation::windows::window_state::DirectoryListingController::handle_list_dir_complete
    pub pending_drive_fallback: Option<PendingDriveFallback>,
    /// The cancel mark of the staleness check of the folder-size cache running in this tab
    /// (#2327).
    ///
    /// The check is started every time a listing is fixed, so when the next check of the same tab
    /// is started, the previous one is stopped (so threads that merely wait on a slow NAS do not
    /// pile up).
    /// [`FolderSizeController::begin_stale_check`](crate::presentation::windows::window_state::FolderSizeController::begin_stale_check)
    /// replaces it.
    pub folder_size_check_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

/// The content of [`Tab::nav_sync_job`] (#1432).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavSyncJob {
    /// The listing job that carries the mark. Effective only when it matches the `job_id` of the
    /// completion notification.
    pub job: JobId,
    pub origin: NavSyncJobOrigin,
}

/// The operation that carried a [`NavSyncJob`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavSyncJobOrigin {
    /// Following a move of the opposite pane.
    Follow,
    /// A command between panes (sync, swap, open in the other). On completion (whether it
    /// succeeded or not) the actual locations of both panes become the new base point — taking
    /// them again at the time of the command would make a location that was never reached because
    /// of a failure the base.
    PaneCommand,
}

/// The content of [`Tab::pending_drive_fallback`] (#1350).
#[derive(Debug, Clone)]
pub struct PendingDriveFallback {
    /// The listing job that carries this mark. If it does not match the `job_id` of the
    /// completion notification, it is discarded as stale.
    pub job: JobId,
    /// The drive root to fall back to.
    pub root: VirtualPath,
    /// The target drive letter (passed to `history_manager.forget_drive_dir_if`).
    pub drive: char,
    /// The value of the record used in this entry (exactly the return value of
    /// `HistoryManager::drive_dir`). On failure it is deleted only while the record is still this
    /// value — if another tab updated the record of the same drive during the listing, that is a
    /// new valid record, so it is kept.
    pub remembered: String,
}

/// The container of per-tab attributes (#1395).
///
/// It is separated from the `Tab` body (navigation state, job bindings) because 3 places — the
/// tab bar ([`TabItem`](crate::presentation::components::tab_control::state::TabItem)), the config
/// (`left_locked_tabs` / `right_locked_tabs` of
/// [`WindowConfig`](crate::domain::config::WindowConfig)) and the startup restore
/// ([`StartupTab`](super::startup_tabs::StartupTab)) carry the same shape as it is. Even if fields
/// are added, the carrying side only has to hand over the struct as a whole.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TabAttributes {
    /// Tab lock (#1395). While raised, it rejects closing operations (explicit close, range close,
    /// the automatic close by the dir watcher), and the tab bar draws a padlock icon at the
    /// position of the ×. A navigation the user starts on the spot is diverted to a new tab
    /// (`NavigationController::navigate_to_path` / `dispatch_prepared`). The write entrance is
    /// `tab_ops::set_tab_locked` (except the restore at startup). `tab_ops::transfer_tab` (#1417;
    /// the move between panes) writes it too — a move carries the container of attributes as a
    /// whole, but a duplicate does not.
    pub locked: bool,
}

/// How to point at the row for which in-place editing (#899) should start as soon as it appears in
/// the list ([`Tab::pending_inline_rename`]).
#[derive(Debug, Clone)]
pub struct PendingInlineEdit {
    /// The name of the target. In new creation (#884) there is no row at submission, so this is
    /// all that is known.
    pub name: String,
    /// The real-entity path of the target (#1453). **Rows with the same name can line up in a
    /// cross-FS aggregated listing (`search://` / tags)**, so if it is known, identify by this.
    /// Searching by name alone would find a same-named file of another folder first and start
    /// editing there, and the user would rename a different file thinking it was the neighboring
    /// row.
    pub path: Option<std::path::PathBuf>,
    /// Whether to go as far as in-place editing once the row appears. If false, **only put the
    /// cursor on it** (the created item of smart paste #1367). In creation the original focus row
    /// does not disappear, so [`Tab::select_after_op`], which makes the real-entity path the first
    /// candidate, does not move the cursor — this piggybacks on the wait for the row to appear.
    pub edit: bool,
}

impl PendingInlineEdit {
    /// A target for which only the name is known (new creation, #884).
    pub fn by_name(name: String) -> Self {
        Self {
            name,
            path: None,
            edit: true,
        }
    }

    /// For a target for which only the name is known, put only the cursor on it without editing
    /// (smart paste #1367).
    pub fn focus_by_name(name: String) -> Self {
        Self {
            name,
            path: None,
            edit: false,
        }
    }

    /// A target for which even the real-entity path is known (the destination of `Tab`, #1453).
    pub fn by_item(name: String, path: std::path::PathBuf) -> Self {
        Self {
            name,
            path: Some(path),
            edit: true,
        }
    }

    /// Whether `item` is the row this pending points to. If the path is known it is matched by
    /// path, otherwise by name.
    pub fn matches(&self, item: &crate::domain::file_system::FileItem) -> bool {
        match &self.path {
            Some(path) => item.path == *path,
            None => item.name == self.name,
        }
    }
}

/// The selection restore hint tied to a listing job (#1049). Like `in_flight_listing` /
/// `streaming_listing`, it is bound by job_id so that it is not diverted to the result of another
/// navigation.
#[derive(Debug, Clone)]
pub struct PendingSelection {
    /// The listing job that carries this hint. If it does not match the `job_id` of the
    /// completion / progressive notification, it is discarded as stale.
    pub job: JobId,
    /// The restore destination.
    pub restore: SelectionRestore,
}

/// The landing point of a boundary crossing tied to a listing job (#1408). Bound to job_id in the
/// same form as [`PendingSelection`].
///
/// **Without the binding, it breaks in 2 ways.** When the navigation that was thrown fails (the
/// path cannot be resolved, the listing errors), only the landing point remains, and **the next
/// listing of that tab** (any later navigation, or `F5`) eats it, and the cursor that should have
/// been restored jumps to the file at the edge. Conversely, if a re-listing caused by the old
/// folder's watch is fixed before the navigation lands, that one steals the landing point and the
/// old folder's cursor moves, while the real landing falls to the default and rides on `..`.
#[derive(Debug, Clone, Copy)]
pub struct PendingAdvanceLanding {
    /// The listing job that carries this landing point. If it does not match the `job_id` of the
    /// completion notification, it is discarded as stale.
    pub job: JobId,
    /// The edge of the landing destination.
    pub landing: crate::presentation::windows::window_state::AdvanceLanding,
    /// Who started the boundary crossing (#2015). When the listing of the landing ends in
    /// failure / cancellation, stop the run here if it was the crossing of a slideshow — if not
    /// stopped, `advance_in_progress` keeps seeing this mark and permanently discards every tick
    /// while the display stays at "running".
    pub origin: crate::presentation::windows::window_state::AdvanceOrigin,
}

/// A hint for restoring the display state after a re-listing (#1049 / #1407).
///
/// In addition to the cursor row (real-entity path → name → position), it also carries over the
/// **marks and the scroll position** (#1407). A full listing replaces the whole model with
/// [`ListViewOperation::set_model`], which drops both the checked set and the scroll position, so
/// everything that should be kept is put here and round-tripped.
///
/// **It is taken only by `navigate_refresh` (`NavKind::Replace`)**, so a transition to another
/// folder (Push/Back/Forward) has no hint, and marks structurally cannot be carried over.
///
/// [`ListViewOperation::set_model`]:
///     crate::presentation::components::specs::ListViewOperation::set_model
#[derive(Debug, Clone, Default)]
pub struct SelectionRestore {
    /// The real-entity path of the row to follow. With the name alone, when files with the same
    /// name from other folders line up in search results (`search://`), it would jump to the first
    /// match, so identification is done by this first.
    pub path: Option<std::path::PathBuf>,
    /// The name of the row to follow. It can be looked up again by name even if the sort order
    /// changes. **This is needed for following after a rename** (because the old path vanishes
    /// with the rename).
    pub name: Option<String>,
    /// The position for when the name is not found. If the row vanished by deletion, it points to
    /// the **next row**, which moved up, and if the end vanished, it is clamped to the previous row
    /// (following Explorer).
    pub index: Option<i32>,
    /// The **real-entity paths** of the rows that were marked (checked) before the re-listing
    /// (#1407). If a row with the same path is in the new list as well, it is marked again. The
    /// mark of a vanished item naturally drops because its path is not found.
    ///
    /// Unlike the cursor ([`path`](Self::path) → [`name`](Self::name) →
    /// [`index`](Self::index)), it **has no fallback to the name**. Search results (`search://`)
    /// flatten multiple folders, so restoring by name would also mark same-named files in other
    /// places, and the later deletion / move would target a set wider than intended (PR#1648 review
    /// P2). The mark of a renamed item drops (the narrower side).
    ///
    /// Usually there is no mark at all, so in that case it is left empty without taking anything
    /// (even the scan is skipped).
    pub checked_paths: std::collections::HashSet<std::path::PathBuf>,
    /// The scroll position before the re-listing (px, #1407). `set_model` returns it to 0, so
    /// without restoring, even if the cursor row is right, **the look of the screen changes every
    /// time** (`ensure_visible` scrolls the minimum, so calling it from offset 0 sticks the cursor
    /// row to the bottom edge).
    pub scroll_offset: Option<i32>,
}

impl SelectionRestore {
    /// Takes **the display state `tab` is showing right now** (cursor row, marks, scroll
    /// position, #1049 / #1407 / #1993). A tab that has never been listed (no `list_view`) returns
    /// an empty hint.
    pub(crate) fn capture(tab: &Tab) -> Self {
        let Some(lv) = tab.list_view.as_ref() else {
            return Self::default();
        };
        let index = lv.get_focused_item_index();
        let focused = index.and_then(|i| lv.item_at(i as usize));
        Self {
            path: focused.as_ref().map(|i| i.path.clone()),
            name: focused.map(|i| i.name),
            index,
            // `checked_paths` returns empty without scanning if there is no mark (this is the
            // usual case).
            checked_paths: lv.checked_paths().into_iter().collect(),
            scroll_offset: Some(lv.scroll_offset()),
        }
    }
}

/// Where a [`TabSeed`] comes from (it became two, duplicate and restore, in #1343).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeedOrigin {
    /// Duplicating a tab (#1993). `source_index` is the source tab and the base of the insertion
    /// position (#1994).
    Duplicate {
        /// The index of the source tab. **The base of the insertion position (#1994)**; with the
        /// "next to the active tab" setting, the duplicate goes to the right of this tab.
        ///
        /// The base is the source rather than the active tab because the right-click menu (#1734)
        /// **can be pressed on an inactive tab** — with the active tab as the base, the duplicate
        /// would sprout away from where it was pressed. The insertion destination is aligned with
        /// the convention of this type, which takes location, history and display state from one
        /// source.
        source_index: usize,
    },
    /// Restoring a closed tab (#1343). `index` is the position it was at, and it is put back
    /// there **without going through the setting (#1994)**.
    Reopen {
        /// The display index of the restore destination.
        index: usize,
    },
    /// A transition diverted from a locked tab (#1395). It is inserted **next to the source tab,
    /// like a duplicate** (following `new_tab_position`, #1994), but the location differs from the
    /// source tab — the duplicate's premise "the same location as the tab at `source_index`" (the
    /// debug_assert of `open_path_in_new_tab`) is not applied here.
    Divert {
        /// The origin of the diversion = the index of the locked tab. Used as the base of the
        /// insertion position.
        source_index: usize,
    },
    /// Moving / duplicating a tab between panes (#1417). If `index` is `Some`, **it is inserted
    /// there as it is, without going through the setting** (a drop-target slot is specified). If
    /// `None`, it follows "next to the active tab of the other pane" (`new_tab_position`, #1994),
    /// the same as duplicate and divert — the base of the insertion destination is always the
    /// active tab of the other pane, and unlike `Duplicate`/`Divert` **it does not use the source
    /// tab itself as the base** (it crosses panes, so the meaning of "next to" is on the side of
    /// the other pane, not the source pane).
    Transfer {
        /// The display index of the drop destination. `None` follows the setting.
        index: Option<usize>,
    },
}

/// The state carried over from a duplicated tab, or from one tab before it was closed (#1993 /
/// #1343).
///
/// Location, history and display state are taken together from the source tab, or from **one**
/// tab before it was closed. It is not made separate arguments because the premise of
/// [`Navigator::adopt_history`] — `history[index]` is the same as the current location — is
/// precisely that the three belong to the same tab. If they could be passed separately, a caller
/// could pass a history taken from a different tab, and from then on "Back" would jump to a place
/// unrelated to the current location.
///
/// **The expansion state of the tree is not included.** The tree is one per window
/// (`tree_view_state` of [`WindowState::ui`](super::WindowState)) and not held per tab, so even
/// after a duplicate the same tree is visible — there is nothing to carry over in the first
/// place. It is the same design axis as #1456 saving the expansion state to
/// `window.expanded_tree_nodes` **per window**.
///
/// [`Navigator::adopt_history`]: crate::application::navigator::Navigator::adopt_history
pub struct TabSeed {
    /// Where this seed comes from. How the insertion position is decided changes with it (see
    /// [`SeedOrigin`]).
    pub origin: SeedOrigin,
    /// The navigation history (stack) of the source / before closing.
    pub history: Vec<VirtualPath>,
    /// The current position on that stack. `history[history_index]` matches the current location
    /// of the source / before closing.
    pub history_index: usize,
    /// The display state restored after the listing completes (cursor row, marks, scroll
    /// position).
    pub selection: SelectionRestore,
}

/// The view settings a tab remembers while it keeps showing the same search (#3411).
///
/// Search results (`search://`) have no per-folder key in the config, so a change of sort,
/// grouping, columns, column widths, view mode or icon size would otherwise be reverted by the
/// next re-seed or refresh. These values live only in the tab and are never written to the config
/// file. `key` is the canonical URL of the search; the memory is used only while the tab's current
/// path has the same key, and is dropped when the tab navigates elsewhere. A `None` field means
/// "not changed": the usual resolution applies.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchViewMemory {
    /// The canonical URL of the search this memory belongs to.
    pub key: String,
    pub sort: Option<SortSpec>,
    /// Outer `None` = not set; `Some(None)` = grouping was turned off explicitly.
    pub group_role: Option<Option<SortRole>>,
    pub visible_columns: Option<Vec<ColumnId>>,
    pub column_widths: Option<std::collections::BTreeMap<String, i32>>,
    pub view_mode: Option<ViewMode>,
    pub icon_size: Option<IconSize>,
}

/// The global counter of the `ViewId` issued when a `Tab` is created. To separate the namespaces
/// of LV and TV, the initial value on the ListView side is 1 (the TreeView side has a separate
/// counter).
static NEXT_LV_VIEW_ID: AtomicU64 = AtomicU64::new(1);

fn next_lv_view_id() -> ViewId {
    ViewId(NEXT_LV_VIEW_ID.fetch_add(1, Ordering::Relaxed))
}

/// Stops the staleness check (#2327) of a closed tab. The route that stops at the next check
/// exists only while the tab remains, and the check of a closed tab keeps running on a slow NAS
/// until the stat of each item returns.
impl Drop for Tab {
    fn drop(&mut self) {
        if let Some(cancel) = &self.folder_size_check_cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl Tab {
    /// The remembered search view for `path` (#3411). `Some` only when `path` is a search and
    /// the memory was made for the same search.
    pub fn search_view_for(&self, path: &VirtualPath) -> Option<&SearchViewMemory> {
        path.search_base()?;
        let key = path.to_canonical_url();
        self.search_view.as_ref().filter(|m| m.key == key)
    }

    /// The remembered search view for `path` for writing (#3411). A memory of another search is
    /// replaced by a fresh one. The caller must pass a search path.
    pub fn search_view_mut_for(&mut self, path: &VirtualPath) -> &mut SearchViewMemory {
        let key = path.to_canonical_url();
        if self.search_view.as_ref().is_none_or(|m| m.key != key) {
            self.search_view = Some(SearchViewMemory {
                key,
                ..SearchViewMemory::default()
            });
        }
        self.search_view.as_mut().expect("just ensured")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        start_path: VirtualPath,
        fs: Arc<dyn FileSystem>,
        shell_fs: Arc<dyn FileSystem>,
        cloud_fs: Arc<CloudFileSystems>,
        auth_services: Arc<AuthServices>,
        sftp_connections: Arc<SftpConnections>,
        ftp_connections: Arc<FtpConnections>,
        webdav_connections: Arc<WebDavConnections>,
        s3_connections: Arc<S3Connections>,
        seafile_connections: Arc<SeafileConnections>,
        mega_connections: Arc<MegaConnections>,
        wpd_devices: Arc<WpdDevices>,
        factory: Box<dyn ArchiveFileSystemFactory>,
        providers: Vec<Arc<dyn ArchiveProvider>>,
    ) -> Self {
        let navigator = Navigator::new(
            fs,
            shell_fs,
            cloud_fs,
            auth_services,
            sftp_connections,
            ftp_connections,
            webdav_connections,
            s3_connections,
            seafile_connections,
            mega_connections,
            wpd_devices,
            factory,
            providers,
            start_path,
        );
        Self {
            navigator,
            list_view: None,
            pending_advance_landing: None,
            in_flight_listing: None,
            in_flight_listing_path: None,
            in_flight_listing_fs: None,
            nav_sync_job: None,
            streaming_listing: None,
            view_id: next_lv_view_id(),
            in_flight_sort: None,
            metadata_scan: None,
            pending_metadata_mark: None,
            sort_generation: 0,
            show_hidden_override: None,
            search_view: None,
            select_after_op: None,
            pending_selection: None,
            pending_inline_rename: None,
            initial_listing_failed: false,
            deferred_settle: false,
            file_opens_parent: false,
            held_filter: None,
            attrs: TabAttributes::default(),
            pending_drive_fallback: None,
            folder_size_check_cancel: None,
        }
    }

    /// Records that the list (model) changed (#540 Phase 2b route B). If a background sort is
    /// running, its result is discarded at completion as stale. Called on a new listing and on a
    /// file-watch diff.
    pub fn bump_sort_generation(&mut self) {
        self.sort_generation = self.sort_generation.wrapping_add(1);
    }

    /// The name shown on the tab.
    ///
    /// Bidirectional control characters are expanded into the spelling `<U+202E>` (#1987). The tab
    /// band is a narrow surface where only a few names line up, so if one name is reversed it
    /// **drags in even the characters of the neighboring tab** and the layout breaks. What decides
    /// where a navigation goes is the path held by `navigator`, not this string, so expanding does
    /// not change the destination.
    pub fn get_name(&self) -> String {
        // The home/section nodes (#656) use the same fixed localized names as the tree (with the
        // shell's display name, home would become the user name and mismatch).
        let raw =
            crate::presentation::utils::section_display_name(self.navigator.get_current_path())
                .unwrap_or_else(|| self.navigator.get_display_name());
        crate::domain::suspicious_name::display_safe(&raw).into_owned()
    }
}
