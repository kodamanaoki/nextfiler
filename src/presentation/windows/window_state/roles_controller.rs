use super::DirectoryListingController;
use super::WindowState;
use crate::domain::virtual_path::VirtualPath;
use std::path::Path;

/// Whether role resolution (icon / thumbnail) must **not hand the real path to the shell API** for
/// an item
/// ([`RoleItem::is_virtual`](crate::application::roles_updater::RoleItem::is_virtual)).
///
/// If true, it is resolved with `get_file_icon_index_virtual` (based on kind + name), and
/// `SHGetFileInfoW` / `IShellItemImageFactory` are not called. There are 4 kinds of targets:
///
/// - Cloud URL / ID addresses (`https://` / `gdrive://`) — there is no local real entity at all
/// - **The share root of a WSL distribution** (`\\wsl.localhost\Ubuntu`) — an absolute path, but
///   resolving it through the shell triggers a 9P mount and starts the distribution (#658). Since
///   this runs for every visible item, merely opening a `wsl://` listing would even start
///   `docker-desktop`. Only the share root **exactly** is the target; anything under it
///   (`…\Ubuntu\home`) is already mounted by the time of listing, so the real icon is resolved
///   as usual
/// - Relative paths (inside an archive, etc.) — shell parsing names (`::{GUID}`) can be really
///   resolved, so they are excluded
/// - **Paths containing an abnormal name** (trailing period / space, bare reserved device name.
///   #1706 / #1719) — the shell cannot point at such a name, so `SHGetFileInfoW` fails. If a
///   zero-valued `SHFILEINFOW` is used without looking at the return value, **icon index 0 lines
///   up uniformly** (this is what actually happened inside an `AUX` folder). Falling back to
///   kind + extension gives an ordinary icon. An item that has an ancestor with a trailing space
///   could also fetch the real icon, but **the decision is not kept in two ways** (to avoid the
///   route changing per row within the same listing).
///
/// A pure function carved out of `seed_roles_updater_for_pane`. A miss in the decision becomes
/// the bug "unintentionally touches the real path" as it is, so it is tested directly here.
pub(crate) fn resolves_as_virtual(path: &Path) -> bool {
    let path_str = path.to_string_lossy();
    path_str.starts_with("https://")
        || path_str.starts_with("gdrive://")
        || crate::domain::virtual_path::is_wsl_distro_root(path)
        || (path.is_relative() && !VirtualPath::is_shell_parsing_name(&path_str))
        || crate::infrastructure::win32_path::has_shell_unaddressable_component(path)
}

/// Distributes one item's metadata (#1385) to the cell-text-side table of all 6 columns. A column
/// with no value gets an empty string, which is treated as an empty cell that creates no entry.
///
/// The shared point so that the result of resolving the visible range
/// ([`RolesController::handle_role_resolved`]) and the result of the whole-list scan
/// (`MetadataSortController::handle_scanned`) **pass through the same function**.
pub(crate) fn apply_metadata_cells(
    lv: &dyn crate::presentation::components::specs::ListViewOperation,
    stable_id: usize,
    metadata: Option<&crate::domain::item_metadata::ItemMetadata>,
) {
    for (column, field) in crate::presentation::itemviews::columns::METADATA_COLUMNS {
        lv.apply_resolved_cell_text(stable_id, column, metadata_cell_text(field, metadata));
    }
}

/// Builds, from one row of the view, the [`RoleItem`](crate::application::roles_updater::RoleItem)
/// to register with the resolution layer. A row of a section-heading listing (cloud `cloud://`
/// #656 / tag `tag://` #1318) already has an SVG icon applied, so it is `None` (not a resolution
/// target; this prevents it from being overwritten by a folder icon). The decision of the target
/// is the same as the display side,
/// [`section_listing_svg_id`](crate::presentation::utils::section_listing_svg_id).
///
/// The shared point so that the whole-list seed at the end of listing
/// ([`RolesController::seed_role_items_for_pane`]) and the appending of streaming follow-up
/// batches ([`RolesController::append_role_items_for_pane`]) **register by the same rule**. If
/// this were split, the decision of `is_virtual` would change per row within the same listing,
/// and only some rows would hand the real path to the shell API.
///
/// `thumb_size` is the thumbnail request size of this view (actual px, #883). If sizes were mixed
/// within the same listing, the resolution would change per row, so, as with `is_virtual`, this
/// is the only decision point.
///
/// `fs` is the FS of the current location. `RoleItem::entry_fs` is set here only when `current`
/// is a `VirtualPath::Archive`, `item` is a file, and `fs` is `Some` (to read an image inside an
/// archive and make it a thumbnail, #1445). Otherwise it is `None` — this function is the only
/// one that makes `entry_fs` `Some`.
pub(crate) fn build_role_item(
    stable_id: usize,
    item: &crate::domain::FileItem,
    current: &crate::domain::virtual_path::VirtualPath,
    thumb_size: i32,
    fs: Option<&std::sync::Arc<dyn crate::domain::file_system::FileSystem>>,
) -> Option<crate::application::roles_updater::RoleItem> {
    build_role_item_with(
        stable_id,
        item,
        current,
        thumb_size,
        fs,
        crate::infrastructure::system_icon::extension_has_own_icon,
    )
}

/// [`build_role_item`] with the registration check of the Google-native icon extensions passed in
/// (#3066), so a test can pin "registered" without depending on whether this machine has Google
/// Drive for desktop.
fn build_role_item_with(
    stable_id: usize,
    item: &crate::domain::FileItem,
    current: &crate::domain::virtual_path::VirtualPath,
    thumb_size: i32,
    fs: Option<&std::sync::Arc<dyn crate::domain::file_system::FileSystem>>,
    registered: impl Fn(&'static str) -> bool,
) -> Option<crate::application::roles_updater::RoleItem> {
    let path_str = item.path.to_string_lossy();
    if crate::presentation::utils::section_listing_svg_id(current, &path_str).is_some() {
        return None;
    }
    let is_virtual = resolves_as_virtual(&item.path);
    let entry_fs = match fs {
        Some(fs)
            if matches!(current, VirtualPath::Archive { .. })
                && item.file_type == crate::domain::file_system::FileType::File =>
        {
            Some(crate::application::roles_updater::RoleEntryFs(fs.clone()))
        }
        _ => None,
    };
    // Ask the registration once: registered -> the name carries the extension (#3066); unregistered
    // -> the icon is taken from the Drive API by MIME (#3067).
    let google_ext = item
        .subkind
        .and_then(crate::domain::file_system::ItemSubkind::google_icon_extension);
    let ext_registered = google_ext.is_some_and(registered);
    let remote_icon_mime = match (google_ext, ext_registered) {
        (Some(_), false) => item
            .subkind
            .and_then(crate::domain::file_system::ItemSubkind::google_icon_mime),
        _ => None,
    };
    Some(crate::application::roles_updater::RoleItem {
        index: stable_id,
        path: item.path.clone(),
        file_type: item.file_type,
        // The single merge point for list rows, search rows and the info chip (#3066): a
        // Google-native item is looked up under the extension Drive for desktop registers.
        name: crate::infrastructure::system_icon::icon_lookup_name_with(
            &item.name,
            item.subkind,
            |_| ext_registered,
        )
        .into_owned(),
        is_virtual,
        thumb_size,
        entry_fs,
        remote_icon_mime,
    })
}

/// Thumbnail generation for the info chip that has been submitted (#1435).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TipThumbJob {
    pub job_id: crate::application::job_manager::JobId,
    pub view_id: crate::application::roles_updater::ViewId,
    /// Stable ID of the item being generated.
    pub source_id: usize,
}

/// The size (square, in **actual pixels**, #883) at which the pane's active tab should now request
/// thumbnails.
///
/// The view's icon-size step converted by DPI. When there is no view (tests, etc.) it is the
/// default size. It is returned as a value outside the grid too (it has no effect, since no
/// thumbnails are submitted in the details view).
pub(crate) fn thumb_size_for_pane(state: &WindowState, pane_index: usize) -> i32 {
    let lv = state
        .ui
        .pane_manager
        .panes
        .get(pane_index)
        .and_then(|p| p.active_tab().list_view.as_ref());
    let Some(lv) = lv else {
        return crate::infrastructure::thumbnail::DEFAULT_THUMBNAIL_SIZE;
    };
    let size = lv.icon_size().unwrap_or_default();
    let dpi = lv.dpi().unwrap_or(96);
    (size.thumb_px() * dpi as i32 / 96).max(1)
}

/// The bundle of resolution backends for each `RoleKind` to submit (#534/#1105).
///
/// The submitter closure cannot re-borrow `state` (it would conflict with the mutable borrow of
/// `roles_updater`), so the needed `Arc`s are taken out of `state.services` together before
/// submission. So that the arguments passed to the closure do not grow every time a kind is
/// added, the selection is also confined to [`Self::for_kind`].
struct RoleResolvers {
    icon: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
    thumbnail: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
    sync_status: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
    zone_id: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
    metadata: std::sync::Arc<dyn crate::application::roles_updater::RoleResolver>,
}

impl RoleResolvers {
    fn from_state(state: &WindowState) -> Self {
        Self {
            icon: state.services.role_resolver.clone(),
            thumbnail: state.services.thumbnail_resolver.clone(),
            sync_status: state.services.sync_status_resolver.clone(),
            zone_id: state.services.zone_id_resolver.clone(),
            metadata: state.services.metadata_resolver.clone(),
        }
    }

    fn for_kind(
        &self,
        kind: crate::application::roles_updater::RoleKind,
    ) -> std::sync::Arc<dyn crate::application::roles_updater::RoleResolver> {
        use crate::application::roles_updater::RoleKind;
        match kind {
            RoleKind::Icon => self.icon.clone(),
            RoleKind::Thumbnail => self.thumbnail.clone(),
            RoleKind::SyncStatus => self.sync_status.clone(),
            RoleKind::ZoneId => self.zone_id.clone(),
            RoleKind::Metadata => self.metadata.clone(),
        }
    }
}

/// The set of resolution roles requested by the visible columns (`ColumnDef.resolved_role`)
/// (#1105 / #1373).
///
/// Only the details (List) mode has columns, so nothing is submitted in grid / tree mode even if
/// the visible set contains asynchronously resolved columns. This is the gate that keeps
/// per-item shell I/O from running in a folder that shows no such columns; if it is lax, the
/// state becomes "opening the property store of every item for columns that cannot be seen". It
/// is a pure function determined only by the view mode and the visible set, so that it can be
/// tested directly without a view.
pub(crate) fn column_roles_wanted(
    mode: crate::presentation::itemviews::item_list_view::ViewMode,
    visible_columns: &[crate::presentation::itemviews::columns::ColumnId],
) -> Vec<crate::application::roles_updater::RoleKind> {
    use crate::presentation::itemviews::item_list_view::ViewMode;
    if mode != ViewMode::List {
        return Vec::new();
    }
    // The 6 metadata columns (#1385) request the same `RoleKind::Metadata`. Passing them with the
    // duplicates would line up the same kind many times, so deduplicate while keeping the order
    // of first appearance.
    let mut wanted = Vec::new();
    for kind in visible_columns
        .iter()
        .filter_map(|c| crate::presentation::itemviews::columns::resolved_role(*c))
    {
        if !wanted.contains(&kind) {
            wanted.push(kind);
        }
    }
    wanted
}

/// Formats the resolved sync status into the cell text of the "Status" column (#1105).
///
/// An unknown status value or an item with no sync status (non-cloud, virtual path, `..`) gives
/// an empty string, i.e. an empty cell. Showing nothing is preferred to showing a wrong label.
/// The label is resolved by a dynamic key, as with the column header (`fl!` is for literals only).
pub(crate) fn sync_status_cell_text(
    status: Option<crate::domain::sync_status::SyncStatus>,
) -> String {
    status
        .and_then(|s| s.label_key())
        .map(crate::infrastructure::i18n::tr)
        .unwrap_or_default()
}

/// Formats the resolved zone into the cell text of the "Zone" column (#1373).
///
/// `None` (an item with no stream) gives an empty string, i.e. an empty cell. The label is
/// resolved by a dynamic key, as with the column header (`fl!` is for literals only).
pub(crate) fn zone_cell_text(zone: Option<crate::domain::zone_identifier::ZoneId>) -> String {
    zone.map(|z| crate::infrastructure::i18n::tr(z.label_key()))
        .unwrap_or_default()
}

/// Formats the resolved metadata into the cell text of the metadata column `field` (#1385).
///
/// A field with no value (`None`, or an empty field) gives an empty string, i.e. an empty cell.
/// The date-time is local time in the same format as the "Modified" column
/// (`%Y/%m/%d %H:%M`). The image size is `{w} × {h}` (U+00D7) only when **both** width and height
/// exist, and the artist joins multiple values with `"; "`.
pub(crate) fn metadata_cell_text(
    field: crate::domain::item_metadata::MetadataField,
    m: Option<&crate::domain::item_metadata::ItemMetadata>,
) -> String {
    use crate::domain::item_metadata::MetadataField;
    let Some(m) = m else {
        return String::new();
    };
    match field {
        MetadataField::DateTaken => m
            .date_taken
            .map(|t| {
                let dt: chrono::DateTime<chrono::Local> = t.into();
                dt.format("%Y/%m/%d %H:%M").to_string()
            })
            .unwrap_or_default(),
        MetadataField::Dimensions => match (m.width, m.height) {
            (Some(w), Some(h)) => format!("{w} \u{00D7} {h}"),
            _ => String::new(),
        },
        MetadataField::Title => m.title.clone().unwrap_or_default(),
        MetadataField::Artist => m.artists.join("; "),
        MetadataField::Album => m.album.clone().unwrap_or_default(),
        MetadataField::PageCount => m.page_count.map(|n| n.to_string()).unwrap_or_default(),
    }
}

/// A resolved view layout: mode, visible columns, saved column widths and icon size.
type ViewLayout = (
    crate::presentation::itemviews::item_list_view::ViewMode,
    Option<Vec<crate::presentation::itemviews::columns::ColumnId>>,
    Option<std::collections::BTreeMap<String, i32>>,
    crate::presentation::itemviews::item_list_view::IconSize,
);

pub struct RolesController;

impl RolesController {
    /// Resolves the view mode, visible columns, column widths and icon size of `path` (#535 /
    /// #836 / #834 / #883), the remembered search view `memory` (#3411) winning over the config.
    /// Without a path the defaults apply. Shared by the seed and by a hidden tab's completion.
    pub(crate) fn resolve_view_layout(
        state: &WindowState,
        path: Option<&VirtualPath>,
        memory: Option<&super::tab::SearchViewMemory>,
    ) -> ViewLayout {
        let mode = path
            .and_then(|p| DirectoryListingController::resolve_saved_view_mode(state, p, memory))
            .unwrap_or(crate::presentation::itemviews::item_list_view::ViewMode::List);
        let columns = path
            .map(|p| DirectoryListingController::resolve_saved_visible_columns(state, p, memory));
        let icon_size = path
            .and_then(|p| DirectoryListingController::resolve_saved_icon_size(state, p, memory))
            .unwrap_or_default();
        let widths = path.and_then(|p| {
            DirectoryListingController::resolve_saved_column_widths(state, p, memory)
        });
        (mode, columns, widths, icon_size)
    }

    /// Applies a resolved layout (see [`resolve_view_layout`](Self::resolve_view_layout)) to a
    /// list view. The order matters: mode first (it may rebuild the columns), then the visible
    /// columns, then the widths.
    pub(crate) fn apply_view_layout(
        lv: &dyn crate::presentation::components::specs::ListViewOperation,
        mode: crate::presentation::itemviews::item_list_view::ViewMode,
        columns: Option<Vec<crate::presentation::itemviews::columns::ColumnId>>,
        saved_widths: &Option<std::collections::BTreeMap<String, i32>>,
        icon_size: crate::presentation::itemviews::item_list_view::IconSize,
    ) {
        // #535: Apply this folder's saved mode to the view (details <-> grid). Since
        // viewport_range from here on is multi-column based in grid mode, apply it before
        // computing the role submission range. With the same mode, set_view_mode is a no-op
        // (scroll and selection are kept).
        lv.set_view_mode(mode);
        // #883: Apply the saved icon-size step (in grid mode it is reflected immediately in the
        // cell geometry). The stable IDs of discarded thumbnails need not be restored one by one,
        // since the following `seed_role_items_for_pane` rebuilds them together with the
        // resolution state via `set_items`.
        let _ = lv.set_icon_size(icon_size);
        // #836: Apply the saved visible columns (only details mode reflects them in the column
        // layout; Grid/Tree only remember them). The resolved value is normalized by the view
        // side into canonical order with Name mandatory. The Location column of search results
        // (#653) is maintained on a separate axis.
        if let Some(columns) = columns {
            lv.set_visible_columns(Some(columns));
        }
        // #834: Apply the saved column widths (after the visible columns are settled, and after
        // set_view_mode since it may rebuild the columns). None is treated as an empty map and
        // returns all columns to the hard-coded defaults.
        lv.apply_saved_column_widths(
            saved_widths
                .as_ref()
                .unwrap_or(&std::collections::BTreeMap::new()),
        );
    }

    /// Registers the items of the pane's active tab with `roles_updater`, reflects the ListView's
    /// current visible range, and submits role-resolution jobs.
    pub(crate) fn seed_roles_updater_for_pane(state: &mut WindowState, pane_index: usize) {
        // #535/#836: Resolve this folder's saved view mode (details/grid) and visible columns.
        // Config resolution needs an immutable borrow of state, so do it before the `pane` borrow
        // below. If nothing is saved, the view mode is details (List) and the visible columns are
        // all columns. For search results (search://) or when config is unset, the view mode is
        // None = details and the visible columns default = all columns.
        // #834: The saved column widths are likewise resolved before the pane borrow (None if
        // absent = hard-coded defaults).
        // #883: The icon-size step is likewise resolved in advance (the default = medium if
        // absent).
        let (target_mode, target_columns, saved_widths, target_icon_size) = {
            let path = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .map(|p| p.active_tab().navigator.get_current_path().clone());
            // #3411: The view the user changed in a search is remembered in the tab and wins.
            let memory = path.as_ref().and_then(|p| {
                state
                    .ui
                    .pane_manager
                    .panes
                    .get(pane_index)
                    .and_then(|pane| pane.active_tab().search_view_for(p))
            });
            Self::resolve_view_layout(state, path.as_ref(), memory)
        };

        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        // #1105 / #1373: The resolution roles requested by the visible columns. Taken from the
        // view's effective set after the columns are applied (the saved value is before
        // normalization and has not gone through making Name mandatory or the fallback to the
        // default).
        let mut column_roles = Vec::new();
        if let Some(lv) = pane.active_tab().list_view.as_ref() {
            Self::apply_view_layout(
                lv.as_ref(),
                target_mode,
                target_columns,
                &saved_widths,
                target_icon_size,
            );
            column_roles = column_roles_wanted(target_mode, &lv.visible_columns());
        }
        // #535: Turn the thumbnail-generation gate ON only for a folder in grid view. From here on,
        // submit_role_jobs / update_viewport submit Thumbnail for the visible range (details view
        // has Icon only).
        let want_thumbnails =
            target_mode == crate::presentation::itemviews::item_list_view::ViewMode::Grid;
        state
            .ui
            .roles_updater
            .set_thumbnails_enabled(view_id, want_thumbnails);
        // #1105 / #1373: Put only the resolution roles requested by the visible columns in the
        // gate. Submitting without such columns would needlessly run the I/O of opening the
        // shell's property store for every visible item.
        state
            .ui
            .roles_updater
            .set_column_roles(view_id, column_roles);
        RolesController::seed_role_items_for_pane(state, pane_index);
    }

    /// Scans the list of the pane's active tab in display order, **re-registers all items** with
    /// `roles_updater`, and submits resolution jobs for the current visible range. Since it goes
    /// through `set_items`, the in-flight jobs of the folder navigated from are canceled and
    /// `resolved` is cleared as well.
    ///
    /// It does **not include** applying the saved view settings (view mode / visible columns /
    /// column widths) or the thumbnail gate. The listing-completion route calls this after
    /// [`Self::seed_roles_updater_for_pane`] has applied them, and the first streaming batch
    /// (`handle_list_dir_partial`) has already applied them itself before `ensure_visible`, so it
    /// calls only this (#1121). In both cases the submission range is this moment's
    /// `viewport_range()` = the visible range after programmatic scrolling.
    pub(crate) fn seed_role_items_for_pane(state: &mut WindowState, pane_index: usize) {
        let Some((view_id, role_items, viewport)) = Self::collect_role_items(state, pane_index)
        else {
            return;
        };
        RolesController::submit_role_jobs(state, view_id, Some(role_items), viewport);
    }

    /// Makes `roles_updater` follow when **only the visible set and the display order** change in
    /// group view (#880).
    ///
    /// The positions in `entry.items` are used as-is as visible indexes for choosing resolution
    /// targets, so if this is not updated when the display order changes through a change of the
    /// group basis or a collapse of a heading, the rows on screen and the resolution targets of
    /// Icon / Thumbnail / SyncStatus drift apart (newly visible rows stay unresolved, and jobs
    /// fly to the old off-screen positions). Its role is the same as the sort route passing
    /// through `roles_updater.reorder`.
    ///
    /// It uses [`set_visible_items`] rather than `seed_role_items_for_pane` so as not to discard
    /// the resolved state. If all items returned to unresolved every time a heading is collapsed
    /// and expanded, icons and thumbnails would fall back to placeholder images every time.
    ///
    /// [`set_visible_items`]: crate::application::roles_updater::ViewportRolesUpdater::set_visible_items
    pub(crate) fn resync_role_items_for_pane(state: &mut WindowState, pane_index: usize) {
        let Some((view_id, role_items, viewport)) = Self::collect_role_items(state, pane_index)
        else {
            return;
        };
        state
            .ui
            .roles_updater
            .set_visible_items(view_id, role_items);
        RolesController::submit_role_jobs(state, view_id, None, viewport);
    }

    /// Scans the active tab's model in display order and builds the `RoleItem` list and the
    /// current visible range.
    ///
    /// `entry.items` is held in display order, and each `RoleItem.index` is the stable ID (source
    /// index). The resolved results' `apply_resolved_icon` / icon_overrides are looked up by the
    /// same stable ID (#548). On a fresh listing the model's order is the identity (display
    /// index == source index). After a column-header re-sort (#540 Phase 2) or group view (#880),
    /// the stable ID is distinct from the display order (it is the source index), so the display
    /// order is the scan order i and the stable key is the stable_id passed by `for_each_item`.
    ///
    /// Single source (#625): items are scanned from the model in display order. `for_each_item`
    /// passes the stable ID as an argument, so `lv.stable_id` need not be called inside the
    /// closure (avoiding a double borrow).
    fn collect_role_items(
        state: &WindowState,
        pane_index: usize,
    ) -> Option<(
        crate::application::roles_updater::ViewId,
        Vec<crate::application::roles_updater::RoleItem>,
        crate::application::roles_updater::ViewportRange,
    )> {
        // The thumbnail request size set on every row (#883). Resolved before the pane borrow.
        let thumb_size = thumb_size_for_pane(state, pane_index);
        let pane = state.ui.pane_manager.panes.get(pane_index)?;
        let tab = pane.active_tab();
        let view_id = tab.view_id;
        let current = tab.navigator.get_current_path().clone();
        let fs = tab.navigator.get_current_fs();
        let mut role_items: Vec<crate::application::roles_updater::RoleItem> = Vec::new();
        let mut viewport = crate::application::roles_updater::ViewportRange::default();
        if let Some(lv) = tab.list_view.as_ref() {
            lv.for_each_item(&mut |_i, stable_id, item| {
                if let Some(role) =
                    build_role_item(stable_id, item, &current, thumb_size, Some(&fs))
                {
                    role_items.push(role);
                }
            });
            viewport = lv.viewport_range();
        }
        Some((view_id, role_items, viewport))
    }

    /// Registers with the resolution layer the **rows appended at the end** by a follow-up batch
    /// of streaming listing (#533) (display position `from_display_index` onward) and submits
    /// them for the current visible range (#1121).
    ///
    /// It appends rather than re-seeding (`set_items`) so as to keep the rows that became resolved
    /// / submitted after the first batch. Re-seeding all items on every batch would cancel and
    /// resubmit even the resolved rows (the local FS delivers one batch per 256 items).
    ///
    /// `FlatItemModel::append_items` adds to the end of the visible view even when the instant
    /// filter (#642) is active, so the appended rows always line up at `from_display_index` or
    /// later.
    pub(crate) fn append_role_items_for_pane(
        state: &mut WindowState,
        pane_index: usize,
        from_display_index: usize,
    ) {
        // Set the same request size on the appended rows as on the existing rows (#883). If mixed,
        // the resolution changes per row.
        let thumb_size = thumb_size_for_pane(state, pane_index);
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let tab = pane.active_tab();
        let view_id = tab.view_id;
        let current = tab.navigator.get_current_path().clone();
        let fs = tab.navigator.get_current_fs();
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };
        // `roles_updater` cannot be mutably borrowed while holding the borrow of `lv` (= an
        // immutable borrow of `state`), so first collect the appended rows as
        // `(display position, RoleItem)` and then register them.
        let count = lv.get_item_count().max(0) as usize;
        let mut appended: Vec<(usize, crate::application::roles_updater::RoleItem)> = Vec::new();
        for i in from_display_index..count {
            let Some(item) = lv.item_at(i) else {
                continue;
            };
            let stable_id = lv.stable_id(i).unwrap_or(i);
            if let Some(role) = build_role_item(stable_id, &item, &current, thumb_size, Some(&fs)) {
                appended.push((i, role));
            }
        }
        let viewport = lv.viewport_range();
        for (pos, role) in appended {
            state.ui.roles_updater.insert_role_item(view_id, pos, role);
        }
        RolesController::submit_role_jobs(state, view_id, None, viewport);
    }

    /// Applies the column-header sort **synchronously** (#540 Phase 2b route B). It is used for
    /// small listings and as the synchronous fallback when a background sort has gone stale. It
    /// reorders the model's order and re-seeds `roles_updater` in the new display order.
    pub(crate) fn apply_sort_sync(
        state: &mut WindowState,
        pane_index: usize,
        spec: crate::application::item_model::SortSpec,
    ) {
        if let Some(lv) = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.set_sort(spec);
        }
        RolesController::seed_roles_updater_for_pane(state, pane_index);
        // #478: Save the settled sort to this folder immediately (common to the synchronous route
        // and the stale fallback).
        DirectoryListingController::persist_sort_for_pane(state, pane_index, spec);
    }

    /// Background sort job completion (`AppMessage::SortDone`, #540 Phase 2b route B). Applies the
    /// computed new display order. The active tab is checked by `view_id`, and `order` is applied
    /// only when `in_flight_sort == job_id` and the generation matches. On a generation mismatch
    /// (the model changed during the sort through a file-watch diff, etc.) it is discarded and
    /// re-sorted synchronously. Old / overwritten (job_id mismatch) results and a tab that is no
    /// longer active are discarded (in the latter case the request remaining on that tab is also
    /// dropped, [`Self::forget_discarded_sort`]).
    pub fn handle_sort_done(
        state: &mut WindowState,
        completion: crate::application::job_manager::SortDoneCompletion,
    ) {
        let crate::application::job_manager::SortDoneCompletion {
            job_id,
            view_id,
            generation,
            spec,
            order,
        } = completion;

        // Find the "active" tab whose view_id matches. If it is no longer active, discard (the user
        // moved to another tab / another folder).
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| (pane.active_tab().view_id == view_id).then_some(pi));
        let Some(pane_idx) = target else {
            Self::forget_discarded_sort(state, view_id, job_id);
            return;
        };

        let tab = state.ui.pane_manager.panes[pane_idx].active_tab_mut();
        // Discard if overwritten / canceled (a re-click made in_flight_sort a different job_id).
        if tab.in_flight_sort != Some(job_id) {
            return;
        }
        tab.in_flight_sort = None;
        let stale = tab.sort_generation != generation;

        if stale {
            // The model changed during the sort (diff / re-listing). The stale order is unusable,
            // so re-sort synchronously.
            RolesController::apply_sort_sync(state, pane_idx, spec);
            return;
        }

        // Generation match = the model is unchanged. Apply the computed order as-is (O(1)).
        // `roles_updater` is reordered to the new display order (moves only, without rebuilding
        // everything), and the visible range is resubmitted.
        state.ui.roles_updater.reorder(view_id, &order);
        if let Some(lv) = state.ui.pane_manager.panes[pane_idx]
            .active_tab()
            .list_view
            .as_ref()
        {
            lv.apply_sorted_order(spec, order);
        }
        RolesController::update_roles_viewport_for_active_tab(state, pane_idx);
        // #478: Save the sort settled by the background sort (generation match) to this folder
        // immediately. The stale route is saved on the apply_sort_sync side, so this handles only
        // the generation-match route.
        DirectoryListingController::persist_sort_for_pane(state, pane_idx, spec);
    }

    /// When discarding the result of a background sort addressed to a tab that is no longer
    /// active, also drops the request remaining on that tab (#1480). If only the request remained,
    /// then on returning to the tab the menu / palette check (which reads the requested value)
    /// would disagree with the listing still in the old order, and the header's toggle basis would
    /// drift too. If `in_flight_sort` is not this `job_id` (it was overwritten), the remaining
    /// request belongs to a later job, so it is left alone. It is also used for the cleanup of a
    /// background sort whose completion never arrived because of a panic (#2646).
    pub(super) fn forget_discarded_sort(
        state: &mut WindowState,
        view_id: crate::application::roles_updater::ViewId,
        job_id: crate::application::job_manager::JobId,
    ) {
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .iter_mut()
            .flat_map(|pane| pane.tabs.iter_mut())
            .find(|tab| tab.view_id == view_id)
        else {
            return;
        };
        if tab.in_flight_sort != Some(job_id) {
            return;
        }
        tab.in_flight_sort = None;
        if let Some(lv) = tab.list_view.as_ref() {
            lv.forget_requested_sort();
        }
    }

    /// Puts the registration with `roles_updater` and the viewport submission in one place.
    /// If `items` is `Some`, it calls `set_items` and resets in-flight.
    /// If `None`, it performs only the `update_viewport` of scrolling.
    pub(crate) fn submit_role_jobs(
        state: &mut WindowState,
        view_id: crate::application::roles_updater::ViewId,
        items: Option<Vec<crate::application::roles_updater::RoleItem>>,
        viewport: crate::application::roles_updater::ViewportRange,
    ) {
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        // Choose the resolution backend per kind (#534/#1105): Icon uses the default resolver,
        // Thumbnail the generator, and SyncStatus the shell property read. state.services cannot be
        // re-borrowed inside the closure, so take them all out beforehand.
        let resolvers = RoleResolvers::from_state(state);
        // JobManager methods take `&self`, so only a reference is borrowed.
        if let Some(items) = items {
            state
                .ui
                .roles_updater
                .set_items(view_id, items, |id| jm.request_cancel(id));
        }
        state.ui.roles_updater.update_viewport(
            view_id,
            viewport,
            |item, kind| {
                jm.request_role_resolve(view_id, item.clone(), kind, resolvers.for_kind(kind))
            },
            |id| jm.request_cancel(id),
        );
    }

    /// Re-imports the icon-fetch tuning (#1374) from the settings. **Returns `true` if a re-fetch
    /// is needed.**
    ///
    /// Already resolved icons stay under the old policy unless they are fetched again (the same
    /// reason as re-establishing the watch for auto refresh, #1375). There are 3 destinations —
    /// the UI-thread side `ui.icons` and the background `role_resolver` / `thumbnail_resolver`.
    /// **Swapping all three** is the responsibility of this function; swapping only one would
    /// leave a mismatch such as "the listing is simplified but the tree is really resolved".
    ///
    /// The simplification derived from a timeout (a learned result) is reset to blank under the
    /// new tuning. A user who changed the settings wants to see "the result measured again under
    /// the current settings", so a share that failed under the previous settings is not dragged
    /// along.
    pub fn apply_icon_tuning(
        state: &mut WindowState,
        config: &crate::domain::config::AppConfig,
    ) -> bool {
        let next = crate::application::icon_tuning::IconTuning::from_config(
            config,
            std::sync::Arc::new(crate::infrastructure::network_path::Win32NetworkPathProbe),
        );
        if next == state.ui.icons {
            return false;
        }
        state.ui.icons = next.clone();
        state.services.role_resolver = std::sync::Arc::new(
            crate::infrastructure::system_icon::DefaultRoleResolver::new(next.clone()),
        );
        state.services.thumbnail_resolver = std::sync::Arc::new(
            crate::infrastructure::thumbnail::ThumbnailResolver::with_tuning(next),
        );
        true
    }

    /// Submits thumbnail generation for the info chip (`ILVN_TIP_THUMBNAIL_WANTED`, #1435).
    ///
    /// The target is the item that the notifying pane's active tab is showing in the chip. The
    /// request is built with the same [`build_role_item`] as the listing's rows (the decisions of
    /// `is_virtual` and the in-archive `entry_fs` do not change per row). The size is the actual
    /// px of the chip's frame ([`TIP_THUMB_PX`]). The resolver is a variant that returns only real
    /// thumbnails; an item that cannot be made falls to an icon, which is read as "no picture".
    ///
    /// The result is dispatched by job ID in [`Self::handle_role_resolved`]. It is not registered
    /// with `roles_updater` — it is separate from resolving the visible range, so that it is not
    /// canceled by scrolling and does not fight over the resolved mark with the grid thumbnail of
    /// the same stable ID.
    ///
    /// [`TIP_THUMB_PX`]: crate::presentation::components::info_tip::TIP_THUMB_PX
    pub(crate) fn request_tip_thumbnail(state: &mut WindowState, pane_index: usize) {
        let Some(tab) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab())
        else {
            return;
        };
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };
        let Some((index, source_id)) = lv.take_pending_tip_thumbnail() else {
            return;
        };
        // The notification is synchronous, so the row should not have shifted, but check so that a
        // different item is not generated.
        if lv.stable_id(index) != Some(source_id) {
            return;
        }
        let Some(item) = lv.item_at(index) else {
            return;
        };
        let dpi = lv.dpi().unwrap_or(96);
        let size =
            (crate::presentation::components::info_tip::TIP_THUMB_PX * dpi as i32 / 96).max(1);
        let current = tab.navigator.get_current_path().clone();
        let fs = tab.navigator.get_current_fs();
        let view_id = tab.view_id;
        let Some(role) = build_role_item(source_id, &item, &current, size, Some(&fs)) else {
            return;
        };
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        // A running job is canceled and replaced even for the same (view, stable ID). On
        // navigation `view_id` does not change and the stable IDs are reassigned, so "the same
        // item" cannot be decided by these two (the result from before the move would be attached
        // to a different item at the destination). The view asks only when it shows the chip, so
        // the cost of replacement is one restart.
        if let Some(old) = state.ui.tip_thumb_job.take() {
            jm.request_cancel(old.job_id);
        }
        let resolver = std::sync::Arc::new(
            crate::infrastructure::thumbnail::ThumbnailResolver::thumbnail_only(
                state.ui.icons.clone(),
            ),
        );
        let job_id = jm.request_role_resolve(
            view_id,
            role,
            crate::application::roles_updater::RoleKind::Thumbnail,
            resolver,
        );
        state.ui.tip_thumb_job = Some(TipThumbJob {
            job_id,
            view_id,
            source_id,
        });
    }

    /// If this is the result of the info-chip job (#1435), hands it to that view and returns
    /// `true`.
    ///
    /// It is matched by job ID alone. Looking at `(view_id, index, kind)` would mix up results
    /// when the thumbnail of the same item (visible-range resolution) is running at the same
    /// time in the grid (the same pattern as #883). The late-arriving result of a canceled job
    /// does not match the ID and is discarded by `mark_resolved` as before.
    fn route_tip_thumbnail(
        state: &mut WindowState,
        job_id: crate::application::job_manager::JobId,
        value: &mut Option<crate::application::roles_updater::RoleValue>,
    ) -> bool {
        let Some(job) = state.ui.tip_thumb_job.filter(|j| j.job_id == job_id) else {
            return false;
        };
        state.ui.tip_thumb_job = None;
        let thumb = match value.take() {
            Some(crate::application::roles_updater::RoleValue::Thumbnail(thumb)) => Some(thumb),
            // A fallback to an icon means "could not be made".
            _ => None,
        };
        let lv = state
            .ui
            .pane_manager
            .panes
            .iter()
            .flat_map(|p| p.tabs.iter())
            .find(|t| t.view_id == job.view_id)
            .and_then(|t| t.list_view.as_ref());
        if let Some(lv) = lv {
            lv.apply_tip_thumbnail(job.source_id, thumb);
        }
        true
    }

    /// Receives `AppMessage::RoleResolved` and updates the icon of one item.
    pub fn handle_role_resolved(
        state: &mut WindowState,
        payload: crate::application::job_manager::RoleResolvedPayload,
    ) {
        let crate::application::job_manager::RoleResolvedPayload {
            job_id,
            view_id,
            index,
            kind,
            value,
        } = payload;

        let mut value = Some(value);
        if Self::route_tip_thumbnail(state, job_id, &mut value) {
            return;
        }
        let Some(value) = value else {
            return;
        };

        // The TreeView ones are spawned directly without going through roles_updater, so for
        // TREE_VIEW_ID the result is forwarded as-is to the icon swap of the HTREEITEM. The LV ones
        // are managed as in-flight via roles_updater, so staleness is decided by `mark_resolved`.
        if view_id == crate::application::roles_updater::TREE_VIEW_ID {
            // The tree resolves only icons (thumbnails are not submitted). If a Thumbnail arrives,
            // value is dropped here and released automatically (#534).
            if let (
                crate::application::roles_updater::RoleKind::Icon,
                crate::application::roles_updater::RoleValue::Icon(icon),
            ) = (kind, value)
            {
                crate::presentation::windows::window_state::tree_controller::TreeController::apply_resolved_icon_to_tree(state, index, icon);
            }
            return;
        }

        // If `mark_resolved` is false (already canceled / overwritten, or the result of a different
        // job), discard without updating the UI. The `job_id` check prevents a late-arriving
        // notification of a canceled job from consuming the new job of the same key (#883).
        if !state
            .ui
            .roles_updater
            .mark_resolved(view_id, index, kind, job_id)
        {
            return;
        }

        // Reverse-look-up (pane, tab) from view_id. The LV ViewId matches Tab.view_id.
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.view_id == view_id)
                    .map(|ti| (pi, ti))
            });
        let Some((pane_idx, tab_idx)) = target else {
            return;
        };
        let active_tab_idx = state.ui.pane_manager.panes[pane_idx].active_tab_index();
        if tab_idx != active_tab_idx {
            // Inactive tab: drawing is re-listed and resubmitted the next time it becomes active,
            // so discard here.
            return;
        }
        // The borrow of lv (an immutable borrow of state) must be closed before roles_updater is
        // mutably borrowed, so the evicted keys are received as the block's return value.
        let evicted_thumbs: Vec<usize> = {
            let Some(lv) = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].list_view else {
                return;
            };
            match (kind, value) {
                (
                    crate::application::roles_updater::RoleKind::Icon,
                    crate::application::roles_updater::RoleValue::Icon(icon),
                ) => {
                    lv.apply_resolved_icon(index, icon);
                    Vec::new()
                }
                // Store the generated thumbnail in the view-side LRU slot (#534 Phase 3). Actual
                // drawing is only in the grid (#535), and if the view side is visible, that cell
                // is partially redrawn (#1661). Receives the keys evicted by exceeding capacity.
                (
                    crate::application::roles_updater::RoleKind::Thumbnail,
                    crate::application::roles_updater::RoleValue::Thumbnail(thumb),
                ) => lv.apply_resolved_thumbnail(index, thumb),
                // Store the cloud sync status (#1105) in the view-side cell-text table. If the
                // "Status" column is visible, only that row is partially redrawn; if not, only the
                // value is kept.
                (
                    crate::application::roles_updater::RoleKind::SyncStatus,
                    crate::application::roles_updater::RoleValue::SyncStatus(status),
                ) => {
                    lv.apply_resolved_cell_text(
                        index,
                        crate::presentation::itemviews::columns::STATUS,
                        sync_status_cell_text(status),
                    );
                    Vec::new()
                }
                // Store the Zone.Identifier zone (#1373) in the view-side cell-text table.
                (
                    crate::application::roles_updater::RoleKind::ZoneId,
                    crate::application::roles_updater::RoleValue::ZoneId(zone),
                ) => {
                    lv.apply_resolved_cell_text(
                        index,
                        crate::presentation::itemviews::columns::ZONE,
                        zone_cell_text(zone),
                    );
                    Vec::new()
                }
                // Item metadata (#1385). Distributes the result of one read to the cell-text table
                // of all 6 columns. A column with no value gets an empty string, which is treated
                // as an empty cell that creates no entry.
                (
                    crate::application::roles_updater::RoleKind::Metadata,
                    crate::application::roles_updater::RoleValue::Metadata(metadata),
                ) => {
                    apply_metadata_cells(lv.as_ref(), index, metadata.as_deref());
                    Vec::new()
                }
                // A mismatch between kind and value (a fallback, etc.) is discarded.
                _ => Vec::new(),
            }
        };
        // A thumbnail evicted from the LRU is returned to unresolved in the resolution layer too.
        // Without this, resubmission is suppressed as "resolved" when it becomes visible again,
        // and it can never be restored, staying a cache miss (#534).
        for evicted_id in evicted_thumbs {
            state.ui.roles_updater.mark_unresolved(
                view_id,
                evicted_id,
                crate::application::roles_updater::RoleKind::Thumbnail,
            );
        }
    }

    /// Discards the role-resolution state and in-flight jobs tied to the given `view_id` (the LV
    /// Tab.view_id). Called before a tab/pane is deleted, to prevent the accumulation of
    /// resolution state and missed background jobs (#477 PR review finding 2).
    pub fn cleanup_roles_for_view(
        state: &mut WindowState,
        view_id: crate::application::roles_updater::ViewId,
    ) {
        // The metadata whole-list scan (#1385) is also cleaned up for the same tab. On a route
        // where the tab has already been removed, the caller calls `cancel_for_view` before
        // removing it.
        super::MetadataSortController::cancel_for_view(state, view_id);
        // The info-chip thumbnail (#1435) is also canceled if it belongs to this tab.
        let tip_job = state.ui.tip_thumb_job.take_if(|job| job.view_id == view_id);
        let Some(jm) = state.services.job_manager.as_ref() else {
            state.ui.roles_updater.clear(view_id, |_| {});
            return;
        };
        if let Some(job) = tip_job {
            jm.request_cancel(job.job_id);
        }
        state
            .ui
            .roles_updater
            .clear(view_id, |id| jm.request_cancel(id));
    }

    /// ListView visible-range change (during scrolling, resize): runs `update_viewport` with the
    /// current visible range. Called on receiving `ILVN_VIEWPORT_CHANGED`.
    pub fn update_roles_viewport_for_active_tab(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        let viewport = pane
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        RolesController::submit_role_jobs(state, view_id, None, viewport);
    }

    /// ListView scroll start: stops submitting new role resolution.
    pub fn pause_roles_for_active_tab(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        state.ui.roles_updater.pause(view_id);
    }

    /// ListView scroll stop: resubmits with the current visible range.
    pub fn resume_roles_for_active_tab(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let view_id = pane.active_tab().view_id;
        let viewport = pane
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.viewport_range())
            .unwrap_or_default();
        let Some(jm) = state.services.job_manager.as_ref() else {
            return;
        };
        let resolvers = RoleResolvers::from_state(state);
        // resume also takes the viewport and calls update_viewport internally.
        state.ui.roles_updater.resume(
            view_id,
            |item, kind| {
                jm.request_role_resolve(view_id, item.clone(), kind, resolvers.for_kind(kind))
            },
            |id| jm.request_cancel(id),
        );
        // The sync inside resume uses the last saved viewport, but the viewport may have changed
        // during scrolling, so update explicitly with the latest value.
        state.ui.roles_updater.update_viewport(
            view_id,
            viewport,
            |item, kind| {
                jm.request_role_resolve(view_id, item.clone(), kind, resolvers.for_kind(kind))
            },
            |id| jm.request_cancel(id),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::itemviews::columns;
    use crate::presentation::itemviews::item_list_view::ViewMode;
    use std::path::PathBuf;

    // ---- Info-chip thumbnails (#1435) ----

    #[derive(Debug)]
    struct StubThumb(isize);

    impl crate::application::roles_updater::ThumbBitmap for StubThumb {
        fn hbitmap(&self) -> isize {
            self.0
        }
    }

    /// Loads `items` into the listing and returns the observation handles for the chip's request
    /// entrance and receiver.
    fn seed_tip_list(
        state: &mut WindowState,
        items: Vec<crate::domain::FileItem>,
    ) -> (
        crate::tests::mocks::ui_mock::PendingTipThumbnail,
        crate::tests::mocks::ui_mock::AppliedTipThumbnails,
    ) {
        use crate::presentation::windows::window_state::pane_test_support::enable_role_resolve_jobs;
        let mock = crate::tests::mocks::ui_mock::MockListView::new();
        mock.set_viewport(0, 5);
        let handles = (
            mock.pending_tip_thumbnail.clone(),
            mock.tip_thumbnails.clone(),
        );
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        enable_role_resolve_jobs(state);
        super::super::DirectoryListingController::apply_items_to_pane(state, 0, items, None, true)
            .expect("apply_items_to_pane should succeed");
        handles
    }

    fn images(n: usize) -> Vec<crate::domain::FileItem> {
        use crate::presentation::windows::window_state::pane_test_support::mk_item;
        (0..n).map(|i| mk_item(&format!("p{i}.png"))).collect()
    }

    /// The chip's request is one per window and does not go on the visible-range resolution
    /// (`roles_updater`). Asking again replaces it even for the same item — on navigation
    /// `view_id` does not change and the stable IDs are reassigned, so the same (view, stable ID)
    /// can still be a different item (if it were rejected by duplicate suppression, the job for
    /// the destination's item would not be submitted and the result from before the move would
    /// be attached).
    #[test]
    fn tip_thumbnail_request_runs_one_job_outside_the_roles_updater() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, thumbnail_role_submitted,
        };
        let mut state = create_test_state();
        let (pending, _) = seed_tip_list(&mut state, images(5));
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;

        *pending.lock().unwrap() = Some((2, 2));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let first = state.ui.tip_thumb_job.expect("should be submitted");
        assert_eq!((first.view_id, first.source_id), (view_id, 2));
        assert!(
            pending.lock().unwrap().is_none(),
            "the request should be taken out"
        );
        assert!(
            !thumbnail_role_submitted(&state, 2),
            "no thumbnail goes on details-view visible-range resolution (the chip is separate)"
        );

        // Replaced even for the same (view, stable ID).
        *pending.lock().unwrap() = Some((2, 2));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let again = state.ui.tip_thumb_job.expect("should be replaced");
        assert_eq!(again.source_id, 2);
        assert_ne!(again.job_id, first.job_id);

        // Replaced for a different item too.
        *pending.lock().unwrap() = Some((3, 3));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let second = state.ui.tip_thumb_job.expect("should be replaced");
        assert_eq!(second.source_id, 3);
        assert_ne!(second.job_id, first.job_id);
    }

    /// The result is dispatched by job ID and delivered to the view's `apply_tip_thumbnail`, and
    /// the late-arriving result of a canceled (replaced) job is not delivered. A fallback to an
    /// icon means "could not be made".
    #[test]
    fn tip_thumbnail_result_routes_by_job_id() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        let mut state = create_test_state();
        let (pending, tips) = seed_tip_list(&mut state, images(5));
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let payload = |job_id, index, value| RoleResolvedPayload {
            job_id,
            view_id,
            index,
            kind: RoleKind::Thumbnail,
            value,
        };

        *pending.lock().unwrap() = Some((1, 1));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let stale = state.ui.tip_thumb_job.unwrap().job_id;
        *pending.lock().unwrap() = Some((2, 2));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let live = state.ui.tip_thumb_job.unwrap().job_id;

        RolesController::handle_role_resolved(
            &mut state,
            payload(stale, 1, RoleValue::Thumbnail(Box::new(StubThumb(11)))),
        );
        assert!(
            tips.lock().unwrap().is_empty(),
            "the result of a replaced job should not arrive"
        );

        RolesController::handle_role_resolved(
            &mut state,
            payload(live, 2, RoleValue::Thumbnail(Box::new(StubThumb(22)))),
        );
        assert_eq!(*tips.lock().unwrap(), vec![(2, Some(22))]);
        assert_eq!(
            state.ui.tip_thumb_job, None,
            "the wait should be cleared on arrival"
        );

        *pending.lock().unwrap() = Some((3, 3));
        RolesController::request_tip_thumbnail(&mut state, 0);
        let icon_job = state.ui.tip_thumb_job.unwrap().job_id;
        RolesController::handle_role_resolved(
            &mut state,
            payload(icon_job, 3, RoleValue::Icon(Default::default())),
        );
        assert_eq!(tips.lock().unwrap().last(), Some(&(3, None)));
    }

    /// Cleaning up a tab also drops that tab's chip job (since the destination is gone).
    #[test]
    fn cleanup_drops_the_tip_job_of_the_view() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        let mut state = create_test_state();
        let (pending, _) = seed_tip_list(&mut state, images(3));
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        *pending.lock().unwrap() = Some((1, 1));
        RolesController::request_tip_thumbnail(&mut state, 0);
        assert!(state.ui.tip_thumb_job.is_some());
        RolesController::cleanup_roles_for_view(&mut state, view_id);
        assert_eq!(state.ui.tip_thumb_job, None);
    }

    /// The column resolution gate opens only **when a column is visible in details (List) mode**
    /// (#1105 / #1373). Grid / tree have no columns at all, so nothing is submitted even if the
    /// visible set still holds them.
    #[test]
    fn column_roles_are_wanted_only_for_the_list_mode_with_the_status_column() {
        use crate::application::roles_updater::RoleKind;
        let with_status = [columns::NAME, columns::STATUS];
        let without = [columns::NAME, columns::SIZE];
        assert_eq!(
            column_roles_wanted(ViewMode::List, &with_status),
            vec![RoleKind::SyncStatus]
        );
        assert_eq!(column_roles_wanted(ViewMode::List, &without), Vec::new());
        for mode in [ViewMode::Grid, ViewMode::Tree] {
            assert_eq!(
                column_roles_wanted(mode, &with_status),
                Vec::new(),
                "{mode:?}"
            );
        }
        // If multiple asynchronously resolved columns are visible, all are requested in visible
        // order (#1373).
        let with_status_and_zone = [columns::NAME, columns::STATUS, columns::ZONE];
        assert_eq!(
            column_roles_wanted(ViewMode::List, &with_status_and_zone),
            vec![RoleKind::SyncStatus, RoleKind::ZoneId]
        );
    }

    /// A known status falls to a label, and an unknown value or no status falls to an empty cell
    /// (#1105). Assigning a label to an unknown value would present a status that was never
    /// measured as if it were certain.
    #[test]
    fn sync_status_cell_text_maps_known_states_and_blanks_the_rest() {
        use crate::domain::sync_status::SyncStatus;
        for s in [
            SyncStatus::OnlineOnly,
            SyncStatus::AvailableOnDevice,
            SyncStatus::AlwaysAvailable,
            SyncStatus::SyncPending,
            SyncStatus::Excluded,
        ] {
            assert!(
                !sync_status_cell_text(Some(s)).is_empty(),
                "{s:?} needs a label"
            );
        }
        assert_eq!(sync_status_cell_text(Some(SyncStatus::Unknown(7))), "");
        assert_eq!(sync_status_cell_text(None), "");
    }

    /// Every zone value (including `ZoneId::Unknown`) falls to a label, and an item with no stream
    /// (`None`) falls to an empty cell (#1373). Unlike `SyncStatus`, `ZoneId::Unknown` also has
    /// the label "Unknown zone", so only `None` becomes an empty cell.
    #[test]
    fn zone_cell_text_maps_every_zone_and_blanks_none() {
        use crate::domain::zone_identifier::ZoneId;
        for z in ZoneId::ALL {
            assert!(!zone_cell_text(Some(*z)).is_empty(), "{z:?} needs a label");
        }
        assert_eq!(zone_cell_text(None), "");
    }

    /// The label keys of the "Status" column are defined in both the en and ja ftl (#1105).
    ///
    /// Both the column label and the status values use dynamic key resolution
    /// ([`crate::infrastructure::i18n::tr`]), so even with a missing key **the build passes and
    /// the ID string appears on screen as-is at run time** (the same trade-off that `columns.rs`
    /// states explicitly). The i18n loader is uninitialized in tests = `tr` always returns the ID,
    /// so it cannot be detected from the resolved result. Look at the contents of the ftl
    /// directly.
    #[test]
    fn status_column_labels_exist_in_both_catalogs() {
        use crate::domain::sync_status::SyncStatus;
        const EN: &str = include_str!("../../../../assets/i18n/en/nextfiler.ftl");
        const JA: &str = include_str!("../../../../assets/i18n/ja/nextfiler.ftl");
        let mut keys: Vec<&str> = vec![
            columns::column_def(columns::STATUS)
                .expect("the Status column should be in the registry")
                .label_key,
        ];
        keys.extend(
            [
                SyncStatus::OnlineOnly,
                SyncStatus::AvailableOnDevice,
                SyncStatus::AlwaysAvailable,
                SyncStatus::SyncPending,
                SyncStatus::Excluded,
            ]
            .iter()
            .filter_map(|s| s.label_key()),
        );
        for (lang, catalog) in [("en", EN), ("ja", JA)] {
            for key in &keys {
                assert!(
                    catalog
                        .lines()
                        .any(|l| l.trim_start().starts_with(&format!("{key} ="))),
                    "the {lang} ftl lacks `{key}`"
                );
            }
        }
    }

    /// The label key of the "Zone" column and the label keys of all zone values are defined in
    /// both the en and ja ftl (#1373). The reason is the same as
    /// `status_column_labels_exist_in_both_catalogs` (dynamic key resolution lets the build pass).
    #[test]
    fn every_zone_label_key_exists_in_both_catalogs() {
        use crate::domain::zone_identifier::ZoneId;
        const EN: &str = include_str!("../../../../assets/i18n/en/nextfiler.ftl");
        const JA: &str = include_str!("../../../../assets/i18n/ja/nextfiler.ftl");
        let mut keys: Vec<&str> = vec![
            columns::column_def(columns::ZONE)
                .expect("the Zone column should be in the registry")
                .label_key,
        ];
        keys.extend(ZoneId::ALL.iter().map(|z| z.label_key()));
        for (lang, catalog) in [("en", EN), ("ja", JA)] {
            for key in &keys {
                assert!(
                    catalog
                        .lines()
                        .any(|l| l.trim_start().starts_with(&format!("{key} ="))),
                    "the {lang} ftl lacks `{key}`"
                );
            }
        }
    }

    /// The sync status of `AppMessage::RoleResolved` reaches the view keyed by the **stable ID and
    /// the "Status" column** (#1105). Keying by the display index would put the value on a
    /// different row after a sort or after applying a diff (the pattern of #548).
    #[test]
    fn resolved_sync_status_reaches_the_view_keyed_by_stable_id_and_column() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::domain::sync_status::SyncStatus;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 3, RoleKind::SyncStatus);

        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 3,
                kind: RoleKind::SyncStatus,
                value: RoleValue::SyncStatus(Some(SyncStatus::OnlineOnly)),
            },
        );

        let cells = cells.lock().unwrap();
        assert_eq!(
            cells.get(&(3, columns::STATUS)).map(String::as_str),
            Some(sync_status_cell_text(Some(SyncStatus::OnlineOnly)).as_str()),
            "the localized label should land in the \"Status\" column of stable ID 3"
        );
        assert_eq!(
            cells.len(),
            1,
            "nothing should land in other rows or columns"
        );
    }

    /// An item with no status (non-cloud, etc.) gets an empty cell = no entry is created (#1105).
    /// Filling with an empty string would inflate the side table to every item.
    #[test]
    fn resolved_sync_status_of_none_leaves_the_cell_empty() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::STATUS);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 2, RoleKind::SyncStatus);

        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 2,
                kind: RoleKind::SyncStatus,
                value: RoleValue::SyncStatus(None),
            },
        );
        assert!(cells.lock().unwrap().is_empty());
    }

    /// Even when several metadata columns are shown, only one role kind is requested (#1385). The
    /// 6 columns request the same `RoleKind::Metadata`, so without deduplication the same kind
    /// would line up as many times as there are columns. The order relative to other
    /// asynchronously resolved columns keeps the visible order (first appearance).
    #[test]
    fn column_roles_wanted_dedups_metadata_kind() {
        use crate::application::roles_updater::RoleKind;
        let cols = [
            columns::NAME,
            columns::TITLE,
            columns::ARTIST,
            columns::STATUS,
            columns::PAGES,
        ];
        assert_eq!(
            column_roles_wanted(ViewMode::List, &cols),
            vec![RoleKind::Metadata, RoleKind::SyncStatus]
        );
        assert_eq!(
            column_roles_wanted(ViewMode::Grid, &cols),
            Vec::new(),
            "the grid has no columns"
        );
    }

    /// Formatting of each field (#1385). The date-time is local time in the same
    /// `%Y/%m/%d %H:%M` as the "Modified" column, the image size is `16 × 8` only when both are
    /// present, the artist is joined with `; `, and no value is an empty string.
    #[test]
    fn metadata_cell_text_formats_each_field() {
        use crate::domain::item_metadata::{ItemMetadata, MetadataField};
        use chrono::TimeZone;
        let taken: std::time::SystemTime = chrono::Local
            .with_ymd_and_hms(2021, 5, 6, 7, 8, 9)
            .single()
            .expect("unambiguous local time")
            .into();
        let m = ItemMetadata {
            date_taken: Some(taken),
            width: Some(16),
            height: Some(8),
            title: Some("曲タイトル".into()),
            artists: vec!["歌手A".into(), "歌手B".into()],
            album: Some("アルバムX".into()),
            page_count: Some(7),
        };
        let text = |f| metadata_cell_text(f, Some(&m));
        assert_eq!(text(MetadataField::DateTaken), "2021/05/06 07:08");
        assert_eq!(text(MetadataField::Dimensions), "16 \u{00D7} 8");
        assert_eq!(text(MetadataField::Title), "曲タイトル");
        assert_eq!(text(MetadataField::Artist), "歌手A; 歌手B");
        assert_eq!(text(MetadataField::Album), "アルバムX");
        assert_eq!(text(MetadataField::PageCount), "7");

        // Width alone does not produce an image size. No value and no metadata are all empty
        // strings.
        let width_only = ItemMetadata {
            width: Some(16),
            ..Default::default()
        };
        assert_eq!(
            metadata_cell_text(MetadataField::Dimensions, Some(&width_only)),
            ""
        );
        for f in MetadataField::ALL {
            assert_eq!(
                metadata_cell_text(f, Some(&ItemMetadata::default())),
                "",
                "{f:?}"
            );
            assert_eq!(metadata_cell_text(f, None), "", "{f:?}");
        }
    }

    /// The metadata of `AppMessage::RoleResolved` reaches the view keyed by the **stable ID and the
    /// 6 metadata columns** (#1385). Entries are created only for the columns of fields that have
    /// a value, and nothing lands in other rows or columns.
    #[test]
    fn resolved_metadata_reaches_all_six_columns_keyed_by_stable_id() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::domain::item_metadata::ItemMetadata;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::TITLE);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 3, RoleKind::Metadata);

        let m = ItemMetadata {
            date_taken: Some(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(86_400 * 365),
            ),
            width: Some(16),
            height: Some(8),
            title: Some("題".into()),
            artists: vec!["甲".into(), "乙".into()],
            album: Some("盤".into()),
            page_count: Some(7),
        };
        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 3,
                kind: RoleKind::Metadata,
                value: RoleValue::Metadata(Some(std::sync::Arc::new(m.clone()))),
            },
        );

        let cells = cells.lock().unwrap();
        for (column, field) in columns::METADATA_COLUMNS {
            assert_eq!(
                cells.get(&(3, column)).map(String::as_str),
                Some(metadata_cell_text(field, Some(&m)).as_str()),
                "{column:?}"
            );
        }
        assert_eq!(
            cells.len(),
            6,
            "nothing should land in other rows or columns"
        );
    }

    /// An item with no value (`None`) gets empty cells in all 6 columns = no entry is created
    /// (#1385).
    #[test]
    fn resolved_metadata_of_none_leaves_every_cell_empty() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::TITLE);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 2, RoleKind::Metadata);

        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 2,
                kind: RoleKind::Metadata,
                value: RoleValue::Metadata(None),
            },
        );
        assert!(cells.lock().unwrap().is_empty());
    }

    /// The zone of `AppMessage::RoleResolved` reaches the view keyed by the **stable ID and the
    /// "Zone" column** (#1373). Same shape as
    /// `resolved_sync_status_reaches_the_view_keyed_by_stable_id_and_column`.
    #[test]
    fn resolved_zone_id_reaches_the_view_keyed_by_stable_id_and_column() {
        use crate::application::job_manager::RoleResolvedPayload;
        use crate::application::roles_updater::{RoleKind, RoleValue};
        use crate::domain::zone_identifier::ZoneId;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, in_flight_job, mk_item, seed_list_with_viewport_observing_cells,
        };
        use crate::presentation::windows::window_state::view_settings_controller::ViewSettingsController;

        let mut state = create_test_state();
        let items: Vec<crate::domain::FileItem> =
            (0..10).map(|i| mk_item(&format!("f{i}.txt"))).collect();
        let cells = seed_list_with_viewport_observing_cells(&mut state, items, 5);
        ViewSettingsController::toggle_column(&mut state, columns::ZONE);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = in_flight_job(&state, 3, RoleKind::ZoneId);

        RolesController::handle_role_resolved(
            &mut state,
            RoleResolvedPayload {
                job_id,
                view_id,
                index: 3,
                kind: RoleKind::ZoneId,
                value: RoleValue::ZoneId(Some(ZoneId::Internet)),
            },
        );

        let cells = cells.lock().unwrap();
        assert_eq!(
            cells.get(&(3, columns::ZONE)).map(String::as_str),
            Some(zone_cell_text(Some(ZoneId::Internet)).as_str()),
            "the localized label should land in the \"Zone\" column of stable ID 3"
        );
        assert_eq!(
            cells.len(),
            1,
            "nothing should land in other rows or columns"
        );
    }

    /// The share root of a WSL distribution is treated as virtual = not handed to the shell API
    /// (#658 review P1). Both the `wsl://` section listing and the pinned listing pass through
    /// this decision.
    #[test]
    fn wsl_distribution_share_root_resolves_as_virtual() {
        for p in [
            r"\\wsl.localhost\Ubuntu",
            r"\\wsl.localhost\Ubuntu-24.04",
            r"\\wsl.localhost\docker-desktop",
            r"\\wsl$\Ubuntu",
        ] {
            assert!(resolves_as_virtual(&PathBuf::from(p)), "{p}");
        }
    }

    /// **Under** the share root, the real icon is resolved. Making these virtual too would give
    /// all files inside WSL the same generic icon (they are already mounted by listing, so
    /// there is no additional cost of shell resolution either).
    #[test]
    fn paths_inside_a_distribution_resolve_for_real() {
        for p in [
            r"\\wsl.localhost\Ubuntu\home",
            r"\\wsl.localhost\Ubuntu\etc\hosts",
        ] {
            assert!(!resolves_as_virtual(&PathBuf::from(p)), "{p}");
        }
    }

    /// A path containing an abnormal name is treated as virtual = not handed to the shell API
    /// (#1719).
    ///
    /// `SHGetFileInfoW` fails on such a name, and `get_file_icon`, which does not look at the
    /// return value, makes the **icon at index 0** from the zero-valued `SHFILEINFOW`. If the
    /// decision covers it, an ordinary icon based on kind + extension appears. **Not only the
    /// leaf but also the ancestors are checked** — everything inside `dotdir.` cannot be pointed
    /// at by the shell.
    #[test]
    fn paths_with_abnormal_names_resolve_as_virtual() {
        for p in [
            r"C:\dir\dot.",
            "C:\\dir\\space ",
            r"C:\dir\CON",
            // If an ancestor has an abnormal name, what is under it cannot be pointed at either
            r"C:\dotdir.\child.txt",
            r"C:\AUX\sub\deep.txt",
        ] {
            assert!(resolves_as_virtual(&PathBuf::from(p)), "{p}");
        }
        // A reserved name + extension is an ordinary file (do not break the granularity of #1706
        // here either).
        for p in [r"C:\dir\CON.txt", r"C:\dir\a.b", "C:\\dir\\a b"] {
            assert!(!resolves_as_virtual(&PathBuf::from(p)), "{p}");
        }
    }

    /// The existing decisions (cloud URL / ID, relative path, shell parsing name, local real path)
    /// are unchanged.
    #[test]
    fn existing_classification_is_unchanged() {
        for virtual_path in [
            "https://contoso.sharepoint.com/sites/Team",
            "gdrive://abc123",
            r"folder\file.txt", // a relative path such as inside an archive
        ] {
            assert!(
                resolves_as_virtual(&PathBuf::from(virtual_path)),
                "{virtual_path}"
            );
        }
        for real_path in [
            r"C:\Users\foo",
            r"C:\",
            r"\\server\share", // a UNC path other than WSL is really resolved as before
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", // a shell parsing name
        ] {
            assert!(
                !resolves_as_virtual(&PathBuf::from(real_path)),
                "{real_path}"
            );
        }
    }

    /// `entry_fs` is set only for "an archive's current location, a file row, with an FS" (#1445).
    /// If it were set for a real path, a directory, or no FS, an item outside the archive would be
    /// read or a row without content would be read.
    #[test]
    fn build_role_item_attaches_entry_fs_only_inside_archive() {
        use crate::domain::FileItem;
        use crate::domain::file_system::{FileSystem, FileType};
        use crate::infrastructure::archive_filesystem::ArchiveFileSystem;
        use crate::infrastructure::zip_provider::ZipArchiveProvider;
        use std::sync::Arc;

        let fs: Arc<dyn FileSystem> = Arc::new(ArchiveFileSystem::new(
            PathBuf::from("no-such.zip"),
            Arc::new(ZipArchiveProvider::default()),
        ));
        let archive = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::Physical(PathBuf::from("C:\\work\\a.zip"))),
            internal_path: PathBuf::new(),
        };
        let physical = VirtualPath::Physical(PathBuf::from("C:\\work"));
        let file = FileItem::new(
            "a.jpg".to_string(),
            PathBuf::from("pics/a.jpg"),
            FileType::File,
            1,
            None,
            0,
        );
        let dir = FileItem::new(
            "pics".to_string(),
            PathBuf::from("pics"),
            FileType::Directory,
            0,
            None,
            0,
        );
        let entry_fs = |item: &FileItem, cur: &VirtualPath, fs: Option<&Arc<dyn FileSystem>>| {
            build_role_item(0, item, cur, 96, fs)
                .expect("role item")
                .entry_fs
        };
        assert!(entry_fs(&file, &archive, Some(&fs)).is_some());
        assert!(entry_fs(&dir, &archive, Some(&fs)).is_none());
        assert!(entry_fs(&file, &physical, Some(&fs)).is_none());
        assert!(entry_fs(&file, &archive, None).is_none());
    }

    /// A Google-native item's role name carries the registered icon extension (#3066) — and only
    /// when it is registered — while an ordinary item keeps its exact name. The registration is
    /// pinned through the seam, so dropping the naming from the one builder of list rows fails on
    /// any machine, with or without Google Drive for desktop.
    #[test]
    fn build_role_item_names_google_items_for_icon_lookup() {
        use crate::domain::FileItem;
        use crate::domain::file_system::{FileType, ItemSubkind};
        use crate::domain::google_export::GoogleNativeKind;

        let current = VirtualPath::Physical(PathBuf::from("C:\\work"));
        let subkind = Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document));
        let doc = FileItem::new(
            "メモ".to_string(),
            PathBuf::from("gdrive://DOC"),
            FileType::File,
            0,
            None,
            0,
        )
        .with_subkind(subkind);
        let named = |registered: bool| {
            build_role_item_with(0, &doc, &current, 96, None, |_| registered)
                .expect("role item")
                .name
        };
        assert_eq!(named(true), "メモ.gdoc");
        assert_eq!(named(false), "メモ");
        // The production entry point goes through the same naming with the real check.
        assert_eq!(
            build_role_item(0, &doc, &current, 96, None)
                .expect("role item")
                .name,
            crate::infrastructure::system_icon::icon_lookup_name("メモ", subkind)
        );

        let plain = FileItem::new(
            "メモ".to_string(),
            PathBuf::from("gdrive://DOC"),
            FileType::File,
            0,
            None,
            0,
        );
        let role = build_role_item(0, &plain, &current, 96, None).expect("role item");
        assert_eq!(role.name, "メモ");
    }

    /// The remote icon MIME is set only for a Google-native item whose extension is unregistered.
    /// Fails if it is set when registered, missing when unregistered, or set for an ordinary file.
    #[test]
    fn build_role_item_sets_remote_mime_only_when_extension_unregistered() {
        use crate::domain::FileItem;
        use crate::domain::file_system::{FileType, ItemSubkind};
        use crate::domain::google_export::GoogleNativeKind;

        let current = VirtualPath::Physical(PathBuf::from("C:\\work"));
        let doc = FileItem::new(
            "メモ".to_string(),
            PathBuf::from("gdrive://DOC"),
            FileType::File,
            0,
            None,
            0,
        )
        .with_subkind(Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document)));
        let role = |registered: bool| {
            build_role_item_with(0, &doc, &current, 96, None, |_| registered).expect("role item")
        };
        let registered = role(true);
        assert_eq!(registered.remote_icon_mime, None);
        assert_eq!(registered.name, "メモ.gdoc");
        let unregistered = role(false);
        assert_eq!(
            unregistered.remote_icon_mime,
            Some("application/vnd.google-apps.document")
        );
        assert_eq!(unregistered.name, "メモ");

        let plain = FileItem::new(
            "メモ".to_string(),
            PathBuf::from("gdrive://DOC"),
            FileType::File,
            0,
            None,
            0,
        );
        for reg in [true, false] {
            let r =
                build_role_item_with(0, &plain, &current, 96, None, |_| reg).expect("role item");
            assert_eq!(r.remote_icon_mime, None);
        }
    }
}
