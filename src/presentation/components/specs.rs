use crate::application::item_model::{IconRef, ItemModel, SortSpec};
use crate::application::mark_pattern::MarkPatternSpec;
use crate::application::roles_updater::ViewportRange;
use crate::domain::file_system::{FileItem, NameEquivalence};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::breadcrumb::BreadcrumbSegment;
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::toolbar::CommandContext;
use crate::presentation::theme::{CommandBarColors, DriveBarColors, Theme};
use windows::Win32::Foundation::{COLORREF, HWND, POINT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

/// Abstract interface for ListView operations (a port of the presentation layer).
///
/// The application layer (pane_controller / command_handler / keyboard, etc.) drives the list
/// view through this trait. The production implementation is the owner-draw unified view
/// [`ItemListView`](crate::presentation::itemviews::item_list_view::ItemListView).
/// Data is passed by `set_model` with an [`ItemModel`], not by a per-row `add_item` (#480).
///
/// Two vocabularies of selection: the highlight selection / focus (`set_selected_item` /
/// `get_selected_item_index(es)` / `get_focused_item_index` / `remove_selection_and_focus` /
/// `clear_all_selection_and_focus`), and the checked set that file operations act on
/// (`is_selected` = the check test / `toggle_selection` / `select_all` / `has_any_checked`).
/// One operation of the differential list update (#548): a change per [`FileItem`] that
/// normalizes a file-watch event.
pub enum ListDiff {
    /// Insert (keeping the sort order).
    Insert(FileItem),
    /// Remove (identified by name).
    Remove(String),
    /// Content update (the name is unchanged; only the size / modified time change).
    Update { name: String, item: FileItem },
    /// Rename (`old_name` to `item` (new name / path)).
    Rename { old_name: String, item: FileItem },
    /// Insert / update identified by `item.path` (#2250). If a row with the same path already
    /// exists, it is replaced and repositioned; otherwise the item is inserted keeping the sort
    /// order. A search result list can hold several rows with the same name, so the name key
    /// ([`Insert`](Self::Insert) / [`Update`](Self::Update)) does not determine a unique row.
    UpsertPath(FileItem),
    /// Remove one row with `path` (#2250). The path version of the name key
    /// ([`Remove`](Self::Remove)).
    RemovePath(std::path::PathBuf),
}

/// The result of [`ListViewOperation::apply_diff`]. The display positions and the stable ID the
/// receiving side needs to update `roles_updater` incrementally. `old_pos` is the display index
/// of the removal / move source, `new_pos` that of the insertion / move destination.
pub struct ListDiffApplied {
    pub old_pos: Option<usize>,
    pub new_pos: Option<usize>,
    pub source_id: usize,
}

/// The operation kind adopted on a drop of the internal D&D (#587). The source view decides it
/// from the modifier keys; for `Default`, the parent settles it after resolving the destination
/// into "move on the same volume, copy on another volume".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropEffectKind {
    /// `Ctrl` held = copy.
    Copy,
    /// `Shift` held = move.
    Move,
    /// `Ctrl+Shift` held = create a shortcut (#590). Local destinations only.
    Link,
    /// No modifier = move on the same volume / copy to another volume (settled by the parent).
    Default,
}

/// The items selectable in the menu shown on a right-drag drop (#590) (#2447). They are narrowed
/// by both the effects the drag source allows (OLE's `dwOKEffects`) and the circumstances of the
/// destination and source (a shortcut is limited to a local destination).
/// Items that cannot be chosen are shown disabled (dimmed).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DropMenuItems {
    pub copy: bool,
    pub move_: bool,
    pub link: bool,
}

/// How a drag from the list (the tree is the same view) is carried out (#2447).
/// `FileOperationController::drag_start_plan` decides it from the selection, and
/// `item_list_view::dnd` follows it.
#[derive(Debug, PartialEq, Eq)]
pub enum DragStartPlan {
    /// Every item is a local physical path. Starts an OLE drag with `CF_HDROP` (the shell's
    /// `IDataObject`) and allows only `ok_effects` as the drag source (a source that cannot be
    /// moved allows only copy and link).
    Local {
        paths: Vec<std::path::PathBuf>,
        ok_effects: windows::Win32::System::Ole::DROPEFFECT,
    },
    /// Non-local (cloud / archive). Tries a virtual drag with delayed rendering (#597).
    Virtual,
    /// Does not start OLE and turns to the manual internal D&D.
    Manual,
}

/// How the destination of a drop is designated (#1730).
///
/// The D&D gatekeeper (`resolve_drop_target` of `FileOperationController` and its 4 callers)
/// could originally take only "the HWND of the drop target view and client coordinates". A tab
/// has neither an HWND nor coordinates (it is only a rectangle inside a band), so **the way of
/// designating the destination itself** is widened here, and the difference is confined to the
/// step that builds `(target_dir, dest_fs)`. The allowed/denied decision (`evaluate_drop`) and
/// the submission (`submit_transfer`) are shared completely by both.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DropDestination {
    /// A point on an item view (the list pane or the tree). The coordinates are client
    /// coordinates of `view`.
    View { view: HWND, x: i32, y: i32 },
    /// Tab `tab_index` of pane `pane_index` (#1730). The destination is **the location that tab
    /// has open**, which is not necessarily the active tab (a background tab may have another FS
    /// open).
    Tab { pane_index: usize, tab_index: usize },
    /// A button of the folder bar (#1431) = bookmark `index`. `generation` is the generation of
    /// the bookmarks when the index was counted; if the list changed during the drag, it is not
    /// made the destination.
    RegisteredFolder { index: usize, generation: u64 },
}

/// The destination label of the drop description shown beside the cursor during a drag
/// (`CFSTR_DROPDESCRIPTION`, #2745).
///
/// It carries only the **kind** of destination and the **name** to embed in the text. The text
/// itself ("Move to …" and the like) is built by the display side by combining it with the
/// effect of the modifier keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropLabel {
    /// The display name of the destination folder.
    Into(String),
    /// A drop onto a tag node (#1770). The tag name.
    AssignTag(String),
    /// Reordering within the Pinned section (#1899). It is not a transfer, so it carries no name.
    Reorder,
}

/// The settled information of a drop of the internal D&D (#587). The source view settles it at
/// `WM_LBUTTONUP` and holds it; on receiving `ILVN_DROP`, the parent takes it with
/// `take_pending_drop()` and submits the transfer.
pub struct PendingDrop {
    /// The drop target.
    pub target: DropDestination,
    /// The operation kind by the modifier keys.
    pub effect: DropEffectKind,
}

pub trait ListViewOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn set_visible(&self, visible: bool);
    fn set_columns(&self, theme: &Theme);
    fn update_column_headers(&self, theme: &Theme);
    /// Replaces the model to display (reflecting the list). The view owns the model.
    fn set_model(&self, model: Box<dyn ItemModel>);
    /// Appends a batch of the streaming listing to the end in arrival order (#533). Keeps the
    /// scroll position and the selection and only increases the count. A no-op for models other
    /// than the flat model. The default is a no-op.
    ///
    /// The caller must register the appended rows with the role resolution layer through
    /// [`RolesController::append_role_items_for_pane`](crate::presentation::windows::window_state::RolesController::append_role_items_for_pane)
    /// (#1121). Without it, the items of the resolution layer stay as they were before the
    /// append, and the rows are not submitted even when they enter the visible range, so they
    /// keep the provisional icon.
    fn append_streaming_batch(&self, _items: Vec<FileItem>) {}
    /// Reflects an asynchronously resolved real icon into one row (on receiving
    /// `AppMessage::RoleResolved`). `source_id` is the stable ID of the model (so that the right
    /// row is updated even when the display index shifts through a differential update, #548).
    /// `icon` is a pair of the icon index and the shell's overlay index (#898).
    fn apply_resolved_icon(&self, source_id: usize, icon: IconRef);
    /// Reflects an asynchronously generated thumbnail (an owning `HBITMAP` handle) into one row
    /// (on receiving the Thumbnail of `AppMessage::RoleResolved`, #534). `source_id` is the
    /// stable ID of the model. It goes only as far as storing it in the view's thumbnail LRU
    /// cache (the actual drawing is #535). When `_thumb` is accepted and then stored or
    /// discarded, the `HBITMAP` is released by the drop of the `Box`.
    ///
    /// The return value is the list of stable IDs set aside for exceeding the capacity (the
    /// caller removes them from `resolved` of the resolution layer). The default is a no-op
    /// (a view without thumbnail support) and returns an empty `Vec`.
    fn apply_resolved_thumbnail(
        &self,
        _source_id: usize,
        _thumb: Box<dyn crate::application::roles_updater::ThumbBitmap>,
    ) -> Vec<usize> {
        Vec::new()
    }
    /// Reflects an asynchronously resolved cell text into one cell of one row (the "Status"
    /// column #1105 / the size column #39). `source_id` is the stable ID of the model. An empty
    /// string means "no value" and is treated as an empty cell.
    ///
    /// It is used not only for columns whose value cannot be derived synchronously from
    /// `ItemRoles` ([`columns::resolved_role`] returns `Some`) but also for **columns that should
    /// be overwritten with a value obtained later** (the folder size calculation replaces the
    /// ` <dir>` of the size column). The value placed is cleared by re-listing (`set_model`) and
    /// by the differential application. The default is a no-op.
    ///
    /// [`columns::resolved_role`]: crate::presentation::itemviews::columns::resolved_role
    fn apply_resolved_cell_text(
        &self,
        _source_id: usize,
        _column: crate::presentation::itemviews::columns::ColumnId,
        _text: String,
    ) {
    }
    /// Reflects a value restored from the persistent cache (folder size, #1415) into one cell of
    /// one row. The entry point is the same as `apply_resolved_cell_text`, but the value is
    /// placed with a mark (`stale`) saying it was **not measured on the spot**. It is drawn in a
    /// lighter color (see the `ItemListView` implementation). The default is a no-op.
    fn apply_cached_cell_text(
        &self,
        _source_id: usize,
        _column: crate::presentation::itemviews::columns::ColumnId,
        _text: String,
    ) {
    }
    /// Registers an SVG resource as a custom icon and returns its iIcon (#656). The same
    /// resource is cached in the view and registered only once. Use it by setting this iIcon on
    /// a row with `apply_resolved_icon`. `tint` is `0xRRGGBB` (`None` keeps the original color of
    /// the SVG). The default is unsupported (-1).
    fn custom_icon_from_svg(&self, _res_id: u16, _tint: Option<u32>) -> i32 {
        -1
    }
    /// Reflects one file system difference into the model, the selection, the scroll position
    /// and the resolved icons (#548). `None` for models other than the flat model or when the
    /// target is absent. The default is a no-op.
    fn apply_diff(&self, _diff: ListDiff) -> Option<ListDiffApplied> {
        None
    }
    /// The paths of the rows that are any of `prefixes` themselves or under one (respecting
    /// separator boundaries) (#2250). Empty for models other than the flat model (the tree) and
    /// for unsupported views. The default is a no-op.
    fn paths_under_any(
        &self,
        _prefixes: &std::collections::HashSet<std::path::PathBuf>,
    ) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    /// The current visible range (used to start the viewport of the role resolution).
    fn viewport_range(&self) -> ViewportRange {
        ViewportRange::default()
    }
    /// The current display mode (#535). `None` for unsupported or uninitialized views.
    fn view_mode(&self) -> Option<crate::presentation::itemviews::item_list_view::ViewMode> {
        None
    }
    /// Switches the display mode of the content pane between List and Grid (#535). A no-op for
    /// unsupported views.
    fn set_view_mode(&self, _mode: crate::presentation::itemviews::item_list_view::ViewMode) {}
    /// The current grid icon size step (#883). `None` for unsupported or uninitialized views.
    fn icon_size(&self) -> Option<crate::presentation::itemviews::item_list_view::IconSize> {
        None
    }
    /// Sets the grid icon size step (#883). When one side of the frame changes, the old thumbnails
    /// no longer match the requested size, so they are discarded and their stable IDs are
    /// returned (the caller puts them back to unresolved in the resolution layer). A no-op
    /// (empty) for unsupported views.
    fn set_icon_size(
        &self,
        _size: crate::presentation::itemviews::item_list_view::IconSize,
    ) -> Vec<usize> {
        Vec::new()
    }
    /// The current criterion of the group display (#880). `None` when not grouped or for
    /// unsupported views.
    fn group_role(&self) -> Option<crate::application::item_model::SortRole> {
        None
    }
    /// Sets the criterion of the group display (#880). `None` clears it. The display order and
    /// the counts (collapsing) change, so the selection follows by stable ID. A no-op for
    /// unsupported views (the tree).
    fn set_group_role(&self, _role: Option<crate::application::item_model::SortRole>) {}
    /// Takes out the new display step settled with Ctrl+wheel (#883). Once taken, it returns to
    /// `None`. Always `None` for unsupported views.
    fn take_pending_icon_size(
        &self,
    ) -> Option<(
        crate::presentation::itemviews::item_list_view::ViewMode,
        crate::presentation::itemviews::item_list_view::IconSize,
    )> {
        None
    }
    /// The DPI this view uses for its layout (#883). Used by callers that convert a setting in
    /// logical px into real pixels. `None` for unsupported or uninitialized views.
    fn dpi(&self) -> Option<u32> {
        None
    }
    /// Applies the "columns to show (visible columns)" the user chose (#836). `None` means the
    /// columns of the default display (the "Status" column is hidden by default, #1105). It is
    /// reflected in the column layout only in List mode; other modes only remember it. The count,
    /// the scroll position and the selection are kept. A no-op for unsupported views.
    fn set_visible_columns(
        &self,
        _columns: Option<Vec<crate::presentation::itemviews::columns::ColumnId>>,
    ) {
    }
    /// Returns the current effective visible columns (the set of base columns) in canonical
    /// order (#836). The default is all base columns. The parent (`PaneController`) uses it as
    /// the check state of the column selection menu and as the base of toggles. Empty for
    /// unsupported views.
    fn visible_columns(&self) -> Vec<crate::presentation::itemviews::columns::ColumnId> {
        Vec::new()
    }
    /// Returns whether the screen coordinates are inside the column header band of List mode
    /// (#836). Used to decide whether to show the column selection menu (right-click on the
    /// header). `false` for unsupported views and header-less modes.
    fn point_in_header(&self, _screen_x: i32, _screen_y: i32) -> bool {
        false
    }
    /// The display index of the row under the screen coordinates (#884). `None` for a blank area
    /// with no row.
    ///
    /// Used to decide whether to show the context menu as "for an item" or "for the folder (New,
    /// Paste)". The focused row cannot stand in for it — right-clicking a blank area does not
    /// move the focus, so it would always be the item menu. `None` for unsupported views (= treated
    /// as a blank area).
    fn index_at_point(&self, _screen_x: i32, _screen_y: i32) -> Option<usize> {
        None
    }
    fn get_selected_item_index(&self) -> Option<i32>;
    fn get_selected_item_indices(&self) -> Vec<i32>;
    fn get_focused_item_index(&self) -> Option<i32>;
    /// Scrolls so that the whole row `index` is visible.
    ///
    /// **This programmatic scroll does not send `ILVN_VIEWPORT_CHANGED` to the parent** (#1116).
    /// The visible range changes, so after releasing its borrow of the view, the caller must call
    /// [`RolesController::update_roles_viewport_for_active_tab`](crate::presentation::windows::window_state::RolesController::update_roles_viewport_for_active_tab)
    /// and submit the icon / thumbnail resolution of the rows that appeared. If it does not, they
    /// keep the provisional icon until the user scrolls by hand.
    ///
    /// The view side cannot emit the notification because there is a route where the controller
    /// calls while holding `&mut WindowState` (entering the parent handler by `SendMessage` would
    /// re-borrow `WindowState`).
    fn ensure_visible(&self, index: i32);
    fn set_selected_item(&self, index: i32);
    fn get_item_count(&self) -> i32;
    fn is_selected(&self, index: i32) -> bool;
    fn toggle_selection(&self, index: i32);
    /// When a group heading has the keyboard focus, collapses / expands that group and returns
    /// `true` (`Space` on a heading, #3122); otherwise does nothing and returns `false`. The
    /// default is `false` (a view without group headings).
    ///
    /// **The view does not send `ILVN_GROUP_CHANGED` to the parent**, for the same reason as
    /// [`ensure_visible`](Self::ensure_visible): the caller holds `&mut WindowState`. After
    /// releasing its borrow of the view, the caller must call
    /// [`RolesController::resync_role_items_for_pane`](crate::presentation::windows::window_state::RolesController::resync_role_items_for_pane),
    /// which is what the notification would have done — the visible set and its order changed.
    fn toggle_focused_group(&self) -> bool {
        false
    }
    fn select_all(&self, select: bool);
    fn remove_selection_and_focus(&self, index: i32);
    fn has_any_checked(&self) -> bool;
    /// When **exactly one** item is checked, its display-order index (#1501). `None` for 0 items
    /// and for 2 or more. The default is `None`.
    ///
    /// Together with [`has_any_checked`](Self::has_any_checked), it answers "is the operation
    /// target exactly one item?". [`get_selected_item_indices`](Self::get_selected_item_indices)
    /// **cannot** stand in for it — that returns the highlight selection, not the checked set,
    /// and also involves allocating a `Vec`.
    fn single_checked_index(&self) -> Option<usize> {
        None
    }
    /// The real-entity paths of the checked rows (display order, #1407). A collection point for
    /// carrying marks across a re-listing of the same folder. Restore with
    /// [`set_checks_by_path`](Self::set_checks_by_path).
    ///
    /// The check key is not the stable ID because the new model built by a re-listing renumbers
    /// them. It is **the path, not the name,** because search results (`search://`) flatten
    /// several folders — restoring by name would also mark files with the same name in other
    /// places, and the following delete / move would then target a wider set than intended.
    /// Checks hidden by the instant filter (#642) are not included. The default is empty.
    fn checked_paths(&self) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    /// Puts only the rows listed in `paths` into the checked state (#1407). The checks of rows
    /// not listed are dropped (replacement, not addition). `..` is never checked. The default is
    /// a no-op.
    fn set_checks_by_path(&self, _paths: &std::collections::HashSet<std::path::PathBuf>) {}
    /// The **names** of the checked rows (display order, #1459 M3). A collection point for
    /// transcribing marks to the opposite pane.
    ///
    /// Unlike [`checked_paths`](Self::checked_paths), it uses names rather than paths because the
    /// destination is **another pane** — a path of another pane points to a different real
    /// entity, and on the cloud (Google Drive / Box) a path is an ID, so it cannot serve as the
    /// check key. `..` is not included. The default is empty.
    fn checked_names(&self) -> Vec<String> {
        Vec::new()
    }
    /// Checks additively the displayed rows whose name key is listed in `keys` (#1459 M3, the
    /// mark transcription to the opposite pane). Existing checks are kept. `..` is never checked.
    /// The return value is the number of matching rows (including rows already checked). The
    /// default is 0 (a no-op).
    fn mark_by_names(
        &self,
        _keys: &std::collections::HashSet<String>,
        _case: NameEquivalence,
    ) -> usize {
        0
    }
    /// Checks additively the rows at the **display-order indices** listed in `indices` (#2293,
    /// mark all during a search). Existing checks are kept. `..` is never checked. Out-of-range
    /// indices are ignored. The return value is the number of matching rows (excluding protected
    /// rows). The default is 0 (a no-op).
    ///
    /// Its role is the same "additive mark" as [`mark_by_names`](Self::mark_by_names), but the
    /// key is an index rather than a name because a view that flattens several folders, like
    /// `search://`, would also pick up non-matching rows with the same name (the caller passes
    /// the result of judging row by row with `SearchController::is_hit` as it is).
    fn mark_indices(&self, _indices: &[usize]) -> usize {
        0
    }
    /// The current scroll position (px, #1407). The default is 0.
    fn scroll_offset(&self) -> i32 {
        0
    }
    /// Restores the scroll position (px, #1407). An out-of-range value is clamped by the view.
    ///
    /// Like [`ensure_visible`](Self::ensure_visible), it **does not send
    /// `ILVN_VIEWPORT_CHANGED`** (#1116). The visible range changes, so after releasing its
    /// borrow of the view, the caller must update the viewport of the role resolution. The
    /// default is a no-op.
    fn set_scroll_offset(&self, _offset: i32) {}
    fn clear_all_selection_and_focus(&self);
    fn apply_theme(&self, theme: &Theme, font: HFONT);
    /// Sets the dimming amount of the inactive pane (#1429). `alpha` is the opacity of the
    /// background-color veil laid over the content, and **0 means no dimming** (the active pane,
    /// the setting off, high contrast).
    ///
    /// The view cannot judge "am I active?" (having focus is no substitute — both panes lose it
    /// when the application is deactivated, and the tree uses the same view implementation), so
    /// the [`PaneManager`](crate::presentation::windows::window_state::PaneManager) hands it out.
    /// Redraw only when the value changes. The default is a no-op.
    fn set_inactive_dim(&self, _alpha: u8) {}
    /// Sets the matcher used to highlight the matched ranges of the incremental search (#1469).
    /// `None` means no highlight. `marked_only` says whether a mark search is in progress (#2293
    /// M2); when true, matches in unchecked rows are not painted. The default is a no-op
    /// (unsupported views).
    fn set_search_highlight(
        &self,
        _matcher: Option<
            std::sync::Arc<crate::application::incremental_matcher::IncrementalMatcher>,
        >,
        _marked_only: bool,
    ) {
    }
    /// Internal D&D (#587). If the row at client coordinates `(x, y)` is a folder row that can be
    /// dropped onto, returns its display index (`..` is excluded). A file row or a blank area
    /// gives `None` (= a drop onto the current directory). The default is `None`.
    fn folder_index_at(&self, _x: i32, _y: i32) -> Option<usize> {
        None
    }
    /// Internal D&D (#587). Takes out the settled drop information (clears it when taken). The
    /// default is `None`.
    fn take_pending_drop(&self) -> Option<PendingDrop> {
        None
    }
    /// Takes out the sort request [`SortSpec`] settled by a column header click (#540 Phase 2).
    /// Clears it when taken. The default is `None`.
    fn take_pending_sort(&self) -> Option<SortSpec> {
        None
    }
    /// The current sort [`SortSpec`] as the user sees it (#1480). The last requested sort takes
    /// precedence over the value of the model. The default is a single key, name ascending.
    fn current_sort(&self) -> SortSpec {
        SortSpec::default()
    }
    /// Records a sort requested by a route other than the header (a sort command, #1480) as the
    /// toggle base of the next header click. The default is a no-op.
    fn note_requested_sort(&self, _spec: SortSpec) {}
    /// Discards the recorded request and returns the toggle base and the check display to the
    /// actual order of the model (#1480). Used when the result of a background sort is discarded
    /// without being applied. The default is a no-op.
    fn forget_requested_sort(&self) {}
    /// The sort the model actually has (does not look at the record of the request). Test only.
    /// The default is `None`.
    #[cfg(test)]
    fn model_sort(&self) -> Option<SortSpec> {
        None
    }
    /// Starts an inline rename (#899) on the row at display-order `index`. Overlays an `EDIT` on
    /// the rectangle of the name cell and moves focus with the basename excluding the extension
    /// selected. Returns `true` if it could start. When it cannot start (tree mode, out of range,
    /// `..`, and so on), it returns `false` and the caller falls back to the conventional rename
    /// dialog. The default is `false` (a view without inline editing).
    ///
    /// If `initial` is given, it is used instead of the display name of the row as the initial
    /// text of the EDIT (also the selection range of the basename and the base of the "no change"
    /// comparison) (#2414). It is the entry for starting the edit from the real name in a list
    /// whose display name is not the real name (in the Shell list the extension is dropped, and
    /// `desktop.ini` gets another name).
    fn begin_inline_rename(&self, _index: usize, _initial: Option<&str>) -> bool {
        false
    }
    /// Takes out `(display index, the new name entered)` of a settled inline rename (clears it
    /// when taken). Called on receiving `ILVN_RENAME_COMMIT`. The default is `None`.
    fn take_pending_rename(&self) -> Option<(usize, String)> {
        None
    }
    /// Takes out the **display index of the neighboring row** to edit next with `Tab` /
    /// `Shift+Tab` (clears it when taken, #1453). Called on receiving `ILVN_RENAME_COMMIT`,
    /// paired with [`Self::take_pending_rename`]. The caller resolves it **on the spot** to a name
    /// and a real-entity path, stacks that on the tab's pending value, and opens the edit once
    /// the rename has landed and the list has settled (a display index points to another row
    /// across a re-listing). The default is `None`.
    fn take_pending_advance(&self) -> Option<usize> {
        None
    }
    /// Takes out the display index of the destination decided by spring loading (#902) (clears
    /// it when taken). Called on receiving `ILVN_SPRING_NAVIGATE`. The default is `None`.
    fn take_pending_spring(&self) -> Option<usize> {
        None
    }
    /// Takes out the display index of the row that was middle-clicked (clears it when taken,
    /// #1418). Called on receiving `ILVN_MIDDLE_CLICK`. `None` for unsupported views (the
    /// default).
    fn take_pending_middle_click(&self) -> Option<usize> {
        None
    }
    /// Takes out the `(display index, stable ID)` of the thumbnail wanted for the info tip
    /// (clears it when taken, #1435). Called on receiving `ILVN_TIP_THUMBNAIL_WANTED`. `None`
    /// for unsupported views.
    fn take_pending_tip_thumbnail(&self) -> Option<(usize, usize)> {
        None
    }
    /// Passes the result of generating the thumbnail for the info tip (#1435). `None` means
    /// "could not be made". The default is a no-op (`thumb` is released by its drop).
    fn apply_tip_thumbnail(
        &self,
        _source_id: usize,
        _thumb: Option<Box<dyn crate::application::roles_updater::ThumbBitmap>>,
    ) {
    }
    /// Applies the saved column widths (#834, from `ViewProperties.column_widths`). `widths` maps
    /// the column config key ("name", etc.) to 96dpi logical px. A no-op for unsupported views.
    /// The default is a no-op.
    fn apply_saved_column_widths(&self, _widths: &std::collections::BTreeMap<String, i32>) {}
    /// Takes out the column width map (#834) to hand to the parent when a column resize is
    /// settled (clears it when taken). The values are 96dpi logical px of the columns to be
    /// saved. Called on receiving `ILVN_COLUMN_RESIZED`. The default is `None`.
    fn take_pending_column_widths(&self) -> Option<std::collections::BTreeMap<String, i32>> {
        None
    }
    /// Fits the width of a column to its content (auto-fit, #1499). If `column` is `None`, all
    /// displayed columns. Returns `true` if it could fit. The settled widths go into the same
    /// pending as a column drag, so the caller takes them with
    /// [`take_pending_column_widths`](Self::take_pending_column_widths) and saves them. `false`
    /// for unsupported views and header-less modes (the default).
    fn autofit_columns(
        &self,
        _column: Option<crate::presentation::itemviews::columns::ColumnId>,
    ) -> bool {
        false
    }
    /// Requests a re-fit for the always-on auto-fit (#1829). Called right after the setting is
    /// turned on. Does nothing for unsupported views (the default).
    fn request_auto_fit(&self) {}
    /// Re-judges the automatic hiding of columns (#1422). Called right after the setting is
    /// switched. Does nothing for unsupported views (the default).
    fn refresh_column_layout(&self) {}
    /// The stable ID of the column under the screen coordinates (#1499). `None` outside the
    /// header band and for unsupported views (the default). Used by the header right-click menu
    /// to grab "the column that was clicked".
    fn column_at_point(
        &self,
        _screen_x: i32,
        _screen_y: i32,
    ) -> Option<crate::presentation::itemviews::columns::ColumnId> {
        None
    }
    /// Applies the sort specification (primary key + secondary key) **synchronously** and
    /// rebuilds the display order (#540 Phase 2a). Keeps the selection and the scroll position.
    /// A no-op for models other than the flat model. The default is a no-op.
    fn set_sort(&self, _spec: SortSpec) {}
    /// Applies the switch of the natural-order sort (#1357) and rebuilds the display order. Keeps
    /// the selection and the scroll position. It affects **both** the list and the tree. The
    /// default is a no-op.
    fn set_natural_sort(&self, _natural: bool) {}
    /// Puts the on-demand calculated total size of the contents (#39) into the comparison key
    /// (#1426). `sizes` is `(stable ID, bytes)`. If the current sort is the size column, a
    /// reorder happens and `true` is returned (the selection and the scroll position are kept).
    /// The default is `false` (= no reorder).
    fn apply_measured_sizes(&self, _sizes: &[(usize, u64)]) -> bool {
        false
    }
    /// The stable IDs of rows whose metadata has not been scanned yet (whose comparison key is
    /// unscanned) (#1385). Directories and `..` are treated as scanned at creation, so they are
    /// not included. Empty for models other than the flat model and for unsupported views (the
    /// default).
    fn unscanned_metadata_ids(&self) -> Vec<usize> {
        Vec::new()
    }
    /// Puts the metadata read by the full scan (#1385) into the comparison key. `entries` is
    /// `(stable ID, value)`, and the value `None` means "has none" (empty after the scan). If the
    /// current sort involves metadata, a reorder happens and `true` is returned (the selection
    /// and the scroll position are kept). The default is `false` (= no reorder).
    fn apply_item_metadata(
        &self,
        _entries: &[(
            usize,
            Option<std::sync::Arc<crate::domain::item_metadata::ItemMetadata>>,
        )],
    ) -> bool {
        false
    }
    /// For rows found stale by the background stat (#2327), removes **only the cache-derived
    /// (stale) override** of the size column, and also removes the comparison key (the computed
    /// value that `apply_measured_sizes` placed). It does not touch overrides measured on the
    /// spot (not stale) or rows without an override. `source_ids` is `(stable ID)`. If the
    /// current sort is the size column and a reorder happened, `true` (the selection and the
    /// scroll position are kept). The default is `false` (= no reorder). A no-op for models
    /// other than the flat model.
    fn discard_cached_sizes(&self, _source_ids: &[usize]) -> bool {
        false
    }
    /// Takes out a snapshot of the current keys and display order for the background sort (#540
    /// Phase 2b route B). `Some` only for the flat model. The default is `None` (no background
    /// sort support = fall back to the synchronous one).
    fn sort_snapshot(&self) -> Option<crate::application::item_model::SortSnapshot> {
        None
    }
    /// Applies the new display order `order` computed by the background sort (#540 Phase 2b
    /// route B). Keeps the selection and the scroll position. A no-op for models other than the
    /// flat model. The default is a no-op.
    fn apply_sorted_order(&self, _spec: SortSpec, _order: Vec<usize>) {}
    /// The stable ID of display-order `index` (the source index for the flat model). Used to
    /// align the stable keys in the re-registration of `roles_updater` after a sort (#540
    /// Phase 2). The default is `None`.
    fn stable_id(&self, _index: usize) -> Option<usize> {
        None
    }
    /// Returns a clone of the item at display-order `index` (#625 single source). The entry by
    /// which a consumer looks up a domain object from a display index. The model sits behind
    /// interior mutability, so a clone is returned instead of a borrow. `None` when out of range
    /// or when no model is set. The default is `None`.
    fn item_at(&self, _index: usize) -> Option<FileItem> {
        None
    }
    /// A clone of the value of the row at display-order `index`, with the scan state of its
    /// metadata (#2578). The entry by which the tag auto-assignment rules and the `when` of user
    /// commands look up the scanned value of a selected item. `None` when out of range, when no
    /// model is set, and for models that hold no value. The default is `None`.
    fn metadata_at(&self, _index: usize) -> Option<crate::application::item_model::MetadataKey> {
        None
    }
    /// Walks all items in display order and passes each `(display index, stable ID, &FileItem)`
    /// to `f` (#625 single source). The entry for iterating consumers (roles registration, name
    /// resolution, count aggregation) while avoiding the clones of `item_at` for every item.
    /// Calling a view method (`state_mut`) again inside `f` would be a double mutable borrow, so
    /// the stable ID needed for roles registration is passed as an argument. It takes `&mut dyn
    /// FnMut` to be object-safe. The default is a no-op.
    fn for_each_item(&self, _f: &mut dyn FnMut(usize, usize, &FileItem)) {}
    /// Walks all items ignoring the instant filter (#642) (#861 folder comparison). The
    /// counterpart of the comparison must be "the items that actually exist in the folder", not
    /// "the displayed rows", so this is a separate entry from `for_each_item`. The default is a
    /// no-op.
    fn for_each_unfiltered_item(&self, _f: &mut dyn FnMut(&FileItem)) {}
    /// Walks all items ignoring the filter, with their stable IDs (#1385). The full metadata scan
    /// also puts values on rows hidden by the instant filter. The default is a no-op.
    fn for_each_unfiltered_item_with_id(&self, _f: &mut dyn FnMut(usize, &FileItem)) {}
    /// Applies the matching word of the instant filter (#642). Hides non-matching rows, and the
    /// selection follows by stable ID. Empty or `None` for `query` clears it. A no-op for models
    /// other than the flat model. The default is a no-op.
    fn set_filter(&self, _query: Option<&str>) {}
    /// Same as [`set_filter`](Self::set_filter), but exempts folders from matching and always
    /// shows them (for the held filter #1347, #2229). This keeps them as a route for tracing and
    /// choosing a folder. The instant filter during temporary input keeps using `set_filter` and
    /// also narrows folders. The default is a no-op.
    fn set_held_filter(&self, _query: &str) {}
    /// Whether the instant filter contains a metadata condition (#2572). If true, it is evaluated
    /// with the result of the full scan. The default is false.
    fn filter_reads_metadata(&self) -> bool {
        false
    }
    /// Whether the displayed rows (other than `..`) include a file whose metadata is not yet
    /// scanned (#2578). Used to decide whether the pattern mark-all has to wait for the scan
    /// before evaluating a metadata condition. The default is false.
    fn mark_awaits_metadata(&self) -> bool {
        false
    }
    /// Pattern mark-all (#860 / #1487). Moves the checks of the displayed rows matching `spec`
    /// as the action of `spec` (add / remove / invert) says. The default is a no-op.
    ///
    /// The parsing of the input has been done by the caller (the Omnibar) — a format error has to
    /// be told to the user, and only the place that parsed can do that.
    fn mark_by_pattern(&self, _spec: &MarkPatternSpec) {}
    /// Toggle of the pattern mark-all (#860). If all matching rows are already checked, removes
    /// the checks; otherwise adds them. Does not look at the action switch of `spec` (uses only
    /// its filtering of the target). The default is a no-op.
    fn toggle_mark_by_pattern(&self, _spec: &MarkPatternSpec) {}
    /// Invert the checks (#860). Inverts the check of every row except `..`, each on its own. The
    /// default is a no-op.
    fn invert_checks(&self) {}
    /// Mark from the cursor onward (#1346). Marks additively the displayed rows from the cursor
    /// row to the end (excluding `..`). Existing marks are kept. The default is a no-op.
    fn mark_to_end(&self) {}
    /// Mark up to the cursor (#1346). The reverse direction of [`Self::mark_to_end`]. The default
    /// is a no-op.
    fn mark_to_start(&self) {}
    /// Range mark from the previous mark position (#1346). Marks additively from the origin to
    /// the cursor row, and if it could be applied, updates the origin to the cursor row. If there
    /// is no origin, does nothing and returns `false`. The default is a no-op (`false`).
    fn mark_range_from_anchor(&self) -> bool {
        false
    }
    /// Mark similar (#1459 M2). Marks additively all displayed rows that are of the same kind as
    /// the cursor row by the criterion `kind` (`..` is excluded). `None` when there is no cursor
    /// or the cursor is on `..`. The default is a no-op (`None`).
    fn mark_similar(
        &self,
        _kind: crate::presentation::itemviews::controller::SimilarKind,
        _case: NameEquivalence,
    ) -> Option<usize> {
        None
    }
    /// Folder comparison mark (#861). Matches against the index `other` of the opposite pane and
    /// checks all displayed rows that meet `criteria` (existing checks are kept). The default is
    /// a no-op.
    fn mark_by_compare(
        &self,
        _other: &crate::application::folder_compare::FolderIndex,
        _criteria: crate::application::folder_compare::CompareCriteria,
    ) {
    }
    /// Sets the state of the in-view placeholder (#897). Only when there is not a single row, the
    /// corresponding glyph and message are drawn in the center of the view (the drawing side
    /// stays silent if there is even one row, so the caller can pass only the "state" without
    /// minding the count). The zero-result case of the instant filter is derived from the model
    /// by the view side, so it is not handled here. The default is a no-op.
    fn set_placeholder(
        &self,
        _placeholder: crate::presentation::itemviews::item_list_view::ViewPlaceholder,
    ) {
    }
    /// Whether the instant filter is active (#642). The default is `false`.
    fn filter_active(&self) -> bool {
        false
    }
    /// The total number of items excluding `..`, ignoring the filter (the denominator M of the
    /// status bar's "N / M", #642). The default is 0.
    fn total_item_count(&self) -> usize {
        0
    }
    /// A summary of the operation target (the count / the total size of files only / whether it
    /// includes a file, #680 / #2424).
    ///
    /// It counts the same set as `Pane::get_selected_file_items` — the checked set if there are
    /// checks (marks), otherwise the one focused row (`..` is not counted). It is not the
    /// highlight.
    ///
    /// The status bar calls it at every selection change, so the implementation should aggregate
    /// on the model without cloning `FileItem` and keep the amount scanned to the number of
    /// marks (not depending on the total count of the list). The default is empty.
    fn selection_summary(&self) -> crate::presentation::utils::SelectionSummary {
        crate::presentation::utils::SelectionSummary::default()
    }
    /// The generation of the mark (check) set. It changes every time the checks are rewritten
    /// (`SelectionManager::check_epoch` in the real view). It is O(1) and does not scan the
    /// list. The Details tab (#1507) uses it to know "whether the set of marks changed" without
    /// a full-row scan. The default is 0.
    fn mark_epoch(&self) -> u64 {
        0
    }
    /// Returns the file type summary (#1467) aggregates in two parts: for **the displayed list**
    /// and for **the checked set**. The second is `None` if nothing counts as checked. The
    /// default is empty.
    ///
    /// The second is the checks (not the highlight) to match what other commands call the
    /// "selected items" (the highlight is effectively the cursor row; see the doc of
    /// `ItemListView::file_type_summaries`).
    ///
    /// Both are returned in one call because querying the selection during the walk over all
    /// items would make the implementation borrow the internal state of the list twice.
    fn file_type_summaries(
        &self,
    ) -> (
        crate::application::file_type_summary::FileTypeSummary,
        Option<crate::application::file_type_summary::FileTypeSummary>,
    ) {
        (
            crate::application::file_type_summary::FileTypeSummary::default(),
            None,
        )
    }
    /// The target of the list export (#1366). The checked set (excluding `..`) if it is not
    /// empty, otherwise all displayed rows (excluding `..`). The second value tells whether it
    /// was taken from the checks. The default is empty.
    ///
    /// The reason for looking at the checks is the same as for
    /// [`file_type_summaries`](Self::file_type_summaries).
    fn export_targets(&self) -> (Vec<crate::domain::FileItem>, bool) {
        (Vec::new(), false)
    }
    /// Reloads the name for assistive technology (#802) in the current locale (#1667). The
    /// default is a no-op.
    ///
    /// The name is **put once** with `SetWindowTextW`, so it is not written back when the
    /// language changes. Implement it by calling the same function as at creation (writing the
    /// key in two places would leave only one of them stale).
    fn apply_accessible_name(&self) {}
    /// Moves the focus to the start / end (`Ctrl+Home` / `Ctrl+End`, etc., #1390). `extend` is
    /// range selection (linked to the checks, #1423). The default is a no-op.
    ///
    /// Implement it **asynchronously** (`PostMessage` to its own window). The caller (the command
    /// handler) may call while borrowing `WindowState`, and running synchronously would make the
    /// parent notification (`ILVN_*`) re-enter the same borrow. The posted side applies the move
    /// through **the same route** as a real key press (Home/End of `WM_KEYDOWN`), so the tree
    /// selection notification (navigation drive) and `ILVN_VIEWPORT_CHANGED` (role resolution)
    /// are also emitted asynchronously at the same timing. **The caller does not need to call
    /// `update_roles_viewport` again.**
    fn navigate_to_edge(&self, _to_end: bool, _extend: bool) {}
}

/// Abstract interface for TabControl operations
pub trait TabControlOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    /// Inserts a tab. If `icon` is `Some`, the icon is displayed.
    /// Ownership of `icon` moves to this method, and `DestroyIcon` is called internally.
    fn insert_tab(&mut self, index: usize, text: &str, icon: Option<HICON>);
    fn delete_tab(&mut self, index: usize);
    /// Moves a tab from `from` to `to` (drag reordering, #901).
    ///
    /// `to` is the insertion position in **the sequence after `from` is removed** (the same
    /// convention as `Vec::remove` followed by `Vec::insert`). The selected tab is followed by
    /// identity, not by index.
    fn move_tab(&mut self, from: usize, to: usize);
    fn set_item_text(&mut self, index: usize, text: &str);
    /// The heading the tab at display-order `index` currently shows in the band. `None` when out
    /// of range. It does not query the FS = it may be fetched every time during a drag.
    fn caption(&self, index: usize) -> Option<String>;
    /// Updates the icon of a tab. An extension point for the future display of folder-specific
    /// icons. Ownership of `icon` moves to this method, and `DestroyIcon` is called internally.
    fn set_tab_icon(&mut self, tab_index: usize, icon: HICON);
    /// Sets whether the tab is loading (a directory listing is in progress) (#679).
    ///
    /// While it is set, the icon of that tab is replaced by a rotating spinner. The value comes
    /// from
    /// [`Tab::in_flight_listing`](crate::presentation::windows::window_state::Tab::in_flight_listing),
    /// and
    /// [`Pane::sync_tab_loading`](crate::presentation::components::pane::Pane::sync_tab_loading)
    /// pushes them in all at once.
    fn set_tab_loading(&mut self, tab_index: usize, loading: bool);
    /// Sets the display state of the tab lock (#1395). The value comes from `locked` of
    /// [`Tab::attrs`](crate::presentation::windows::window_state::Tab::attrs), and
    /// [`Pane::sync_tab_locks`](crate::presentation::components::pane::Pane::sync_tab_locks)
    /// and [`Pane::sync_tabs`](crate::presentation::components::pane::Pane::sync_tabs) push it in.
    /// A locked tab draws a padlock instead of the × and does not set up the hit area of the ×.
    fn set_tab_locked(&mut self, tab_index: usize, locked: bool);
    /// Sets the display state of the tab coloring (#1437). `None` means no color. The value
    /// comes from `TabDecorationManager` (the key is the canonical URL of the path the tab has
    /// open), and
    /// [`Pane::sync_tabs`](crate::presentation::components::pane::Pane::sync_tabs),
    /// [`Pane::add_tab_at`](crate::presentation::components::pane::Pane::add_tab_at),
    /// [`Pane::refresh_tab_label`](crate::presentation::components::pane::Pane::refresh_tab_label)
    /// and
    /// [`Pane::apply_decoration`](crate::presentation::components::pane::Pane::apply_decoration)
    /// push it in.
    fn set_tab_color(&mut self, tab_index: usize, color: Option<crate::domain::tag::TagColor>);
    /// Re-reads the animation setting (`SPI_GETCLIENTAREAANIMATION`) and re-aligns the rotation
    /// of the spinner (#679). It does not change the loading state.
    ///
    /// `WM_SETTINGCHANGE` does not reach child windows, so the top-level side
    /// ([`main_window::layout`](crate::presentation::windows::main_window::layout)) receives
    /// `SPI_SETCLIENTAREAANIMATION` and calls it. Without it, switching the setting during a
    /// listing leaves the spinner rotating forever / stopped forever.
    fn refresh_animation_setting(&mut self);
    fn get_current_sel(&self) -> Option<usize>;
    fn set_current_sel(&mut self, index: usize);
    fn apply_theme(&mut self, theme: &Theme, font: HFONT);
    fn set_dpi(&mut self, dpi: u32);
    fn hit_test(&self, pt: POINT) -> Option<usize>;
    /// Raises / lowers the tab that the right-click menu targets (#1734).
    ///
    /// While it is raised, that tab is drawn with the **hover look even if the pointer has left**.
    /// The menu targets the tab that was pressed but neither selects nor activates it, so this is
    /// the only mark of "which tab the close is based on" (when a popup takes the capture, the
    /// hover disappears with `WM_MOUSELEAVE`).
    ///
    /// Only
    /// [`MainWindowActions::show_tab_context_menu`](crate::presentation::windows::main_window_actions::MainWindowActions)
    /// calls it, in **one round trip**: passing `Some` just before opening and `None` just after
    /// closing. Lower it even when the menu closes without a choice (forgetting to lower it
    /// leaves the mark stuck).
    fn set_menu_target(&mut self, index: Option<usize>);
    /// Reloads the name for assistive technology (#802) in the current locale (#1667). The
    /// default is a no-op. For details see [`ListViewOperation::apply_accessible_name`].
    fn apply_accessible_name(&self) {}
}

/// Abstract interface for TreeView operations (a port of the presentation layer).
///
/// The application layer (tree_controller / treeview_notify_handler / keyboard, etc.) drives the
/// tree through this trait. The production implementation is the tree mode of the owner-draw
/// unified view
/// [`ItemListView`](crate::presentation::itemviews::item_list_view::ItemListView).
///
/// Instead of the native TreeView's `HTREEITEM`, nodes are identified by a **stable node
/// handle** (`usize` = the arena index of
/// [`TreeItemModel`](crate::application::tree_item_model::TreeItemModel)). The handle does not
/// change even when the display order changes through expand / collapse / sort, so the driving
/// side (`tree_controller`) can safely hold the node→VirtualPath mapping and the bookkeeping of
/// the asynchronous role resolution (the same placement of responsibility as `roles_updater` on
/// the List side).
pub trait TreeViewOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn set_visible(&self, visible: bool);
    /// Replaces the tree model including the roots (the view owns the model).
    fn set_model(&self, model: Box<dyn ItemModel>);
    /// The handles of the root nodes (display order). Register root→VirtualPath right after
    /// `set_model`.
    fn root_nodes(&self) -> Vec<usize>;
    /// Attaches the lazily fetched children to node `node` and returns the handles of the
    /// attached children (display order).
    fn set_children(&self, node: usize, children: Vec<FileItem>) -> Vec<usize>;
    /// The fixed-order version of `set_children` (#656). Attaches the children **in the order
    /// given** and never reorders this node's children afterward (for the fixed placement right
    /// under a section heading. Pinned follows the config's registration order #657, the cloud
    /// follows the service's fixed order #656, and WSL follows the order already settled on the
    /// listing side #658). The default delegates to `set_children`.
    fn set_children_ordered(&self, node: usize, children: Vec<FileItem>) -> Vec<usize> {
        self.set_children(node, children)
    }
    /// Adds one child `item` to the expanded node `parent` and returns its handle (existing
    /// children are kept).
    fn append_child(&self, parent: usize, item: FileItem) -> Option<usize>;
    /// Removes the child `child` of `parent` (for REMOVED of the tree differential update #549).
    /// Returns `true` if it could be removed.
    fn remove_child(&self, parent: usize, child: usize) -> bool;
    /// Inserts one new root `item` at position `slot` among the roots (clamped to the end) and
    /// returns its handle. Other nodes keep their expansion state. The default does nothing.
    fn insert_root(&self, _slot: usize, _item: FileItem) -> Option<usize> {
        None
    }
    /// Removes the root `node` together with everything below it. Returns `true` if it could be
    /// removed. The caller clears the selection (a removed root has no landing). The default does
    /// nothing.
    fn remove_root(&self, _node: usize) -> bool {
        false
    }
    /// Moves the child `child` of `parent` to **before** the `slot`-th child in the current order
    /// (the D&D reordering of Pinned #1899). Returns `true` if the order changed.
    ///
    /// The node is not recreated, so the expansion state, the load state and the icon of `child`
    /// and its descendants remain (recreating the whole section would collapse everything under
    /// an expanded pin). `slot` is counted in the order **before the removal**. For nodes in the
    /// fixed order attached with `set_children_ordered`. The default is `false`.
    fn move_child(&self, _parent: usize, _child: usize, _slot: usize) -> bool {
        false
    }
    /// Replaces the source data of the child `child` of `parent` with `item` and re-sorts its
    /// display position (for RENAMED of the tree differential update #549). The expansion state
    /// and the child nodes are kept.
    fn update_child(&self, parent: usize, child: usize, item: FileItem);
    /// The handles of the children directly under node `node` (display order).
    fn node_children(&self, node: usize) -> Vec<usize>;
    /// The display text of node `node` (also keeps display names that differ from the path, such
    /// as `gdrive://{id}`).
    fn node_text(&self, node: usize) -> Option<String>;
    /// Replaces the display text of node `node` (for reloading on a locale switch #1675).
    ///
    /// The node is not recreated, so **the expansion state, the selection and the scroll
    /// position do not move**. No reordering happens either, so use it only for **nodes whose
    /// order does not depend on the name** (section headings = roots, and children attached in a
    /// fixed order). To rename siblings that are ordered by name, use `update_child`.
    fn set_node_text(&self, node: usize, text: String);
    /// The parent handle of node `node` (`None` for a root). Some properties of a node cannot be
    /// told from the path and are **decided by the section it belongs to** (a pinned item right
    /// under `pinned://` has the path of the real folder but is not allowed to be renamed
    /// #1050). Used for that decision. The default is `None`.
    fn node_parent(&self, _node: usize) -> Option<usize> {
        None
    }
    /// Whether node `node` has fetched its children (the decision of whether lazy loading is
    /// needed when expanding an unloaded container).
    fn is_node_loaded(&self, node: usize) -> bool;
    /// Whether node `node` is currently expanded (used to collect the targets of the tree
    /// watching #537).
    fn is_node_expanded(&self, node: usize) -> bool;
    /// Whether node `node` exists on the visible tree (= all its ancestors are expanded; distinct
    /// from being visible in the viewport). The tree watching targets only nodes that are "on the
    /// visible tree and expanded" (#537).
    fn is_node_visible(&self, node: usize) -> bool;
    /// Sets the matching word of the tree filter (`None` / empty clears it, #1447). Shows
    /// only the matching nodes and their ancestors and does not change the expansion state. The
    /// selection is kept only if it is a node still displayed after the filtering.
    fn set_tree_filter(&self, query: Option<&str>);
    /// Whether the tree is being narrowed (#1447).
    fn tree_filter_active(&self) -> bool;
    /// Returns node `node` to "unexpanded, unloaded, no children" (for refreshing a cloud root).
    fn reset_node_children(&self, node: usize);
    /// Expands node `node` programmatically (fetching the children is done separately by the
    /// driving side).
    fn expand_node(&self, node: usize);
    /// Collapses node `node` programmatically.
    fn collapse_node(&self, node: usize);
    /// Collapses all nodes (#1752).
    ///
    /// No default implementation is provided. If a no-op default were provided, a view whose
    /// implementer forgot to implement it would **compile and keep the tests green while nothing
    /// is collapsed** (in fact, in the first version that had a default, the mock passed through
    /// and the controller's test became a no-op).
    fn collapse_all_nodes(&self);
    /// Selects node `node` alone, focuses it and scrolls it into view (no selection change
    /// notification is sent).
    fn select_node(&self, node: usize);
    /// The node handle currently selected by the user. The equivalent of the native TreeView's
    /// `get_selected_item`.
    fn selected_node(&self) -> Option<usize>;
    /// The node the selection-based items of the tree's right-click menu act on (#3044): the
    /// right-clicked node while a mouse menu is open, otherwise the selected node. While the menu
    /// is open the right-clicked node is only highlighted — [`selected_node`](Self::selected_node)
    /// keeps answering the committed selection, so the current location is never moved by it.
    ///
    /// The default is the selected node, which is right for a view that never borrows the
    /// selection for a menu.
    fn menu_target_node(&self) -> Option<usize> {
        self.selected_node()
    }
    /// Reflects the resolved real icon of node `node` (called when the role resolution
    /// completes). `icon` is a pair of the icon index and the shell's overlay index (#898).
    fn apply_resolved_icon_for_node(&self, node: usize, icon: IconRef);
    /// Adds a custom icon (the SVG of a cloud root, etc.) to the image list for drawing and
    /// returns its iIcon. Use it by setting this iIcon on a node with
    /// `apply_resolved_icon_for_node`. -1 on failure.
    fn add_custom_icon(&self, icon: HICON) -> i32;
    /// Registers an SVG resource as a custom icon and returns its iIcon (#656). The same resource
    /// is cached in the view and registered only once (it does not grow with tree rebuilds).
    /// `tint` is `0xRRGGBB` (`None` keeps the original color of the SVG). The default is -1.
    fn custom_icon_from_svg(&self, _res_id: u16, _tint: Option<u32>) -> i32 {
        -1
    }
    /// Takes out the handle of the node that was expanded and awaits fetching its children (on
    /// receiving `ILVN_EXPAND_NEEDED`).
    fn take_pending_expand(&self) -> Option<usize>;
    /// Takes out the handle of the node that was middle-clicked (clears it when taken, #1418).
    /// Called on receiving `ILVN_MIDDLE_CLICK`. `None` for unsupported views (the default).
    fn take_pending_middle_click_node(&self) -> Option<usize> {
        None
    }
    /// Takes out the handle of the node that was left-clicked with a modifier key, and its
    /// intent (clears it when taken, #1468). Called on receiving `ILVN_TREE_MODIFIER_CLICK`.
    /// `None` for unsupported views (the default).
    fn take_pending_modifier_click_node(
        &self,
    ) -> Option<(
        usize,
        crate::presentation::itemviews::item_list_view::ModifierClickAction,
    )> {
        None
    }
    /// Starts an inline rename (#1050) on the row of node `node`. Overlays an `EDIT` on the
    /// rectangle of the name cell and moves focus with the basename excluding the extension
    /// selected. Returns `true` if it could start. When it cannot, for example because the node
    /// is collapsed and not visible, it returns `false` and the caller falls back to the
    /// conventional rename dialog. **Judging whether a node may be renamed is the caller's
    /// responsibility** (the view knows neither the FS nor the section layout). The default is
    /// `false`.
    fn begin_inline_rename_node(&self, _node: usize) -> bool {
        false
    }
    /// Takes out `(node handle, the new name entered)` of a settled inline rename (clears it when
    /// taken). Called on receiving `ILVN_RENAME_COMMIT`. It is returned by node handle rather
    /// than by display index because the display order moves through differential application
    /// and lazy loading during the edit. The default is `None`.
    fn take_pending_rename_node(&self) -> Option<(usize, String)> {
        None
    }
    /// The currently visible node handles (used to collect the targets of the role resolution).
    fn visible_nodes(&self) -> Vec<usize>;
    /// The current visible range (default is default. For future extension).
    fn viewport_range(&self) -> ViewportRange {
        ViewportRange::default()
    }
    fn apply_theme(&self, theme: &Theme, font: HFONT);
    /// Internal D&D (#587). Returns the tree node handle at client coordinates `(x, y)`. `None`
    /// if there is no node. The default is `None`.
    fn node_at(&self, _x: i32, _y: i32) -> Option<usize> {
        None
    }
    /// `(display index, node handle, whether in the lower half of the row)` at client coordinates
    /// `(x, y)` (#1899).
    ///
    /// The difference from [`node_at`](Self::node_at) is that it also returns **which side within
    /// the row**. The D&D reordering of Pinned drops between rows, so "which row" alone does not
    /// decide the insertion position. The display index is returned too because that row is where
    /// the insertion line is drawn (if the drawing side looked it up again, it could point at a
    /// different row from the one used for the allowed/denied decision and the submission). The
    /// default is `None`.
    fn node_half_at(&self, _x: i32, _y: i32) -> Option<(usize, usize, bool)> {
        None
    }
    /// The tree node handle under the **screen** coordinates (#1742). `None` for a blank area with
    /// no node.
    ///
    /// It differs from [`node_at`](Self::node_at) in the coordinate system and is used to decide
    /// the target of the right-click menu — `WM_CONTEXTMENU` carries screen coordinates, so the
    /// conversion is gathered here so that the caller needs no `ScreenToClient`. It is symmetric
    /// to [`ListViewOperation::index_at_point`] on the list side.
    ///
    /// **The selected node cannot stand in for it** (#1742). `WM_RBUTTONDOWN` moves the selection
    /// only when the hit test hits, so right-clicking a blank area would target the selected node
    /// elsewhere. The default is `None` (= treated as a blank area).
    fn node_at_point(&self, _screen_x: i32, _screen_y: i32) -> Option<usize> {
        None
    }
    /// Internal D&D (#587). Takes out the settled drop information (clears it when taken). The
    /// default is `None`.
    fn take_pending_drop(&self) -> Option<PendingDrop> {
        None
    }
    /// Applies the switch of the natural-order sort (#1357) to the children of all nodes and
    /// rebuilds the visible list. Roots are not reordered (the fixed placement is kept). The
    /// default is a no-op.
    fn set_natural_sort(&self, _natural: bool) {}
    /// Reloads the name for assistive technology (#802) in the current locale (#1667). The
    /// default is a no-op. For details see [`ListViewOperation::apply_accessible_name`].
    fn apply_accessible_name(&self) {}
    /// Moves the focus to the start / end (`Ctrl+Home` / `Ctrl+End`, etc., #1390). The tree has
    /// single selection, so `extend` is ignored. The default is a no-op. For details see
    /// [`ListViewOperation::navigate_to_edge`].
    fn navigate_to_edge(&self, _to_end: bool, _extend: bool) {}
}

/// One entry to line up on the permanent bookmark bar (#1431).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderBarItem {
    /// The label of the button (`RegisteredFolder::display_label()`).
    pub label: String,
    /// The registered path (shown in the tooltip).
    pub path: String,
}

/// Abstract interface for the permanent bookmark bar operations (#1431).
///
/// The production implementation is
/// [`FolderBar`](crate::presentation::components::folder_bar::FolderBar).
/// `FolderBarController::sync` replaces its content after checking the generation of the
/// bookmarks.
pub trait FolderBarOperation {
    fn get_handle(&self) -> HWND;
    /// Passes the bookmarks to line up and the generation of that list. Does nothing if both the
    /// generation and the content are the same.
    fn set_folders(&mut self, generation: u64, folders: Vec<FolderBarItem>);
    /// The generation of the list currently lined up. `None` if none has been received yet.
    fn generation(&self) -> Option<u64>;
    /// The indices (registration order) of the bookmarks that did not fit and went to "»".
    fn hidden_indices(&self) -> Vec<usize>;
    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32);
    fn set_visible(&self, visible: bool);
    fn apply_theme(&mut self, theme: &Theme, font: HFONT, dpi: u32);
    /// Whether the header band extends Mica (#822).
    fn set_mica_active(&mut self, active: bool);
    /// Reloads the name for assistive technology in the current locale (#1667). The default is a
    /// no-op.
    fn apply_accessible_name(&self) {}
    fn invalidate(&self);
}

/// Abstract interface for the breadcrumb bar operations (#676).
///
/// It overlaps the same rectangle as the address bar (COMBOBOX) and is visible only in
/// breadcrumb mode. The production implementation is
/// [`BreadcrumbBar`](crate::presentation::components::breadcrumb_bar::BreadcrumbBar).
pub trait BreadcrumbBarOperation {
    fn get_handle(&self) -> HWND;
    /// Replaces the sequence of segments to show (the topmost ancestor first, the current last).
    /// If the content is the same, it does not re-layout and keeps the hover state.
    fn set_segments(&mut self, segments: Vec<BreadcrumbSegment>);
    /// The navigation destination of the `index`-th segment. `None` when out of range.
    fn segment_target(&self, index: usize) -> Option<VirtualPath>;
    /// Returns, in their original order, the ancestors omitted for lack of width (the leading
    /// side collapsed into "…") (#825). Empty if nothing is omitted.
    fn hidden_ancestors(&self) -> Vec<BreadcrumbSegment>;
    /// Sets the chevron that is waiting for the fetch of the child list (#825). While waiting, it
    /// is drawn in the pressed state.
    fn set_pending_chevron(&mut self, segment_index: Option<usize>);
    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32);
    /// Switches visible / invisible (in edit mode it swaps with the COMBOBOX).
    fn set_visible(&self, visible: bool);
    fn apply_theme(&mut self, theme: &Theme, font: HFONT);
    fn set_dpi(&mut self, dpi: u32);
    fn invalidate(&self);
}

/// Abstract interface for AddressBar operations
pub trait AddressBarOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn set_path(&self, path: &str);
    fn get_path(&self) -> String;
    fn get_selected_history(&self) -> Option<String>;
    /// Switches visible / invisible (#676). Hidden in breadcrumb mode, visible in the edit,
    /// filter, command and search input modes. The default does nothing (backward compatibility
    /// for test mocks, etc.).
    fn set_visible(&self, _visible: bool) {}
    fn add_history(&self, path: &str);
    /// Adds to the history with the display text (display) and the navigation value (nav)
    /// separated. display is the string shown in the dropdown, and nav is a string that can be
    /// parsed by from_string(). The default implementation uses only nav (backward
    /// compatibility).
    fn add_history_display(&self, display: &str, nav: &str) {
        let _ = display;
        self.add_history(nav);
    }
    fn select_all(&self);
    /// Clears the selection and puts the caret at the end (#1356). After a preset token is added
    /// to the input field, returning the focus makes the COMBOBOX select everything, so the caret
    /// is moved to the end so that the next typed character does not erase the added part along
    /// with it. The default does nothing (backward compatibility for test mocks, etc.).
    fn set_caret_to_end(&self) {}
    fn apply_font(&self, font: HFONT);
    fn set_item_height(&self, index: i32, height: i32);
    /// Deletes the preceding path segment. `AddressBarKeyHandler` routes here the Ctrl+Backspace
    /// pressed in the path edit mode of the Omnibar (#1139). If there is a selection, only the
    /// selected part is deleted.
    fn delete_word_backwards(&self);
    /// Sets / clears the placeholder (cue banner) (#644, the mode display of the Omnibar). The
    /// COMBOBOX itself does not accept `EM_SETCUEBANNER`, so the implementation forwards it to
    /// the EDIT child. The default does nothing (backward compatibility for test mocks, etc.).
    fn set_cue_banner(&self, _text: Option<&str>) {}
    /// Closes the history dropdown (#644, the history display is suppressed during filter mode).
    /// **The EDIT string and selection stay as they were** (#3045): on close-up the COMBOBOX
    /// copies the row that prefix-matches the EDIT into it, which the real one puts back, so
    /// closing the path completion candidates with `Esc` keeps what was typed. The default does
    /// nothing.
    fn close_dropdown(&self) {}
    /// Clears all list items (#42, used when replacing the candidates in command mode). If there
    /// is a `Box<String>` (the nav value of the history) held as itemdata, it is released. The
    /// default does nothing.
    fn clear_items(&self) {}
    /// Appends a plain list item without itemdata to the end (#42, a command candidate). The
    /// default does nothing.
    fn add_plain_item(&self, _text: &str) {}
    /// Opens the dropdown list (#42, showing the command candidates). The default does nothing.
    fn show_dropdown(&self) {}
    /// The current list selection index (`None` when nothing is selected). The default is `None`.
    fn get_cur_sel(&self) -> Option<usize> {
        None
    }
    /// Opens the dropdown and **restores the EDIT string and selection that were rewritten the
    /// moment it opened** (the path completion of #1377). On opening, the COMBOBOX selects the
    /// row that prefix-matches the string of the EDIT and replaces the EDIT with the string of
    /// that row — the candidates start from the half-typed string, so without restoring, the
    /// word typed so far would turn into the first candidate. The default is
    /// [`show_dropdown`](Self::show_dropdown).
    fn show_dropdown_keeping_text(&self) {
        self.show_dropdown();
    }
    /// Whether the dropdown is open (`CB_GETDROPPEDSTATE`). The default is `false`.
    fn is_dropdown_open(&self) -> bool {
        false
    }
    /// Whether the current string of the EDIT differs from what [`set_path`](Self::set_path)
    /// wrote last (#1377).
    ///
    /// Used to tell whether a `CBN_EDITCHANGE` comes from the user's keystroke or from a
    /// programmatic rewrite (cycling through the history / bookmarks, restoring on `Esc`). It
    /// compares **by string**, not by the presence of a notification, so it does not depend on
    /// whether `SetWindowTextW` emits a notification. The default is `true`.
    fn edit_changed_by_user(&self) -> bool {
        true
    }
    /// Makes the system COMBOBOX follow the theme (#833). Called when the theme is applied.
    ///
    /// `is_dark` darkens the non-client area (frame, dropdown button), and `field` is the (text
    /// color, background color) of the EDIT / list. `field` is passed in light themes too, so that
    /// the background while editing matches the color of the breadcrumb island (#2609). `None`
    /// (high contrast) leaves it to the system default drawing. The default does nothing
    /// (backward compatibility for test mocks, etc.).
    fn apply_field_theme(&self, _is_dark: bool, _field: Option<(COLORREF, COLORREF)>) {}

    /// The real height of the selection field (the visible part) (px, #2609). After
    /// `CB_SETITEMHEIGHT`, the COMBOBOX does not get exactly the specified height, so the height
    /// of the overlapping breadcrumb is matched to this so that it does not jump when switching to
    /// edit mode. `None` when it cannot be obtained (the default).
    fn visible_height(&self) -> Option<i32> {
        None
    }
    /// Reloads the name for assistive technology (#802) in the current locale (#1667). The
    /// default is a no-op.
    ///
    /// **Only this one holds its name through a dynamic annotation** (`IAccPropServices`) rather
    /// than `SetWindowTextW`. That is because the window text is the "path being displayed"
    /// itself; even though the way of putting it differs, **it is the same in that it is written
    /// only once** = it is not written back even if the loader is replaced.
    /// For details see [`ListViewOperation::apply_accessible_name`].
    fn apply_accessible_name(&self) {}
}

/// Abstract interface for the date-time input field (`DateTimeField`) operations
pub trait DateTimeFieldOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn set_format(&self, format: &str);
    fn set_system_time(&self, st: windows::Win32::Foundation::SYSTEMTIME);
    fn get_system_time(&self) -> Option<windows::Win32::Foundation::SYSTEMTIME>;
    fn apply_font(&self, font: HFONT);
}

/// Abstract interface for DriveBar operations
pub trait DriveBarOperation {
    fn get_handle(&self) -> HWND;
    fn set_focus(&self);
    fn invalidate(&self);
    fn resize(&self, x: i32, y: i32, width: i32, height: i32);
    fn add_drive(&self, drive: &str);
    /// Clears all list items (for rebuilding on device hot-plug #661). The default is a no-op.
    fn clear_drives(&self) {}
    fn get_selected_drive(&self) -> Option<String>;
    fn select_drive_from_path(&self, path: &str);
    fn set_cur_sel(&self, index: usize);
    fn set_item_height(&self, index: i32, height: i32);
    fn apply_font(&self, font: HFONT);
    /// Reloads the name for assistive technology (#802) in the current locale (#1667). The
    /// default is a no-op. For details see [`ListViewOperation::apply_accessible_name`].
    fn apply_accessible_name(&self) {}
}

/// Abstract interface for StatusBar operations
pub trait StatusBarOperation {
    fn get_handle(&self) -> HWND;
    fn set_parts(&self, widths: &[i32]);
    fn set_part_text(&self, part: usize, text: &str);
    fn set_text(&self, text: &str);
    fn apply_font(&self, font: HFONT);
}

/// Abstract interface for command bar (Toolbar) operations.
///
/// In #677 the band became a single self-drawn window, so the per-button `HWND` is gone
/// (`get_buttons` was removed). The colors, DPI and font are received all at once from `Theme`,
/// and whether a command can run is received through [`CommandContext`].
pub trait ToolbarOperation {
    fn get_handle(&self) -> HWND;
    /// Moves the focus to the band itself (the entry of the `Tab` cycling of #827).
    ///
    /// The bar is a single self-drawn window, and the band itself holds which button is pointed
    /// at (it starts from the first enabled button on `WM_SETFOCUS`). Hence the target of the
    /// move is always the band, not a button.
    fn set_focus(&self);
    fn get_drive_bar(&self) -> Option<&dyn DriveBarOperation>;
    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32);
    /// Reflects the colors, DPI and font. Called from both a theme switch and a DPI change.
    ///
    /// It receives Copy derived values rather than `&Theme`. The caller (`LayoutController`)
    /// borrows `state.ui.theme_state` and `state.ui.ui_components.toolbar` at the same time, so it
    /// cannot mutably borrow the bar while holding a reference to the theme.
    /// `drive_colors` is a separate color set for the DriveBar (#832). The DriveBar is drawn as an
    /// opaque island on the Mica band, so its colors are derived differently from the command bar
    /// itself.
    /// `menu_style` is the theme for drawing the DriveBar dropdown with its own popup (#853). It
    /// needs the source tokens as a whole, so it is passed separately from `DriveBarColors` (a
    /// thin derived view).
    fn apply_theme(
        &mut self,
        colors: CommandBarColors,
        drive_colors: DriveBarColors,
        menu_style: MenuPopupStyle,
        dpi: u32,
        font: HFONT,
    );
    /// Updates whether commands can run.
    fn set_command_context(&mut self, context: CommandContext);
    /// Returns, in order, the rows to put in the "…" overflow, including whether each is enabled
    /// and the separators (#2604).
    fn overflow_items(
        &self,
    ) -> Vec<crate::presentation::components::toolbar::commands::OverflowItem>;
    /// Replaces the effective layout (`[command_bar]`, #2604). Called after
    /// `binding::reload_from_config` on a settings change (aligns the slots of the user-defined
    /// commands to the same version as the table).
    fn set_layout(
        &mut self,
        layout: crate::presentation::components::toolbar::commands::CommandBarLayout,
    );
    /// Reflects whether the header band extends Mica (#822). When true, the band background is
    /// made glass, and the icons and the DriveBar backing are drawn with alpha. The default does
    /// nothing (for test mocks).
    fn set_mica_active(&mut self, _active: bool) {}
    /// Reloads the name for assistive technology (#802) in the current locale (#1667). The
    /// default is a no-op.
    ///
    /// **It puts only the name of the band itself.** The caller reloads the inner DriveBar (#881)
    /// by itself through [`Self::get_drive_bar`] — if it were delegated here, the delegation
    /// itself would be mirrored in the implementation side (both production and mock), and the
    /// caller's test could not fail it.
    /// For details see [`ListViewOperation::apply_accessible_name`].
    fn apply_accessible_name(&self) {}
}
