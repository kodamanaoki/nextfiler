use crate::application::auth_services::AuthServices;
use crate::application::navigator::CloudFileSystems;
use crate::application::roles_updater::ViewId;
use crate::application::tab_decoration_manager::TabDecorationManager;
use crate::domain::FileSystem;
use crate::domain::archive_provider::{ArchiveFileSystemFactory, ArchiveProvider};
use crate::domain::config::NewTabPosition;
use crate::domain::tag::TagColor;
use crate::domain::virtual_path::{VirtualPath, same_location};
use crate::infrastructure::ftp_filesystem::FtpConnections;
use crate::infrastructure::mega_filesystem::MegaConnections;
use crate::infrastructure::s3_filesystem::S3Connections;
use crate::infrastructure::seafile_filesystem::SeafileConnections;
use crate::infrastructure::sftp_filesystem::SftpConnections;
use crate::infrastructure::webdav_filesystem::WebDavConnections;
use crate::infrastructure::wpd_filesystem::WpdDevices;
use crate::presentation::components::specs::TabControlOperation;
use crate::presentation::components::tab_control::drag::follow_index;
use crate::presentation::icon_helper;
use crate::presentation::windows::window_state::tab::{Tab, TabAttributes};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The chain of tabs opened in succession "next to the active tab" (#1994).
///
/// `anchor` is the active tab at the time the chain started, and `last` is the tab inserted
/// most recently. **Holding two is the point** — with `last` alone, opening a tab after moving to
/// another tab would insert it continuing the previous chain (a tab would sprout at a place
/// unrelated to where the user is working).
#[derive(Debug, Clone, Copy)]
struct AdjacentAnchor {
    anchor: ViewId,
    last: ViewId,
}

/// Decides the insertion position for "next to the active tab" (#1994). It returns the index to
/// pass to [`Pane::add_tab_at`]. `from` is the base tab it was opened from (the `anchor` of
/// [`Pane::add_tab_positioned`]).
///
/// Simply inserting at `from + 1` every time makes **the order reverse the opening order when
/// middle-clicking repeatedly** (the "next" setting of DOpus does this). So it remembers the tab
/// inserted most recently (`chain.1`) and continues to its right — "only the first one goes
/// next to it, and the rest go to its right". The chain is **not split by entry point**, so tabs
/// opened from the same tab line up in the order they were opened even if foreground,
/// background and duplicated ones are mixed.
///
/// The chain is **restarted if any one of the following breaks** (back to `from + 1`). Each
/// means "the user's working position moved / the scaffolding of the chain is gone":
///
/// - The base tab at the time the chain started is not the current base tab (opened from
///   another place).
/// - The tab inserted most recently no longer exists (it was closed).
/// - The tab inserted most recently was moved **before** the base tab (the drag reordering of
///   #901). Continuing as is would make the new tab sprout to the left of the base tab.
///
/// This function re-fetches both `ViewId`s every time, so [`Pane::remove_tab`] /
/// [`Pane::move_tab`] need no cleanup of the chain.
pub(crate) fn adjacent_insert_index(
    view_ids: &[ViewId],
    from: usize,
    chain: Option<(ViewId, ViewId)>,
) -> usize {
    let restart = (from + 1).min(view_ids.len());
    let Some((chain_anchor, last)) = chain else {
        return restart;
    };
    if view_ids.get(from) != Some(&chain_anchor) {
        return restart;
    }
    match view_ids.iter().position(|id| *id == last) {
        Some(pos) if pos >= from => pos + 1,
        _ => restart,
    }
}

/// The identity of a pane (#1343). The pane number
/// (the index of
/// [`PaneManager::panes`](crate::presentation::windows::window_state::pane_manager::PaneManager::panes))
/// is not an identity: if the left pane is collapsed, the right pane is promoted to 0, and if
/// the panes are rebuilt from 1 pane to 2 panes, a different pane uses the same number 1. It is
/// issued at creation and never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaneId(pub u64);

static NEXT_PANE_ID: AtomicU64 = AtomicU64::new(1);

fn next_pane_id() -> PaneId {
    PaneId(NEXT_PANE_ID.fetch_add(1, Ordering::Relaxed))
}

pub struct Pane {
    /// The identity of the pane (#1343). The pane number can point to a different pane after the
    /// left pane is promoted or the panes are rebuilt, so this is used to judge the identity in
    /// the closed-tab history (`ClosedTab::pane_id`).
    pub id: PaneId,
    pub tabs: Vec<Tab>,
    /// The displayed tab. **It is private to gather the writes in one place** (#1992). Read it
    /// through [`active_tab_index`](Self::active_tab_index) and write it through
    /// [`set_active_tab_index`](Self::set_active_tab_index) — the latter updates
    /// [`activation_history`](Self::activation_history), so with a public field an "activation
    /// that is not recorded in the history" would silently be born.
    active_tab_index: usize,
    /// The order in which tabs became active in this pane ([`Tab::view_id`] in oldest-first order,
    /// **the end being the current active tab**). The only way out is
    /// [`activation_history_recent_first`](Self::activation_history_recent_first), and its readers
    /// are listed in the doc there (the landing after a close #1992 and the tab list #1392).
    ///
    /// It is held by view_id rather than index because the numbers move on reordering
    /// ([`move_tab`](Self::move_tab)) and removal ([`remove_tab`](Self::remove_tab)). The same
    /// view_id appears only once (it is moved to the end at each re-activation), so the length
    /// never exceeds the number of tabs.
    ///
    /// State within the session only; not saved to the config.
    activation_history: Vec<ViewId>,
    /// The chain for when **background tabs are opened in succession** with "next to the active
    /// tab" (#1994). [`add_tab_positioned`](Self::add_tab_positioned) updates it only for a
    /// background tab, and [`adjacent_insert_index`] is the one place that reads it.
    ///
    /// It has no cleanup for removal and reordering because [`adjacent_insert_index`] **re-fetches
    /// the two `ViewId`s every time to confirm the chain holds** (if it has broken, the chain is
    /// restarted).
    ///
    /// State within the session only; not saved to the config.
    adjacent_anchor: Option<AdjacentAnchor>,
    pub tab_control: Option<Box<dyn TabControlOperation>>,
    /// The Home screen (#681). **One per pane**; it is visible only while `home://` is displayed,
    /// overlapping the same rectangle as the list view. It is not held per tab because the
    /// content of Home is decided not by the tab but by "the current environment" (the drive
    /// layout, Pinned, Recent) and does not vary between tabs.
    pub home_view: Option<crate::presentation::components::home_view::HomeView>,
    pub fs: Arc<dyn FileSystem>,
    pub shell_fs: Arc<dyn FileSystem>,
    pub cloud_fs: Arc<CloudFileSystems>,
    pub auth_services: Arc<AuthServices>,
    pub sftp_connections: Arc<SftpConnections>,
    pub ftp_connections: Arc<FtpConnections>,
    pub webdav_connections: Arc<WebDavConnections>,
    pub s3_connections: Arc<S3Connections>,
    pub seafile_connections: Arc<SeafileConnections>,
    pub mega_connections: Arc<MegaConnections>,
    pub wpd_devices: Arc<WpdDevices>,
    pub archive_factory: Arc<dyn ArchiveFileSystemFactory>,
    pub archive_providers: Vec<Arc<dyn ArchiveProvider>>,
    /// The tab colors and custom names (#1437). The key is the canonical URL of the path the tab
    /// has open ([`VirtualPath::to_canonical_url`]). [`tab_caption`](Self::tab_caption) and
    /// [`tab_color`](Self::tab_color) look them up here.
    pub tab_decorations: Arc<TabDecorationManager>,
}

impl Pane {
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
        tab_decorations: Arc<TabDecorationManager>,
    ) -> Self {
        let initial_tab = Tab::new(
            start_path,
            fs.clone(),
            shell_fs.clone(),
            cloud_fs.clone(),
            auth_services.clone(),
            sftp_connections.clone(),
            ftp_connections.clone(),
            webdav_connections.clone(),
            s3_connections.clone(),
            seafile_connections.clone(),
            mega_connections.clone(),
            wpd_devices.clone(),
            factory.clone_box(),
            providers.clone(),
        );
        let initial_view_id = initial_tab.view_id;
        Self {
            id: next_pane_id(),
            tabs: vec![initial_tab],
            active_tab_index: 0,
            activation_history: vec![initial_view_id],
            adjacent_anchor: None,
            tab_control: None,
            home_view: None,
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
            archive_factory: Arc::from(factory),
            archive_providers: providers,
            tab_decorations,
        }
    }

    /// The index of the displayed tab.
    pub fn active_tab_index(&self) -> usize {
        self.active_tab_index
    }

    /// Makes the tab at `index` the displayed tab and records it in the activation history
    /// (#1992).
    ///
    /// **It does not move the selection of the tab bar (`TCM_SETCURSEL`).** Some callers have no
    /// tab bar (the pane construction at startup), and some have already aligned the tab bar for
    /// another reason.
    ///
    /// An out-of-range index is ignored (the history does not move either). Passing the same
    /// index again does not change the order of the history — it only moves what is already at
    /// the end to the end.
    pub fn set_active_tab_index(&mut self, index: usize) {
        let Some(view_id) = self.tabs.get(index).map(|tab| tab.view_id) else {
            return;
        };
        self.active_tab_index = index;
        self.note_activation(view_id);
    }

    /// Sets the active tab on restoring at startup (#1992).
    /// Unlike [`set_active_tab_index`](Self::set_active_tab_index), it **collapses the activation
    /// history to that one tab**.
    ///
    /// [`Pane::new`](Self::new) pushes the first tab into the history as "displayed", but in a
    /// restore the first tab is replaced by the tab at `active_index` **without ever appearing on
    /// screen**. If it were left as is, the first time the active tab is closed right after
    /// startup, "the tab that was active just before" ([`CloseTabFocus::Recent`]) would point to
    /// **the first tab that was never displayed in this session** — the more tabs there are, the
    /// more it looks like a jump to a position that is neither adjacent nor at the end.
    ///
    /// After collapsing, the history has 1 entry, so closing then makes `Recent` fall back to the
    /// rule of [`CloseTabFocus::Right`] (no tab remains in the history).
    ///
    /// [`CloseTabFocus::Recent`]: crate::domain::config::CloseTabFocus::Recent
    /// [`CloseTabFocus::Right`]: crate::domain::config::CloseTabFocus::Right
    pub fn restore_active_tab_index(&mut self, index: usize) {
        self.set_active_tab_index(index);
        let active = self.tabs[self.active_tab_index].view_id;
        self.activation_history.clear();
        self.activation_history.push(active);
    }

    /// Moves `view_id` to the end of the activation history (without duplicating it).
    fn note_activation(&mut self, view_id: ViewId) {
        self.activation_history.retain(|&id| id != view_id);
        self.activation_history.push(view_id);
    }

    /// Returns the activation history in **most-recent-first order** (the first is the current
    /// active tab).
    ///
    /// Readers: 2 uses in 3 places:
    ///
    /// - The landing after a tab is closed,
    ///   [`CloseTabFocus::Recent`](crate::domain::config::CloseTabFocus::Recent) (#1992). Two
    ///   routes pass this sequence to `tab_ops::next_active_after_close`:
    ///   `PaneLifecycleController::close_tab`, which closes one tab by a click on the tab bar, and
    ///   `tab_ops::close_tabs`, where all the other routes (the command / key, the bulk close of
    ///   the tab bar's context menu, the automatic close of #1991) merge.
    /// - The "last active order" of the tab list popup (`window_state::tab_list`, #1392).
    pub fn activation_history_recent_first(&self) -> impl Iterator<Item = ViewId> + '_ {
        self.activation_history.iter().rev().copied()
    }

    pub fn active_tab(&self) -> &Tab {
        &self.tabs[self.active_tab_index]
    }

    pub fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab_index]
    }

    pub fn get_current_path(&self) -> &VirtualPath {
        self.active_tab().navigator.get_current_path()
    }

    pub fn get_current_fs(&self) -> Arc<dyn FileSystem> {
        self.active_tab().navigator.get_current_fs()
    }

    /// Returns the (path, display name) pairs of the selected items. The display name is
    /// `FileItem.name` and not a `file_name()` derived from the path, so the real name is kept
    /// even on an FS where the path and the display name differ, like `gdrive://{id}` of Google
    /// Drive.
    ///
    /// The rule for the target (including the exclusion of `..`) is the same as
    /// [`get_selected_file_items`](Self::get_selected_file_items) — it is derived from the same
    /// function.
    pub fn get_selected_items(&self) -> Vec<(PathBuf, String)> {
        self.get_selected_file_items()
            .into_iter()
            .map(|item| (item.path, item.name))
            .collect()
    }

    pub fn get_selected_paths(&self) -> Vec<PathBuf> {
        self.get_selected_items()
            .into_iter()
            .map(|(path, _)| path)
            .collect()
    }

    /// Returns the complete [`FileItem`]s of the selected items (#939). They include attributes
    /// and modified time, so they are used to collect the targets of the bulk change of
    /// attributes / timestamps and to capture the old values. When nothing is selected, it falls
    /// back to the one focused row.
    ///
    /// **It does not return `..`
    /// ([`FileType::ParentDir`](crate::domain::FileType::ParentDir))** (#1274). The `FileItem` of
    /// `..` has **the parent folder itself as its path** (synthesized in
    /// `local_filesystem/query.rs`), so an operation it is passed to would target the parent
    /// folder rather than the current one (compress would make the whole parent an archive, and
    /// the rename dialog would rename the parent folder). `..` cannot be chosen by checking, but
    /// the fallback above picks up a state where `..` has the focus, so it is dropped here.
    ///
    /// **It is dropped in this one central place.** When a guard was placed at each entry point,
    /// the miss recurred every time an entry point was added (delete #862 / duplicate #1103 /
    /// properties #1113 / batch rename #935 were handled individually, and compress and the
    /// rename dialog were left out = #1274). No caller wants `..` as a target — "open" and "up"
    /// look at `NavigationController::get_focused_item`, not here, so they are unaffected.
    ///
    /// Whether a command is **enabled** follows the same rule (`CommandContext::has_target` does
    /// not count `..` under the cursor, #3049), so a command that would receive nothing here is
    /// dimmed rather than left to do nothing.
    pub fn get_selected_file_items(&self) -> Vec<crate::domain::FileItem> {
        // Check for emptiness **before** dropping `..` (if only `..` is marked and it falls back
        // to the cursor row, a result that used to be empty would change).
        let mut items = self.marked_rows_including_parent_dir();
        if items.is_empty()
            && let Some(lv) = &self.active_tab().list_view
            && let Some(index) = lv.get_focused_item_index()
            && let Some(item) = lv.item_at(index as usize)
        {
            items.push(item);
        }
        items.retain(|item| item.file_type != crate::domain::FileType::ParentDir);
        items
    }

    /// Returns each item with the scanned metadata (#2578) of the list model attached, selected
    /// in **the same way and the same order** as
    /// [`get_selected_file_items`](Self::get_selected_file_items). The value is cloned from
    /// `metadata_at` of the list model. When it cannot be obtained (no model, or a model that
    /// holds no value), it is `Unscanned`. The tag auto-assignment rules and the `when` of user
    /// commands use it to evaluate the metadata conditions of the selected items.
    pub fn get_selected_file_items_with_metadata(
        &self,
    ) -> Vec<(
        crate::domain::FileItem,
        crate::application::item_model::MetadataKey,
    )> {
        use crate::application::item_model::MetadataKey;
        let mut rows = self.marked_rows_with_metadata_including_parent_dir();
        if rows.is_empty()
            && let Some(lv) = &self.active_tab().list_view
            && let Some(index) = lv.get_focused_item_index()
            && let Some(item) = lv.item_at(index as usize)
        {
            let metadata = lv
                .metadata_at(index as usize)
                .unwrap_or(MetadataKey::Unscanned);
            rows.push((item, metadata));
        }
        rows.retain(|(item, _)| item.file_type != crate::domain::FileType::ParentDir);
        rows
    }

    /// The version of [`get_marked_file_items`](Self::get_marked_file_items) with the scanned
    /// metadata (#2578) attached. The tags of the Details tab use it to look up the values of all
    /// marks.
    pub fn get_marked_file_items_with_metadata(
        &self,
    ) -> Vec<(
        crate::domain::FileItem,
        crate::application::item_model::MetadataKey,
    )> {
        let mut rows = self.marked_rows_with_metadata_including_parent_dir();
        rows.retain(|(item, _)| item.file_type != crate::domain::FileType::ParentDir);
        rows
    }

    /// Returns only the marked (checked) [`FileItem`]s in list order. The version of
    /// [`get_selected_file_items`](Self::get_selected_file_items) that **does not fall back to the
    /// cursor row** (`..` is likewise excluded).
    ///
    /// The target selection of the diff (#1382) has to distinguish "0 marks" from "only the
    /// cursor" (to allow the combination of 1 mark and the cursor of the opposite pane).
    ///
    /// [`FileItem`]: crate::domain::FileItem
    pub fn get_marked_file_items(&self) -> Vec<crate::domain::FileItem> {
        let mut items = self.marked_rows_including_parent_dir();
        items.retain(|item| item.file_type != crate::domain::FileType::ParentDir);
        items
    }

    /// In the same walk as
    /// [`marked_rows_including_parent_dir`](Self::marked_rows_including_parent_dir), attaches to
    /// each row the scanned metadata of the list model (`Unscanned` if it cannot be obtained)
    /// (#2578).
    fn marked_rows_with_metadata_including_parent_dir(
        &self,
    ) -> Vec<(
        crate::domain::FileItem,
        crate::application::item_model::MetadataKey,
    )> {
        use crate::application::item_model::MetadataKey;
        let mut rows = Vec::new();
        if let Some(lv) = &self.active_tab().list_view {
            let count = lv.get_item_count();
            for i in 0..count {
                if lv.is_selected(i)
                    && let Some(item) = lv.item_at(i as usize)
                {
                    let metadata = lv.metadata_at(i as usize).unwrap_or(MetadataKey::Unscanned);
                    rows.push((item, metadata));
                }
            }
        }
        rows
    }

    /// Returns the marked rows in list order (without dropping `..`). The walk shared by the two
    /// above.
    fn marked_rows_including_parent_dir(&self) -> Vec<crate::domain::FileItem> {
        let mut items = Vec::new();
        if let Some(lv) = &self.active_tab().list_view {
            let count = lv.get_item_count();
            for i in 0..count {
                if lv.is_selected(i)
                    && let Some(item) = lv.item_at(i as usize)
                {
                    items.push(item);
                }
            }
        }
        items
    }

    /// Returns the folders displayed in the list, in list order (`..` is not included).
    ///
    /// The auto-sorting (#1368) uses it to take the candidates of the sorting destination. It
    /// looks at **the displayed rows only** — folders hidden by the instant filter and the like
    /// do not become candidates (nothing is silently carried to a place that is not on screen).
    /// It reads only the rows the list already holds and does not touch the FS.
    pub fn listed_folders(&self) -> Vec<crate::domain::FileItem> {
        let Some(lv) = &self.active_tab().list_view else {
            return Vec::new();
        };
        (0..lv.get_item_count())
            .filter_map(|i| lv.item_at(i as usize))
            .filter(|item| item.is_dir())
            .collect()
    }

    /// When the operation target is **exactly one folder**, returns its [`FileItem`] (#1501).
    ///
    /// [`FileItem`]: crate::domain::FileItem
    ///
    /// The target is decided by the same rule as [`Self::get_selected_file_items`] (if the
    /// checked set is empty it falls back to the focused row, and `..` is not a target), but it
    /// **does not scan all rows**. "Is the target exactly one folder?" is queried by
    /// `CommandContext`, which is rebuilt every time the selection moves (the hot path of #1266),
    /// so going through `get_selected_file_items` on a list of 100,000 items would run a clone of
    /// a `FileItem` for every row on each keystroke.
    ///
    /// **The decision and the execution share this one place.** If the dimming
    /// (`needs_paste_into_folder`) and the execution
    /// (`FileOperationController::handle_paste_into_folder`) counted separately, then when only
    /// one side's rule changed, "it can be pressed but nothing happens" / "it could run but cannot
    /// be pressed" would arise (the pattern of #1753).
    ///
    /// `..` is excluded by kind — `ParentDir` is not `Directory`, so a state where the focus is
    /// merely on `..` naturally gives `None` (the same result as the `retain` of
    /// `get_selected_file_items`).
    pub fn single_selected_folder(&self) -> Option<crate::domain::FileItem> {
        let lv = self.active_tab().list_view.as_ref()?;
        let index = if lv.has_any_checked() {
            // With 2 or more checks the destination is not fixed to one (`None`).
            lv.single_checked_index()?
        } else {
            usize::try_from(lv.get_focused_item_index()?).ok()?
        };
        let item = lv.item_at(index)?;
        (item.file_type == crate::domain::FileType::Directory).then_some(item)
    }

    pub fn get_focused_index(&self) -> Option<i32> {
        self.active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index())
    }

    pub fn sync_tabs(&mut self) {
        if self.tab_control.is_none() {
            return;
        }
        // Build the headings first (`tab_caption` borrows `&self`, so do it before borrowing the
        // tab bar mutably).
        let rows: Vec<_> = self
            .tabs
            .iter()
            .map(|tab| {
                (
                    icon_helper::get_tab_icon(tab.navigator.get_current_path()),
                    self.tab_caption(tab),
                    self.tab_color(tab),
                    tab.attrs.locked,
                )
            })
            .collect();
        let active = self.active_tab_index;
        if let Some(tc) = self.tab_control.as_mut() {
            for (i, (icon, caption, color, locked)) in rows.into_iter().enumerate() {
                tc.insert_tab(i, &caption, Some(icon));
                // `insert_tab` always inserts unlocked. On the startup route that attaches the tab
                // bar later (`main_window_initializer` / switching to 2 panes), this is the only
                // place that can pass the restored lock (#1395). For the same reason, the coloring
                // (#1437) also reaches the tab bar only here.
                tc.set_tab_locked(i, locked);
                tc.set_tab_color(i, color);
            }
            tc.set_current_sel(active);
        }
    }

    /// The name to show in the tab bar (#1437). Returns the custom name (`TabDecorationManager`)
    /// if there is one (after neutralizing suspicious control characters), otherwise the folder
    /// name.
    pub fn tab_caption(&self, tab: &Tab) -> String {
        self.custom_caption(tab.navigator.get_current_path())
            .unwrap_or_else(|| tab.get_name())
    }

    /// Returns the custom name attached to location `path` (#1437), with suspicious control
    /// characters neutralized. `None` if unregistered. The part shared so that an open tab
    /// ([`tab_caption`](Self::tab_caption)) and the "closed tab" rows of the tab list (#2301)
    /// look it up by the same rule.
    pub fn custom_caption(&self, path: &VirtualPath) -> Option<String> {
        self.tab_decorations
            .get(&path.to_canonical_url())
            .and_then(|decoration| decoration.label)
            .map(|label| crate::domain::suspicious_name::display_safe(&label).into_owned())
    }

    /// The tab coloring (#1437). `None` if nothing is registered in `TabDecorationManager`.
    fn tab_color(&self, tab: &Tab) -> Option<TagColor> {
        let key = tab.navigator.get_current_path().to_canonical_url();
        self.tab_decorations.get(&key).and_then(|d| d.color)
    }

    /// When the decoration (color, custom name, #1437) of path `key` (canonical URL) changes,
    /// reflects it only to the tabs that **currently have** that path open.
    ///
    /// Only when `text_changed` is true is the caption string rewritten (there is no need to
    /// build [`tab_caption`](Self::tab_caption) and call `set_item_text` every time for a
    /// color-only change). Tabs with a different key are not touched — if the tab bar heading were
    /// rebuilt in a way equivalent to [`get_display_name`] (an FS query), the UI would freeze on
    /// an unrelated tab that has an unreachable NAS open (the same reason as the doc of
    /// [`relabel_tab_for_locale`](Self::relabel_tab_for_locale)).
    pub fn apply_decoration(&mut self, key: &str, text_changed: bool) {
        for i in 0..self.tabs.len() {
            if !same_location(
                &self.tabs[i].navigator.get_current_path().to_canonical_url(),
                key,
            ) {
                continue;
            }
            let color = self.tab_color(&self.tabs[i]);
            let caption = if text_changed {
                Some(self.tab_caption(&self.tabs[i]))
            } else {
                None
            };
            if let Some(tc) = self.tab_control.as_mut() {
                tc.set_tab_color(i, color);
                if let Some(caption) = caption {
                    tc.set_item_text(i, &caption);
                }
            }
        }
    }

    /// Reflects the "loading" display of each tab to the bar (#679).
    ///
    /// The source is
    /// [`Tab::in_flight_listing`](crate::presentation::windows::window_state::Tab::in_flight_listing).
    /// **Call it after submitting a listing job and after dropping the flag on completion.** All
    /// tabs are pushed every time because passing only the one that changed would make the caller
    /// carry indices around, which leaves room for a mismatch with tabs being added, removed or
    /// reordered (#901). The bar redraws only when a value changes, so a no-op call is cheap.
    pub fn sync_tab_loading(&mut self) {
        if let Some(tc) = self.tab_control.as_mut() {
            for (i, tab) in self.tabs.iter().enumerate() {
                tc.set_tab_loading(i, tab.in_flight_listing.is_some());
            }
        }
    }

    /// Reflects the lock display (#1395) of each tab to the tab bar.
    ///
    /// The source is `locked` of
    /// [`Tab::attrs`](crate::presentation::windows::window_state::Tab::attrs). For the same
    /// reason as [`sync_tab_loading`](Self::sync_tab_loading), all tabs are pushed every time
    /// (passing only the one that changed would require carrying indices around, which leaves
    /// room for a mismatch with additions, removals and reordering). The bar redraws only when a
    /// value changes, so a no-op call is cheap.
    ///
    /// The caller is the write entry of the lock (`tab_ops::set_tab_locked`). The restore at
    /// startup creates the tabs while there is no tab bar yet, so [`sync_tabs`](Self::sync_tabs),
    /// when the tab bar is attached, pushes the attributes in rather than this. A new tab is always
    /// created unlocked and the initial value on the tab bar side is also unlocked, so the
    /// ordinary `add_tab`/`add_tab_at` agree without calling this.
    pub fn sync_tab_locks(&mut self) {
        if let Some(tc) = self.tab_control.as_mut() {
            for (i, tab) in self.tabs.iter().enumerate() {
                tc.set_tab_locked(i, tab.attrs.locked);
            }
        }
    }

    /// Rebuilds the heading (name and icon) of the tab at `index` from the current location. **It
    /// does not move the selection.**
    ///
    /// Normally it is enough to update only the active tab when a listing completes, but on the
    /// route that **resets a background tab that had an invalidated connection open to Home on
    /// the spot** (#1593), no listing is involved and the heading keeps pointing at the old
    /// connection destination. The selection is not moved because this route touches a background
    /// tab (calling `set_current_sel` would switch the tab).
    pub fn refresh_tab_label(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        // Without a tab bar there is nothing to update, so the icon is not fetched: it is a shell
        // call whose handle nobody would take over (it leaked). A pane gets its tab bar later
        // during startup and `sync_tabs` then builds every heading, icon included. Unit tests
        // reach this route on threads with no COM apartment, where the shell call is what
        // crashed them (#3176).
        if self.tab_control.is_none() {
            return;
        }
        let name = self.tab_caption(tab);
        let color = self.tab_color(tab);
        let icon = icon_helper::get_tab_icon(tab.navigator.get_current_path());
        if let Some(tc) = self.tab_control.as_mut() {
            tc.set_item_text(index, &name);
            tc.set_tab_icon(index, icon);
            tc.set_tab_color(index, color);
        }
    }

    /// Reloads the heading of the tab at `index` **for a locale switch** (#1675).
    ///
    /// Unlike [`refresh_tab_label`](Self::refresh_tab_label), it rewrites only the string, without
    /// touching the icon, and **only for tabs that have a section heading (`home://` etc.)
    /// open**. What changes with the language is only that heading; a folder tab shows the folder
    /// name and does not change.
    ///
    /// It is not made to rebuild everything uniformly "even what does not change" because of the
    /// cost — composing the heading (`Navigator::get_display_name`) queries the FS for the
    /// display name, and the icon calls `SHGetFileInfoW` on the real path. Both run on the UI
    /// thread, so **with even one tab open on a disconnected drive or an unreachable NAS, the app
    /// freezes the moment the language is changed**.
    pub fn relabel_tab_for_locale(&mut self, index: usize) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        // A tab with a custom name (#1437) does not change with the locale, so do nothing.
        let key = tab.navigator.get_current_path().to_canonical_url();
        if self
            .tab_decorations
            .get(&key)
            .is_some_and(|d| d.label.is_some())
        {
            return;
        }
        // Only tabs that have a section heading (`home://` etc.) open are targeted. Folder tabs
        // do not change with the language, so they are left alone.
        if crate::presentation::utils::section_display_name(tab.navigator.get_current_path())
            .is_none()
        {
            return;
        }
        let name = self.tab_caption(tab);
        if let Some(tc) = self.tab_control.as_mut() {
            tc.set_item_text(index, &name);
        }
    }

    pub fn update_active_tab_text(&mut self) {
        let index = self.active_tab_index;
        self.refresh_tab_label(index);
        if let Some(tc) = self.tab_control.as_mut() {
            tc.set_current_sel(index);
        }
    }

    /// Adds a tab **to the end**.
    ///
    /// **The tab restore at startup (#1472) uses this one.** It does not go through the setting
    /// for the insertion position (#1994), so the saved order comes back as it was — applying
    /// "next to the active tab" to a restore would break the previous order. Routes that should
    /// follow the setting use [`add_tab_positioned`](Self::add_tab_positioned).
    pub fn add_tab(&mut self, path: VirtualPath) -> usize {
        self.add_tab_at(path, self.tabs.len())
    }

    /// Inserts a tab at `index`. An out-of-range `index` is rounded to the end. It returns **the
    /// position where it actually went in**.
    ///
    /// **Every route that creates a tab merges here** (both [`add_tab`](Self::add_tab) and
    /// [`add_tab_positioned`](Self::add_tab_positioned) delegate here). This is to keep the
    /// reflection to the tab bar and the following of the number in one place; if written
    /// separately, one of them would drop the shift of
    /// [`active_tab_index`](Self::active_tab_index).
    ///
    /// The active tab **follows by positional relationship, not by index** — if the insertion is
    /// before the displayed tab, its number shifts back by 1. If this is skipped, the displayed
    /// list stays as it is while a different tab is drawn as selected (the same form as
    /// [`move_tab`](Self::move_tab)). The selection of the tab bar (`selected_index`) is shifted by
    /// `TabControlOperation::insert_tab` by the same rule, so `set_current_sel` is not called from
    /// here.
    pub fn add_tab_at(&mut self, path: VirtualPath, index: usize) -> usize {
        let new_tab = Tab::new(
            path,
            self.fs.clone(),
            self.shell_fs.clone(),
            self.cloud_fs.clone(),
            self.auth_services.clone(),
            self.sftp_connections.clone(),
            self.ftp_connections.clone(),
            self.webdav_connections.clone(),
            self.s3_connections.clone(),
            self.seafile_connections.clone(),
            self.mega_connections.clone(),
            self.wpd_devices.clone(),
            self.archive_factory.clone_box(),
            self.archive_providers.clone(),
        );
        let new_index = index.min(self.tabs.len());
        self.tabs.insert(new_index, new_tab);
        // The newborn tab is not active yet (there are the background tabs of #1418). It is put
        // in the history only when `set_active_tab_index` actually switches.
        if new_index <= self.active_tab_index {
            self.active_tab_index += 1;
        }

        if self.tab_control.is_some() {
            let icon = icon_helper::get_tab_icon(self.tabs[new_index].navigator.get_current_path());
            let caption = self.tab_caption(&self.tabs[new_index]);
            let color = self.tab_color(&self.tabs[new_index]);
            if let Some(tc) = self.tab_control.as_mut() {
                tc.insert_tab(new_index, &caption, Some(icon));
                tc.set_tab_color(new_index, color);
            }
        }
        new_index
    }

    /// Inserts a tab at the position following the setting (#1994). **The only place that holds
    /// the rule for the insertion position**, shared by the route that opens in the foreground
    /// (`NavigationController::open_path_in_new_tab`) and the background tab
    /// (`tab_ops::open_path_in_background_tab`).
    ///
    /// `anchor` is the base regarded as **"opened from that tab"** ("next" means its right
    /// neighbor). Most routes pass the active tab, but **duplicating a tab (#1993) passes the tab
    /// that was clicked** — the right-click menu can be pressed on an inactive tab, so with the
    /// active tab as the base the duplicate would sprout away from where it was clicked. The
    /// insertion destination is aligned with the convention of #1993, which takes the location,
    /// history and display state from the clicked tab.
    ///
    /// **The chain ([`adjacent_insert_index`]) is not split by entry point.** A time inserted with
    /// `Adjacent` always updates "the tab last opened from `anchor`" — if any route only reads the
    /// chain and does not update it, the tab opened next from the same `anchor` goes **to the left
    /// of the previously opened tab**, and the reversed order that #1994 was meant to eliminate
    /// comes right back (self-review high). A route that opens in the foreground moves to the
    /// opened tab, so the next `anchor` does not match the base of the chain and the chain
    /// naturally restarts.
    pub fn add_tab_positioned(
        &mut self,
        path: VirtualPath,
        position: NewTabPosition,
        anchor: usize,
    ) -> usize {
        let anchor = anchor.min(self.tabs.len() - 1);
        let index = match position {
            NewTabPosition::End => self.tabs.len(),
            NewTabPosition::Adjacent => {
                let view_ids: Vec<ViewId> = self.tabs.iter().map(|tab| tab.view_id).collect();
                adjacent_insert_index(
                    &view_ids,
                    anchor,
                    self.adjacent_anchor.as_ref().map(|a| (a.anchor, a.last)),
                )
            }
        };
        let anchor_view = self.tabs[anchor].view_id;
        let inserted = self.add_tab_at(path, index);
        if position == NewTabPosition::Adjacent {
            self.adjacent_anchor = Some(AdjacentAnchor {
                anchor: anchor_view,
                last: self.tabs[inserted].view_id,
            });
        }
        inserted
    }

    /// Removes the tab at `index`. The last remaining tab is not removed (returns `false`).
    ///
    /// # Handling of the active tab (#1992)
    ///
    /// What this does is **only the clamping of the range**, and it writes nothing to the
    /// activation history. Choosing the landing is the responsibility of the callers
    /// (`tab_ops::close_tabs` and `PaneLifecycleController::close_tab`); both settle the landing
    /// by view_id **before the removal** and set it with
    /// [`set_active_tab_index`](Self::set_active_tab_index) after the removal.
    ///
    /// The history is not written by the clamping because the bulk close removes one tab at a
    /// time in descending order — if an intermediate clamping were put in the history, **a tab
    /// that was never displayed** would cut in at the head of "the tab that was active just
    /// before".
    ///
    /// **Production callers go through
    /// [`PaneManager::remove_tab`](crate::presentation::windows::window_state::pane_manager::PaneManager::remove_tab)**
    /// (the closed-tab history #1343 is recorded there). A route that calls this directly is not
    /// recorded.
    pub fn remove_tab(&mut self, index: usize) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }

        let removed = self.tabs.remove(index);
        // Drop the removed tab from the history too (#1992). Leaving it looks harmless because the
        // same view_id never appears again, but the history would keep growing beyond the number
        // of tabs.
        self.activation_history.retain(|&id| id != removed.view_id);
        if let Some(tc) = self.tab_control.as_mut() {
            tc.delete_tab(index);
        }

        if self.active_tab_index >= self.tabs.len() {
            self.active_tab_index = self.tabs.len() - 1;
        }

        if let Some(tc) = self.tab_control.as_mut() {
            tc.set_current_sel(self.active_tab_index);
        }
        true
    }

    /// Moves a tab from `from` to `to` (drag reordering, #901). Returns `true` if it actually
    /// moved.
    ///
    /// `to` is the insertion position in **the sequence after `from` is removed** (the same
    /// convention as `Vec::remove` followed by `Vec::insert`). It is the value the tab bar passes
    /// as the drop destination.
    ///
    /// The active tab **follows by identity**, not by index. If
    /// [`active_tab_index`](Self::active_tab_index) were left in place on a reorder, the displayed
    /// list would stay as it is while a different tab is drawn as selected, and later operations
    /// would disagree.
    pub fn move_tab(&mut self, from: usize, to: usize) -> bool {
        let len = self.tabs.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        // The displayed tab does not change (only the number moves), so the activation history is
        // left alone — the history is held by view_id, and the identity does not move on a
        // reorder (#1992).
        self.active_tab_index = follow_index(self.active_tab_index, from, to);

        if let Some(tc) = self.tab_control.as_mut() {
            tc.move_tab(from, to);
            tc.set_current_sel(self.active_tab_index);
        }
        true
    }

    pub fn switch_tab(&mut self, index: usize) {
        if index < self.tabs.len() {
            self.set_active_tab_index(index);
            if let Some(tc) = self.tab_control.as_mut() {
                tc.set_current_sel(self.active_tab_index);
            }
        }
    }

    pub fn get_tab_paths(&self) -> Vec<String> {
        self.tabs.iter().map(Self::tab_path_string).collect()
    }

    /// Returns the same conversion as [`get_tab_paths`](Self::get_tab_paths) with the
    /// [`TabAttributes`] of each tab attached (#1395). The entry for the saving side
    /// (`LayoutController::save_config` → `compute_pane_save_fields`) to handle the lock paired
    /// with the path.
    pub fn get_tab_paths_with_attrs(&self) -> Vec<(String, TabAttributes)> {
        self.tabs
            .iter()
            .map(|t| (Self::tab_path_string(t), t.attrs))
            .collect()
    }

    fn tab_path_string(t: &Tab) -> String {
        let path = t.navigator.get_current_path();
        match path {
            VirtualPath::Archive { archive_path, .. } => archive_path
                .outermost_physical_path()
                .map(|p| {
                    p.parent()
                        .map(|pp| pp.to_string_lossy().to_string())
                        .unwrap_or_else(|| p.to_string_lossy().to_string())
                })
                .unwrap_or_default(),
            _ => path.to_string_lossy(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::archive_provider::ArchiveProvider;

    use crate::tests::mocks::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    fn create_dummy_pane() -> Pane {
        create_dummy_pane_with_fs().0
    }

    /// Returns the same Pane as [`create_dummy_pane`], together with the injected FSs. To match
    /// the resolution target of `get_current_fs()` by **reference identity**, it hands the local
    /// FS and the shell FS to the caller (#894). The two are separate instances, so a mix-up can
    /// be told apart with `Arc::ptr_eq`.
    fn create_dummy_pane_with_fs() -> (Pane, Arc<dyn FileSystem>, Arc<dyn FileSystem>) {
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let shell_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let cloud_fs = Arc::new(CloudFileSystems::new());
        let auth_services = Arc::new(AuthServices::new());
        let factory = Box::new(MockFactory);
        let providers = vec![Arc::new(MockArchiveProvider) as Arc<dyn ArchiveProvider>];
        let pane = Pane::new(
            VirtualPath::from_physical(PathBuf::from("C:\\")),
            fs.clone(),
            shell_fs.clone(),
            cloud_fs,
            auth_services,
            SftpConnections::for_test(),
            FtpConnections::for_test(),
            WebDavConnections::for_test(),
            S3Connections::for_test(),
            crate::infrastructure::seafile_filesystem::SeafileConnections::for_test(),
            crate::infrastructure::mega_filesystem::MegaConnections::for_test(),
            crate::infrastructure::wpd_filesystem::WpdDevices::for_test(),
            factory,
            providers,
            Arc::new(TabDecorationManager::new()),
        );
        (pane, fs, shell_fs)
    }

    /// **A pane without a tab bar fetches no tab icon when a label is refreshed** (#3176). The
    /// fetch is a shell call whose handle nobody takes over, and the tests that sweep or rebind
    /// background tabs reached it on threads with no COM apartment, where parallel calls let COM
    /// unload `thumbcache.dll` under another test's call. A test build's `get_tab_icon` no longer
    /// calls the shell, so this counts the calls rather than relying on that.
    #[test]
    fn refreshing_a_label_without_a_tab_bar_fetches_no_icon() {
        let mut pane = create_dummy_pane();
        assert!(pane.tab_control.is_none());
        let before = crate::presentation::icon_helper::tab_icon_fetches_for_test();

        pane.refresh_tab_label(0);
        pane.update_active_tab_text();

        assert_eq!(
            crate::presentation::icon_helper::tab_icon_fetches_for_test(),
            before,
            "no shell call without a tab bar"
        );
    }

    #[test]
    fn test_sync_tabs() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls: Arc<Mutex<Vec<String>>> = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        pane.sync_tabs();

        let calls = calls.lock().unwrap();
        // Initial tab is created in Pane::new
        assert!(calls.iter().any(|c: &String| c.starts_with("insert_tab(0")));
        assert!(
            calls
                .iter()
                .any(|c: &String| c.contains("set_current_sel(0)"))
        );
    }

    /// A tab with a custom name (#1437) writes that name to the tab bar instead of the folder name.
    #[test]
    fn caption_prefers_decoration_label() {
        let pane = create_dummy_pane();
        let key = pane.get_current_path().to_canonical_url();
        pane.tab_decorations
            .set_label(&key, Some("お気に入り".to_string()));

        let caption = pane.tab_caption(pane.active_tab());
        assert_eq!(caption, "お気に入り");
    }

    /// `sync_tabs` pushes `set_tab_color` with the color into a colored tab (#1437).
    /// At startup the tab bar is attached later, so the color reaches it only here (the same
    /// pattern as #1395).
    #[test]
    fn sync_tabs_pushes_decoration_color() {
        let mut pane = create_dummy_pane();
        let key = pane.get_current_path().to_canonical_url();
        pane.tab_decorations.set_color(&key, Some(TagColor::Red));

        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        pane.sync_tabs();

        let calls = calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|c: &String| c == &format!("set_tab_color(0, {:?})", Some(TagColor::Red))),
            "set_tab_color was not called for the colored tab: {calls:?}"
        );
    }

    /// `apply_decoration` touches only the tabs whose canonical URL matches. It fails if
    /// `set_item_text` / `set_tab_color` is called on an unrelated tab.
    #[test]
    fn apply_decoration_touches_only_matching_tabs() {
        let mut pane = create_dummy_pane();
        let target_key = pane.get_current_path().to_canonical_url();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        calls.lock().unwrap().clear();

        pane.tab_decorations
            .set_label(&target_key, Some("Custom".to_string()));
        pane.tab_decorations
            .set_color(&target_key, Some(TagColor::Blue));
        pane.apply_decoration(&target_key, true);

        let calls = calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|c: &String| c.starts_with("set_item_text(0")),
            "set_item_text was not called on the matching tab (0): {calls:?}"
        );
        assert!(
            !calls.iter().any(|c: &String| c.contains("(1,")),
            "must not be called on the unrelated tab (1): {calls:?}"
        );
    }

    /// `apply_decoration` matches a key that differs only in letter case as the same location
    /// (#2302).
    #[test]
    fn apply_decoration_matches_other_case() {
        let mut pane = create_dummy_pane();
        let other_case_key = VirtualPath::from_physical(PathBuf::from("c:\\")).to_canonical_url();

        pane.tab_decorations
            .set_color(&other_case_key, Some(TagColor::Red));
        pane.apply_decoration(&other_case_key, false);

        assert_eq!(pane.tab_color(&pane.tabs[0]), Some(TagColor::Red));
    }

    /// With `text_changed = false`, `apply_decoration` does not rewrite the caption (calling
    /// `set_item_text` every time for a color-only change would not be cheap).
    #[test]
    fn apply_decoration_color_only_does_not_rewrite_text() {
        let mut pane = create_dummy_pane();
        let key = pane.get_current_path().to_canonical_url();

        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        calls.lock().unwrap().clear();

        pane.tab_decorations.set_color(&key, Some(TagColor::Green));
        pane.apply_decoration(&key, false);

        let calls = calls.lock().unwrap();
        assert!(
            !calls
                .iter()
                .any(|c: &String| c.starts_with("set_item_text")),
            "set_item_text must not be called with text_changed=false: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c: &String| c == &format!("set_tab_color(0, {:?})", Some(TagColor::Green))),
            "set_tab_color must be called: {calls:?}"
        );
    }

    /// A section tab with a custom name (#1437) is not rewritten by the reload for a locale
    /// switch.
    #[test]
    fn locale_relabel_keeps_custom_label() {
        let mut pane = create_dummy_pane();
        let home = VirtualPath::from_string("home://");
        let index = pane.add_tab(home.clone());
        let key = home.to_canonical_url();
        pane.tab_decorations
            .set_label(&key, Some("My Home".to_string()));

        let mock_tc = Box::new(MockTabControl::new());
        let calls = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        calls.lock().unwrap().clear();

        pane.relabel_tab_for_locale(index);

        let calls = calls.lock().unwrap();
        assert!(
            !calls
                .iter()
                .any(|c: &String| c.starts_with(&format!("set_item_text({index}"))),
            "a tab with a custom name must not be rewritten by the locale reload: {calls:?}"
        );
    }

    /// Only a tab that is being listed raises the spinner (#679), and it drops on completion.
    #[test]
    fn sync_tab_loading_mirrors_in_flight_listing() {
        use crate::application::job_manager::JobId;

        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let loading = mock_tc.loading.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        // Only the second tab is being listed.
        pane.tabs[1].in_flight_listing = Some(JobId::from_raw(1));
        pane.sync_tab_loading();
        assert_eq!(*loading.lock().unwrap(), vec![false, true]);

        // When it completes and in-flight drops, the spinner disappears too.
        pane.tabs[1].in_flight_listing = None;
        pane.sync_tab_loading();
        assert_eq!(*loading.lock().unwrap(), vec![false, false]);
    }

    /// The loading mark is attached to the **tab**, not to the index (#679). If it did not follow
    /// a reorder (#901), a tab that has stopped would keep spinning.
    #[test]
    fn the_loading_mark_follows_the_tab_through_a_reorder() {
        use crate::application::job_manager::JobId;

        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let loading = mock_tc.loading.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("E:\\")));

        pane.tabs[2].in_flight_listing = Some(JobId::from_raw(1));
        pane.sync_tab_loading();
        assert_eq!(*loading.lock().unwrap(), vec![false, false, true]);

        // Move the last to the first. The mark on the bar side moves together.
        pane.move_tab(2, 0);
        assert_eq!(*loading.lock().unwrap(), vec![true, false, false]);
    }

    #[test]
    fn test_add_tab_updates_control() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls: Arc<Mutex<Vec<String>>> = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        calls.lock().unwrap().clear();

        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        let calls = calls.lock().unwrap();
        // Index 1 (second tab)
        assert!(calls.iter().any(|c: &String| c.starts_with("insert_tab(1")));
    }

    #[test]
    fn test_remove_tab_updates_control() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls: Arc<Mutex<Vec<String>>> = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();

        // Add a second tab so we can remove one
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        // Clear history to focus on remove_tab
        calls.lock().unwrap().clear();

        // Remove the first tab (index 0)
        let removed = pane.remove_tab(0);
        assert!(removed);

        let calls = calls.lock().unwrap();
        assert!(calls.iter().any(|c: &String| c.contains("delete_tab(0)")));
        // Should update selection
        assert!(calls.iter().any(|c: &String| c.contains("set_current_sel")));
    }

    #[test]
    fn test_update_active_tab_text() {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let calls: Arc<Mutex<Vec<String>>> = mock_tc.calls.clone();
        pane.tab_control = Some(mock_tc);

        pane.update_active_tab_text();

        let calls = calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|c: &String| c.starts_with("set_item_text(0"))
        );
        assert!(
            calls
                .iter()
                .any(|c: &String| c.contains("set_current_sel(0)"))
        );
    }

    #[test]
    fn test_get_selected_paths() {
        let mut pane = create_dummy_pane();
        let mock_lv = Box::new(MockListView::new());

        // Single source (#625): supply the items through the model.
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use crate::presentation::components::specs::ListViewOperation;
        let items = vec![
            FileItem::new(
                "item1".to_string(),
                PathBuf::from("C:\\item1"),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new(
                "item2".to_string(),
                PathBuf::from("C:\\item2"),
                FileType::File,
                0,
                None,
                0,
            ),
        ];
        // set_model resets the selection state, so call it before setting the checks.
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        mock_lv.checked_indices.lock().unwrap().push(1); // Select item at index 1

        pane.active_tab_mut().list_view = Some(mock_lv);

        let paths = pane.get_selected_paths();

        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], PathBuf::from("C:\\item2"));
    }

    /// Sets up a list with `..` first and one plain file (the shape right after opening a
    /// folder). The `FileItem` of `..` has **the parent folder itself as its path**, as in the
    /// implementation (`local_filesystem/query.rs`) — if it were a relative path named `..`
    /// here, a failure to drop it would look harmless.
    #[allow(clippy::type_complexity)]
    fn attach_parent_dir_listing(
        pane: &mut Pane,
    ) -> (
        Arc<std::sync::Mutex<Option<i32>>>,
        Arc<std::sync::Mutex<Vec<i32>>>,
    ) {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use crate::presentation::components::specs::ListViewOperation;

        let mock_lv = Box::new(MockListView::new());
        let focused = mock_lv.selected_index.clone();
        let checked = mock_lv.checked_indices.clone();
        let items = vec![
            FileItem::new(
                "..".to_string(),
                PathBuf::from("C:\\parent"),
                FileType::ParentDir,
                0,
                None,
                0,
            ),
            FileItem::new(
                "item1".to_string(),
                PathBuf::from("C:\\parent\\current\\item1"),
                FileType::File,
                0,
                None,
                0,
            ),
        ];
        // set_model resets the selection state, so call it before setting the checks.
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        pane.active_tab_mut().list_view = Some(mock_lv);
        (focused, checked)
    }

    /// When the focus is merely on `..` (0 checks), the operation target is empty (#1274).
    ///
    /// If the fallback to the focused row when the checks are empty picked up `..` as it is, its
    /// path is **the parent folder itself**, so compress would make the whole parent an archive
    /// and the rename dialog would rename the parent folder. All 3 accessors are checked because
    /// which one is used differs by entry point.
    #[test]
    fn selection_excludes_the_parent_dir_entry_on_focus_fallback() {
        let mut pane = create_dummy_pane();
        let (focused, _checked) = attach_parent_dir_listing(&mut pane);
        *focused.lock().unwrap() = Some(0);

        assert!(
            pane.get_selected_file_items().is_empty(),
            "`..` must not be an operation target"
        );
        assert!(pane.get_selected_items().is_empty());
        assert!(pane.get_selected_paths().is_empty());

        // Control: if a plain row has the focus, the fallback works as before.
        *focused.lock().unwrap() = Some(1);
        assert_eq!(
            pane.get_selected_paths(),
            vec![PathBuf::from("C:\\parent\\current\\item1")]
        );
    }

    /// The status bar's "N selected" (`selection_summary`) counts the same number as the
    /// operation targets (#2424). If the mock's summary had no branch for the checked set (always
    /// counting the focused row), it would give 0 for "1 mark, focus on `..`" and fail. The rules
    /// of the real view are guarded by `item_list_view::selection_ops::tests`.
    #[test]
    fn selection_summary_counts_the_same_items_as_the_operation_targets() {
        let mut pane = create_dummy_pane();
        let (focused, checked) = attach_parent_dir_listing(&mut pane);
        let summary_count = |pane: &Pane| {
            pane.active_tab()
                .list_view
                .as_ref()
                .expect("no list")
                .selection_summary()
                .count
        };

        for (focus, marks, expected) in [
            (Some(1), vec![], 1),  // no marks → the cursor row
            (Some(0), vec![], 0),  // no marks, cursor on `..` → not counted
            (Some(0), vec![1], 1), // 1 mark → the mark, not the cursor (`..`)
            (Some(1), vec![0], 0), // only `..` is marked → 0, no fallback
        ] {
            *focused.lock().unwrap() = focus;
            *checked.lock().unwrap() = marks.clone();
            assert_eq!(
                pane.get_selected_file_items().len(),
                expected,
                "operation target focus={focus:?} marks={marks:?}"
            );
            assert_eq!(
                summary_count(&pane),
                expected,
                "summary focus={focus:?} marks={marks:?}"
            );
        }
    }

    /// Even if `..` is mixed into the checked set, it is dropped (#1274).
    ///
    /// The real view's `select_all` / `toggle_selection` exclude `..`, but if the ground for the
    /// exclusion is "it cannot be checked", it would silently pass when selection routes are
    /// added.
    #[test]
    fn selection_excludes_the_parent_dir_entry_even_when_checked() {
        let mut pane = create_dummy_pane();
        let (_focused, checked) = attach_parent_dir_listing(&mut pane);
        // The checked set of `MockListView` is a raw sequence of display indices. Mix `..` in.
        *checked.lock().unwrap() = vec![0, 1];

        assert_eq!(
            pane.get_selected_paths(),
            vec![PathBuf::from("C:\\parent\\current\\item1")],
            "only `..` should be dropped and the ordinary selection should remain"
        );
    }

    /// Sets up a list with `..` first, 2 folders and 1 file (#1501).
    /// The indices are `0=..` / `1=dirA` / `2=dirB` / `3=file.txt`.
    #[allow(clippy::type_complexity)]
    fn attach_folders_and_file_listing(
        pane: &mut Pane,
    ) -> (
        Arc<std::sync::Mutex<Option<i32>>>,
        Arc<std::sync::Mutex<Vec<i32>>>,
    ) {
        use crate::application::item_model::FileItemModel;
        use crate::domain::{FileItem, FileType};
        use crate::presentation::components::specs::ListViewOperation;

        let mock_lv = Box::new(MockListView::new());
        let focused = mock_lv.selected_index.clone();
        let checked = mock_lv.checked_indices.clone();
        let items = vec![
            FileItem::new(
                "..".to_string(),
                PathBuf::from("C:\\parent"),
                FileType::ParentDir,
                0,
                None,
                0,
            ),
            FileItem::new(
                "dirA".to_string(),
                PathBuf::from("C:\\parent\\current\\dirA"),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "dirB".to_string(),
                PathBuf::from("C:\\parent\\current\\dirB"),
                FileType::Directory,
                0,
                None,
                0,
            ),
            FileItem::new(
                "file.txt".to_string(),
                PathBuf::from("C:\\parent\\current\\file.txt"),
                FileType::File,
                0,
                None,
                0,
            ),
        ];
        // set_model resets the selection state, so call it before setting the checks.
        mock_lv.set_model(Box::new(FileItemModel::new(items)));
        pane.active_tab_mut().list_view = Some(mock_lv);
        (focused, checked)
    }

    /// "Is the target exactly one folder?" is answered by **the same rule** as
    /// `get_selected_file_items` (#1501).
    ///
    /// It is a separate implementation that avoids the scan, so if the rules drift, the dimming
    /// and the execution would disagree on the target. Here the two are matched against the same
    /// input so that a drift fails the test.
    #[test]
    fn a_single_selected_folder_follows_the_same_rule_as_the_selection() {
        let mut pane = create_dummy_pane();
        let (focused, checked) = attach_folders_and_file_listing(&mut pane);

        for (why, focus, checks, expected) in [
            ("1 check, a folder", None, vec![1], Some("dirA")),
            ("1 check, a file", None, vec![3], None),
            ("2 checks", None, vec![1, 2], None),
            (
                "0 checks, cursor on a folder",
                Some(2),
                vec![],
                Some("dirB"),
            ),
            ("0 checks, cursor on a file", Some(3), vec![], None),
            ("0 checks, cursor on `..`", Some(0), vec![], None),
            ("0 checks, no cursor either", None, vec![], None),
            // With checks, the cursor is not looked at (the same priority as
            // `get_selected_file_items`).
            (
                "1 check, cursor on another row",
                Some(3),
                vec![2],
                Some("dirB"),
            ),
        ] {
            *focused.lock().unwrap() = focus;
            *checked.lock().unwrap() = checks;

            let got = pane.single_selected_folder();
            assert_eq!(
                got.as_ref().map(|i| i.name.as_str()),
                expected,
                "{why}: returned a different folder than expected"
            );

            // How the targets are collected is canonical in the one central place
            // (`get_selected_file_items`). If this answers "one folder", that one should return
            // the same one.
            let items = pane.get_selected_file_items();
            match got {
                Some(folder) => {
                    assert_eq!(
                        items.len(),
                        1,
                        "{why}: count differs from the central collection"
                    );
                    assert_eq!(
                        items[0].path, folder.path,
                        "{why}: the target itself differs"
                    );
                }
                None => assert!(
                    items.len() != 1 || items[0].file_type != crate::domain::FileType::Directory,
                    "{why}: the central collection returns one folder but this gave `None`"
                ),
            }
        }
    }

    #[test]
    fn test_get_tab_paths() {
        let mut pane = create_dummy_pane();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        let paths = pane.get_tab_paths();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], "file:///C:/");
        assert_eq!(paths[1], "file:///D:/");
    }

    #[test]
    fn test_get_tab_paths_archive_returns_parent_dir() {
        let mut pane = create_dummy_pane();
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(
                    "C:\\docs\\archive.zip",
                ))),
                internal_path: PathBuf::from("folder\\sub"),
            });

        let paths = pane.get_tab_paths();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], "C:\\docs");
    }

    #[test]
    fn test_get_tab_paths_archive_root_returns_parent_dir() {
        let mut pane = create_dummy_pane();
        pane.active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\archive.zip"))),
                internal_path: PathBuf::new(),
            });

        let paths = pane.get_tab_paths();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], "C:\\");
    }
    #[test]
    fn test_switch_tab_updates_active_path() {
        let mut pane = create_dummy_pane(); // Initial tab is C:\
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));

        // Initial active tab is 0 (C:\)
        assert_eq!(pane.active_tab_index, 0);
        assert_eq!(pane.get_current_path().address_bar_path(), "C:\\");

        // Switch to tab 1 (D:\)
        pane.switch_tab(1);
        assert_eq!(pane.active_tab_index, 1);
        assert_eq!(pane.get_current_path().address_bar_path(), "D:\\");
    }

    /// The order and selection that the mock tab bar shows (a peephole returned by
    /// [`pane_with_three_tabs`]).
    struct BarView {
        tabs: Arc<Mutex<Vec<String>>>,
        selected: Arc<Mutex<usize>>,
        /// The display state of the tab lock (#1395).
        locked: Arc<Mutex<Vec<bool>>>,
    }

    /// A pane with 3 tabs (`C:\` / `D:\` / `E:\`) connected to a mock tab bar.
    fn pane_with_three_tabs() -> (Pane, BarView) {
        let mut pane = create_dummy_pane(); // the initial tab is C:\
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("E:\\")));

        let mut mock_tc = Box::new(MockTabControl::new());
        let tabs = mock_tc.tabs.clone();
        let sel = mock_tc.current_sel.clone();
        let locked = mock_tc.locked.clone();
        // The order of the bar is 1:1 with the model. It does not go through `sync_tabs` (that
        // fetches the icon and the display name from the shell, so the "order" we want to see
        // here would depend on the display names of the drives).
        for (i, drive) in ["C", "D", "E"].iter().enumerate() {
            mock_tc.insert_tab(i, drive, None);
        }
        pane.tab_control = Some(mock_tc);
        (
            pane,
            BarView {
                tabs,
                selected: sel,
                locked,
            },
        )
    }

    fn tab_drives(pane: &Pane) -> Vec<String> {
        pane.tabs
            .iter()
            .map(|t| t.navigator.get_current_path().address_bar_path())
            .collect()
    }

    /// If the grabbed tab itself is active, the active tab goes along to the destination (#901).
    ///
    /// If `active_tab_index` were left in place, a different tab would be drawn as selected
    /// although the content of the list has not moved. The acceptance criterion "the active tab
    /// and the displayed content are maintained after a reorder" is here.
    #[test]
    fn test_move_tab_active_follows_the_dragged_tab() {
        let (mut pane, bar) = pane_with_three_tabs();
        pane.switch_tab(0); // make C:\ active

        assert!(pane.move_tab(0, 2), "first tab to the end");

        assert_eq!(tab_drives(&pane), vec!["D:\\", "E:\\", "C:\\"]);
        assert_eq!(pane.active_tab_index, 2);
        assert_eq!(
            pane.get_current_path().address_bar_path(),
            "C:\\",
            "the content of the active tab does not change"
        );
        // The order and selection of the bar also match the model.
        assert_eq!(*bar.tabs.lock().unwrap(), vec!["D", "E", "C"]);
        assert_eq!(*bar.selected.lock().unwrap(), 2);
    }

    /// If the tab that was overtaken by the grabbed tab is active, the active index shifts and
    /// follows (#901).
    #[test]
    fn test_move_tab_active_bystander_shifts() {
        let (mut pane, bar) = pane_with_three_tabs();
        pane.switch_tab(1); // make D:\ active

        // Move the last E:\ to the first → [E, C, D]. D shifts from 1 to 2.
        assert!(pane.move_tab(2, 0));

        assert_eq!(tab_drives(&pane), vec!["E:\\", "C:\\", "D:\\"]);
        assert_eq!(pane.active_tab_index, 2);
        assert_eq!(pane.get_current_path().address_bar_path(), "D:\\");
        assert_eq!(*bar.tabs.lock().unwrap(), vec!["E", "C", "D"]);
        assert_eq!(*bar.selected.lock().unwrap(), 2);
    }

    /// The restore at startup (#1395) puts the lock on the tab before the tab bar is attached. If
    /// `sync_tabs`, when the tab bar is attached later, does not deliver that lock to the tab bar,
    /// no padlock appears and the × looks pressable, yet pressing it is rejected with "This tab is
    /// locked and can't be closed." (because `insert_tab` always inserts unlocked).
    #[test]
    fn sync_tabs_pushes_restored_locks_to_the_bar() {
        let mut pane = create_dummy_pane(); // the initial tab is C:\
        pane.add_tab(VirtualPath::from_physical(PathBuf::from("D:\\")));
        pane.tabs[1].attrs.locked = true;

        let mock_tc = Box::new(MockTabControl::new());
        let locked = mock_tc.locked.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();

        assert_eq!(*locked.lock().unwrap(), vec![false, true]);
    }

    /// The lock mark (#1395) does not move to another tab on a reorder. It checks that both
    /// `Tab::attrs` (the model side) and `TabItem.locked` (the tab bar side, observed through the
    /// mock) stay attached to the same tab after the move.
    #[test]
    fn move_tab_carries_locked_flag() {
        let (mut pane, bar) = pane_with_three_tabs();
        // Lock D:\ (index 1).
        pane.tabs[1].attrs.locked = true;
        if let Some(tc) = pane.tab_control.as_mut() {
            tc.set_tab_locked(1, true);
        }

        // Move the first C:\ to the end → [D, E, C]. The lock stays on D and moves to the
        // first (index 0).
        assert!(pane.move_tab(0, 2));

        assert_eq!(tab_drives(&pane), vec!["D:\\", "E:\\", "C:\\"]);
        assert!(pane.tabs[0].attrs.locked, "the lock of D:\\ did not remain");
        assert!(!pane.tabs[1].attrs.locked, "E:\\ became locked");
        assert!(!pane.tabs[2].attrs.locked, "C:\\ became locked");
        assert_eq!(*bar.locked.lock().unwrap(), vec![true, false, false]);
    }

    /// A specification that does not move does nothing and returns `false` (the bar is not told
    /// either).
    #[test]
    fn test_move_tab_rejects_no_op_and_out_of_range() {
        let (mut pane, bar) = pane_with_three_tabs();
        let before = tab_drives(&pane);

        assert!(!pane.move_tab(1, 1), "same position");
        assert!(!pane.move_tab(3, 0), "nonexistent source");
        assert!(!pane.move_tab(0, 3), "nonexistent destination");

        assert_eq!(tab_drives(&pane), before);
        assert_eq!(*bar.tabs.lock().unwrap(), vec!["C", "D", "E"]);
        assert_eq!(pane.active_tab_index, 0);
    }

    /// `get_current_fs()` returns **the FS corresponding to the current location of the active
    /// tab**.
    ///
    /// The old test (#894), which only called it, stayed green both for a regression that always
    /// returns the local FS and for one that returns the FS of an inactive tab. It pins down
    /// "which FS" by reference identity.
    #[test]
    fn test_get_current_fs_follows_active_tab() {
        let (mut pane, local_fs, shell_fs) = create_dummy_pane_with_fs();

        // The initial tab is Physical `C:\` = the injected local FS itself (not the shell FS).
        assert!(
            Arc::ptr_eq(&pane.get_current_fs(), &local_fs),
            "the local FS is returned for a tab with a physical path"
        );
        assert!(!Arc::ptr_eq(&pane.get_current_fs(), &shell_fs));

        // A tab that opens inside an archive gets another FS made by the factory (#1199).
        pane.add_tab(VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\archive.zip"))),
            internal_path: PathBuf::new(),
        });
        pane.switch_tab(1);
        let archive_fs = pane.get_current_fs();
        assert!(
            !Arc::ptr_eq(&archive_fs, &local_fs),
            "the local FS must not be returned for an archive tab"
        );

        // Switching the tab back returns to the local FS = it follows the active tab.
        pane.switch_tab(0);
        assert!(Arc::ptr_eq(&pane.get_current_fs(), &local_fs));
        // The FS of a tab that became inactive is kept as it is (not recreated).
        pane.switch_tab(1);
        assert!(Arc::ptr_eq(&pane.get_current_fs(), &archive_fs));
    }

    /// The activation history grows **only when switching**, and choosing the same tab many times
    /// does not duplicate it (#1992).
    ///
    /// "The tab that was active just before" is decided by this order alone, so the order itself
    /// is checked. The expectation is in **most-recent-first order**
    /// (`activation_history_recent_first`), with the current active tab first.
    #[test]
    fn the_activation_history_orders_tabs_by_when_they_were_last_shown() {
        let mut pane = create_dummy_pane();
        for name in [r"D:\one", r"D:\two", r"D:\three"] {
            pane.add_tab(VirtualPath::from_physical(PathBuf::from(name)));
        }
        let ids: Vec<_> = pane.tabs.iter().map(|tab| tab.view_id).collect();

        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            vec![ids[0]],
            "a tab that was merely born is not in the history (the background tabs of #1418)"
        );

        pane.switch_tab(2);
        pane.switch_tab(1);
        pane.switch_tab(1); // the same tab once more: no duplicate
        pane.switch_tab(3);

        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            vec![ids[3], ids[1], ids[2], ids[0]],
            "not in most-recent-first order"
        );
    }

    /// The restore at startup **collapses the history to the one active tab** (#1992).
    ///
    /// `Pane::new` pushes the first tab into the history, so setting with a plain
    /// `set_active_tab_index` would make the history 2 entries (`[first, restored active]`), and
    /// the first close right after startup would land on **the first tab that was never
    /// displayed**. After collapsing, `Recent` falls back to the default rule.
    #[test]
    fn restoring_the_active_tab_collapses_the_history_to_that_tab() {
        let mut pane = create_dummy_pane();
        for name in [r"D:\one", r"D:\two"] {
            pane.add_tab(VirtualPath::from_physical(PathBuf::from(name)));
        }
        let ids: Vec<_> = pane.tabs.iter().map(|tab| tab.view_id).collect();

        pane.restore_active_tab_index(2);

        assert_eq!(pane.active_tab_index(), 2);
        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            vec![ids[2]],
            "the first tab (not on screen) remains in the history"
        );
    }

    /// An out-of-range index does not move the history (#1992). `set_active_tab_index` has no
    /// side effect other than "making a tab active".
    #[test]
    fn setting_an_out_of_range_active_index_changes_nothing() {
        let mut pane = create_dummy_pane();
        pane.add_tab(VirtualPath::from_physical(PathBuf::from(r"D:\one")));
        pane.switch_tab(1);
        let before: Vec<_> = pane.activation_history_recent_first().collect();

        pane.set_active_tab_index(99);

        assert_eq!(pane.active_tab_index(), 1, "the active tab must not move");
        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            before,
            "the history must not move either"
        );
    }

    /// A closed tab drops out of the history (#1992). If it were kept, the history would keep
    /// growing beyond the number of tabs.
    #[test]
    fn removing_a_tab_drops_it_from_the_activation_history() {
        let mut pane = create_dummy_pane();
        for name in [r"D:\one", r"D:\two"] {
            pane.add_tab(VirtualPath::from_physical(PathBuf::from(name)));
        }
        pane.switch_tab(1);
        pane.switch_tab(2);
        let ids: Vec<_> = pane.tabs.iter().map(|tab| tab.view_id).collect();

        pane.remove_tab(1);

        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            vec![ids[2], ids[0]],
            "the closed tab remains in the history"
        );
    }

    /// A reorder does not move the history (#1992). The history is held by view_id, so even if
    /// the numbers move, the order of "when it was displayed" does not change.
    #[test]
    fn reordering_tabs_leaves_the_activation_history_alone() {
        let mut pane = create_dummy_pane();
        for name in [r"D:\one", r"D:\two"] {
            pane.add_tab(VirtualPath::from_physical(PathBuf::from(name)));
        }
        pane.switch_tab(1);
        pane.switch_tab(2);
        let before: Vec<_> = pane.activation_history_recent_first().collect();

        pane.move_tab(0, 2);

        assert_eq!(
            pane.activation_history_recent_first().collect::<Vec<_>>(),
            before
        );
    }

    // -----------------------------------------------------------------------
    // The insertion position of a new tab (#1994)
    // -----------------------------------------------------------------------

    /// Builds the path of one tab from a spelling like `D:\one`.
    fn vpath(name: &str) -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(name))
    }

    /// Reads the order of the tabs by location (`get_tab_paths` involves the archive folding, so
    /// look at the raw paths).
    fn tab_paths(pane: &Pane) -> Vec<VirtualPath> {
        pane.tabs
            .iter()
            .map(|t| t.navigator.get_current_path().clone())
            .collect()
    }

    /// Builds the expected order from spellings.
    fn paths(names: &[&str]) -> Vec<VirtualPath> {
        names.iter().map(|n| vpath(n)).collect()
    }

    /// A pane that has `n` tabs (`C:\` plus `D:\1`..) and shows `active`. The tab bar (a mock) is
    /// connected too, so that a drift between the model and the tab bar is noticed.
    fn pane_with_tabs(extra: usize, active: usize) -> (Pane, Arc<Mutex<usize>>) {
        let mut pane = create_dummy_pane();
        let mock_tc = Box::new(MockTabControl::new());
        let current_sel = mock_tc.current_sel.clone();
        pane.tab_control = Some(mock_tc);
        pane.sync_tabs();
        for i in 1..=extra {
            pane.add_tab(vpath(&format!("D:\\{i}")));
        }
        pane.switch_tab(active);
        (pane, current_sel)
    }

    /// **`add_tab` still appends at the end.** The tab restore at startup uses it, so its meaning
    /// must not change when the setting for the insertion position (#1994) comes in. The number
    /// of the displayed tab does not move either.
    #[test]
    fn add_tab_still_appends_at_the_end() {
        let (mut pane, current_sel) = pane_with_tabs(2, 1);

        let index = pane.add_tab(vpath(r"E:\new"));

        assert_eq!(index, 3, "goes in at the end");
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\1", r"D:\2", r"E:\new"]),
            "the order stays as saved"
        );
        assert_eq!(
            pane.active_tab_index(),
            1,
            "the displayed tab does not move"
        );
        assert_eq!(
            *current_sel.lock().unwrap(),
            1,
            "the tab bar selection does not move either"
        );
    }

    /// Inserting **before** the displayed tab shifts the number of the displayed tab back by 1.
    ///
    /// Both production routes insert only at `active + 1` or later, so this branch is reached
    /// only by calling [`Pane::add_tab_at`] directly. If the following is dropped, a different
    /// tab is drawn as selected although the visible list stays as it is (the same form as
    /// `move_tab`).
    #[test]
    fn add_tab_at_shifts_the_active_index_when_inserted_before_it() {
        let (mut pane, current_sel) = pane_with_tabs(3, 2);
        let active_before = pane.active_tab().view_id;

        let index = pane.add_tab_at(vpath(r"E:\new"), 0);

        assert_eq!(index, 0);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"E:\new", r"C:\", r"D:\1", r"D:\2", r"D:\3"])
        );
        assert_eq!(
            pane.active_tab_index(),
            3,
            "the displayed tab shifts back by 1"
        );
        assert_eq!(
            pane.active_tab().view_id,
            active_before,
            "the tab pointed at does not change"
        );
        assert_eq!(
            *current_sel.lock().unwrap(),
            3,
            "the tab bar selection keeps pointing at the same tab (`insert_tab` shifts it by the \
             same rule)"
        );
    }

    /// An out-of-range index is rounded to the end.
    #[test]
    fn add_tab_at_clamps_an_out_of_range_index_to_the_end() {
        let (mut pane, _) = pane_with_tabs(1, 0);

        assert_eq!(pane.add_tab_at(vpath(r"E:\new"), 99), 2);
        assert_eq!(tab_paths(&pane), paths(&[r"C:\", r"D:\1", r"E:\new"]));
    }

    /// Without a chain, "next to the active tab" = `active + 1`.
    #[test]
    fn adjacent_insert_index_lands_next_to_the_active_tab_without_a_chain() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();
        assert_eq!(adjacent_insert_index(&ids, 1, None), 2);
        assert_eq!(
            adjacent_insert_index(&ids, 3, None),
            4,
            "does not overflow at the end"
        );
    }

    /// While the scaffolding of the chain is alive, it continues **to the right of the tab
    /// inserted most recently** (keeping the opening order).
    #[test]
    fn adjacent_insert_index_continues_the_chain_while_the_anchor_is_active() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();

        // The chain started from the active = ids[0], and the most recently inserted is ids[2].
        assert_eq!(adjacent_insert_index(&ids, 0, Some((ids[0], ids[2]))), 3);
    }

    /// If a tab is opened after moving to another tab, the chain restarts. Continuing would
    /// make a tab sprout at a place unrelated to where the user is working.
    #[test]
    fn adjacent_insert_index_restarts_when_the_active_tab_changed() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();

        assert_eq!(adjacent_insert_index(&ids, 1, Some((ids[0], ids[2]))), 2);
    }

    /// If the tab inserted most recently has been closed, the chain restarts.
    #[test]
    fn adjacent_insert_index_restarts_when_the_last_tab_is_gone() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();
        let gone = ViewId(99);

        assert_eq!(adjacent_insert_index(&ids, 0, Some((ids[0], gone))), 1);
    }

    /// If the tab inserted most recently has been moved before the active tab, the chain
    /// restarts (#901). Continuing as is would make the new tab sprout to the left of the active
    /// tab.
    #[test]
    fn adjacent_insert_index_restarts_when_the_last_tab_moved_before_the_active_tab() {
        let ids: Vec<ViewId> = (1..=4).map(ViewId).collect();

        assert_eq!(adjacent_insert_index(&ids, 2, Some((ids[2], ids[0]))), 3);
    }

    /// **Even when opened in succession, they line up to the right in the opening order** (the
    /// main point of #1994). An implementation that inserts "next to the active tab" every time
    /// would give the reverse order `[C:\, C, B, A]`.
    #[test]
    fn consecutive_adjacent_inserts_keep_the_opening_order() {
        let (mut pane, current_sel) = pane_with_tabs(0, 0);

        for name in ["A", "B", "C"] {
            pane.add_tab_positioned(vpath(&format!("D:\\{name}")), NewTabPosition::Adjacent, 0);
        }

        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\B", r"D:\C"]),
            "they line up to the right in the opening order"
        );
        assert_eq!(
            pane.active_tab_index(),
            0,
            "a background tab does not move where the user is"
        );
        assert_eq!(*current_sel.lock().unwrap(), 0);
    }

    /// If the user moves to another tab in the middle of a chain, a new chain starts from there.
    #[test]
    fn switching_tabs_starts_a_new_adjacent_chain() {
        let (mut pane, _) = pane_with_tabs(1, 0);

        pane.add_tab_positioned(vpath(r"D:\A"), NewTabPosition::Adjacent, 0);
        pane.add_tab_positioned(vpath(r"D:\B"), NewTabPosition::Adjacent, 0);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\B", r"D:\1"])
        );

        // Open after moving to the last `D:\1`. It does not continue the previous chain (to the
        // right of `D:\B`).
        pane.switch_tab(3);
        pane.add_tab_positioned(vpath(r"D:\C"), NewTabPosition::Adjacent, 3);

        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\B", r"D:\1", r"D:\C"])
        );
    }

    /// **Even when entry points are mixed, tabs opened from the same tab line up to the right in
    /// the opening order** (self-review high).
    ///
    /// If a route reads the chain but does not update it, `C`, opened later here, goes to the
    /// left of `B`, opened earlier — the reversed order that #1994 was meant to eliminate comes
    /// back only when background and foreground are mixed.
    #[test]
    fn a_live_chain_keeps_the_opening_order_across_entry_points() {
        let (mut pane, _) = pane_with_tabs(1, 0);

        // One in the background from the first tab (e.g. a middle click).
        pane.add_tab_positioned(vpath(r"D:\A"), NewTabPosition::Adjacent, 0);
        // One in the foreground from the same first tab (e.g. duplicate, `Ctrl+Insert`).
        pane.add_tab_positioned(vpath(r"D:\B"), NewTabPosition::Adjacent, 0);
        // One more in the background.
        pane.add_tab_positioned(vpath(r"D:\C"), NewTabPosition::Adjacent, 0);

        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\B", r"D:\C", r"D:\1"]),
            "the opening order is kept even with a foreground tab in between"
        );
    }

    /// The case where the insertion destination is **the same position as the displayed tab**
    /// (`new_index == active_tab_index`).
    ///
    /// In production it is hit by the setting "next" plus "right-click duplicate the tab one
    /// before the active one". If the following condition of [`Pane::add_tab_at`] regresses from
    /// `<=` to `<`, `active_tab_index` points to **the new tab itself**, the list that the caller
    /// (`open_path_in_new_tab`) grabs in order to hide it becomes the empty new tab, and the old
    /// list stays visible. Only the tab bar shifts correctly, so the model and the tab bar disagree
    /// (self-review medium).
    #[test]
    fn inserting_exactly_at_the_active_index_shifts_it() {
        let (mut pane, current_sel) = pane_with_tabs(2, 2);
        let active_before = pane.active_tab().view_id;

        // The displayed one is the 2nd. The base is the one before it, so the destination is
        // 2 = the same position as the displayed tab.
        let index = pane.add_tab_positioned(vpath(r"E:\new"), NewTabPosition::Adjacent, 1);

        assert_eq!(index, 2);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\1", r"E:\new", r"D:\2"])
        );
        assert_eq!(
            pane.active_tab_index(),
            3,
            "the displayed tab shifts back by 1"
        );
        assert_eq!(
            pane.active_tab().view_id,
            active_before,
            "the tab pointed at does not change (it must not point at the new tab)"
        );
        assert_eq!(
            *current_sel.lock().unwrap(),
            3,
            "the tab bar selection points at the same tab"
        );
    }

    /// The base of the insertion destination is **the `anchor` passed in**, not the displayed
    /// tab (the duplicate of #1993). If it were read as based on the active tab, the duplicate of
    /// an inactive tab that was right-clicked would sprout away from where it was clicked.
    #[test]
    fn the_anchor_decides_where_the_tab_lands_not_the_active_tab() {
        let (mut pane, _) = pane_with_tabs(3, 0);

        // The displayed one is the first (0), but the base is the 2nd tab.
        let index = pane.add_tab_positioned(vpath(r"E:\new"), NewTabPosition::Adjacent, 2);

        assert_eq!(index, 3);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\1", r"D:\2", r"E:\new", r"D:\3"])
        );
        assert_eq!(
            pane.active_tab_index(),
            0,
            "the displayed tab does not move"
        );
    }

    /// An out-of-range `anchor` is rounded to the last tab (it does not crash even if the caller
    /// holds a stale index).
    #[test]
    fn an_out_of_range_anchor_clamps_to_the_last_tab() {
        let (mut pane, _) = pane_with_tabs(1, 0);

        let index = pane.add_tab_positioned(vpath(r"E:\new"), NewTabPosition::Adjacent, 99);

        assert_eq!(index, 2);
        assert_eq!(tab_paths(&pane), paths(&[r"C:\", r"D:\1", r"E:\new"]));
    }

    /// The default (end) appends to the end even when a chain exists. **The difference from an
    /// implementation that always inserts next to it without reading the setting** shows up here.
    #[test]
    fn end_placement_appends_even_when_a_chain_exists() {
        let (mut pane, _) = pane_with_tabs(2, 0);
        pane.add_tab_positioned(vpath(r"D:\A"), NewTabPosition::Adjacent, 0);

        let index = pane.add_tab_positioned(vpath(r"D:\B"), NewTabPosition::End, 0);

        assert_eq!(index, 4);
        assert_eq!(
            tab_paths(&pane),
            paths(&[r"C:\", r"D:\A", r"D:\1", r"D:\2", r"D:\B"])
        );
    }

    /// Builds a pane with a list of `..` and 3 rows, with the cursor at `cursor` and the marks
    /// at `marked`.
    fn pane_with_marks(cursor: i32, marked: &[i32]) -> Pane {
        use crate::domain::{FileItem, FileType};
        let mut pane = create_dummy_pane();
        let view = MockListView::new();
        let mut items = vec![FileItem::new(
            "..".to_string(),
            PathBuf::from(r"C:\"),
            FileType::ParentDir,
            0,
            None,
            0,
        )];
        for name in ["a.txt", "b.txt", "c.txt"] {
            items.push(FileItem::new(
                name.to_string(),
                PathBuf::from(format!(r"C:\d\{name}")),
                FileType::File,
                0,
                None,
                0,
            ));
        }
        *view.item_count.lock().unwrap() = items.len() as i32;
        *view.model_items.lock().unwrap() = items;
        *view.selected_index.lock().unwrap() = Some(cursor);
        *view.checked_indices.lock().unwrap() = marked.to_vec();
        pane.active_tab_mut().list_view = Some(Box::new(view));
        pane
    }

    /// With 0 marks, `get_marked_file_items` returns empty without falling back to the cursor
    /// row (#1382). The target selection of the diff has to distinguish "0 marks" from "only the
    /// cursor". In contrast, `get_selected_file_items` falls back to the cursor row as before.
    #[test]
    fn marked_items_do_not_fall_back_to_cursor() {
        let pane = pane_with_marks(2, &[]);

        assert!(pane.get_marked_file_items().is_empty());
        let selected = pane.get_selected_file_items();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].name, "b.txt");
    }

    /// If there are marks, it returns only those rows in list order and does not include `..`.
    #[test]
    fn marked_items_are_the_marked_rows_without_parent_dir() {
        let pane = pane_with_marks(1, &[0, 3, 1]);

        let names: Vec<String> = pane
            .get_marked_file_items()
            .into_iter()
            .map(|item| item.name)
            .collect();
        assert_eq!(names, ["a.txt", "c.txt"]);
    }
}
