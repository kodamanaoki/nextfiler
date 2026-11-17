//! The general-purpose ItemModel abstraction layer (the counterpart of Dolphin's `KItemModelBase` /
//! `KFileItemModel`).
//!
//! Separates the data source supplied to "views that show many items", such as a ListView /
//! TreeView, from the view implementation. A view refers, through the ItemModel, only to the count
//! (`count`), the display roles of an item (`data`), and the sort / group / expansion state, so it
//! can draw without knowing the kind of Win32 control or the concrete structure of `FileItem`.
//!
//! This module provides only the data layer (Phase A). The unified owner-draw view that actually
//! draws through this model (`ItemListView` / `Layouter` / `SelectionManager`) is added in a later
//! phase. The asynchronous resolution of per-item things such as icons is handled by another layer
//! ([roles_updater](crate::application::roles_updater)), and this module returns through `data()`
//! only up to the placeholder icon shown right after enumeration.

mod grouping;

pub use grouping::{GroupKey, GroupSpan};

use crate::application::item_condition::ItemCondition;
use crate::application::name_sort;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::item_metadata::{ItemMetadata, MetadataField, MetadataSortValues, cmp_field};
use std::collections::HashSet;
use std::ffi::OsString;
use std::sync::Arc;
use std::time::SystemTime;

/// The role that serves as the criterion for sort / group.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub enum SortRole {
    /// The display name.
    #[default]
    Name,
    /// The size.
    Size,
    /// The modified time.
    ModifiedTime,
    /// The created time (#1500). For a FS that does not supply it, all items have the same value
    /// (`None`), and the order is decided by the name tiebreak alone.
    CreatedTime,
    /// The kind (extension).
    Type,
    /// A metadata column (#1385). Items with no value are placed at the end in both ascending and
    /// descending order. It is also a grouping criterion (#2570), and the no-value group is
    /// likewise placed at the end in both directions.
    Metadata(MetadataField),
}

impl SortRole {
    /// A stable string representation for config persistence (#478 `ViewProperties.sort_role`). It
    /// is mapped explicitly so that the persisted format is not dragged along by renaming an enum
    /// variant.
    pub fn as_config_str(self) -> &'static str {
        match self {
            SortRole::Name => "name",
            SortRole::Size => "size",
            SortRole::ModifiedTime => "modified",
            SortRole::CreatedTime => "created",
            SortRole::Type => "type",
            SortRole::Metadata(MetadataField::DateTaken) => "date_taken",
            SortRole::Metadata(MetadataField::Dimensions) => "dimensions",
            SortRole::Metadata(MetadataField::Title) => "title",
            SortRole::Metadata(MetadataField::Artist) => "artist",
            SortRole::Metadata(MetadataField::Album) => "album",
            SortRole::Metadata(MetadataField::PageCount) => "pages",
        }
    }

    /// Restores from a config string (the inverse of [`as_config_str`](Self::as_config_str)).
    /// An unknown string (a role removed in the future, etc.) gives `None`.
    pub fn from_config_str(s: &str) -> Option<SortRole> {
        match s {
            "name" => Some(SortRole::Name),
            "size" => Some(SortRole::Size),
            "modified" => Some(SortRole::ModifiedTime),
            "created" => Some(SortRole::CreatedTime),
            "type" => Some(SortRole::Type),
            "date_taken" => Some(SortRole::Metadata(MetadataField::DateTaken)),
            "dimensions" => Some(SortRole::Metadata(MetadataField::Dimensions)),
            "title" => Some(SortRole::Metadata(MetadataField::Title)),
            "artist" => Some(SortRole::Metadata(MetadataField::Artist)),
            "album" => Some(SortRole::Metadata(MetadataField::Album)),
            "pages" => Some(SortRole::Metadata(MetadataField::PageCount)),
            _ => None,
        }
    }

    /// The field if it is a metadata role.
    pub fn metadata_field(self) -> Option<MetadataField> {
        match self {
            SortRole::Metadata(field) => Some(field),
            _ => None,
        }
    }
}

/// How the display changed because of a value loaded afterwards (the scanned metadata, #1385 /
/// #2570).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ViewChange {
    /// Nothing changes.
    Unchanged,
    /// The order of the rows is the same, and only the group headings (labels, counts, boundaries)
    /// changed. The correspondence between visible indexes and rows is kept.
    Layout,
    /// The order of the visible rows changed.
    Rows,
}

/// The maximum number of sort keys (primary + secondary) (#1462).
pub const MAX_SORT_KEYS: usize = 3;

/// The specification of a multi-level sort (#1462). The first is the primary key and the rest are
/// secondary keys, and each key is a pair `(criterion, descending?)`. There is always exactly one
/// primary key.
///
/// It is held in a fixed-length array, so it is `Copy` (it can be passed by value between jobs,
/// messages and views). The default is a single key of name ascending (the same as the conventional
/// default sort).
#[derive(Copy, Clone, Debug)]
pub struct SortSpec {
    keys: [(SortRole, bool); MAX_SORT_KEYS],
    len: u8,
}

/// Compares only the valid `keys()` (the values of unused trailing slots do not affect equality).
impl PartialEq for SortSpec {
    fn eq(&self, other: &Self) -> bool {
        self.keys() == other.keys()
    }
}

impl Eq for SortSpec {}

impl Default for SortSpec {
    fn default() -> Self {
        Self::single(SortRole::Name, false)
    }
}

impl SortSpec {
    /// A specification with a single key and no secondary keys.
    pub fn single(role: SortRole, descending: bool) -> Self {
        Self {
            keys: [
                (role, descending),
                (SortRole::Name, false),
                (SortRole::Name, false),
            ],
            len: 1,
        }
    }

    /// The primary key (criterion, descending?).
    pub fn primary(&self) -> (SortRole, bool) {
        self.keys[0]
    }

    /// The primary key + the secondary keys as a whole (length 1..=[`MAX_SORT_KEYS`]).
    pub fn keys(&self) -> &[(SortRole, bool)] {
        &self.keys[..self.len as usize]
    }

    /// The secondary keys only (empty if none).
    pub fn secondary(&self) -> &[(SortRole, bool)] {
        &self.keys[1..self.len as usize]
    }

    /// Whether `role` is included in the primary key or a secondary key.
    pub fn contains(&self, role: SortRole) -> bool {
        self.keys().iter().any(|&(r, _)| r == role)
    }

    /// Whether the primary key or a secondary key is a metadata role (#1385).
    pub fn has_metadata_role(&self) -> bool {
        self.keys()
            .iter()
            .any(|&(r, _)| r.metadata_field().is_some())
    }

    /// Changes only the criterion of the primary key to `role`. The secondary keys are cleared (the
    /// rule of the operation that changes the criterion). The direction of the primary key is kept.
    /// If the primary key is already `role`, nothing changes (the secondary keys remain too).
    pub fn with_primary_role(&self, role: SortRole) -> Self {
        let (cur, descending) = self.primary();
        if cur == role {
            return *self;
        }
        Self::single(role, descending)
    }

    /// Changes only the direction of the primary key. The criterion and the secondary keys are
    /// kept.
    pub fn with_primary_descending(&self, descending: bool) -> Self {
        let mut out = *self;
        out.keys[0].1 = descending;
        out
    }

    /// The secondary-key operation equivalent to Ctrl+click. For a primary-key column, flip the
    /// primary direction (secondary keys kept); for a secondary-key column, cycle ascending ->
    /// descending -> removed; for an unused column, add it as an ascending secondary key. If full
    /// ([`MAX_SORT_KEYS`]), replace the last secondary key.
    pub fn toggled_secondary(&self, role: SortRole) -> Self {
        let (primary, descending) = self.primary();
        if primary == role {
            return self.with_primary_descending(!descending);
        }
        let len = self.len as usize;
        let mut out = *self;
        if let Some(pos) = (1..len).find(|&i| self.keys[i].0 == role) {
            if !self.keys[pos].1 {
                out.keys[pos].1 = true;
            } else {
                for i in pos..len - 1 {
                    out.keys[i] = out.keys[i + 1];
                }
                out.len -= 1;
            }
            return out;
        }
        if len < MAX_SORT_KEYS {
            out.keys[len] = (role, false);
            out.len += 1;
        } else {
            out.keys[MAX_SORT_KEYS - 1] = (role, false);
        }
        out
    }

    /// A specification with all secondary keys removed (the primary key is left as it is).
    pub fn cleared_secondary(&self) -> Self {
        let (role, descending) = self.primary();
        Self::single(role, descending)
    }

    /// Turns the secondary keys into config strings (`"<role>:asc"` / `"<role>:desc"`,
    /// `ViewProperties::sort_then`). Empty if there are no secondary keys.
    pub fn secondary_config_strs(&self) -> Vec<String> {
        self.secondary()
            .iter()
            .map(|&(role, descending)| {
                let dir = if descending { "desc" } else { "asc" };
                format!("{}:{dir}", role.as_config_str())
            })
            .collect()
    }

    /// Builds a specification from the primary key (`role`, `descending`) and the config strings of
    /// the secondary keys. Elements that cannot be read, those that duplicate the primary key or an
    /// earlier criterion, and those beyond [`MAX_SORT_KEYS`] are discarded.
    pub fn from_config(role: SortRole, descending: bool, then: &[String]) -> Self {
        let mut spec = Self::single(role, descending);
        for entry in then {
            if spec.len as usize >= MAX_SORT_KEYS {
                break;
            }
            let Some((role_str, dir)) = entry.split_once(':') else {
                continue;
            };
            let Some(role) = SortRole::from_config_str(role_str) else {
                continue;
            };
            let descending = match dir {
                "asc" => false,
                "desc" => true,
                _ => continue,
            };
            if spec.contains(role) {
                continue;
            }
            spec.keys[spec.len as usize] = (role, descending);
            spec.len += 1;
        }
        spec
    }
}

/// An icon reference of the image list (#898). A pair of the main icon index and the overlay index
/// returned by the shell (the shortcut arrow, the sync-state badge of OneDrive and others).
///
/// The shell's `SHGFI_OVERLAYINDEX` packs the overlay index into the upper 8 bits of one `iIcon`
/// and returns it, but `CUSTOM_ICON_BASE` (`1 << 24`), which the view side uses as the marker of
/// the custom (SVG) image list, overlaps exactly that area. If the raw `iIcon` were carried around,
/// a custom icon and overlay index 1 could not be told apart, so it is decomposed and held at the
/// time of acquisition.
///
/// If [`overlay`](Self::overlay) is 0 (the default), there is no overlay = the same drawing as
/// before. A shell-derived overlay is composited onto the base icon when drawn, and is a different
/// display slot from the corner badge [`RowOverlay`] that the app's own state badges (#479) use
/// (the two can coexist).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct IconRef {
    /// The icon index (`iIcon`) of the system/custom image list, or in the remote band
    /// (`REMOTE_ICON_BASE` and above) a slot of the shared `google_drive_icons` cache.
    pub index: i32,
    /// The shell's overlay index (1..=15). 0 means no overlay.
    pub overlay: u8,
}

impl IconRef {
    /// An icon reference with no overlay. Used on routes where a shell overlay cannot be attached
    /// in the first place, such as custom (SVG) icons and placeholder icons.
    pub const fn plain(index: i32) -> Self {
        Self { index, overlay: 0 }
    }

    /// The mark of the remote (Drive API) icon band. Above the view's `CUSTOM_ICON_BASE`
    /// (`1 << 24`), and the drawing side checks it first. `index - REMOTE_ICON_BASE` is the slot
    /// of the shared cache.
    pub const REMOTE_ICON_BASE: i32 = 1 << 25;

    /// A remote icon reference for a slot of the shared cache, with no overlay.
    pub const fn remote(slot: u32) -> Self {
        Self::plain(Self::REMOTE_ICON_BASE + slot as i32)
    }

    /// The cache slot if this is a remote icon reference.
    pub fn remote_slot(self) -> Option<u32> {
        (self.index >= Self::REMOTE_ICON_BASE).then(|| (self.index - Self::REMOTE_ICON_BASE) as u32)
    }
}

/// The drawing descriptor of one overlay/badge laid over a row (the extension foundation of #887).
///
/// It is placed in the application layer and is a pure descriptor that does not depend on
/// Win32/GDI. The view (renderer) interprets [`kind`](Self::kind) and [`corner`](Self::corner) and
/// draws it at a corner of the icon frame. State overlays (#479) and folder comparison marks (#861)
/// can be displayed just by a [`RowDecorator`] implementation pushing onto this list in
/// [`ItemRoles::overlays`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RowOverlay {
    /// What to draw.
    pub kind: OverlayKind,
    /// Which corner of the icon frame to put it at.
    pub corner: OverlayCorner,
    /// The i18n message ID of what this badge represents (assumed to be resolved dynamically by
    /// [`tr`](crate::infrastructure::i18n::tr) rather than `fl!`). `None` has no label.
    ///
    /// It is held **so that meaning is not conveyed by color alone**. Even if the colors of the
    /// dots can be told apart, which color means what needs explanation, and nothing remains as a
    /// clue for users who have difficulty distinguishing colors. The info chip (#896) reads this
    /// and adds one line.
    pub label_key: Option<&'static str>,
}

/// The drawing kind of [`RowOverlay`] (#887). For now only a solid-color dot. When adding a new
/// look (a glyph, etc.), just add a variant and add one arm to the drawing match on the renderer
/// side.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OverlayKind {
    /// A solid-color round badge. The color is `0x00BB_GGRR` (the raw value of the Win32
    /// `COLORREF`). Usable for folder comparison marks (#861: same/different/one side only) and
    /// general state marks (#479).
    Dot { color: u32 },
}

/// The corner of the icon frame at which a [`RowOverlay`] is placed (#887).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OverlayCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// The set of display roles of one item. The view receives this and draws one row (or one node).
///
/// The string fields are locale-dependent formatted text (via `crate::fl!`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemRoles {
    /// The display name (`FileItem.name`).
    pub name: String,
    /// The text of the size column. A directory is ` <dir>`, a file is the byte count with comma
    /// separators.
    pub size_text: String,
    /// The text of the kind column. Empty for `ParentDir`.
    pub type_text: String,
    /// The text of the modified-time column. Empty for `ParentDir`; not yet acquired is `----`
    /// (`file-date-unknown`).
    pub modified_text: String,
    /// The text of the created-time column (#1500). The format is the same as `modified_text`.
    /// Empty for `ParentDir`. **For a FS that does not supply the created time (S3, SFTP/FTP,
    /// archives, Dropbox, etc.) it is always `----`.**
    pub created_text: String,
    /// The text of the location column (#653). Only when showing search results (`search://`), it
    /// expresses the folder where each item resides as a path relative to the search origin `base`.
    /// Always empty in ordinary directory lists and the tree. An item directly under base is empty
    /// (= the search origin itself).
    pub location_text: String,
    /// The text of the tag column (#1317). The names of the attached tags joined with `, ` in
    /// definition order. Empty for an item with no tags or when the tag feature is disabled.
    ///
    /// It cannot be derived from `FileItem` (the data source is outside the FS), so it is filled in
    /// by a [`RowDecorator`], not by `file_item_roles`, which builds the basic roles. It is looked
    /// up from the same table as the badges, so the mismatch "the badge is shown but the column is
    /// empty" cannot occur.
    pub tags_text: String,
    /// The placeholder icon shown right after enumeration (the iIcon of the system image list). It
    /// has no overlay. The real icon is swapped in asynchronously by
    /// [roles_updater](crate::application::roles_updater), and only there does the shell's overlay
    /// index (#898) enter.
    pub icon: IconRef,
    /// Whether it is a directory (`Directory` / `ParentDir`).
    pub is_dir: bool,
    /// The indentation level when displayed as a tree. Always 0 in a flat list.
    pub level: u16,
    /// Whether it is a node that can expand children (meaningful only when displayed as a tree).
    pub expandable: bool,
    /// Whether it is currently expanded (meaningful only when displayed as a tree).
    pub expanded: bool,
    /// An override of the text color of the name (label) (the extension foundation of #887). `None`
    /// is the default palette (`palette.text`). The color is `0x00BB_GGRR` (the raw value of the
    /// Win32 `COLORREF`). When a [`RowDecorator`] such as color coding by extension (#865) puts a
    /// color here, the renderers of both List and Grid draw the label in that color.
    ///
    /// **It affects only the name**, and does not reach the other columns such as size, kind and
    /// modified time in the details view, nor the checkbox / expansion toggle (coloring the whole
    /// row would make the list hard to read and wrongly convey the state of the operation parts).
    /// To express the state of the row itself, use [`dimmed`](Self::dimmed).
    pub text_color: Option<u32>,
    /// An override of the text color of the **modified-time column** (#1416). `None` is the same
    /// default color as the other columns. The color is `0x00BB_GGRR` (the raw value of the Win32
    /// `COLORREF`).
    ///
    /// It is a field separate from [`text_color`](Self::text_color) because the color coding by
    /// elapsed time appears **simultaneously in the same row** as color coding by extension (#865)
    /// and the warning for disguised names (#1372). If one `text_color` were shared, either one
    /// would silently disappear, or the name and the modified time would be dyed the same color and
    /// "which axis the color belongs to" could not be read.
    ///
    /// **It affects only the modified-time column**, and does not reach the created-time column
    /// (#1500) or other columns. It does not appear in the grid display, which has no columns
    /// (there is no column to apply it to).
    pub modified_color: Option<u32>,
    /// An override of the text color of the **created-time column** (#1500) (#1438). `None` is the
    /// same default color as the other columns. The color is `0x00BB_GGRR` (the raw value of the
    /// Win32 `COLORREF`).
    ///
    /// The color table of the bands itself is shared with [`modified_color`](Self::modified_color),
    /// but **the field is kept separate**. It is common for the bands of the modified time and the
    /// created time to differ in the same row (a file that was edited many times after it was
    /// created), and if one field were shared, the one put in later would erase the earlier one.
    /// They can also be turned off separately in settings.
    pub created_color: Option<u32>,
    /// The list of overlays/badges laid over a row (the extension foundation of #887). The default
    /// is empty. When a [`RowDecorator`] such as state overlays (#479) and folder comparison marks
    /// (#861) pushes descriptors, the renderer draws them at the corner.
    pub overlays: Vec<RowOverlay>,
    /// Whether to show it dimmed (equivalent to Explorer's `LVIS_CUT`) (#872). When a
    /// [`RowDecorator`] sets `true` for an item being cut to the clipboard, the renderer draws the
    /// icon semi-transparent and the label in gray. It is cleared when the clipboard contents
    /// change. The default is `false` (no decoration).
    pub dimmed: bool,
}

/// An extension point that resolves the drawing attributes of a row (text color, overlays) after
/// the fact (#887).
///
/// A seam for overriding, on the basic [`ItemRoles`] built from the enumeration result, decorations
/// whose data source lies on an axis separate from enumeration, such as extension, state and
/// comparison results. Color coding by extension (#865), state overlays (#479) and folder
/// comparison marks (#861) are reflected in the List/Grid drawing just by implementing this trait
/// once and plugging it in with [`FileItemModel::set_decorators`]. By default (no decorator set)
/// [`ItemRoles`] stays undecorated = it matches the current drawing exactly.
///
/// **Performance note**: [`decorate`](Self::decorate) runs every time `data()` is called via
/// `roles_for`. `data()` is called for every visible row and every redraw, so keep decoration
/// light. A pure function such as extension -> color is fine as it is, but an implementation
/// involving an external lookup (a tag DB, comparison results, state monitoring) should only refer
/// to results precomputed with a stable ID (source index, etc.) as the key, and must not do
/// synchronous I/O or heavy computation inside `decorate`.
pub trait RowDecorator: Send + Sync {
    /// Fills in `text_color` / `modified_color` / `created_color` / `overlays` / `dimmed` of
    /// `roles` corresponding to `item` as needed. If it does nothing, the default drawing results
    /// (single color, no overlay, not dimmed). It is called for every visible row and every redraw,
    /// so keep it light (see the trait documentation for details).
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles);

    /// Calls [`decorate`](Self::decorate) with the **scanned metadata value** that the list model
    /// attached in its full scan (#2578; unscanned or no value is `None`). Only implementations
    /// that change decoration by value, such as the tag auto-assignment rule with a metadata
    /// condition, override it. The default discards the value and delegates to `decorate`. The
    /// model's drawing route (`roles_for`) calls this one. Do no synchronous I/O (the same as
    /// `decorate`).
    fn decorate_with_metadata(
        &self,
        item: &FileItem,
        _metadata: Option<&MetadataSortValues>,
        roles: &mut ItemRoles,
    ) {
        self.decorate(item, roles);
    }
}

/// The abstraction of the data source supplied to a view.
///
/// The index is a 0-based sequence number in display order (after sorting). The view refers to an
/// item only by this index and does not know the storage format of the source data (`FileItem`,
/// etc.).
pub trait ItemModel {
    /// The number of displayed items.
    fn count(&self) -> usize;

    /// Returns the display roles of the item at display-order `index`. `None` if out of range.
    fn data(&self, index: usize) -> Option<ItemRoles>;

    /// Returns the original `FileItem` corresponding to display-order `index` as a borrow. `None`
    /// if out of range. The entry point for consumers to look up a domain object from a display
    /// index in the single-sourcing of the directory list (#625). Implemented by the flat model;
    /// the default for the tree and others is `None`.
    fn item_at(&self, _index: usize) -> Option<&FileItem> {
        None
    }

    /// The value of the row at display `index`, with the scan state of the metadata (#2578). Looked
    /// up by the batch mark by pattern to evaluate metadata conditions. A model that has none (the
    /// tree, etc.) gives `None`.
    fn metadata_at(&self, _index: usize) -> Option<&MetadataKey> {
        None
    }

    /// Scans all items ignoring the instant filter (#642) (#861 folder comparison).
    ///
    /// An entry point for consumers that need "the items that actually exist in that folder" rather
    /// than "the rows currently displayed". If the other side of a comparison is looked at through
    /// the filtered list, items that are merely hidden are judged to be "absent on the other side",
    /// and the process proceeds as-is to a differential copy.
    ///
    /// The default does not support filtering (the tree, test stubs), so it is the same as scanning
    /// the visible ones. Only the flat model directly walks the display order (`order`) before
    /// filtering.
    fn for_each_unfiltered(&self, f: &mut dyn FnMut(&FileItem)) {
        for index in 0..self.count() {
            if let Some(item) = self.item_at(index) {
                f(item);
            }
        }
    }

    /// The version of [`for_each_unfiltered`](Self::for_each_unfiltered) with the stable ID (source
    /// index) added (#1385). The full scan must attach values to rows hidden by the filter as well
    /// (the order is the order of the whole model, unrelated to the filter). The default does not
    /// support filtering, so it walks the visible ones with their stable IDs.
    fn for_each_unfiltered_with_id(&self, f: &mut dyn FnMut(usize, &FileItem)) {
        for index in 0..self.count() {
            if let (Some(id), Some(item)) = (self.stable_id(index), self.item_at(index)) {
                f(id, item);
            }
        }
    }

    /// The current sort role (the criterion of the primary key in a multi-level sort).
    fn sort_role(&self) -> SortRole;

    /// Sets the sort role and rebuilds the display order.
    fn set_sort_role(&mut self, role: SortRole);

    /// Whether the current sort is descending (the direction of the primary key in a multi-level
    /// sort). The default for ascending (the tree, test stubs) is always `false`.
    fn descending(&self) -> bool {
        false
    }

    /// The current sort specification (primary key + secondary keys, #1462). Implementations that
    /// do not support multi-level sort (the tree, test stubs) return a single specification of the
    /// primary key only.
    fn sort_spec(&self) -> SortSpec {
        SortSpec::single(self.sort_role(), self.descending())
    }

    /// Sets the sort specification and rebuilds the display order. Implementations that do not
    /// support descending or secondary keys (the tree, test stubs) apply only the criterion of the
    /// primary key.
    fn set_sort(&mut self, spec: SortSpec) {
        self.set_sort_role(spec.primary().0);
    }

    /// Switches whether names are sorted in natural order (comparing digit sequences as numbers,
    /// #1357) and rebuilds the display order. Returns `true` only when the display order may change
    /// (= the caller needs to follow the selection and redraw).
    ///
    /// The default is a no-op `false`. It is used by the route that reflects a switch in the
    /// settings dialog, and is irrelevant to test stubs that do not sort by name.
    fn set_natural_sort(&mut self, _natural: bool) -> bool {
        false
    }

    /// Returns a snapshot for the background sort (#540 Phase 2b route B). `Some` only for the flat
    /// model. The default is `None` (background sort is not supported = the tree and test stubs
    /// stay with the synchronous sort).
    fn sort_snapshot(&self) -> Option<SortSnapshot> {
        None
    }

    /// Applies the new display order computed by the background sort (#540 Phase 2b route B). The
    /// default falls back to the synchronous [`set_sort`](Self::set_sort) (ignores `order` and
    /// re-sorts).
    fn apply_sorted_order(&mut self, spec: SortSpec, order: Vec<usize>) {
        let _ = order;
        self.set_sort(spec);
    }

    /// The role used for grouping. `None` if not grouped.
    fn group_role(&self) -> Option<SortRole> {
        None
    }

    /// Sets the grouping criterion and rebuilds the visible index list (#880). `None` releases the
    /// grouping. Implementations that do not support grouping (the tree, test stubs) use the
    /// default no-op.
    fn set_group_role(&mut self, _role: Option<SortRole>) {}

    /// The current group boundaries (#880). The list of groups in display order, and the leading
    /// `..` is included in no group (see [`leading_ungrouped`](Self::leading_ungrouped)). Empty
    /// when not grouped and in unsupported implementations.
    ///
    /// The view (`Layouter` / renderer) looks it up for every visible-row geometry and header
    /// drawing, so it returns a reference to avoid causing allocations.
    fn group_spans(&self) -> &[GroupSpan] {
        &[]
    }

    /// The number of "rows that belong to no group" at the head of the visible index list (#880). 1
    /// if there is a `..` (`ParentDir`), 0 if not. 0 when not grouped.
    fn leading_ungrouped(&self) -> usize {
        0
    }

    /// Toggles the collapse of the `group_index`-th group of [`group_spans`](Self::group_spans)
    /// (#880). Returns `true` if the visible index list changed (= the view rebuilds the count and
    /// geometry). `false` if out of range or in unsupported implementations.
    fn toggle_group_collapsed(&mut self, _group_index: usize) -> bool {
        false
    }

    /// Whether the item at display-order `index` is expanded.
    fn is_expanded(&self, index: usize) -> bool;

    /// Sets the expansion state of the item at display-order `index`.
    fn set_expanded(&mut self, index: usize, expanded: bool);

    // ---- Conversion to stable keys (source index) (#548 differential update) ----
    //
    // The view's resolved icons (`icon_overrides`) and roles_updater's resolved/in_flight are
    // handled by "stable ID" so that a shifted display index in a differential update is not
    // applied wrongly (this is the conversion). The flat model returns the source index (arena ID),
    // and the tree returns the default (display index identity) (the tree holds resolved icons
    // separately by node handle and `data()` folding, so it does not use icon_overrides).

    /// Returns the stable ID of display-order `index`. The flat model gives the source index; the
    /// default is identity on `index`.
    fn stable_id(&self, index: usize) -> Option<usize> {
        Some(index)
    }

    /// Returns the current display-order index of stable ID `id`. Implemented only by the flat
    /// model; the default is `None`.
    fn visible_index_of(&self, _id: usize) -> Option<usize> {
        None
    }

    /// Whether the instant filter (#642) is enabled. Only filterable implementations (the flat
    /// model) can return `true`.
    fn is_filtered(&self) -> bool {
        false
    }

    /// Whether the instant filter has a metadata condition and there are items not yet scanned
    /// (#2572). While true, the filter result is not final (unscanned items are hidden).
    fn filter_awaits_metadata(&self) -> bool {
        false
    }

    /// Whether the instant filter reads metadata (#2572). If true, it is evaluated after waiting
    /// for the result of the full scan.
    fn filter_reads_metadata(&self) -> bool {
        false
    }

    /// Whether this model has the "Location" column (#653). `true` only for the search-result model
    /// that has the search origin `base`. The view (`ItemListView::set_model`) looks at this and
    /// automatically switches the presence of the Location column. The default is `false` (ordinary
    /// directory lists and the tree).
    fn has_location(&self) -> bool {
        false
    }

    /// The number of all items ignoring the filter (excluding `..` (ParentDir)). Used as the
    /// denominator M of the "N / M items" display of the status bar (#642). The default does not
    /// support filtering, so it is the same as the visible count ([`count`](Self::count)).
    fn total_count(&self) -> usize {
        self.count()
    }

    // ---- Hooks for lazy tree populate (no-op by default for the flat model) ----
    //
    // The view owns exactly one model as a `Box<dyn ItemModel>`, so the minimal operations needed
    // for lazy loading of the tree are placed on this trait. `node` is an opaque handle that does
    // not change on expansion (the arena index in
    // [`TreeItemModel`](crate::application::tree_item_model)), so that even if the visible-order
    // `index` changes by sorting or scrolling, an asynchronous completion can still be reflected on
    // the right node.

    /// When displayed as a tree, if display-order `index` is "expanded but its children are
    /// unloaded", returns the stable handle used to fetch the children. The flat model always
    /// returns `None`.
    fn pending_load(&self, _index: usize) -> Option<usize> {
        None
    }

    /// The path used to fetch the children of the node handle `node` (the value returned by
    /// [`pending_load`](Self::pending_load)).
    fn node_load_path(&self, _node: usize) -> Option<std::path::PathBuf> {
        None
    }

    /// Attaches the lazily fetched children `children` to the node handle `node` (no-op for the
    /// flat model).
    fn set_children(&mut self, _node: usize, _children: Vec<FileItem>) {}

    // ---- Down-casts to the tree-only node handle API (`None` for the flat model) ----
    //
    // The view owns one `Box<dyn ItemModel>`, so to call the node handle operations of
    // [`TreeItemModel`](crate::application::tree_item_model::TreeItemModel) (root_nodes /
    // set_node_children / set_node_icon, etc.) in tree mode it has to descend to the concrete type.
    // So as not to pollute the trait with many tree-only methods, only two down-casts are provided
    // here.

    /// Returns `&TreeItemModel` if it is the tree model (`None` for the flat model).
    fn as_tree(&self) -> Option<&crate::application::tree_item_model::TreeItemModel> {
        None
    }

    /// Returns `&mut TreeItemModel` if it is the tree model (`None` for the flat model).
    fn as_tree_mut(&mut self) -> Option<&mut crate::application::tree_item_model::TreeItemModel> {
        None
    }

    /// Returns `&mut FileItemModel` if it is the flat model (`None` for the tree model). A
    /// down-cast for the view's `apply_diff` to call the mutating methods
    /// (insert/remove/update/rename) (#548).
    fn as_flat_mut(&mut self) -> Option<&mut FileItemModel> {
        None
    }

    /// Returns `&FileItemModel` if it is the flat model (`None` for the tree model).
    /// For read-only down-casts such as [`paths_under`](FileItemModel::paths_under) (#2250).
    fn as_flat(&self) -> Option<&FileItemModel> {
        None
    }
}

/// The precomputed sort key of one item. To avoid reallocating `name.to_lowercase()` and
/// `extension().to_ascii_lowercase()` on every comparison, it is generated and cached only once per
/// item at model construction and differential insertion (#540). The re-sort of `order` and the
/// binary search of differential insertion are all done by comparing these keys with each other
/// ([`key_cmp`]).
#[derive(Clone, Debug)]
pub(crate) struct SortKey {
    /// Whether it is `..` (`ParentDir`). The highest-priority key for always placing it first.
    is_parent: bool,
    /// Whether it is a directory (`Directory` / `ParentDir`). Placed before files.
    is_dir: bool,
    /// The lowercased display name. Used for the `Name` role, the equal-value tiebreak common to
    /// all roles, and the matching of the instant filter (#642).
    name_lower: String,
    /// The collation key of the name, held only when natural order (#1357) is enabled. If `Some`,
    /// the `Name` role and the tiebreak compare by this byte sequence.
    ///
    /// With `None` (natural order OFF), `name_lower` is compared as it is, so both the order and
    /// the memory size of the keys are exactly the same as before #1357 -- to leave the escape
    /// hatch "for huge counts, cut it and take speed" in a form that actually costs nothing.
    ///
    /// Within one model all keys are on the same side (because they are made by
    /// [`FileItemModel::natural`]).
    name_natural: Option<Box<[u8]>>,
    /// The lowercased extension (`None` if none). Used for the `Type` role.
    ext_lower: Option<OsString>,
    /// The size. Used for the `Size` role.
    size: u64,
    /// The total size of the contents computed on demand (#39 / #1426). If `Some`, the `Size` role
    /// compares by this instead of `size`. The `size` of a folder is always 0 at enumeration, so
    /// without this, even a folder whose size was computed would line up as 0 bytes when sorted by
    /// the size column.
    ///
    /// [`from_item`](SortKey::from_item) always creates it as `None`. Differential application
    /// (`update_item` / `rename_item`) rebuilds the key, so the computed value is dropped here, and
    /// that is correct -- once the contents change the total is stale, and the view-side
    /// `cell_overrides` (the display of the size column) is also discarded in the same diff.
    measured_size: Option<u64>,
    /// The modified time. Used for the `ModifiedTime` role.
    mtime: Option<SystemTime>,
    /// The created time. Used for the `CreatedTime` role (#1500).
    ///
    /// The key is created only once per item and is not rebuilt on a role switch, so both it and
    /// `mtime` need to be held (about +1.6MB for 100,000 items). `None` for all items on a FS that
    /// does not supply it.
    ctime: Option<SystemTime>,
    /// The value of the metadata column (#1385). Used by the `Metadata` role.
    metadata: MetadataKey,
}

/// A value with the scan state of the metadata (#1385). Distinguishes "not read yet" from "read but
/// has no value" (needed to select scan targets). For comparison both are "no value".
#[derive(Clone, Debug)]
pub enum MetadataKey {
    /// Not scanned.
    Unscanned,
    /// Scanned. `None` if there is no value.
    Scanned(Option<MetadataSortValues>),
}

impl MetadataKey {
    /// Whether it is not scanned.
    pub(crate) fn is_unscanned(&self) -> bool {
        matches!(self, MetadataKey::Unscanned)
    }

    /// The value (`None` for not scanned or no value).
    pub(crate) fn value(&self) -> Option<&MetadataSortValues> {
        match self {
            MetadataKey::Scanned(Some(m)) => Some(m),
            _ => None,
        }
    }
}

/// Whether the displayed rows (other than `..`) include an item whose metadata is not scanned
/// (#2578). Used to decide whether the batch mark by pattern should wait for a scan before
/// evaluating metadata conditions. False for a model that has no `metadata_at`.
pub fn has_unscanned_visible_row(model: &dyn ItemModel) -> bool {
    (0..model.count()).any(|index| {
        model
            .metadata_at(index)
            .is_some_and(MetadataKey::is_unscanned)
            && model
                .item_at(index)
                .is_some_and(|item| item.file_type != FileType::ParentDir)
    })
}

impl SortKey {
    /// Generates a sort key from a `FileItem` only once. `natural` is that model's natural-order
    /// setting (#1357). Always pass the same value within the same model.
    fn from_item(item: &FileItem, natural: bool) -> Self {
        let name_lower = item.name.to_lowercase();
        let name_natural = natural.then(|| name_sort::natural_key(&name_lower));
        Self {
            is_parent: item.file_type == FileType::ParentDir,
            is_dir: item.is_dir(),
            name_lower,
            name_natural,
            ext_lower: item.path.extension().map(|e| e.to_ascii_lowercase()),
            size: item.size,
            measured_size: None,
            mtime: item.last_modified,
            ctime: item.created,
            // A non-file has no value even if scanned, so it is already scanned from the start
            // (removed from the scan targets). A row rebuilt by a diff returns to `Unscanned`, so
            // it is not ordered by an old value.
            metadata: if item.file_type == FileType::File {
                MetadataKey::Unscanned
            } else {
                MetadataKey::Scanned(None)
            },
        }
    }

    /// The value used for the comparison of the `Size` role. If there is a computed folder size
    /// (#1426), that; otherwise the size the enumeration returned (an uncomputed folder is 0 as
    /// before).
    fn effective_size(&self) -> u64 {
        self.measured_size.unwrap_or(self.size)
    }

    /// Compares by name. If natural order (#1357) is enabled, the collation key; if disabled, the
    /// lowercased name itself.
    ///
    /// A combination in which only one side has a collation key does not occur within one model
    /// (the keys are generated all at once by the model's `natural`). If they are ever mixed,
    /// compare by the lowercased name to keep a total order.
    fn name_cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (&self.name_natural, &other.name_natural) {
            (Some(a), Some(b)) => a.cmp(b),
            _ => self.name_lower.cmp(&other.name_lower),
        }
    }
}

/// The candidate key of the path index (#2250). **Two paths that are equal by path identity always
/// get the same key** (the converse does not hold -- candidates with the same key are confirmed
/// with `same_path`).
///
/// A sequence folded to uppercase is not used as the key (the policy of `path_identity`: agreement
/// of an uppercasing API is not a guarantee of file-name identity). Instead, **all code units that
/// can have case are collapsed into the same filler**, and only ASCII without case (digits,
/// separators, symbols) is left. An ordinal case-insensitive comparison corresponds per code unit,
/// so the length is preserved, and ASCII without case is not identified with any other character.
/// Letters and non-ASCII (including those that can be identified with ASCII letters, as `ı` -> `I`)
/// are not distinguished, so the key never splits.
fn path_candidate_key(path: &std::path::Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .map(|u| {
            if u < 0x80 && !(u as u8).is_ascii_alphabetic() {
                u
            } else {
                0
            }
        })
        .collect()
}

/// Adds the row of `arena_id` to the index (if any). Written in a form that does not take `&mut
/// self` so that `append_items` can call it with field-level borrows.
fn index_insert_into(
    index: &mut Option<std::collections::HashMap<Vec<u16>, Vec<usize>>>,
    items: &[FileItem],
    arena_id: usize,
) {
    if let Some(index) = index {
        index
            .entry(path_candidate_key(&items[arena_id].path))
            .or_default()
            .push(arena_id);
    }
}

/// Compares two precomputed keys by `spec`. Shared by the sort of `order` and by the determination
/// of the insertion point by binary search at differential insertion. Places `..` (`ParentDir`)
/// always first and directories before files, then compares each key of `spec` in order, in the
/// direction of that key (#1462). If all keys are equal it stabilizes by name (lowercase), and that
/// direction follows the primary key. Descending reverses only the order of the role comparison +
/// name tiebreak (the grouping of `..` first and directories first is kept, as in Explorer). The
/// result for a single key matches the old `item_cmp` exactly.
fn key_cmp(a: &SortKey, b: &SortKey, spec: &SortSpec) -> std::cmp::Ordering {
    // `ParentDir` is always first (regardless of ascending/descending).
    if a.is_parent != b.is_parent {
        return b.is_parent.cmp(&a.is_parent);
    }
    // Directories before files (regardless of ascending/descending).
    if a.is_dir != b.is_dir {
        return b.is_dir.cmp(&a.is_dir);
    }
    for &(role, descending) in spec.keys() {
        let ord = match role {
            SortRole::Name => a.name_cmp(b),
            SortRole::Size => a.effective_size().cmp(&b.effective_size()),
            SortRole::ModifiedTime => a.mtime.cmp(&b.mtime),
            SortRole::CreatedTime => a.ctime.cmp(&b.ctime),
            SortRole::Type => a.ext_lower.cmp(&b.ext_lower),
            SortRole::Metadata(field) => {
                // No-value goes to the end regardless of direction. The reversal of direction
                // applies only to the result when both have a value, and the order of "presence" is
                // not reversed. If both are empty, go to the next key. Presence is looked at in
                // **this field** (not whether the item has other metadata. An MP3 with only a title
                // is empty for the shooting date and time).
                let present_a = a.metadata.value().filter(|v| v.has(field));
                let present_b = b.metadata.value().filter(|v| v.has(field));
                match (present_a, present_b) {
                    (Some(x), Some(y)) => {
                        let ord = cmp_field(field, x, y).unwrap_or(std::cmp::Ordering::Equal);
                        if ord.is_ne() {
                            return if descending { ord.reverse() } else { ord };
                        }
                        continue;
                    }
                    (Some(_), None) => return std::cmp::Ordering::Less,
                    (None, Some(_)) => return std::cmp::Ordering::Greater,
                    (None, None) => continue,
                }
            }
        };
        if ord.is_ne() {
            return if descending { ord.reverse() } else { ord };
        }
    }
    // If all keys are equal, stabilize by name (the direction follows the primary key).
    let ord = a.name_cmp(b);
    if spec.primary().1 { ord.reverse() } else { ord }
}

/// Sorts `order` (a list of source indexes) by `spec` with the precomputed `keys`. Shared by
/// [`FileItemModel::refresh_order`] and the background sort job
/// ([`SortSnapshot::into_sorted_order`]).
fn sort_order(keys: &[SortKey], order: &mut [usize], spec: &SortSpec) {
    order.sort_by(|&a, &b| key_cmp(&keys[a], &keys[b], spec));
}

/// An immutable snapshot cut out of [`FileItemModel`] for the background sort (#540 Phase 2b route
/// B).
///
/// The view (UI thread) obtains it from the model in O(1) (`keys` is shared via `Arc`, only `order`
/// is duplicated) and passes it to `SortJob` (a worker thread). The worker computes and returns the
/// new display order `order` with [`into_sorted_order`](Self::into_sorted_order), and the UI thread
/// applies it with [`FileItemModel::apply_sorted_order`]. The inner [`SortKey`] is opaque (fields
/// are private), so the comparison logic stays closed within this module even across layers.
pub struct SortSnapshot {
    keys: Arc<Vec<SortKey>>,
    order: Vec<usize>,
}

impl SortSnapshot {
    /// Returns the new display order `order` obtained by sorting the snapshot by `spec`.
    /// Meant to be run on a worker thread (to take the heavy `sort` off the UI thread).
    pub(crate) fn sorted_order(&self, spec: SortSpec) -> Vec<usize> {
        let mut order = self.order.clone();
        sort_order(&self.keys, &mut order, &spec);
        order
    }
}

/// Sorts the list into display order (default role `Name`: `..` first, directories first, name
/// case-insensitive). To satisfy the premise of the binary search of differential insertion
/// [`FileItemModel::insert_item`] (that `order` is sorted in [`key_cmp`] order), it is called right
/// after enumeration (just before constructing [`FileItemModel`]). The local FS's `list_directory`
/// returns the enumeration order of `FindFirstFileW` (directories and files mixed) as it is, so it
/// is normalized here. Archives / cloud are already sorted on their own, but re-sorting here gives
/// the same result.
///
/// The sort of the default role (`Name`) matches the lexicographic order of `(!is_parent, !is_dir,
/// the collation key of the name)`, so instead of reallocating `to_lowercase()` on every
/// comparison, it sorts with `sort_by_cached_key`, which generates the key only once per item
/// (#540).
///
/// Whether natural order (#1357) is on is read from [`name_sort::natural_sort_enabled`]. If this
/// and [`FileItemModel`] received the flag separately, then when the two disagree the premise of
/// the binary search of differential insertion (that `order` is sorted by the current comparison
/// function) would silently break, so it is read from a single source.
///
/// **It returns the mode it used.** The setting can be switched between sorting on a worker and the
/// UI creating the model, so the caller carries the return value and can check it against the
/// setting at the time of receipt (`PreparedListing::sorted_natural`). It returns the value read
/// here as it is, so there is no room for a mismatch from re-reading the flag for the check.
pub fn sort_in_display_order(items: &mut [FileItem]) -> bool {
    let natural = name_sort::natural_sort_enabled();
    items.sort_by_cached_key(|item| {
        // Keys that are smaller toward the front: `..` -> directory -> name order. `!` aligns
        // "front = false = 0".
        (
            item.file_type != FileType::ParentDir,
            !item.is_dir(),
            name_sort::name_sort_key(item.name.to_lowercase(), natural),
        )
    });
    natural
}

/// Materializes a `FileItem` sequence as an `ItemModel`.
///
/// `items` is an **append-only arena**, and the position of each entry (the source index) works as
/// a stable ID that does not change during the lifetime of the model. The display order is
/// expressed by `order` (a list of live source indexes), and the default is identity (the input
/// order is preserved). The input is assumed to have been sorted by the enumeration choke point
/// with [`sort_in_display_order`] into the default role (`Name`: `..` first, directories first,
/// name order), and that order is kept as it is. It re-sorts only when `set_sort_role` is called.
///
/// In differential updates (#538), [`insert_item`](Self::insert_item) /
/// [`remove_item`](Self::remove_item) / [`update_item`](Self::update_item) /
/// [`rename_item`](Self::rename_item) maintain `order` according to the sort rule. Removal is only
/// removal from `order`, and the entry of `items` is left as a tombstone (not reused, in order to
/// keep the source index stable). This lets the View / `roles_updater` side follow resolved icons
/// and the like without index drift, using the source index as a stable key.
///
/// **Invariant**: `order` is always sorted in [`item_cmp`] order by the role of `self.sort`. The
/// input passed to [`new`](Self::new) is assumed to be sorted by the default role (`Name`) (the FS
/// / job layer sorts it so). The binary search of differential insertion depends on this invariant.
pub struct FileItemModel {
    /// An append-only arena. Removed entries remain as tombstones (they are only taken out of
    /// `order`).
    items: Vec<FileItem>,
    /// Precomputed sort keys parallel to `items` (indexed by source index). Updated in sync when
    /// items are added or replaced, to avoid reallocating `to_lowercase()` on every comparison
    /// (#540). It is an `Arc` so that a snapshot can be shared in O(1) with the background sort
    /// (#540 Phase 2b route B). Diff changes use `Arc::make_mut` (a full clone only while shared =
    /// while a background sort is running, a rare race).
    keys: Arc<Vec<SortKey>>,
    /// Display order -> source index of `items` (live ones only).
    order: Vec<usize>,
    /// The current sort specification (primary key + secondary keys, #1462). Each key carries its
    /// own direction (#540 Phase 2: toggled by clicking the column header again).
    sort: SortSpec,
    /// Whether to sort names in natural order (comparing digit sequences as numbers) (#1357).
    ///
    /// Read at construction from [`name_sort::natural_sort_enabled`], and afterwards kept to make
    /// **this model's** key generation consistent (keys added by differential insertion are also
    /// made on the same side). To reflect a setting change, call
    /// [`set_natural_sort`](Self::set_natural_sort).
    natural: bool,
    /// The set of source indexes of expanded items (used when displayed as a tree).
    expanded: HashSet<usize>,
    /// The instant filter (#642 / #859 / #1356). `None` means the filter is disabled. It holds
    /// the trimmed input, the conditions interpreted from it (the name part is, via `NameMatcher`,
    /// a case-insensitive partial match or a whole match of a wildcard mask; `type:` / `after:` /
    /// `before:` / `size:` / `attr:` are metadata conditions), and whether to exempt folders from
    /// matching (`keep_dirs`). `keep_dirs` is for the held filter (#1347) -- a held filter stays in
    /// effect across folder moves, so if folders are not visible one cannot descend into the
    /// contents (#2229). The temporary instant filter while typing stays `false` and narrows
    /// folders too as before.
    filter: Option<(String, ItemCondition, bool)>,
    /// The list of display-order source indexes of the visible items. `None` means no projection =
    /// `order` is used as it is.
    ///
    /// The **composed result** of the instant filter (#642) and grouping (#880), built in the
    /// order: `order` -> narrow by the filter -> stably distribute per group bucket and remove the
    /// collapsed part. With the filter alone, the sort order of `order` is kept as it is, and `..`
    /// (ParentDir) is always included at the head.
    view: Option<Vec<usize>>,
    /// The criterion role of grouping (#880). `None` means no grouping.
    group: Option<SortRole>,
    /// The set of keys of collapsed groups (#880). Held by locale-independent keys, so switching
    /// the language keeps them collapsed. Lost when the list is rebuilt (= it becomes a different
    /// model).
    collapsed_groups: HashSet<GroupKey>,
    /// The current group boundaries (#880). Empty when `group` is `None`.
    groups: Vec<GroupSpan>,
    /// The number of non-group rows (`..`) at the head of `view` (#880). 0 or 1.
    leading_ungrouped: usize,
    /// Whether to show the "Location" column as search results (`search://`) (#653). When true, the
    /// `data()` of each item returns [`FileItem::relative_dir`] as the location text. False for
    /// ordinary directory lists (no location column).
    ///
    /// The location itself is held by the item (#1303). What this holds is only **whether to show
    /// the column**, and it cannot be substituted by the presence of values -- for a search where
    /// only items directly under the origin hit, all items are `None`, and even then the column is
    /// shown (blank).
    show_location: bool,
    /// The sequence of decorators that resolve the drawing attributes of a row (color, overlays)
    /// after the fact (the extension foundation of #887). Empty (the default) means no decoration =
    /// it matches the current drawing exactly. The dimmed cut display (#872), color coding by
    /// extension (#865), state overlays (#479) and folder comparison marks (#861) get onto the
    /// List/Grid drawing just by lining up implementations here.
    ///
    /// It is a sequence rather than a single slot because the axes of decoration (color, dimming,
    /// overlays) are independent of each other and we want two or more to take effect at the same
    /// time. If only one could be plugged in, a decoration that came later would push out the
    /// earlier one.
    decorators: Vec<Arc<dyn RowDecorator>>,
    /// The index of the path-keyed diff (#2250). [`path_candidate_key`] -> the list of source
    /// indexes of the rows that have that key (only those alive in `order`). **Built when first
    /// looked up**, and afterwards operations that change membership (append, insert, remove,
    /// replace) maintain it. A model that stays `None` (an ordinary folder list) pays nothing.
    ///
    /// **Whether two are the same is decided by Windows path identity
    /// ([`path_identity::same_path`], ordinal, case- insensitive), and the index only narrows
    /// candidates.** A row and a watch event do not necessarily have the same spelling -- a row
    /// from the Everything route is built from the spelling on disk (`C:\Foo\a.txt`), and a watch
    /// event from the spelling of the origin the user typed (`in:C:\foo` -> `C:\foo\a.txt`)
    /// (PR#2274 review P2). An exact-match index cannot look up these two, so a removal leaves the
    /// old row and an update adds another row. Conversely, scanning all rows with `same_path` would
    /// stall the UI thread on a large list (self-review medium).
    ///
    /// [`path_identity::same_path`]: crate::infrastructure::path_identity::same_path
    path_index: Option<std::collections::HashMap<Vec<u16>, Vec<usize>>>,
}

impl FileItemModel {
    /// Creates a model that keeps the input order. When using the diff API
    /// ([`insert_item`](Self::insert_item), etc.), the input must be already sorted by
    /// [`sort_in_display_order`] in the default role (`Name`) (the enumeration choke point
    /// guarantees this). When using only `set_sort_role`, any order is fine.
    pub fn new(items: Vec<FileItem>) -> Self {
        Self::with_location(items, false)
    }

    /// Creates a model that shows the "Location" column (#653). When `show_location` is true, the
    /// `data()` of each item returns [`FileItem::relative_dir`] as the location text, and
    /// [`has_location`](ItemModel::has_location) returns `true`. Used for the search-result
    /// (`search://`) display. False is the ordinary list, the same as [`new`](Self::new).
    pub fn with_location(items: Vec<FileItem>, show_location: bool) -> Self {
        let len = items.len();
        // Natural order (#1357) is read from the same source as `sort_in_display_order`. If the two
        // disagree, it becomes the form "the input is sorted in natural order but the model
        // binary-searches in dictionary order", and differential insertion silently drifts (the
        // `debug_assert` of `insertion_point` catches it).
        let natural = name_sort::natural_sort_enabled();
        let keys = Arc::new(
            items
                .iter()
                .map(|item| SortKey::from_item(item, natural))
                .collect(),
        );
        Self {
            items,
            keys,
            order: (0..len).collect(),
            sort: SortSpec::default(),
            natural,
            expanded: HashSet::new(),
            filter: None,
            view: None,
            group: None,
            collapsed_groups: HashSet::new(),
            groups: Vec::new(),
            leading_ungrouped: 0,
            show_location,
            decorators: Vec::new(),
            path_index: None,
        }
    }

    /// Plugs in row drawing-attribute decorators (#887). From then on, the [`ItemRoles`] that
    /// `data()` returns pass through [`RowDecorator::decorate`] **in the order given** after the
    /// basic roles are built. The dimmed cut display (#872), color coding by extension (#865),
    /// state overlays (#479) and folder comparison marks (#861) are reflected just by passing
    /// decorators to this method. Passing an empty `Vec` returns to no decoration (the current
    /// drawing).
    ///
    /// If two decorators write the same field of [`ItemRoles`], **the later wins**. This assumes
    /// lining up decorators that touch mutually different axes (color / dimming / overlays); note
    /// that order is meaningful when adding a combination that conflicts.
    pub fn set_decorators(&mut self, decorators: Vec<Arc<dyn RowDecorator>>) {
        self.decorators = decorators;
    }

    /// Whether `order` is sorted in ascending [`key_cmp`] order by the current `self.sort` (for
    /// verifying the invariant).
    fn order_is_sorted(&self) -> bool {
        self.order
            .windows(2)
            .all(|w| key_cmp(&self.keys[w[0]], &self.keys[w[1]], &self.sort).is_le())
    }

    /// The slice of the source data.
    fn items(&self) -> &[FileItem] {
        &self.items
    }

    /// Returns the source index (stable ID) corresponding to display-order `index`. `None` if out
    /// of range. When the filter is enabled it is looked up through the visible view (`view`), and
    /// when disabled directly from `order` (#642).
    fn source_index(&self, index: usize) -> Option<usize> {
        match &self.view {
            Some(view) => view.get(index).copied(),
            None => self.order.get(index).copied(),
        }
    }

    /// Sets the collation term of the instant filter (#642 / #1356). When `query` is whitespace
    /// only / `None` it is cleared. The sort order (`order`) is kept and only the matching ones are
    /// gathered into `view`. `..` (ParentDir) is always shown regardless of the term (to leave the
    /// route to move to the parent folder).
    ///
    /// The same token grammar as search (`*.jpg size:>1MB type:file after:… before:… attr:hidden`)
    /// is interpreted with [`ItemCondition::parse_for_listing`]. If the name part contains `*` /
    /// `?` it is a **whole match** of a wildcard mask (#859, `*.txt` / `*.jpg;*.png`), and if not,
    /// a partial match as before -- the collation rule is held by `NameMatcher`, shared with the
    /// batch mark by pattern (#860). `content:` / `empty:` / `tag:` need I/O or a scan to evaluate,
    /// and `in:` / `exclude:` (#1400) are tokens that decide the scope of a search's scan and have
    /// no meaning at the single level of a list, so they are silently dropped (exclusion has no
    /// effect). If, as a result of dropping, no condition remains, it is treated as unfiltered (to
    /// avoid all items disappearing with an input of only `content:x`). Metadata conditions
    /// (`width:` / `title:` ..., #2572) are not dropped and are evaluated with the values loaded by
    /// the full scan (`MetadataScanJob`). **Not scanned and no value are both a non-match
    /// (hidden)** -- what cannot be confirmed to satisfy is excluded, and when the scan finishes
    /// [`set_item_metadata`](Self::set_item_metadata) rebuilds the visible set.
    pub fn set_filter(&mut self, query: Option<&str>) {
        self.set_filter_impl(query, false);
    }

    /// The same grammar as [`set_filter`](Self::set_filter), but exempts folders from matching and
    /// always shows them (for the held filter of #1347, #2229). If `query` is whitespace only, or
    /// no condition remains after interpretation, it is treated as unfiltered, the same as
    /// [`set_filter`](Self::set_filter)`(None)`.
    pub fn set_filter_keeping_dirs(&mut self, query: &str) {
        self.set_filter_impl(Some(query), true);
    }

    /// The common body of `set_filter` / `set_filter_keeping_dirs` (#2229).
    fn set_filter_impl(&mut self, query: Option<&str>, keep_dirs: bool) {
        self.filter = query.and_then(|q| {
            let trimmed = q.trim();
            if trimmed.is_empty() {
                return None;
            }
            let condition = ItemCondition::parse_for_listing(trimmed).condition;
            (!condition.is_empty()).then_some((trimmed.to_string(), condition, keep_dirs))
        });
        self.rebuild_view();
    }

    /// The current collation term (the trimmed input itself). `None` if the filter is disabled
    /// (#642).
    pub fn filter_query(&self) -> Option<&str> {
        self.filter.as_ref().map(|(text, _, _)| text.as_str())
    }

    /// Whether the filter is enabled (#642).
    ///
    /// Grouping (#880) also uses the same `view`, so `view.is_some()` cannot be used as a
    /// substitute. This is true only while the instant filter is applied, and the view looks at
    /// it to show the "0 matches" placeholder.
    pub fn is_filtered(&self) -> bool {
        self.filter.is_some()
    }

    /// Whether the instant filter is enabled and its conditions read metadata (#2572).
    pub fn filter_reads_metadata(&self) -> bool {
        self.filter
            .as_ref()
            .is_some_and(|(_, cond, _)| cond.reads_metadata())
    }

    /// Whether a filter that reads metadata is waiting for unscanned items (#2572). While true,
    /// unscanned rows are hidden, so the view can show that a scan is in progress rather than
    /// asserting "0 matches".
    pub fn filter_awaits_metadata(&self) -> bool {
        self.filter_reads_metadata() && self.keys.iter().any(|k| k.metadata.is_unscanned())
    }

    /// Sets the grouping criterion (#880). `None` releases it. When the criterion changes the
    /// collapsed state cannot be carried over (the meaning of the keys changes), so it is
    /// discarded.
    pub fn set_group_role(&mut self, role: Option<SortRole>) {
        if self.group == role {
            return;
        }
        self.group = role;
        self.collapsed_groups.clear();
        self.rebuild_view();
    }

    /// The current grouping criterion (#880).
    pub fn group_role(&self) -> Option<SortRole> {
        self.group
    }

    /// The current group boundaries (#880). Empty if not grouped.
    pub fn group_spans(&self) -> &[GroupSpan] {
        &self.groups
    }

    /// The number of non-group rows (`..`) at the head of `view` (#880).
    pub fn leading_ungrouped(&self) -> usize {
        self.leading_ungrouped
    }

    /// Toggles the collapse of the `group_index`-th group (#880). Returns `true` if the visible
    /// index list changed.
    pub fn toggle_group_collapsed(&mut self, group_index: usize) -> bool {
        let Some(span) = self.groups.get(group_index) else {
            return false;
        };
        let key = span.key.clone();
        if !self.collapsed_groups.remove(&key) {
            self.collapsed_groups.insert(key);
        }
        self.rebuild_view();
        true
    }

    /// The display order with only the instant filter (#642) applied. `None` if the filter is
    /// disabled (= `order` is referenced directly). It keeps the order of `order` as it is and
    /// leaves only the matching ones, so the sort order is maintained.
    fn filtered_order(&self) -> Option<Vec<usize>> {
        let keys = &self.keys;
        self.filter.as_ref().map(|(_, cond, keep_dirs)| {
            let m = cond.matcher();
            self.order
                .iter()
                .copied()
                .filter(|&aid| {
                    keys[aid].is_parent
                        || (*keep_dirs && keys[aid].is_dir)
                        || m.matches_with_metadata(
                            &self.items[aid],
                            &keys[aid].name_lower,
                            keys[aid].metadata.value(),
                        )
                })
                .collect()
        })
    }

    /// Recomputes the visible view `view` from `order` based on the current `filter` and `group`
    /// (#642 / #880).
    ///
    /// 1. Narrow by the instant filter (the order of `order` is kept as it is = the sort order is
    ///    maintained).
    /// 2. If grouping is enabled, **stably** redistribute into contiguous runs per bucket and drop
    ///    the items of collapsed groups.
    ///
    /// If neither is enabled, `view` returns to `None` (= `order` is referenced directly). The
    /// reference time of the date buckets is captured only once here and passed to all items (if
    /// the current time were taken per item, the moment it crossed midnight the items would split
    /// into "Today" and "Yesterday" within the same rebuild).
    fn rebuild_view(&mut self) {
        let filtered = self.filtered_order();

        let Some(role) = self.group else {
            self.groups.clear();
            self.leading_ungrouped = 0;
            self.view = filtered;
            return;
        };

        let base: &[usize] = filtered.as_deref().unwrap_or(&self.order);
        let keys = &self.keys;
        let grouped = grouping::group_items(
            &self.items,
            |i| keys[i].metadata.value(),
            base,
            role,
            self.sort.primary().1,
            &self.collapsed_groups,
            chrono::Local::now(),
        );
        self.groups = grouped.groups;
        self.leading_ungrouped = grouped.leading;
        self.view = Some(grouped.view);
    }

    /// Sorts `order` according to the current `sort`. Comparison is done between precomputed keys,
    /// so no string allocation occurs per comparison (#540).
    fn rebuild_order(&mut self) {
        // `order` (a mutable borrow) and `keys` (an immutable borrow) are different fields, so they
        // can be borrowed at the same time.
        sort_order(&self.keys, &mut self.order, &self.sort);
        // The sort order changed, so rebuild the visible view into the same order too (#642).
        self.rebuild_view();
    }

    /// Switches natural order (#1357) on/off. Returns `true` if it changed.
    ///
    /// Rebuilds only the name-derived keys, and carries over the values loaded afterwards by
    /// scanning/computation (metadata and computed folder sizes). Then it re-sorts `order` with the
    /// current sort. Key generation covers all items (`to_lowercase` + collation key), so call it
    /// **only when it actually switched**, as with a change in the settings dialog. It does nothing
    /// if the value is the same.
    ///
    /// When the return value is `true`, the caller (the view) must treat the display order as
    /// changed and perform a re-seed of `roles_updater` and a redraw.
    pub fn set_natural_sort(&mut self, natural: bool) -> bool {
        if self.natural == natural {
            return false;
        }
        self.natural = natural;
        let items = &self.items;
        let keys = Arc::make_mut(&mut self.keys);
        for (arena_id, key) in keys.iter_mut().enumerate() {
            let mut fresh = SortKey::from_item(&items[arena_id], natural);
            // Values loaded afterwards by scanning/computation do not depend on the name, so carry
            // them over.
            fresh.metadata = std::mem::replace(&mut key.metadata, MetadataKey::Unscanned);
            fresh.measured_size = key.measured_size;
            *key = fresh;
        }
        self.rebuild_order();
        true
    }

    /// Loads the total size of the contents computed on demand (#39) into the comparison keys
    /// (#1426). `sizes` is `(stable ID = source index, byte count)`, and IDs out of range are
    /// ignored. Returns **`true` if the display order actually changed** (the caller follows the
    /// selection, redraws and re-seeds `roles_updater`). It is normal for the order not to move
    /// even while sorting by size (measuring the folder that is last in ascending order, only one
    /// target, etc.), so it answers **the difference in the result, not the fact that it
    /// re-sorted** -- if it returned `true` without any movement, the view would collapse an inline
    /// rename in progress (#899).
    ///
    /// When the current sort specification contains `Size` in **the primary key or a secondary key
    /// (#1462)**, **this method itself re-sorts**. If it only rewrote the keys and left the re-sort
    /// to the caller, on a route where that is forgotten the invariant "`order` is sorted by the
    /// current specification" would silently break, and the binary search of the next watch diff
    /// ([`insertion_point`](Self::insertion_point)) would insert at a wrong position. Looking only
    /// at the primary key and overlooking the size in a secondary key causes the same. If no key
    /// has `Size`, the order does not change (other roles do not look at size), so just writing the
    /// keys keeps the invariant.
    ///
    /// While a background sort (#540 route B) is in flight, `keys` is shared via `Arc`, so
    /// `make_mut` takes a copy = the job keeps sorting with the **keys from before the
    /// computation**. The caller must advance the tab's `sort_generation` and make the result be
    /// discarded as a generation mismatch (the same treatment as the natural-order switch
    /// `apply_natural_sort`).
    pub fn set_measured_sizes(&mut self, sizes: impl IntoIterator<Item = (usize, u64)>) -> bool {
        let keys = Arc::make_mut(&mut self.keys);
        let mut wrote = false;
        for (arena_id, bytes) in sizes {
            let Some(key) = keys.get_mut(arena_id) else {
                continue;
            };
            key.measured_size = Some(bytes);
            wrote = true;
        }
        if !wrote || !self.sort.contains(SortRole::Size) {
            return false;
        }
        let before = self.order.clone();
        self.rebuild_order();
        self.order != before
    }

    /// Loads the scanned metadata (#1385) into the comparison keys. `entries` is `(stable ID =
    /// source index, value)`, and a value of `None` means "scanned but no value". IDs out of range
    /// are ignored. The return value is **the difference in the result** (the same manner as
    /// [`set_measured_sizes`](Self::set_measured_sizes): it answers the result, not the fact that
    /// it re-sorted).
    ///
    /// When the current sort specification contains `Metadata` in **the primary key or a secondary
    /// key**, **this method itself re-sorts** (the reason is the same as `set_measured_sizes`: to
    /// keep the sorted invariant of `order`). Even if it does not, if the grouping criterion is
    /// metadata (#2570) or the instant filter reads metadata (#2572; the loaded value changes the
    /// visible set), it rebuilds the visible view. If it is none of these, the order does not
    /// change, so it just writes the keys.
    ///
    /// Returns separately "rows moved" ([`ViewChange::Rows`]) and "only the headings changed"
    /// ([`ViewChange::Layout`]). With the latter the correspondence between visible indexes and
    /// rows is kept, so the view only syncs the layout without collapsing an inline rename in
    /// progress (#899) (PR#2576 review). If the heading difference were not returned, the layout
    /// sync would not run and the headings would remain stale.
    ///
    /// While a background sort is in flight, `keys` is shared via `Arc`, so `make_mut` takes a copy
    /// = the job keeps sorting with the **keys from before the computation**. The caller must
    /// advance the tab's `sort_generation` and make the result be discarded as a generation
    /// mismatch.
    pub fn set_item_metadata(
        &mut self,
        entries: impl IntoIterator<Item = (usize, Option<Arc<ItemMetadata>>)>,
    ) -> ViewChange {
        // Note the waiting state (#2572) before writing the values. If the scan finishes with all
        // items mismatched, the visible set stays empty and neither rows nor headings move, but the
        // placeholder changes from "loading" to "no matches", so that difference is also returned
        // as a layout change (PR#2608 review).
        let awaited_before = self.filter_awaits_metadata();
        let keys = Arc::make_mut(&mut self.keys);
        let mut wrote = false;
        for (arena_id, value) in entries {
            let Some(key) = keys.get_mut(arena_id) else {
                continue;
            };
            key.metadata = MetadataKey::Scanned(value.map(MetadataSortValues::from));
            wrote = true;
        }
        if !wrote {
            return ViewChange::Unchanged;
        }
        let sorts_by_metadata = self.sort.has_metadata_role();
        let groups_by_metadata = matches!(self.group, Some(SortRole::Metadata(_)));
        if !sorts_by_metadata && !groups_by_metadata && !self.filter_reads_metadata() {
            return ViewChange::Unchanged;
        }
        let before_order = self.order.clone();
        let before_view = self.view.clone();
        let before_groups = self.groups.clone();
        if sorts_by_metadata {
            self.rebuild_order();
        } else {
            self.rebuild_view();
        }
        // If the visible order (`view` if present, otherwise `order`) changes, rows moved.
        let rows_moved =
            self.view != before_view || (self.view.is_none() && self.order != before_order);
        if rows_moved {
            ViewChange::Rows
        } else if self.groups != before_groups || awaited_before != self.filter_awaits_metadata() {
            // Even if the order is the same, a rebuild of the layout is needed if the heading
            // labels, counts or boundaries change. A redraw is also needed when the filter's wait
            // is resolved (the placeholder wording changes).
            ViewChange::Layout
        } else {
            ViewChange::Unchanged
        }
    }

    /// The list of stable IDs (source indexes) of the items not yet scanned (`Unscanned`) (#1385).
    /// Directories and `..` are treated as scanned at creation time, so they are not included.
    pub fn unscanned_metadata_ids(&self) -> Vec<usize> {
        self.keys
            .iter()
            .enumerate()
            .filter(|(_, k)| k.metadata.is_unscanned())
            .map(|(i, _)| i)
            .collect()
    }

    /// Removes the computed value of a row found to be stale by the background stat (#2327). It has
    /// the same invariant as [`set_measured_sizes`](Self::set_measured_sizes) (it recovers the
    /// order by itself only when the primary key or a secondary key contains `SortRole::Size`) --
    /// the caller is responsible for the cross-role cleanup (advancing `sort_generation`, etc.).
    ///
    /// IDs that do not exist and IDs that are already `None` are ignored. `false` if it changed
    /// nothing.
    pub fn clear_measured_sizes(&mut self, ids: impl IntoIterator<Item = usize>) -> bool {
        let keys = Arc::make_mut(&mut self.keys);
        let mut wrote = false;
        for arena_id in ids {
            let Some(key) = keys.get_mut(arena_id) else {
                continue;
            };
            if key.measured_size.take().is_some() {
                wrote = true;
            }
        }
        if !wrote || !self.sort.contains(SortRole::Size) {
            return false;
        }
        let before = self.order.clone();
        self.rebuild_order();
        self.order != before
    }

    /// Cuts out the current keys and display order in O(1) for the background sort (#540 Phase 2b
    /// route B). `keys` is shared via `Arc`, so cloning only increases the reference count, and
    /// only `order` is duplicated.
    pub fn sort_snapshot(&self) -> SortSnapshot {
        SortSnapshot {
            keys: self.keys.clone(),
            order: self.order.clone(),
        }
    }

    /// Applies the new display order `order` computed by the background sort (#540 Phase 2b route
    /// B). It assumes `order` is a replacement of `self.order` at the time of the snapshot
    /// (guaranteed by the caller with a generation guard).
    pub fn apply_sorted_order(&mut self, spec: SortSpec, order: Vec<usize>) {
        debug_assert_eq!(
            order.len(),
            self.order.len(),
            "sorted order length mismatch"
        );
        self.sort = spec;
        self.order = order;
        // The display order was replaced, so rebuild the visible view too (#642).
        self.rebuild_view();
    }

    /// Returns the position in `order` at which the item with source index `arena_id` should be
    /// inserted in `self.sort` order. A binary search (`partition_point`) that depends on the
    /// invariant that `order` is sorted.
    fn insertion_point(&self, arena_id: usize) -> usize {
        // The binary search depends here for the first time on the premise that "order is sorted in
        // self.sort order". The enumeration choke point guarantees that it passes input already
        // sorted by sort_in_display_order.
        debug_assert!(
            self.order_is_sorted(),
            "insert/diff requires order sorted by current sort role; \
             call sort_in_display_order on the listing before using diff APIs"
        );
        let keys = &self.keys;
        let sort = &self.sort;
        self.order
            .partition_point(|&aid| key_cmp(&keys[aid], &keys[arena_id], sort).is_lt())
    }

    /// Linearly searches `order` for the item named `name` and returns its display index.
    /// Names are unique within a local folder, so it can be identified uniquely by name.
    fn position_by_name(&self, name: &str) -> Option<usize> {
        self.order
            .iter()
            .position(|&aid| self.items[aid].name == name)
    }

    /// Returns the stable ID (source index) of the item named `name` (used to clean the override of
    /// the resolved icon before a delete/rename in diff application of #548).
    pub fn source_id_of(&self, name: &str) -> Option<usize> {
        self.position_by_name(name)
            .and_then(|pos| self.order.get(pos).copied())
    }

    /// Returns the display index (the position in `order`) of the item at `path` (#2250).
    ///
    /// A search-result list (`search://`) can have several rows of the same name (files of the same
    /// name in different folders), so the name key of [`position_by_name`](Self::position_by_name)
    /// cannot decide the row pointed to uniquely. The row is narrowed by candidates with the index
    /// (the [`Self::path_index`] field) and confirmed with `same_path`, and only the position is
    /// obtained by an integer comparison in `order`.
    fn position_by_path(&mut self, path: &std::path::Path) -> Option<usize> {
        let target = crate::infrastructure::path_identity::wide(path);
        let key = path_candidate_key(path);
        self.ensure_path_index();
        let items = &self.items;
        let arena_id = self
            .path_index
            .as_ref()?
            .get(&key)?
            .iter()
            .copied()
            .find(|&aid| {
                crate::infrastructure::path_identity::same_wide(
                    &target,
                    &crate::infrastructure::path_identity::wide(&items[aid].path),
                )
            })?;
        self.order.iter().position(|&aid| aid == arena_id)
    }

    /// Builds the path index (the [`Self::path_index`] field) from `order` if it does not exist.
    fn ensure_path_index(&mut self) {
        if self.path_index.is_some() {
            return;
        }
        let mut index: std::collections::HashMap<Vec<u16>, Vec<usize>> =
            std::collections::HashMap::new();
        for &aid in &self.order {
            index
                .entry(path_candidate_key(&self.items[aid].path))
                .or_default()
                .push(aid);
        }
        self.path_index = Some(index);
    }

    /// If an index is held, reflects that the row of `arena_id` entered the live set.
    fn index_insert(&mut self, arena_id: usize) {
        index_insert_into(&mut self.path_index, &self.items, arena_id);
    }

    /// If an index is held, reflects that the row of `arena_id` left the live set.
    fn index_remove(&mut self, arena_id: usize) {
        if let Some(index) = &mut self.path_index {
            let key = path_candidate_key(&self.items[arena_id].path);
            if let Some(bucket) = index.get_mut(&key) {
                bucket.retain(|&aid| aid != arena_id);
                if bucket.is_empty() {
                    index.remove(&key);
                }
            }
        }
    }

    /// Returns the stable ID (source index) of the item at `path` (#2250).
    pub fn source_id_of_path(&mut self, path: &std::path::Path) -> Option<usize> {
        self.position_by_path(path)
            .and_then(|pos| self.order.get(pos).copied())
    }

    /// Gathers the paths of the rows in `order` that are any of `prefixes` themselves, or
    /// descendants having a complete level below them (#2250). It is a comparison with a separator
    /// boundary, so `a\b` does not match `a\bc`.
    ///
    /// The entry point for removing `Remove { subtree: true }` of a search-result list (the folder
    /// itself was removed / became a different name) from the list keyed by path. **It looks up
    /// multiple prefixes in one scan** -- it walks the ancestors of each row and looks up a set, so
    /// the cost is "rows x depth" and does not depend on the number of prefixes. Scanning all rows
    /// for each prefix would make the UI thread loop "count x rows" times on a bulk deletion of a
    /// folder (a `Removed` comes for each item under it) (self-review medium). Matching, as with
    /// the index, narrows candidates by [`path_candidate_key`] and then confirms with path identity
    /// (ordinal, case-insensitive) -- the reason is the same as the note on the
    /// [`Self::path_index`] field.
    pub fn paths_under_any(
        &self,
        prefixes: &std::collections::HashSet<std::path::PathBuf>,
    ) -> Vec<std::path::PathBuf> {
        use crate::infrastructure::path_identity::{same_wide, wide};
        if prefixes.is_empty() {
            return Vec::new();
        }
        let mut by_key: std::collections::HashMap<Vec<u16>, Vec<Vec<u16>>> =
            std::collections::HashMap::new();
        for prefix in prefixes {
            by_key
                .entry(path_candidate_key(prefix))
                .or_default()
                .push(wide(prefix));
        }
        self.order
            .iter()
            .map(|&aid| &self.items[aid].path)
            .filter(|path| {
                path.ancestors().any(|a| {
                    by_key.get(&path_candidate_key(a)).is_some_and(|cands| {
                        let a = wide(a);
                        cands.iter().any(|c| same_wide(c, &a))
                    })
                })
            })
            .cloned()
            .collect()
    }

    /// Returns the stable ID (source index) corresponding to position `order_pos` in `order` (the
    /// return value of [`insert_item`](Self::insert_item), etc.). It ignores `view` (the filter)
    /// and looks up directly from `order` (#642). When the filter is enabled the display index and
    /// the `order` index differ, so for diff application to get a stable ID from the return value
    /// of `insert_item`, use this rather than the display-order-dependent
    /// [`stable_id`](ItemModel::stable_id).
    pub fn source_id_at_order(&self, order_pos: usize) -> Option<usize> {
        self.order.get(order_pos).copied()
    }

    /// **Appends several items to the end in arrival order** (for streaming display of #533). It
    /// does not sort.
    ///
    /// A fast route to lay out batches that arrive during the incremental enumeration of a huge
    /// directory immediately at the end without the cost of a re-sort. After appending, `order` no
    /// longer satisfies the invariant of being sorted, so after using this method the diff API
    /// ([`insert_item`](Self::insert_item), etc.) must not be called. Use it on the premise that
    /// the whole model is rebuilt when enumeration completes (the final sort).
    pub fn append_items(&mut self, items: impl IntoIterator<Item = FileItem>) {
        // **Do not** redistribute groups during enumeration (#880). This method is a fast route
        // that does not even maintain the sort (on the premise that the whole model is rebuilt when
        // enumeration completes), and adding a redistribution per batch there would run an O(n log
        // n) distribution of all items for every batch (256 items), stalling the UI thread on a
        // large folder. The arrivals line up in arrival order with neither sort nor groups, like
        // the other items, and the headings are attached on `set_model` at the end of enumeration
        // (`build_list_model` applies sort and groups again).
        //
        // The dropped projection comes back on the next operation that goes through `rebuild_view`
        // (a criterion change, the filter). The watcher diffs after enumeration run against the
        // other model rebuilt at completion (one that did not go through this method = is sorted),
        // so groups are maintained there.
        if !self.groups.is_empty() {
            self.groups.clear();
            self.leading_ungrouped = 0;
            self.view = self.filtered_order();
        }
        // The matcher reused while the filter is enabled (#642 / #1356). Built only once outside
        // the loop.
        let filter_matcher = self
            .filter
            .as_ref()
            .map(|(_, cond, keep_dirs)| (cond.matcher(), *keep_dirs));
        for item in items {
            let arena_id = self.items.len();
            let key = SortKey::from_item(&item, self.natural);
            // While the filter is enabled, only the matching ones of the arrivals are appended to
            // the end of the visible view (#642). To keep the same arrival order as `order`,
            // appending to the end of `view` is fine too. The held filter (keep_dirs) always
            // exempts folders (#2229).
            if let Some(view) = &mut self.view
                && let Some((m, keep_dirs)) = &filter_matcher
                && (key.is_parent
                    || (*keep_dirs && key.is_dir)
                    || m.matches_with_metadata(&item, &key.name_lower, key.metadata.value()))
            {
                view.push(arena_id);
            }
            Arc::make_mut(&mut self.keys).push(key);
            self.items.push(item);
            self.order.push(arena_id);
            // `filter_matcher` borrows `self.filter`, so `index_insert` (`&mut self`) cannot
            // be called. Do the same thing at field level.
            index_insert_into(&mut self.path_index, &self.items, arena_id);
        }
    }

    /// Inserts one item keeping the sort order. Returns the display index after insertion (#538).
    pub fn insert_item(&mut self, item: FileItem) -> usize {
        let arena_id = self.items.len();
        Arc::make_mut(&mut self.keys).push(SortKey::from_item(&item, self.natural));
        self.items.push(item);
        let pos = self.insertion_point(arena_id);
        self.order.insert(pos, arena_id);
        self.index_insert(arena_id);
        // While the filter is enabled, reflect it in the visible view too (it is not included if it
        // does not match, #642).
        self.rebuild_view();
        pos
    }

    /// Removes one item named `name`. Returns the display index before removal (`None` if absent).
    /// The entry of `items` is left as a tombstone to keep the source index stable (#538).
    pub fn remove_item(&mut self, name: &str) -> Option<usize> {
        let pos = self.position_by_name(name)?;
        self.remove_at(pos);
        Some(pos)
    }

    /// Removes one item at `path`. Returns the display index before removal (`None` if absent). The
    /// path version, because the name key cannot single out multiple rows of the same name (search
    /// results) (#2250).
    pub fn remove_item_by_path(&mut self, path: &std::path::Path) -> Option<usize> {
        let pos = self.position_by_path(path)?;
        self.remove_at(pos);
        Some(pos)
    }

    /// Removes the one item at `order` position `pos` (the shared body of
    /// [`remove_item`](Self::remove_item) / [`remove_item_by_path`](Self::remove_item_by_path)).
    fn remove_at(&mut self, pos: usize) {
        let arena_id = self.order.remove(pos);
        self.index_remove(arena_id);
        // While the filter is enabled, also remove it from the visible view (#642).
        self.rebuild_view();
    }

    /// Replaces the item named `lookup_name` with `new_item` and repositions it in `self.sort`
    /// order. Returns `(the display index before replacement, the display index after
    /// replacement)`.
    fn replace_and_reposition(
        &mut self,
        lookup_name: &str,
        new_item: FileItem,
    ) -> Option<(usize, usize)> {
        let old_pos = self.position_by_name(lookup_name)?;
        Some(self.replace_at(old_pos, new_item))
    }

    /// Replaces the item at `path` with `new_item` and repositions it in `self.sort` order (#2250).
    /// Returns `(the display index before replacement, the display index after replacement)`.
    fn replace_and_reposition_by_path(
        &mut self,
        lookup_path: &std::path::Path,
        new_item: FileItem,
    ) -> Option<(usize, usize)> {
        let old_pos = self.position_by_path(lookup_path)?;
        Some(self.replace_at(old_pos, new_item))
    }

    /// Replaces the one item at `order` position `old_pos` with `new_item` and repositions it (the
    /// shared body of [`replace_and_reposition`] / [`replace_and_reposition_by_path`]).
    fn replace_at(&mut self, old_pos: usize, new_item: FileItem) -> (usize, usize) {
        let arena_id = self.order[old_pos];
        self.index_remove(arena_id);
        Arc::make_mut(&mut self.keys)[arena_id] = SortKey::from_item(&new_item, self.natural);
        self.items[arena_id] = new_item;
        self.index_insert(arena_id);
        self.order.remove(old_pos);
        let new_pos = self.insertion_point(arena_id);
        self.order.insert(new_pos, arena_id);
        // A change of name/sort key can change the match decision, so rebuild the visible view
        // (#642).
        self.rebuild_view();
        (old_pos, new_pos)
    }

    /// Updates the contents of the item named `name` (unchanged) to `new_item` and repositions it
    /// if necessary (#538). Used for the re-ordering when the sort role applies on a change of size
    /// / modified time (`FILE_ACTION_MODIFIED`).
    pub fn update_item(&mut self, name: &str, new_item: FileItem) -> Option<(usize, usize)> {
        self.replace_and_reposition(name, new_item)
    }

    /// Updates the contents of the item at `path` (unchanged) to `new_item` and repositions it if
    /// necessary (#2250). A search-result list can have multiple rows of the same name, so the name
    /// key cannot decide the row pointed to uniquely.
    pub fn update_item_by_path(
        &mut self,
        path: &std::path::Path,
        new_item: FileItem,
    ) -> Option<(usize, usize)> {
        self.replace_and_reposition_by_path(path, new_item)
    }

    /// Renames the item `old_name` to `new_item` (the new name / path) and repositions it in name
    /// order (#538). Used to reflect the pair `FILE_ACTION_RENAMED_OLD_NAME` + `RENAMED_NEW_NAME`
    /// as one rename.
    pub fn rename_item(&mut self, old_name: &str, new_item: FileItem) -> Option<(usize, usize)> {
        self.replace_and_reposition(old_name, new_item)
    }

    /// Formats the display roles of one item. If a decorator (#887) is set, after the basic roles
    /// are built it passes through once to resolve the color and overlays. If not set, it returns
    /// undecorated.
    fn roles_for(&self, item: &FileItem, src_idx: usize) -> ItemRoles {
        let mut roles = file_item_roles(
            item,
            0,
            item.file_type.is_dir(),
            self.expanded.contains(&src_idx),
            self.show_location,
        );
        let metadata = self.keys.get(src_idx).and_then(|k| k.metadata.value());
        for decorator in &self.decorators {
            decorator.decorate_with_metadata(item, metadata, &mut roles);
        }
        roles
    }
}

/// Formats a number with comma separators every 3 digits.
///
/// The cell string of the size column is built in this one place. The value obtained by the folder
/// size computation (#39) is shown in the same column too, so it is public so that it can be called
/// from there (the presentation side) as well. If formatted separately, values with comma
/// separators and values without would line up in the same column.
pub fn format_with_commas(n: u64) -> String {
    let mut s = n.to_string();
    let mut i = s.len() as isize - 3;
    while i > 0 {
        s.insert(i as usize, ',');
        i -= 3;
    }
    s
}

/// Formats a `FileItem` into the display roles `ItemRoles`. Shared by the models of both the flat
/// list and the tree. `level`/`expandable`/`expanded` are meaningful only when displayed as a tree,
/// and for the flat list pass `0` / `is_dir` / `false`. `show_location` is whether to show the
/// "Location" column for search results (#653). When true, the item's [`FileItem::relative_dir`]
/// becomes the location text, and when false (ordinary lists, the tree) it is empty.
pub fn file_item_roles(
    item: &FileItem,
    level: u16,
    expandable: bool,
    expanded: bool,
    show_location: bool,
) -> ItemRoles {
    use chrono::{DateTime, Local};

    let size_text = if item.file_type.is_dir() {
        format!(" {}", crate::fl!("file-size-dir"))
    } else {
        format_with_commas(item.size)
    };

    let type_text = if item.file_type == FileType::ParentDir {
        String::new()
    } else if item.file_type.is_dir() {
        crate::fl!("file-type-dir")
    } else if let Some(ext) = item.path.extension() {
        // The extension is part of the name, so it goes through `display_safe` (#2946): a name
        // like `a.\u{202E}txt` would otherwise reach the Type column, the info chip and the
        // MSAA/UIA description with the raw control. Only the display changes — sorting by type
        // compares `ext_lower`, which keeps the real extension.
        let ext = ext.to_string_lossy().to_uppercase();
        crate::fl!(
            "file-type-file",
            ext = crate::domain::suspicious_name::display_safe(&ext).into_owned()
        )
    } else {
        crate::fl!("file-type-file-generic")
    };

    // The date columns (modified time / created time #1500) are formatted by the same rule. `..`
    // (ParentDir) is empty, and an item with no value is `----`. For a FS that does not supply the
    // created time it is the latter.
    let format_date = |at: Option<std::time::SystemTime>| {
        if item.file_type == FileType::ParentDir {
            String::new()
        } else if let Some(at) = at {
            let dt: DateTime<Local> = at.into();
            dt.format("%Y/%m/%d %H:%M").to_string()
        } else {
            crate::fl!("file-date-unknown")
        }
    };
    let modified_text = format_date(item.last_modified);
    let created_text = format_date(item.created);

    // Only search results (#653) show the location. What decides the location is the enumeration
    // side (#1303), and here the loaded value is merely displayed. `..` (ParentDir) has no
    // location, so it is empty. A hit directly under the origin is also empty (`relative_dir` is
    // `None`), which means "location = the search origin itself".
    let location_text = match &item.relative_dir {
        Some(rel) if show_location && item.file_type != FileType::ParentDir => {
            rel.display().to_string()
        }
        _ => String::new(),
    };

    ItemRoles {
        name: item.name.clone(),
        size_text,
        type_text,
        modified_text,
        created_text,
        location_text,
        // Tags cannot be obtained by FS enumeration (the data source is outside), so it is empty
        // here. If attached, `TagDecorator` fills it in (#1317).
        tags_text: String::new(),
        icon: IconRef::plain(crate::infrastructure::system_icon::placeholder_icon_index(
            &item.file_type,
        )),
        is_dir: item.file_type.is_dir(),
        level,
        expandable,
        expanded,
        // The basic roles are undecorated. The color, overlays and dimming are overwritten by
        // `RowDecorator` (if set) (#887 / #872).
        text_color: None,
        modified_color: None,
        created_color: None,
        overlays: Vec::new(),
        dimmed: false,
    }
}

impl ItemModel for FileItemModel {
    fn count(&self) -> usize {
        // While the filter is enabled, return the count of the visible view (#642).
        match &self.view {
            Some(view) => view.len(),
            None => self.order.len(),
        }
    }

    fn data(&self, index: usize) -> Option<ItemRoles> {
        let src_idx = self.source_index(index)?;
        let item = &self.items()[src_idx];
        Some(self.roles_for(item, src_idx))
    }

    fn item_at(&self, index: usize) -> Option<&FileItem> {
        let src_idx = self.source_index(index)?;
        self.items.get(src_idx)
    }

    fn metadata_at(&self, index: usize) -> Option<&MetadataKey> {
        let src_idx = self.source_index(index)?;
        self.keys.get(src_idx).map(|k| &k.metadata)
    }

    fn for_each_unfiltered(&self, f: &mut dyn FnMut(&FileItem)) {
        // Walk `order` (all live items), not `view` (after filtering) (#861).
        for &src_idx in &self.order {
            f(&self.items[src_idx]);
        }
    }

    fn for_each_unfiltered_with_id(&self, f: &mut dyn FnMut(usize, &FileItem)) {
        for &src_idx in &self.order {
            f(src_idx, &self.items[src_idx]);
        }
    }

    fn stable_id(&self, index: usize) -> Option<usize> {
        // The stable ID of the flat model is the source index (arena ID). It does not change even
        // if the display index shifts by a diff.
        self.source_index(index)
    }

    fn visible_index_of(&self, id: usize) -> Option<usize> {
        // While the filter is enabled, return the position within the visible view (a non-matching
        // item is `None`) (#642).
        match &self.view {
            Some(view) => view.iter().position(|&aid| aid == id),
            None => self.order.iter().position(|&aid| aid == id),
        }
    }

    fn is_filtered(&self) -> bool {
        FileItemModel::is_filtered(self)
    }

    fn filter_awaits_metadata(&self) -> bool {
        FileItemModel::filter_awaits_metadata(self)
    }

    fn filter_reads_metadata(&self) -> bool {
        FileItemModel::filter_reads_metadata(self)
    }

    fn group_role(&self) -> Option<SortRole> {
        FileItemModel::group_role(self)
    }

    fn set_group_role(&mut self, role: Option<SortRole>) {
        FileItemModel::set_group_role(self, role);
    }

    fn group_spans(&self) -> &[GroupSpan] {
        FileItemModel::group_spans(self)
    }

    fn leading_ungrouped(&self) -> usize {
        FileItemModel::leading_ungrouped(self)
    }

    fn toggle_group_collapsed(&mut self, group_index: usize) -> bool {
        FileItemModel::toggle_group_collapsed(self, group_index)
    }

    fn has_location(&self) -> bool {
        self.show_location
    }

    fn total_count(&self) -> usize {
        // The count of all items except `..`, ignoring the filter (the M of the status bar "N / M",
        // #642).
        self.order
            .iter()
            .filter(|&&aid| !self.keys[aid].is_parent)
            .count()
    }

    fn as_flat_mut(&mut self) -> Option<&mut FileItemModel> {
        Some(self)
    }

    fn as_flat(&self) -> Option<&FileItemModel> {
        Some(self)
    }

    fn sort_role(&self) -> SortRole {
        self.sort.primary().0
    }

    fn set_sort_role(&mut self, role: SortRole) {
        self.sort = SortSpec::single(role, false);
        self.rebuild_order();
    }

    fn descending(&self) -> bool {
        self.sort.primary().1
    }

    fn sort_spec(&self) -> SortSpec {
        self.sort
    }

    fn set_sort(&mut self, spec: SortSpec) {
        self.sort = spec;
        self.rebuild_order();
    }

    fn set_natural_sort(&mut self, natural: bool) -> bool {
        FileItemModel::set_natural_sort(self, natural)
    }

    fn sort_snapshot(&self) -> Option<SortSnapshot> {
        Some(FileItemModel::sort_snapshot(self))
    }

    fn apply_sorted_order(&mut self, spec: SortSpec, order: Vec<usize>) {
        FileItemModel::apply_sorted_order(self, spec, order);
    }

    fn is_expanded(&self, index: usize) -> bool {
        self.source_index(index)
            .is_some_and(|src| self.expanded.contains(&src))
    }

    fn set_expanded(&mut self, index: usize, expanded: bool) {
        if let Some(src) = self.source_index(index) {
            if expanded {
                self.expanded.insert(src);
            } else {
                self.expanded.remove(&src);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    /// A remote icon reference round-trips its slot and sits above the custom icon band; a plain
    /// index at the custom base is not remote.
    #[test]
    fn remote_icon_ref_round_trips_and_sits_above_custom_base() {
        assert_eq!(IconRef::remote(3).remote_slot(), Some(3));
        assert_eq!(IconRef::plain(1 << 24).remote_slot(), None);
        assert!(IconRef::remote(0).index > (1 << 24));
    }

    /// The created time (#1500) is assigned in the **opposite direction to the modified time**. An
    /// implementation that mixes up the two (reading `last_modified` for `CreatedTime`, etc.) fails
    /// on this difference in order -- if they were aligned in the same direction, reading either
    /// would give the same order and it would not work as a gatekeeper.
    const CTIME_BASE: u64 = 1_000_000;

    fn item(name: &str, ft: FileType, size: u64, mtime_secs: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            ft,
            size,
            Some(UNIX_EPOCH + Duration::from_secs(mtime_secs)),
            0,
        )
        .with_created(Some(
            UNIX_EPOCH + Duration::from_secs(CTIME_BASE - mtime_secs),
        ))
    }

    /// The gatekeeper of #1987: [`ItemRoles::name`] must stay **the real name**.
    ///
    /// The neutralization of bidirectional control characters takes effect only right before
    /// display (`presentation::itemviews::item_list_view::display_name`). If it were lifted up to
    /// here, three things would break at once -- F2 makes `roles.name` the initial value of the
    /// `EDIT` and `state.inline.original`, so **the moment it is confirmed the file gets another
    /// name**, the instant filter matches against a spelling that is not on screen, and the
    /// inputs for the D&D decision also differ from the actual item.
    ///
    /// "The display is fixed, so fix it at the source" is a natural move, so it is made to go red
    /// here.
    #[test]
    fn roles_keep_the_real_name_even_when_it_carries_bidi_controls() {
        let raw = "photo\u{202E}gnp.exe";
        let roles = file_item_roles(&item(raw, FileType::File, 1, 0), 0, false, false, false);
        assert_eq!(roles.name, raw);
    }

    /// #2946: the Type text embeds the extension, so a bidirectional control in it is opened up the
    /// same way as in the name. Without `display_safe` the raw `U+202E` reaches the Type column.
    #[test]
    fn type_text_opens_bidi_controls_in_the_extension() {
        crate::tests::i18n::init_i18n();
        let raw = "a.\u{202E}txt";
        let roles = file_item_roles(&item(raw, FileType::File, 1, 0), 0, false, false, false);
        assert_eq!(
            roles.type_text,
            crate::fl!("file-type-file", ext = "<U+202E>TXT")
        );
        assert!(
            !roles.type_text.contains('\u{202E}'),
            "{:?}",
            roles.type_text
        );
        // The name stays the real one (rename original / filter target).
        assert_eq!(roles.name, raw);
    }

    /// All sort roles. When adding a role, add it here -- the exhaustive `match` of
    /// [`all_sort_roles_is_exhaustive`] and the count comparison come as a pair, making a forgotten
    /// update go red as a compile error and then a test failure, in that order.
    const ALL_SORT_ROLES: &[SortRole] = &[
        SortRole::Name,
        SortRole::Size,
        SortRole::ModifiedTime,
        SortRole::CreatedTime,
        SortRole::Type,
        SortRole::Metadata(MetadataField::DateTaken),
        SortRole::Metadata(MetadataField::Dimensions),
        SortRole::Metadata(MetadataField::Title),
        SortRole::Metadata(MetadataField::Artist),
        SortRole::Metadata(MetadataField::Album),
        SortRole::Metadata(MetadataField::PageCount),
    ];

    /// [`ALL_SORT_ROLES`] covers all variants (#1500).
    ///
    /// The exhaustiveness of `match` turns adding a variant into a compile error, but that alone
    /// cannot **force an addition to the table**. A count comparison is added so that it does not
    /// go green until both are fixed.
    #[test]
    fn all_sort_roles_is_exhaustive() {
        let mut counted = 0;
        for role in ALL_SORT_ROLES {
            match role {
                SortRole::Name
                | SortRole::Size
                | SortRole::ModifiedTime
                | SortRole::CreatedTime
                | SortRole::Type
                | SortRole::Metadata(_) => counted += 1,
            }
        }
        assert_eq!(
            counted, 11,
            "When a role is added, also add it to ALL_SORT_ROLES"
        );
    }

    #[test]
    fn sort_role_config_str_roundtrips_all_variants() {
        // #478: every variant round-trips through as_config_str -> from_config_str.
        for &role in ALL_SORT_ROLES {
            let s = role.as_config_str();
            assert_eq!(
                SortRole::from_config_str(s),
                Some(role),
                "roundtrip failed for {role:?} (str={s})"
            );
        }
    }

    #[test]
    fn sort_role_config_str_stable_values() {
        // Explicitly pin the stability of the persisted format (changing a value would make
        // existing configs unreadable).
        assert_eq!(SortRole::Name.as_config_str(), "name");
        assert_eq!(SortRole::Size.as_config_str(), "size");
        assert_eq!(SortRole::ModifiedTime.as_config_str(), "modified");
        assert_eq!(SortRole::CreatedTime.as_config_str(), "created");
        assert_eq!(SortRole::Type.as_config_str(), "type");
    }

    #[test]
    fn sort_role_from_config_str_unknown_is_none() {
        assert_eq!(SortRole::from_config_str("bogus"), None);
        assert_eq!(SortRole::from_config_str(""), None);
        // Case is distinguished (the saving side always writes lowercase).
        assert_eq!(SortRole::from_config_str("Name"), None);
    }

    #[test]
    fn count_and_order_preserve_presorted_input() {
        // The input is assumed to be already sorted by sort_in_display_order. new() keeps that
        // order.
        let mut items = vec![
            item("b.txt", FileType::File, 10, 100),
            item("a.txt", FileType::File, 20, 200),
        ];
        sort_in_display_order(&mut items);
        let model = FileItemModel::new(items);
        assert_eq!(model.count(), 2);
        assert_eq!(model.data(0).unwrap().name, "a.txt");
        assert_eq!(model.data(1).unwrap().name, "b.txt");
        assert!(model.data(2).is_none());
    }

    #[test]
    fn append_items_keeps_arrival_order_and_grows_count() {
        // #533 streaming display: append_items does not sort and adds to the end in arrival order.
        let mut model = FileItemModel::new(vec![item("a.txt", FileType::File, 0, 0)]);
        model.append_items(vec![
            item("z.txt", FileType::File, 0, 0),
            item("m.txt", FileType::File, 0, 0),
        ]);
        model.append_items(vec![item("b.txt", FileType::File, 0, 0)]);

        let names: Vec<_> = (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect();
        // No re-sort is done; the initial items of new() + the arrival order of append are kept as
        // they are.
        assert_eq!(names, vec!["a.txt", "z.txt", "m.txt", "b.txt"]);
    }

    #[test]
    fn sort_in_display_order_normalizes_dirs_first_and_parentdir_first() {
        // Normalize a FindFirstFileW-style mixed, unsorted input.
        let mut items = vec![
            item("file.txt", FileType::File, 0, 0),
            item("zdir", FileType::Directory, 0, 0),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 0),
            item("Apple.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let names: Vec<_> = items.iter().map(|i| i.name.clone()).collect();
        // `..` -> directories (name order) -> files (name order, case-insensitive).
        assert_eq!(names, vec!["..", "adir", "zdir", "Apple.txt", "file.txt"]);
    }

    #[test]
    fn sort_by_name_puts_dirs_and_parentdir_first() {
        let items = vec![
            item("file.txt", FileType::File, 0, 0),
            item("zdir", FileType::Directory, 0, 0),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Name);
        let names: Vec<_> = (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect();
        // `..` -> directories (name order) -> files.
        assert_eq!(names, vec!["..", "adir", "zdir", "file.txt"]);
    }

    #[test]
    fn sort_by_size_orders_files_ascending() {
        let items = vec![
            item("big", FileType::File, 300, 0),
            item("small", FileType::File, 100, 0),
            item("mid", FileType::File, 200, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Size);
        let names: Vec<_> = (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect();
        assert_eq!(names, vec!["small", "mid", "big"]);
    }

    #[test]
    fn dir_roles_have_empty_size_bytes_and_expandable() {
        let items = vec![item("d", FileType::Directory, 0, 0)];
        let model = FileItemModel::new(items);
        let roles = model.data(0).unwrap();
        assert!(roles.is_dir);
        assert!(roles.expandable);
        assert_eq!(roles.level, 0);
        assert!(!roles.expanded);
    }

    #[test]
    fn for_each_unfiltered_yields_rows_hidden_by_the_filter() {
        // #861: the other side of a folder comparison must be the items that actually exist, not
        // "the rows being displayed". If looked at through the filtered list, items that are merely
        // hidden are wrongly judged to be "absent on the other side".
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.jpg", FileType::File, 0, 0),
        ]);
        model.set_filter(Some("*.jpg"));
        // The visible ones are narrowed down.
        assert_eq!(model.count(), 1);
        let mut seen = Vec::new();
        model.for_each_unfiltered(&mut |it| seen.push(it.name.clone()));
        assert_eq!(seen, vec!["a.txt", "b.jpg"]);
    }

    #[test]
    fn roles_are_undecorated_by_default() {
        // #887: With no decorator set, text_color/overlays are the defaults (None/empty) = matching
        // the current drawing.
        let model = FileItemModel::new(vec![item("a.txt", FileType::File, 0, 0)]);
        let roles = model.data(0).unwrap();
        assert_eq!(roles.text_color, None);
        assert!(roles.overlays.is_empty());
    }

    #[test]
    fn decorator_injects_color_and_overlays() {
        // #887: Plugging in just one RowDecorator puts the color and overlays onto the ItemRoles
        // that data() returns. A verification of the seam that serves as the receptacle for #865
        // (color by extension) / #479 (state overlays) / #861 (comparison marks).
        struct ExtColor;
        impl RowDecorator for ExtColor {
            fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
                if item.path.extension().is_some_and(|e| e == "txt") {
                    roles.text_color = Some(0x0000_00FF); // red
                    roles.overlays.push(RowOverlay {
                        kind: OverlayKind::Dot { color: 0x0000_FF00 },
                        corner: OverlayCorner::BottomRight,
                        label_key: None,
                    });
                }
            }
        }
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.bin", FileType::File, 0, 0),
        ]);
        model.set_decorators(vec![Arc::new(ExtColor)]);
        // a.txt is decorated.
        let a = model.data(0).unwrap();
        assert_eq!(a.text_color, Some(0x0000_00FF));
        assert_eq!(a.overlays.len(), 1);
        assert_eq!(
            a.overlays[0],
            RowOverlay {
                kind: OverlayKind::Dot { color: 0x0000_FF00 },
                corner: OverlayCorner::BottomRight,
                label_key: None,
            }
        );
        // b.bin is out of scope = stays undecorated.
        let b = model.data(1).unwrap();
        assert_eq!(b.text_color, None);
        assert!(b.overlays.is_empty());
        // Removing the decorators returns to undecorated.
        model.set_decorators(Vec::new());
        assert_eq!(model.data(0).unwrap().text_color, None);
    }

    #[test]
    fn decorators_compose_across_independent_axes() {
        // #865: The extension color (text_color) and the dimmed cut display (dimmed) are separate
        // axes, so when two are lined up both are applied. With a single slot, the one plugged in
        // later would push out the earlier, and the moment a color is added the cut display
        // disappears -- this regression is stopped here.
        struct Color;
        impl RowDecorator for Color {
            fn decorate(&self, _item: &FileItem, roles: &mut ItemRoles) {
                roles.text_color = Some(0x0000_00FF);
            }
        }
        struct Dim;
        impl RowDecorator for Dim {
            fn decorate(&self, _item: &FileItem, roles: &mut ItemRoles) {
                roles.dimmed = true;
            }
        }
        let mut model = FileItemModel::new(vec![item("a.txt", FileType::File, 0, 0)]);
        model.set_decorators(vec![Arc::new(Color), Arc::new(Dim)]);
        let roles = model.data(0).unwrap();
        assert_eq!(roles.text_color, Some(0x0000_00FF));
        assert!(roles.dimmed);
    }

    #[test]
    fn expand_state_tracks_source_item_across_sort() {
        let items = vec![
            item("z", FileType::Directory, 0, 0),
            item("a", FileType::Directory, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // Expand index 0 = "z" in input order.
        model.set_expanded(0, true);
        assert!(model.is_expanded(0));
        // After the name-order sort "a" is first. "z" moves to index 1, but the expansion state
        // follows.
        model.set_sort_role(SortRole::Name);
        assert_eq!(model.data(0).unwrap().name, "a");
        assert_eq!(model.data(1).unwrap().name, "z");
        assert!(!model.is_expanded(0));
        assert!(model.is_expanded(1));
        assert!(model.data(1).unwrap().expanded);
    }

    /// A helper that lines up the model's display names in display order.
    fn names(model: &FileItemModel) -> Vec<String> {
        (0..model.count())
            .map(|i| model.data(i).unwrap().name)
            .collect()
    }

    // ============================================================
    // Natural-order sort (#1357)
    // ============================================================

    /// A list of names containing digit sequences. `..` and directories are mixed in so that one
    /// can also check that natural order does not break "`..` first, directories first".
    fn numbered_items() -> Vec<FileItem> {
        vec![
            item("img10.png", FileType::File, 0, 0),
            item("dir2", FileType::Directory, 0, 0),
            item("img2.png", FileType::File, 0, 0),
            item("..", FileType::ParentDir, 0, 0),
            item("img1.png", FileType::File, 0, 0),
            item("dir10", FileType::Directory, 0, 0),
        ]
    }

    /// With natural order ON, digit sequences line up in numeric order. `..` first and directories
    /// first do not change.
    #[test]
    fn natural_sort_orders_numbered_names_numerically() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let model = FileItemModel::new(items);
        assert_eq!(
            names(&model),
            vec!["..", "dir2", "dir10", "img1.png", "img2.png", "img10.png"]
        );
    }

    /// With natural order OFF it is the plain dictionary order from before #1357 (`10` before `2`).
    #[test]
    fn plain_sort_orders_numbered_names_lexicographically() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let model = FileItemModel::new(items);
        assert_eq!(
            names(&model),
            vec!["..", "dir10", "dir2", "img1.png", "img10.png", "img2.png"]
        );
    }

    /// The sort at enumeration time (`sort_in_display_order`) and the model's comparison
    /// (`key_cmp`) work by the same rule.
    ///
    /// If the two disagree, the premise of the binary search of `insert_item` (that `order` is
    /// sorted) breaks. Verified both by `debug_assert` and by the actual insertion position,
    /// through to differential insertion.
    #[test]
    fn natural_sort_keeps_the_binary_search_insert_position() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        // "img3.png" is between img2 and img10. In plain dictionary order it would not come before
        // img10.
        let pos = model.insert_item(item("img3.png", FileType::File, 0, 0));
        assert_eq!(
            names(&model),
            vec![
                "..",
                "dir2",
                "dir10",
                "img1.png",
                "img2.png",
                "img3.png",
                "img10.png"
            ]
        );
        assert_eq!(pos, 5);
    }

    /// Descending reverses only the order of names, and keeps `..` first and directories first (the
    /// same rule as #540).
    #[test]
    fn natural_sort_descending_reverses_only_the_name_order() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_sort(SortSpec::single(SortRole::Name, true));
        assert_eq!(
            names(&model),
            vec!["..", "dir10", "dir2", "img10.png", "img2.png", "img1.png"]
        );
    }

    /// `set_natural_sort` rebuilds the collation keys and rearranges the display order. It does
    /// nothing if the value is the same.
    #[test]
    fn set_natural_sort_rebuilds_the_order_only_when_it_changes() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        assert_eq!(names(&model)[3..], ["img1.png", "img10.png", "img2.png"]);

        assert!(model.set_natural_sort(true), "Switching returns true");
        assert_eq!(names(&model)[3..], ["img1.png", "img2.png", "img10.png"]);

        assert!(
            !model.set_natural_sort(true),
            "false for the same value (no re-sort)"
        );
        assert_eq!(names(&model)[3..], ["img1.png", "img2.png", "img10.png"]);

        assert!(
            model.set_natural_sort(false),
            "Switching back also switches"
        );
        assert_eq!(names(&model)[3..], ["img1.png", "img10.png", "img2.png"]);
    }

    /// Switching natural order does not discard the scanned metadata. Failing condition: rebuilding
    /// the keys returns `metadata` to `Unscanned` (the order collapses to name order, and
    /// `unscanned_metadata_ids` becomes non-empty).
    #[test]
    fn natural_sort_toggle_keeps_scanned_metadata_order() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_sort(SortSpec::single(TITLE, false));
        model.set_item_metadata([(a, meta_title("Z")), (b, meta_title("A"))]);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);

        assert!(model.set_natural_sort(true));
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
        assert!(model.unscanned_metadata_ids().is_empty());
        model.set_natural_sort(false);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
        assert!(model.unscanned_metadata_ids().is_empty());
    }

    /// Switching natural order does not discard the computed folder sizes (#1426).
    #[test]
    fn natural_sort_toggle_keeps_measured_sizes() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 2, 0),
        ]);
        let a = sid(&model, "a.txt");
        model.set_sort(SortSpec::single(SortRole::Size, false));
        model.set_measured_sizes([(a, 900)]);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);

        model.set_natural_sort(true);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
    }

    /// Even when natural order is switched, the visible view of the instant filter (#642) is
    /// rebuilt in the new display order.
    #[test]
    fn set_natural_sort_rebuilds_the_filtered_view() {
        let _guard = name_sort::NaturalSortGuard::set(false);
        let mut items = numbered_items();
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("img"));
        // `..` always remains regardless of the filter.
        assert_eq!(
            names(&model),
            vec!["..", "img1.png", "img10.png", "img2.png"]
        );

        model.set_natural_sort(true);
        assert_eq!(
            names(&model),
            vec!["..", "img1.png", "img2.png", "img10.png"]
        );
    }

    /// The order of the headings of the name group (#880) and the order of the contents do not
    /// contradict each other even in natural order.
    ///
    /// The bucket is decided by the first letter (symbols < digits < Latin letters), and even with
    /// the natural-order collation key a digit run falls within the ordinal band `'0'..='9'`. If
    /// this breaks, a non-monotonic order arises such as "the headings go digits -> Latin letters
    /// but the contents have Latin letters before digits".
    #[test]
    fn natural_sort_keeps_name_groups_monotonic() {
        let _guard = name_sort::NaturalSortGuard::set(true);
        let mut items = vec![
            item("apple.txt", FileType::File, 0, 0),
            item("10.txt", FileType::File, 0, 0),
            item("_tmp.txt", FileType::File, 0, 0),
            item("2.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        // Symbols -> digits (numeric order) -> Latin letters.
        assert_eq!(
            names(&model),
            vec!["_tmp.txt", "2.txt", "10.txt", "apple.txt"]
        );
    }

    /// The keys of items added or updated by a diff are also made in **the model's** mode.
    ///
    /// If the global were read directly, the moment a diff enters a model that has not been
    /// switched yet after a settings change, the keys of that model alone would be mixed and the
    /// insertion position would drift.
    #[test]
    fn diff_inserts_use_the_models_own_mode_not_the_global_flag() {
        let mut items = numbered_items();
        let mut model = {
            let _guard = name_sort::NaturalSortGuard::set(false);
            sort_in_display_order(&mut items);
            FileItemModel::new(items)
        };
        // After constructing the model, flip only the global to ON (the state right after a
        // settings change, before re-sorting).
        let _guard = name_sort::NaturalSortGuard::set(true);
        model.insert_item(item("img3.png", FileType::File, 0, 0));
        // The model stays consistent in dictionary order (img3 after img2, img10 after img1).
        assert_eq!(
            names(&model)[3..],
            ["img1.png", "img10.png", "img2.png", "img3.png"]
        );
    }

    #[test]
    fn insert_item_keeps_name_sorted_order_and_returns_index() {
        // An input already sorted by the default (Name).
        let items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // "b.txt" goes between a and c.
        let pos = model.insert_item(item("b.txt", FileType::File, 0, 0));
        assert_eq!(pos, 1);
        assert_eq!(names(&model), vec!["a.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn insert_item_places_dir_before_files() {
        let items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // Directories come before files regardless of name.
        let pos = model.insert_item(item("zdir", FileType::Directory, 0, 0));
        assert_eq!(pos, 0);
        assert_eq!(names(&model), vec!["zdir", "a.txt", "b.txt"]);
    }

    #[test]
    fn insert_item_never_precedes_parent_dir() {
        let items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("m.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // "0.txt" is first by name but goes after `..`.
        let pos = model.insert_item(item("0.txt", FileType::File, 0, 0));
        assert_eq!(pos, 1);
        assert_eq!(names(&model), vec!["..", "0.txt", "m.txt"]);
    }

    #[test]
    fn remove_item_drops_row_and_returns_index() {
        let items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        let pos = model.remove_item("b.txt");
        assert_eq!(pos, Some(1));
        assert_eq!(names(&model), vec!["a.txt", "c.txt"]);
        // A name that does not exist is None.
        assert_eq!(model.remove_item("zzz"), None);
    }

    /// A diff keyed by path touches **only the rows of that same path** (#2250). A search-result
    /// list can have files of the same name in different folders, so the name keys (`remove_item` /
    /// `update_item`) cannot tell which of the 2 rows is meant -- this pins that with path keys
    /// each row can be updated and removed independently.
    #[test]
    fn path_keyed_diff_touches_only_the_same_path_among_same_names() {
        let path1 = PathBuf::from(r"C:\dir1\a.txt");
        let path2 = PathBuf::from(r"C:\dir2\a.txt");
        let item1 = FileItem::new(
            "a.txt".to_string(),
            path1.clone(),
            FileType::File,
            10,
            None,
            0,
        );
        let item2 = FileItem::new(
            "a.txt".to_string(),
            path2.clone(),
            FileType::File,
            20,
            None,
            0,
        );
        let mut model = FileItemModel::new(vec![item1, item2]);

        // Only path2 has its contents updated. path1 is not touched.
        let updated2 = FileItem::new(
            "a.txt".to_string(),
            path2.clone(),
            FileType::File,
            999,
            None,
            0,
        );
        let moved = model.update_item_by_path(&path2, updated2);
        assert!(
            moved.is_some(),
            "path2 is in the list, so it should be updatable"
        );

        let sid1 = model.source_id_of_path(&path1).unwrap();
        let idx1 = model.visible_index_of(sid1).unwrap();
        let sid2 = model.source_id_of_path(&path2).unwrap();
        let idx2 = model.visible_index_of(sid2).unwrap();
        assert_eq!(
            model.data(idx1).unwrap().size_text,
            format_with_commas(10),
            "The contents of path1 must not be updated"
        );
        assert_eq!(
            model.data(idx2).unwrap().size_text,
            format_with_commas(999),
            "Only the contents of path2 must be updated"
        );

        // Only path1 is removed. path2 remains.
        let removed = model.remove_item_by_path(&path1);
        assert!(removed.is_some());
        assert_eq!(model.count(), 1, "Only the 1 row of path1 must be removed");
        assert!(
            model.source_id_of_path(&path2).is_some(),
            "The row of path2 must remain"
        );
        assert!(model.source_id_of_path(&path1).is_none());
    }

    /// [`FileItemModel::paths_under`] matches only the prefix itself and the descendants with a
    /// separator boundary, and does not match a sibling without a separator boundary (`a\bc`
    /// against `a\b`) (#2250).
    #[test]
    fn paths_under_matches_self_and_descendants_but_not_siblings() {
        let prefix = PathBuf::from(r"C:\Root\A");
        let under1 = prefix.join("x.txt");
        let under2 = prefix.join("sub").join("y.txt");
        let sibling = PathBuf::from(r"C:\Root\Ax\z.txt"); // A sibling "Ax" of "A" (no separator boundary)
        let self_path = PathBuf::from(r"C:\Root\A"); // itself

        let items = vec![
            FileItem::new(
                "x.txt".to_string(),
                under1.clone(),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new(
                "y.txt".to_string(),
                under2.clone(),
                FileType::File,
                0,
                None,
                0,
            ),
            FileItem::new("z.txt".to_string(), sibling, FileType::File, 0, None, 0),
            FileItem::new(
                "a".to_string(),
                self_path.clone(),
                FileType::Directory,
                0,
                None,
                0,
            ),
        ];
        let model = FileItemModel::new(items);

        let mut got = model.paths_under_any(&std::iter::once(prefix.clone()).collect());
        got.sort();
        let mut expected = vec![under1, under2, self_path];
        expected.sort();
        assert_eq!(
            got, expected,
            "Only the prefix itself and its descendants must match, and the sibling `Ax` without a separator boundary must not"
        );
    }

    /// Path matching is done by Windows path identity (case-insensitive) (PR#2274 review P2). A row
    /// from the Everything route arrives with the spelling on disk, and a watch event with the
    /// spelling of the origin the user typed, so even if the case of the spelling differs, they
    /// must point to the same row. The same goes for removing descendants.
    #[test]
    fn path_keyed_lookups_ignore_case_like_windows_paths() {
        let row = PathBuf::from(r"C:\Foo\Sub\a.txt");
        let sibling = PathBuf::from(r"C:\Foo\Subx\b.txt");
        let file = |p: &PathBuf, name: &str| {
            FileItem::new(name.to_string(), p.clone(), FileType::File, 0, None, 0)
        };
        let mut model = FileItemModel::new(vec![file(&row, "a.txt"), file(&sibling, "b.txt")]);

        assert!(
            model
                .source_id_of_path(std::path::Path::new(r"c:\foo\sub\A.TXT"))
                .is_some(),
            "Spellings that differ in case must still find the same row"
        );
        let prefixes = std::iter::once(PathBuf::from(r"C:\foo\sub")).collect();
        assert_eq!(
            model.paths_under_any(&prefixes),
            vec![row.clone()],
            "Even with a prefix that differs in case, descendants must be found and the sibling without a separator boundary must not"
        );
        model
            .remove_item_by_path(std::path::Path::new(r"C:\FOO\SUB\A.txt"))
            .expect("Spellings that differ in case must be removable");
        assert!(model.source_id_of_path(&row).is_none());
    }

    /// The path index (#2250) also follows insertions and removals by name key made **after** the
    /// index was built. If it stayed as the copy at the time it was built, rows added by a diff
    /// could not be found by path, and rows that disappeared would be found.
    #[test]
    fn path_index_follows_mutations_made_after_it_was_built() {
        let a = PathBuf::from(r"C:\r\a\x.txt");
        let b = PathBuf::from(r"C:\r\b\x.txt");
        let file =
            |p: &PathBuf| FileItem::new("x.txt".to_string(), p.clone(), FileType::File, 0, None, 0);
        let mut model = FileItemModel::new(vec![file(&a)]);
        // Build the index.
        assert!(model.source_id_of_path(&a).is_some());
        assert!(model.source_id_of_path(&b).is_none());

        model.insert_item(file(&b));
        assert!(
            model.source_id_of_path(&b).is_some(),
            "A row inserted after the index was built can also be found by path"
        );

        // A row that disappeared by a removal by name key (the first one of the same name) also
        // disappears from the index.
        let removed_sid = model.source_id_of("x.txt").unwrap();
        model.remove_item("x.txt").unwrap();
        let remaining: Vec<_> = [&a, &b]
            .into_iter()
            .filter(|p| model.source_id_of_path(p).is_some())
            .collect();
        assert_eq!(
            remaining.len(),
            1,
            "Only the 1 removed row leaves the index"
        );
        assert_ne!(model.source_id_of_path(remaining[0]), Some(removed_sid));

        // A replacement that changes the path (a rename) removes the old path and puts on the new
        // path.
        let c = PathBuf::from(r"C:\r\c\y.txt");
        let remaining = remaining[0].clone();
        model
            .update_item_by_path(
                &remaining,
                FileItem::new("y.txt".to_string(), c.clone(), FileType::File, 0, None, 0),
            )
            .unwrap();
        assert!(model.source_id_of_path(&remaining).is_none());
        assert!(model.source_id_of_path(&c).is_some());
    }

    #[test]
    fn update_item_repositions_when_sort_key_changes() {
        let items = vec![
            item("a", FileType::File, 100, 0),
            item("b", FileType::File, 200, 0),
            item("c", FileType::File, 300, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Size);
        assert_eq!(names(&model), vec!["a", "b", "c"]);
        // Update the size of "a" to the maximum -> it moves to the end.
        let moved = model.update_item("a", item("a", FileType::File, 999, 0));
        assert_eq!(moved, Some((0, 2)));
        assert_eq!(names(&model), vec!["b", "c", "a"]);
    }

    #[test]
    fn update_item_keeps_position_when_sort_key_unchanged() {
        let items = vec![
            item("a", FileType::File, 100, 0),
            item("b", FileType::File, 200, 0),
        ];
        let mut model = FileItemModel::new(items);
        // With the default (Name), a size update does not affect the order. The position is
        // unchanged and only the contents are updated.
        let moved = model.update_item("b", item("b", FileType::File, 999, 0));
        assert_eq!(moved, Some((1, 1)));
        assert_eq!(names(&model), vec!["a", "b"]);
        // The new size is reflected in the display roles.
        assert_eq!(model.data(1).unwrap().size_text, format_with_commas(999));
    }

    #[test]
    fn rename_item_moves_to_new_sorted_position() {
        let items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // Rename "a.txt" -> "z.txt" -> to the end.
        let moved = model.rename_item("a.txt", item("z.txt", FileType::File, 0, 0));
        assert_eq!(moved, Some((0, 2)));
        assert_eq!(names(&model), vec!["b.txt", "c.txt", "z.txt"]);
    }

    #[test]
    fn source_index_is_stable_across_remove() {
        // Even if the first is deleted, the source index (stable ID) of the remaining items does
        // not change.
        let items = vec![
            item("a", FileType::File, 0, 0),
            item("b", FileType::File, 0, 0),
            item("c", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        let sid_c_before = model.source_index(2); // arena id of "c" == 2
        model.remove_item("a");
        // "c" is moved up to display index 1, but its source index stays 2.
        assert_eq!(model.data(1).unwrap().name, "c");
        assert_eq!(model.source_index(1), sid_c_before);
    }

    #[test]
    fn stable_id_and_visible_index_track_item_across_diff() {
        // The stable ID (source index) points to the same item even if the display index shifts by
        // a diff.
        let items = vec![
            item("a", FileType::File, 0, 0),
            item("b", FileType::File, 0, 0),
            item("c", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        let sid_c = model.stable_id(2).unwrap(); // The stable ID of "c"
        // Insert "0" at the head -> "c" shifts from display index 2 to 3, but the stable ID does
        // not change.
        model.insert_item(item("0", FileType::File, 0, 0));
        assert_eq!(model.data(3).unwrap().name, "c");
        assert_eq!(model.stable_id(3), Some(sid_c));
        assert_eq!(model.visible_index_of(sid_c), Some(3));
        // Delete "a" -> "c" returns from display index 3 to 2, but the stable ID does not change.
        model.remove_item("a");
        assert_eq!(model.data(2).unwrap().name, "c");
        assert_eq!(model.visible_index_of(sid_c), Some(2));
    }

    #[test]
    fn insert_after_remove_assigns_fresh_arena_id() {
        // A deleted source index is not reused (tombstone).
        let items = vec![item("a", FileType::File, 0, 0)];
        let mut model = FileItemModel::new(items);
        model.remove_item("a"); // tombstone arena id 0
        let pos = model.insert_item(item("b", FileType::File, 0, 0));
        assert_eq!(pos, 0);
        // The new one is arena id 1 (based on len()), and the display is correct.
        assert_eq!(model.source_index(0), Some(1));
        assert_eq!(names(&model), vec!["b"]);
    }

    #[test]
    fn sort_by_type_orders_by_extension_then_name() {
        let items = vec![
            item("b.txt", FileType::File, 0, 0),
            item("a.zip", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
            item("noext", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Type);
        // No extension (None) is first, then .txt -> .zip. Within the same extension, name order.
        assert_eq!(names(&model), vec!["noext", "b.txt", "c.txt", "a.zip"]);
    }

    #[test]
    fn sort_by_modified_time_orders_ascending() {
        let items = vec![
            item("new", FileType::File, 0, 300),
            item("old", FileType::File, 0, 100),
            item("mid", FileType::File, 0, 200),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::ModifiedTime);
        assert_eq!(names(&model), vec!["old", "mid", "new"]);
    }

    /// The text of the created-time column (#1500) is made from `created` and is not mixed with the
    /// modified-time column. `..` (ParentDir) is empty for both, and an item that is not supplied
    /// gets the same "unknown" notation as the modified time.
    #[test]
    fn created_text_comes_from_created_and_is_distinct_from_modified() {
        let items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("a.txt", FileType::File, 0, 200),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::Name);

        let parent = model.data(0).expect("the row of `..`");
        assert_eq!(parent.created_text, "");
        assert_eq!(parent.modified_text, "");

        let file = model.data(1).expect("the row of a.txt");
        assert!(!file.created_text.is_empty());
        // The created time of the fixture is in the opposite direction to the modified time, so if
        // they became the same value they were mixed up.
        assert_ne!(file.created_text, file.modified_text);

        // An item that does not supply the created time falls to the same "unknown" notation as
        // when there is no modified time.
        let bare = FileItem::new(
            "b.txt".to_string(),
            PathBuf::from("b.txt"),
            FileType::File,
            0,
            None,
            0,
        );
        let unsupplied = FileItemModel::new(vec![bare])
            .data(0)
            .expect("the row of b.txt");
        assert_eq!(unsupplied.created_text, unsupplied.modified_text);
        assert!(!unsupplied.created_text.is_empty());
    }

    /// The created-time sort (#1500) orders by `created` and is **independent of the modified
    /// time**.
    ///
    /// The created time of the fixture is in the opposite direction to the modified time
    /// ([`CTIME_BASE`]), so an implementation that wrongly reads `last_modified` with `CreatedTime`
    /// gets the reverse order here and fails.
    #[test]
    fn sort_by_created_time_orders_ascending_and_is_independent_of_modified() {
        let items = vec![
            item("mtime-new", FileType::File, 0, 300),
            item("mtime-old", FileType::File, 0, 100),
            item("mtime-mid", FileType::File, 0, 200),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::ModifiedTime);
        assert_eq!(names(&model), vec!["mtime-old", "mtime-mid", "mtime-new"]);
        // The created time is assigned in the opposite direction, so the order is opposite too.
        model.set_sort_role(SortRole::CreatedTime);
        assert_eq!(names(&model), vec!["mtime-new", "mtime-mid", "mtime-old"]);
        model.set_sort(SortSpec::single(SortRole::CreatedTime, true));
        assert_eq!(names(&model), vec!["mtime-old", "mtime-mid", "mtime-new"]);
    }

    /// Even on a FS that does not supply the created time (all `None`), the total order does not
    /// break and the order is one in which only the name tiebreak takes effect (#1500). The
    /// behavior when the header is clicked on an archive, S3 or SFTP.
    #[test]
    fn sort_by_created_time_falls_back_to_name_when_unsupplied() {
        let bare = |name: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(name),
                FileType::File,
                0,
                None,
                0,
            )
        };
        let items = vec![bare("c.txt"), bare("a.txt"), bare("b.txt")];
        assert!(items.iter().all(|i| i.created.is_none()));
        let mut model = FileItemModel::new(items);
        model.set_sort_role(SortRole::CreatedTime);
        assert_eq!(names(&model), vec!["a.txt", "b.txt", "c.txt"]);
    }

    /// Verifies that the comparison by precomputed keys ([`key_cmp`]) returns **the same order in
    /// all roles** as the naive reference implementation that compares `FileItem` directly (#540:
    /// preventing a regression of the allocation elimination).
    ///
    /// The keys are made with natural order OFF. The reference implementation is the plain
    /// `to_lowercase()` comparison from before #1357, and **that the OFF order matches the previous
    /// one exactly** is also guaranteed by this test.
    #[test]
    fn key_cmp_matches_reference_item_cmp_for_all_roles() {
        use std::cmp::Ordering;
        // Reference implementation: the logic equivalent to the old item_cmp (to_lowercase every
        // time).
        fn ref_cmp(a: &FileItem, b: &FileItem, sort: SortRole) -> Ordering {
            let pa = a.file_type == FileType::ParentDir;
            let pb = b.file_type == FileType::ParentDir;
            if pa != pb {
                return pb.cmp(&pa);
            }
            if a.is_dir() != b.is_dir() {
                return b.is_dir().cmp(&a.is_dir());
            }
            match sort {
                SortRole::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortRole::Size => a.size.cmp(&b.size),
                SortRole::ModifiedTime => a.last_modified.cmp(&b.last_modified),
                SortRole::CreatedTime => a.created.cmp(&b.created),
                SortRole::Type => a
                    .path
                    .extension()
                    .map(|e| e.to_ascii_lowercase())
                    .cmp(&b.path.extension().map(|e| e.to_ascii_lowercase())),
                // Newly made keys are all `Unscanned` = no value and equal. Only the name tiebreak
                // takes effect.
                SortRole::Metadata(_) => Ordering::Equal,
            }
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        }

        let items = [
            item("..", FileType::ParentDir, 0, 0),
            item("Zebra.TXT", FileType::File, 30, 100),
            item("apple.txt", FileType::File, 10, 300),
            item("Banana.zip", FileType::File, 10, 300),
            item("dir_b", FileType::Directory, 0, 50),
            item("Dir_A", FileType::Directory, 0, 50),
            item("noext", FileType::File, 10, 200),
            item("apple.txt", FileType::File, 10, 300), // exactly the same name (to check the stable tiebreak)
            item("img2.png", FileType::File, 10, 300), // digit sequence (with natural order OFF, img10 comes first)
            item("img10.png", FileType::File, 10, 300),
        ];
        let keys: Vec<SortKey> = items
            .iter()
            .map(|it| SortKey::from_item(it, false))
            .collect();
        for &role in ALL_SORT_ROLES {
            for (i, ai) in items.iter().enumerate() {
                for (j, bj) in items.iter().enumerate() {
                    assert_eq!(
                        key_cmp(&keys[i], &keys[j], &SortSpec::single(role, false)),
                        ref_cmp(ai, bj, role),
                        "mismatch role={role:?} i={i} j={j}"
                    );
                }
            }
        }
    }

    #[test]
    fn descending_reverses_within_group_but_keeps_dirs_and_parentdir_first() {
        let items = vec![
            item("file.txt", FileType::File, 0, 0),
            item("zdir", FileType::Directory, 0, 0),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 0),
            item("Apple.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        // Descending Name: `..` first and directories first do not change; only within each group
        // the names are descending.
        model.set_sort(SortSpec::single(SortRole::Name, true));
        assert!(model.descending());
        assert_eq!(
            names(&model),
            vec!["..", "zdir", "adir", "file.txt", "Apple.txt"]
        );
        // set_sort_role returns to ascending.
        model.set_sort_role(SortRole::Name);
        assert!(!model.descending());
        assert_eq!(
            names(&model),
            vec!["..", "adir", "zdir", "Apple.txt", "file.txt"]
        );
    }

    #[test]
    fn background_sort_pipeline_matches_sync_set_sort() {
        // #540 route B: snapshot -> sorted_order (the worker equivalent) -> apply_sorted_order
        // guarantees the same display order as the synchronous set_sort in all roles and both
        // directions.
        let base = vec![
            item("file.txt", FileType::File, 30, 100),
            item("zdir", FileType::Directory, 0, 50),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 70),
            item("Apple.zip", FileType::File, 10, 300),
            item("banana.txt", FileType::File, 20, 200),
        ];
        for &role in ALL_SORT_ROLES {
            for descending in [false, true] {
                // Synchronous version.
                let mut sync_model = FileItemModel::new(base.clone());
                sync_model.set_sort(SortSpec::single(role, descending));
                let by_sync = names(&sync_model);

                // Background version: snapshot -> sorted_order -> apply_sorted_order.
                let mut bg_model = FileItemModel::new(base.clone());
                let snapshot = bg_model.sort_snapshot();
                let new_order = snapshot.sorted_order(SortSpec::single(role, descending));
                bg_model.apply_sorted_order(SortSpec::single(role, descending), new_order);
                let by_bg = names(&bg_model);

                assert_eq!(by_sync, by_bg, "role={role:?} descending={descending}");
                assert_eq!(bg_model.descending(), descending);
            }
        }
    }

    // ============================================================
    // Multi-level sort (#1462)
    // ============================================================

    /// Conversion to a config string round-trips, and unreadable elements, duplicates, the same
    /// criterion as the primary key, and the 4th and later are discarded.
    #[test]
    fn sort_spec_config_str_roundtrip_and_unknown_dropped() {
        let spec = SortSpec::single(SortRole::Type, true)
            .toggled_secondary(SortRole::Size)
            .toggled_secondary(SortRole::Size)
            .toggled_secondary(SortRole::ModifiedTime);
        let strs = spec.secondary_config_strs();
        assert_eq!(strs, vec!["size:desc", "modified:asc"]);
        assert_eq!(SortSpec::from_config(SortRole::Type, true, &strs), spec);
        assert!(
            SortSpec::single(SortRole::Name, false)
                .secondary_config_strs()
                .is_empty()
        );

        let dirty: Vec<String> = [
            "bogus:asc",
            "size",
            "size:sideways",
            "type:asc",
            "size:asc",
            "size:desc",
            "created:desc",
            "modified:asc",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let parsed = SortSpec::from_config(SortRole::Type, false, &dirty);
        assert_eq!(
            parsed.keys(),
            &[
                (SortRole::Type, false),
                (SortRole::Size, false),
                (SortRole::CreatedTime, true)
            ],
            "Unknown, malformed, duplicate primary key and already-seen duplicates are discarded, and it is cut off at 3 keys"
        );
    }

    /// Builds a specification with secondary keys (the first is the primary key).
    fn spec_of(keys: &[(SortRole, bool)]) -> SortSpec {
        let mut spec = SortSpec::single(keys[0].0, keys[0].1);
        for &(role, descending) in &keys[1..] {
            spec = spec.toggled_secondary(role);
            if descending {
                spec = spec.toggled_secondary(role);
            }
        }
        assert_eq!(spec.keys(), keys, "The built specification is as intended");
        spec
    }

    /// A list with combinations of extension and modified time, for checking the effect of
    /// secondary keys.
    fn multi_key_items() -> Vec<FileItem> {
        vec![
            item("a.txt", FileType::File, 10, 100),
            item("b.txt", FileType::File, 30, 300),
            item("c.zip", FileType::File, 20, 200),
            item("d.txt", FileType::File, 20, 200),
        ]
    }

    /// The secondary-key cycle with Ctrl+click: add (ascending) -> descending -> remove. After
    /// removal it returns to the original specification.
    #[test]
    fn sort_spec_ctrl_toggle_cycles_asc_desc_then_removes() {
        let base = SortSpec::single(SortRole::Name, false);
        let added = base.toggled_secondary(SortRole::Size);
        assert_eq!(
            added.keys(),
            &[(SortRole::Name, false), (SortRole::Size, false)]
        );
        let desc = added.toggled_secondary(SortRole::Size);
        assert_eq!(
            desc.keys(),
            &[(SortRole::Name, false), (SortRole::Size, true)]
        );
        let removed = desc.toggled_secondary(SortRole::Size);
        assert_eq!(removed, base);
    }

    /// Ctrl+click on a primary-key column flips only the primary direction, and the secondary keys
    /// are kept.
    #[test]
    fn sort_spec_toggle_on_primary_flips_direction_keeping_secondaries() {
        let spec = spec_of(&[(SortRole::Type, false), (SortRole::ModifiedTime, true)]);
        let flipped = spec.toggled_secondary(SortRole::Type);
        assert_eq!(
            flipped.keys(),
            &[(SortRole::Type, true), (SortRole::ModifiedTime, true)]
        );
    }

    /// Adding an unused criterion when full (3 keys) replaces the last secondary key.
    #[test]
    fn sort_spec_toggle_beyond_max_replaces_last_secondary() {
        let full = spec_of(&[
            (SortRole::Name, false),
            (SortRole::Size, true),
            (SortRole::Type, false),
        ]);
        assert_eq!(full.keys().len(), MAX_SORT_KEYS);
        let replaced = full.toggled_secondary(SortRole::ModifiedTime);
        assert_eq!(
            replaced.keys(),
            &[
                (SortRole::Name, false),
                (SortRole::Size, true),
                (SortRole::ModifiedTime, false)
            ]
        );
    }

    /// Changing the criterion of the primary key clears the secondary keys and keeps the primary
    /// direction. Nothing changes for the same criterion.
    #[test]
    fn sort_spec_with_primary_role_clears_secondaries() {
        let spec = spec_of(&[(SortRole::Type, true), (SortRole::Size, false)]);
        assert_eq!(
            spec.with_primary_role(SortRole::Name),
            SortSpec::single(SortRole::Name, true)
        );
        assert_eq!(spec.with_primary_role(SortRole::Type), spec);
        // An operation that changes only the direction keeps the secondary keys.
        assert_eq!(
            spec.with_primary_descending(false).secondary(),
            spec.secondary()
        );
        assert_eq!(
            spec.cleared_secondary(),
            SortSpec::single(SortRole::Type, true)
        );
    }

    /// Rows with an equal primary key are ordered by the secondary key (Type -> modified time
    /// descending, newest first within the same extension).
    #[test]
    fn multi_key_sort_orders_ties_by_secondary() {
        let mut model = FileItemModel::new(multi_key_items());
        model.set_sort(SortSpec::single(SortRole::Type, false));
        assert_eq!(
            names(&model),
            vec!["a.txt", "b.txt", "d.txt", "c.zip"],
            "Without a secondary key it is the name tiebreak (the premise)"
        );
        model.set_sort(spec_of(&[
            (SortRole::Type, false),
            (SortRole::ModifiedTime, true),
        ]));
        assert_eq!(names(&model), vec!["b.txt", "d.txt", "a.txt", "c.zip"]);
    }

    /// The direction of each key is independent (even with a descending primary key the secondary
    /// key stays ascending).
    #[test]
    fn multi_key_directions_are_independent_per_key() {
        let mut model = FileItemModel::new(multi_key_items());
        model.set_sort(spec_of(&[
            (SortRole::Type, true),
            (SortRole::ModifiedTime, false),
        ]));
        assert_eq!(names(&model), vec!["c.zip", "a.txt", "d.txt", "b.txt"]);
    }

    /// A single-key specification matches the conventional rule for all roles x
    /// ascending/descending (`..` first, directories first, then the role comparison + name
    /// tiebreak, reversed as a whole if descending).
    #[test]
    fn single_key_spec_matches_legacy_order_for_all_roles() {
        use std::cmp::Ordering;
        fn legacy_cmp(a: &FileItem, b: &FileItem, role: SortRole, descending: bool) -> Ordering {
            let pa = a.file_type == FileType::ParentDir;
            let pb = b.file_type == FileType::ParentDir;
            if pa != pb {
                return pb.cmp(&pa);
            }
            if a.is_dir() != b.is_dir() {
                return b.is_dir().cmp(&a.is_dir());
            }
            let ord = match role {
                SortRole::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortRole::Size => a.size.cmp(&b.size),
                SortRole::ModifiedTime => a.last_modified.cmp(&b.last_modified),
                SortRole::CreatedTime => a.created.cmp(&b.created),
                SortRole::Type => a
                    .path
                    .extension()
                    .map(|e| e.to_ascii_lowercase())
                    .cmp(&b.path.extension().map(|e| e.to_ascii_lowercase())),
                // All items are `Unscanned` = no value and equal (the same as the reference
                // implementation above).
                SortRole::Metadata(_) => Ordering::Equal,
            }
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            if descending { ord.reverse() } else { ord }
        }
        let items = [
            item("..", FileType::ParentDir, 0, 0),
            item("Zebra.TXT", FileType::File, 30, 100),
            item("apple.txt", FileType::File, 10, 300),
            item("Banana.zip", FileType::File, 10, 300),
            item("dir_b", FileType::Directory, 0, 50),
            item("Dir_A", FileType::Directory, 0, 50),
            item("noext", FileType::File, 10, 200),
            item("cherry.txt", FileType::File, 10, 300),
        ];
        let keys: Vec<SortKey> = items
            .iter()
            .map(|it| SortKey::from_item(it, false))
            .collect();
        for &role in ALL_SORT_ROLES {
            for descending in [false, true] {
                let spec = SortSpec::single(role, descending);
                for (i, ai) in items.iter().enumerate() {
                    for (j, bj) in items.iter().enumerate() {
                        assert_eq!(
                            key_cmp(&keys[i], &keys[j], &spec),
                            legacy_cmp(ai, bj, role, descending),
                            "role={role:?} descending={descending} i={i} j={j}"
                        );
                    }
                }
            }
        }
    }

    /// The background sort (snapshot -> worker equivalent -> apply) gives, even for a specification
    /// with secondary keys, the same display order as the synchronous sort.
    #[test]
    fn background_sort_pipeline_matches_sync_for_multi_key_specs() {
        let specs = [
            spec_of(&[(SortRole::Type, false), (SortRole::ModifiedTime, true)]),
            spec_of(&[(SortRole::Type, true), (SortRole::Size, false)]),
            spec_of(&[
                (SortRole::Size, true),
                (SortRole::Type, false),
                (SortRole::CreatedTime, true),
            ]),
        ];
        let mut base = multi_key_items();
        base.push(item("zdir", FileType::Directory, 0, 50));
        base.push(item("..", FileType::ParentDir, 0, 0));
        for spec in specs {
            let mut sync_model = FileItemModel::new(base.clone());
            sync_model.set_sort(spec);

            let mut bg_model = FileItemModel::new(base.clone());
            let order = bg_model.sort_snapshot().sorted_order(spec);
            bg_model.apply_sorted_order(spec, order);

            assert_eq!(names(&sync_model), names(&bg_model), "spec={spec:?}");
            assert_eq!(bg_model.sort_spec(), spec);
        }
    }

    /// Even during a sort with secondary keys, differential insertion goes by binary search to the
    /// same position as a full re-sort.
    #[test]
    fn insert_item_keeps_multi_key_order() {
        let spec = spec_of(&[(SortRole::Type, false), (SortRole::ModifiedTime, true)]);
        let mut model = FileItemModel::new(multi_key_items());
        model.set_sort(spec);
        let extra = [
            item("e.txt", FileType::File, 5, 250),
            item("f.zip", FileType::File, 5, 50),
            item("g.txt", FileType::File, 5, 10),
        ];
        let mut all = multi_key_items();
        for it in extra {
            all.push(it.clone());
            model.insert_item(it);
        }
        let mut expected = FileItemModel::new(all);
        expected.set_sort(spec);
        assert_eq!(names(&model), names(&expected));
    }

    /// Even when size is a secondary key, it re-sorts by the measured total size (if it re-sorted
    /// only when the primary key is size, the binary search of the next differential insertion
    /// would lose its premise).
    #[test]
    fn measured_sizes_reorder_when_size_is_a_secondary_key() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort(spec_of(&[(SortRole::Type, false), (SortRole::Size, false)]));
        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"],
            "Before the computation all folders are treated as 0 bytes (the premise)"
        );
        let (a, c) = (sid(&model, "adir"), sid(&model, "cdir"));
        assert!(
            model.set_measured_sizes([(a, 900), (c, 300)]),
            "It must answer that the order changed even when size is a secondary key"
        );
        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"]
        );
    }

    #[test]
    fn sort_snapshot_shares_keys_without_blocking_diff() {
        // Differential insertion works even during a snapshot (while shared via Arc) (COW with
        // make_mut).
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 0, 0),
            item("c.txt", FileType::File, 0, 0),
        ]);
        let snapshot = model.sort_snapshot();
        // Insert while shared (make_mut runs).
        let pos = model.insert_item(item("b.txt", FileType::File, 0, 0));
        assert_eq!(pos, 1);
        assert_eq!(names(&model), vec!["a.txt", "b.txt", "c.txt"]);
        // The old snapshot can still be sorted with the 2 items from before the insertion (stale =
        // the caller discards it by generation).
        let order = snapshot.sorted_order(SortSpec::single(SortRole::Name, false));
        assert_eq!(order.len(), 2);
    }

    // ============================================================
    // Reflecting computed folder sizes in the sort (#1426)
    // ============================================================

    /// `..`, 3 folders and 1 file. The `size` of a folder is always 0 at enumeration, so unless it
    /// is computed, sorting by the size column gives no order among the 3.
    fn folders_for_measurement() -> Vec<FileItem> {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 0),
            item("bdir", FileType::Directory, 0, 0),
            item("cdir", FileType::Directory, 0, 0),
            item("file.txt", FileType::File, 500, 0),
        ];
        sort_in_display_order(&mut items);
        items
    }

    /// Looks up the stable ID (source index) from a name. The destination of a computation result
    /// is the stable ID, not the display index.
    fn sid(model: &FileItemModel, name: &str) -> usize {
        model
            .source_id_of(name)
            .expect("The measured target must be in the list")
    }

    /// Computed folders line up in real-size order, and **an uncomputed folder stays treated as 0
    /// bytes** (rows that were not computed are not dragged into the re-sort).
    #[test]
    fn measured_folder_sizes_order_the_size_column() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        // Before computation: all folders are treated as 0 bytes and line up in the name order of
        // the equal-value tiebreak.
        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"]
        );

        let (a, c) = (sid(&model, "adir"), sid(&model, "cdir"));
        assert!(
            model.set_measured_sizes([(a, 900), (c, 300)]),
            "While sorting by the size column it must answer that the display order changed"
        );

        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"],
            "The 2 measured go into real-size order, and the uncomputed bdir stays at 0, at the head"
        );
    }

    /// It also follows the descending toggle. The grouping of `..` first and directories first is
    /// not reversed.
    ///
    /// It also checks that **the value goes into the keys even if the current role is not the size
    /// column** (if loading it were missed, it would return to being treated as 0 bytes only when
    /// switching to the size column after the computation).
    #[test]
    fn measured_sizes_follow_the_descending_toggle() {
        let mut model = FileItemModel::new(folders_for_measurement());
        let (a, c) = (sid(&model, "adir"), sid(&model, "cdir"));
        // Measure with the default role (Name), then switch to descending by the size column.
        assert!(!model.set_measured_sizes([(a, 900), (c, 300)]));
        model.set_sort(SortSpec::single(SortRole::Size, true));

        assert_eq!(
            names(&model),
            vec!["..", "adir", "cdir", "bdir", "file.txt"]
        );
    }

    /// When sorting by something other than the size column, the order is not changed (other roles
    /// do not look at size).
    ///
    /// **That it returns `false` is itself the contract.** The view decides with this return value
    /// whether to proceed to the cleanup of "collapsing the inline edit and rebuilding the
    /// selection", so if this came to return `true`, a rename in progress would be silently
    /// discarded even though not a single row moved.
    #[test]
    fn measuring_under_another_role_does_not_reorder() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Name);
        let before = names(&model);
        let a = sid(&model, "adir");

        assert!(!model.set_measured_sizes([(a, 900)]));

        assert_eq!(names(&model), before);
    }

    /// Even when sorting by the size column, **it is `false` if the measured rows stay in the same
    /// position**. If the fact of re-sorting were returned as it is, in everyday cases such as
    /// measuring only one folder or measuring the last folder, the view would collapse an inline
    /// rename in progress even though not a single row moved.
    #[test]
    fn measuring_a_folder_that_stays_put_reports_no_reorder() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        // The last folder in ascending order. Even with the real size in, nobody is behind it, so
        // the position does not change.
        let c = sid(&model, "cdir");

        assert!(!model.set_measured_sizes([(c, 900)]));

        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"]
        );
        // The value itself is loaded (it matters in the comparison with the next measured row).
        let a = sid(&model, "adir");
        assert!(model.set_measured_sizes([(a, 1_500)]));
        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"],
            "The value of cdir(900), measured first, must take effect in the comparison"
        );
    }

    /// `clear_measured_sizes` removes the computed values, and if sorted by the size column, the
    /// order returns to the original. A nonexistent id, an empty input and an id that is already
    /// `None` give `false`.
    #[test]
    fn clearing_measured_sizes_restores_the_listing_order() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        let (a, c) = (sid(&model, "adir"), sid(&model, "cdir"));
        assert!(model.set_measured_sizes([(a, 900), (c, 300)]));
        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"]
        );

        assert!(
            model.clear_measured_sizes([a, c]),
            "The order should return to the original"
        );
        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"],
            "Removing the computed values should return to name order with 0 bytes assumed"
        );

        // A nonexistent id, an empty input and an id that is already None change nothing.
        assert!(!model.clear_measured_sizes([999]));
        assert!(!model.clear_measured_sizes(Vec::<usize>::new()));
        assert!(
            !model.clear_measured_sizes([a]),
            "It should already be None"
        );
    }

    /// A stable ID not in the list and an empty input pass through (the result of a target that
    /// disappeared during scanning can arrive).
    #[test]
    fn an_unknown_stable_id_or_empty_input_changes_nothing() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        let before = names(&model);

        assert!(!model.set_measured_sizes([(999, 900)]));
        assert!(!model.set_measured_sizes(Vec::<(usize, u64)>::new()));

        assert_eq!(names(&model), before);
    }

    /// The computed value is dropped by a differential update. Once the contents change the total
    /// is stale, and the display of the size column (the view-side `cell_overrides`) is discarded
    /// in the same diff. If only one remained, the column would be empty while only the order
    /// claimed the old total.
    #[test]
    fn updating_an_item_drops_its_measured_size() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        let a = sid(&model, "adir");
        model.set_measured_sizes([(a, 900)]);
        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "file.txt"]
        );

        model.update_item("adir", item("adir", FileType::Directory, 0, 999));

        assert_eq!(
            names(&model),
            vec!["..", "adir", "bdir", "cdir", "file.txt"],
            "It must return to being treated as 0 bytes, computed value included"
        );
    }

    /// The background sort (#540 route B) also orders by the computed values. If they were put in a
    /// separate side table rather than the comparison keys, they would not ride on the snapshot and
    /// **only the worker would return the order from before the computation**.
    #[test]
    fn the_background_sort_pipeline_carries_measured_sizes() {
        for descending in [false, true] {
            let expected = if descending {
                vec!["..", "adir", "cdir", "bdir", "file.txt"]
            } else {
                vec!["..", "bdir", "cdir", "adir", "file.txt"]
            };

            // Synchronous version.
            let mut sync_model = FileItemModel::new(folders_for_measurement());
            let (a, c) = (sid(&sync_model, "adir"), sid(&sync_model, "cdir"));
            sync_model.set_measured_sizes([(a, 900), (c, 300)]);
            sync_model.set_sort(SortSpec::single(SortRole::Size, descending));

            // Background version: after loading the computed values, snapshot -> sorted_order (the
            // worker equivalent) -> apply.
            let mut bg_model = FileItemModel::new(folders_for_measurement());
            bg_model.set_measured_sizes([(a, 900), (c, 300)]);
            let order = bg_model
                .sort_snapshot()
                .sorted_order(SortSpec::single(SortRole::Size, descending));
            bg_model.apply_sorted_order(SortSpec::single(SortRole::Size, descending), order);

            assert_eq!(names(&sync_model), expected, "descending={descending}");
            assert_eq!(names(&bg_model), expected, "descending={descending}");
        }
    }

    /// The invariant "`order` is sorted by the current role" holds even right after loading the
    /// computed values. If it is broken, the binary search (`insertion_point`) of the next watch
    /// diff inserts at a wrong position -- if only the keys are rewritten and the re-sort is left
    /// to the caller, this silently breaks on a route where that is forgotten.
    #[test]
    fn a_diff_after_measuring_still_inserts_at_the_sorted_position() {
        let mut model = FileItemModel::new(folders_for_measurement());
        model.set_sort_role(SortRole::Size);
        let a = sid(&model, "adir");
        model.set_measured_sizes([(a, 900)]);

        model.insert_item(item("new.txt", FileType::File, 100, 0));

        assert_eq!(
            names(&model),
            vec!["..", "bdir", "cdir", "adir", "new.txt", "file.txt"]
        );
    }

    // ─── Sorting by metadata (#1385 M2) ───────────────────────────────────

    fn meta_title(t: &str) -> Option<Arc<ItemMetadata>> {
        Some(Arc::new(ItemMetadata {
            title: Some(t.to_string()),
            ..Default::default()
        }))
    }

    fn meta_artist(t: &str) -> Option<Arc<ItemMetadata>> {
        Some(Arc::new(ItemMetadata {
            artists: vec![t.to_string()],
            ..Default::default()
        }))
    }

    const TITLE: SortRole = SortRole::Metadata(MetadataField::Title);

    /// 2 with a value (p: "Beta", q: "Alpha"), 1 scanned with no value (r), 1 not scanned (s), 1
    /// folder.
    fn metadata_model() -> FileItemModel {
        let mut model = FileItemModel::new(vec![
            item("dir", FileType::Directory, 0, 0),
            item("p.txt", FileType::File, 1, 0),
            item("q.txt", FileType::File, 1, 0),
            item("r.txt", FileType::File, 1, 0),
            item("s.txt", FileType::File, 1, 0),
        ]);
        let (p, q, r) = (
            sid(&model, "p.txt"),
            sid(&model, "q.txt"),
            sid(&model, "r.txt"),
        );
        model.set_item_metadata([(p, meta_title("Beta")), (q, meta_title("Alpha")), (r, None)]);
        model
    }

    /// Items with no value are at the end in both ascending and descending order. The reversal of
    /// direction applies only to comparisons between values, and the folder stays at the head.
    /// Failing conditions: applying the direction to "presence" as well (empty comes first in
    /// descending) / putting empty first.
    #[test]
    fn metadata_sort_puts_missing_values_last_in_both_directions() {
        let mut model = metadata_model();
        model.set_sort(SortSpec::single(TITLE, false));
        assert_eq!(
            names(&model),
            vec!["dir", "q.txt", "p.txt", "r.txt", "s.txt"]
        );
        model.set_sort(SortSpec::single(TITLE, true));
        assert_eq!(
            names(&model),
            vec!["dir", "p.txt", "q.txt", "s.txt", "r.txt"],
            "Descending: those with values are reversed, and empty ones go to the end by the name tiebreak (descending)"
        );
    }

    /// Whether a value exists is decided by **the field being sorted by**. A music file that has
    /// only a title goes to the end as no-value when sorted by shooting date and time (a defect
    /// observed on a real machine: if an item had any metadata at all it was regarded as "has a
    /// value" and was mixed in by name order among the photos). The same for ascending and
    /// descending.
    #[test]
    fn metadata_presence_is_judged_per_field() {
        use std::time::{Duration, SystemTime};
        let taken = |secs: u64| {
            Some(Arc::new(ItemMetadata {
                date_taken: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
                ..Default::default()
            }))
        };
        let mut model = FileItemModel::new(vec![
            item("a.mp3", FileType::File, 1, 0),
            item("b.jpg", FileType::File, 1, 0),
            item("c.jpg", FileType::File, 1, 0),
            item("d.txt", FileType::File, 1, 0),
        ]);
        let (a, b, c, d) = (
            sid(&model, "a.mp3"),
            sid(&model, "b.jpg"),
            sid(&model, "c.jpg"),
            sid(&model, "d.txt"),
        );
        model.set_item_metadata([
            (a, meta_title("Song")),
            (b, taken(200)),
            (c, taken(100)),
            (d, None),
        ]);
        let date = SortRole::Metadata(MetadataField::DateTaken);
        model.set_sort(SortSpec::single(date, false));
        assert_eq!(names(&model), vec!["c.jpg", "b.jpg", "a.mp3", "d.txt"]);
        model.set_sort(SortSpec::single(date, true));
        assert_eq!(names(&model), vec!["b.jpg", "c.jpg", "d.txt", "a.mp3"]);
    }

    fn meta_width(w: u32) -> Option<Arc<ItemMetadata>> {
        Some(Arc::new(ItemMetadata {
            width: Some(w),
            ..Default::default()
        }))
    }

    /// A filter with a metadata condition hides unscanned items, and when the scan result is loaded
    /// only the matching ones appear (#2572). Failing conditions: letting unscanned ones through /
    /// `set_item_metadata` does not rebuild the view for the filter.
    #[test]
    fn metadata_filter_hides_unscanned_then_reveals_on_scan() {
        let mut model = FileItemModel::new(vec![
            item("..", FileType::ParentDir, 0, 0),
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        assert!(!model.filter_reads_metadata());
        model.set_filter(Some("width:>100"));
        assert_eq!(names(&model), vec![".."]);
        assert!(model.filter_awaits_metadata());
        assert!(model.filter_reads_metadata());
        assert_eq!(
            model.set_item_metadata([(a, meta_width(200)), (b, meta_width(50))]),
            ViewChange::Rows
        );
        assert_eq!(names(&model), vec!["..", "a.txt"]);
        assert!(!model.filter_awaits_metadata());
    }

    /// Even if the scan finishes with all items mismatched, the resolved wait is returned as
    /// `Layout` (PR#2608 review). Failing condition: the visible set stays empty and unchanged, so
    /// `Unchanged` is returned, the view is not redrawn, and "Reading metadata…" remains.
    #[test]
    fn metadata_filter_reports_wait_end_when_nothing_matches() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_filter(Some("width:>1920"));
        assert!(model.filter_awaits_metadata());
        assert_eq!(
            model.set_item_metadata([(a, meta_width(10)), (b, None)]),
            ViewChange::Layout
        );
        assert!(names(&model).is_empty());
        assert!(!model.filter_awaits_metadata());
        // Even if the same result is loaded again after the wait is resolved, nothing changes.
        assert_eq!(
            model.set_item_metadata([(a, meta_width(10))]),
            ViewChange::Unchanged
        );
    }

    /// Whether a value exists is per field: an item with only a title mismatches `width:` and
    /// matches `title:` (#2572).
    #[test]
    fn metadata_filter_presence_is_per_field() {
        let mut model = FileItemModel::new(vec![item("a.mp3", FileType::File, 1, 0)]);
        let a = sid(&model, "a.mp3");
        model.set_item_metadata([(a, meta_title("Song"))]);
        model.set_filter(Some("width:>0"));
        assert!(names(&model).is_empty());
        model.set_filter(Some("title:song"));
        assert_eq!(names(&model), vec!["a.mp3"]);
    }

    /// The held filter exempts folders and hides unscanned files (#2229 / #2572).
    #[test]
    fn held_metadata_filter_keeps_dirs() {
        let mut model = FileItemModel::new(vec![
            item("dir", FileType::Directory, 0, 0),
            item("a.txt", FileType::File, 1, 0),
        ]);
        model.set_filter_keeping_dirs("width:>100");
        assert_eq!(names(&model), vec!["dir"]);
    }

    /// Whether a scan is needed follows the filter (#2572).
    #[test]
    fn filter_reads_metadata_follows_filter() {
        let mut model = FileItemModel::new(vec![item("a.jpg", FileType::File, 1, 0)]);
        assert!(!model.filter_reads_metadata());
        model.set_filter(Some("width:>1"));
        assert!(model.filter_reads_metadata());
        model.set_filter(None);
        assert!(!model.filter_reads_metadata());
        model.set_filter(Some("*.jpg"));
        assert!(!model.filter_reads_metadata());
    }

    /// It re-sorts only when the current specification contains metadata. The return value is the
    /// difference from the old `order`.
    #[test]
    fn set_item_metadata_reorders_only_when_sorted_by_metadata() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        // While sorting by name the order does not change.
        assert_eq!(
            model.set_item_metadata([(a, meta_title("Z")), (b, meta_title("A"))]),
            ViewChange::Unchanged
        );
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
        // Switching to the Metadata sort lines up by value.
        model.set_sort(SortSpec::single(TITLE, false));
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
        // Swapping the values changes the order.
        assert_eq!(
            model.set_item_metadata([(a, meta_title("A")), (b, meta_title("Z"))]),
            ViewChange::Rows
        );
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
        // Setting the same value again does not change the order.
        assert_eq!(
            model.set_item_metadata([(a, meta_title("A")), (b, meta_title("Z"))]),
            ViewChange::Unchanged
        );
        // A nonexistent ID and an empty input are ignored.
        assert_eq!(
            model.set_item_metadata([(999, meta_title("x"))]),
            ViewChange::Unchanged
        );
        assert_eq!(model.set_item_metadata(Vec::new()), ViewChange::Unchanged);
    }

    /// It re-sorts by itself even when the secondary key is metadata (looking only at the primary
    /// key would break the invariant).
    #[test]
    fn set_item_metadata_as_secondary_key() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 5, 0),
            item("b.txt", FileType::File, 5, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_sort(SortSpec::single(SortRole::Size, false).toggled_secondary(TITLE));
        assert_eq!(
            model.set_item_metadata([(a, meta_title("Z")), (b, meta_title("A"))]),
            ViewChange::Rows
        );
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
    }

    #[test]
    fn unscanned_ids_exclude_directories_and_parent() {
        let mut model = FileItemModel::new(vec![
            item("..", FileType::ParentDir, 0, 0),
            item("dir", FileType::Directory, 0, 0),
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        let mut ids = model.unscanned_metadata_ids();
        ids.sort();
        assert_eq!(ids, vec![a.min(b), a.max(b)]);
        // Scanned ones (including no value) leave the list.
        model.set_item_metadata([(a, None)]);
        assert_eq!(model.unscanned_metadata_ids(), vec![b]);
    }

    /// A row rebuilt by a diff returns to `Unscanned` and is not ordered by an old value.
    #[test]
    fn updating_an_item_resets_its_metadata_to_unscanned() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_sort(SortSpec::single(TITLE, false));
        model.set_item_metadata([(a, meta_title("Z")), (b, meta_title("A"))]);
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);

        model.update_item("b.txt", item("b.txt", FileType::File, 2, 0));

        assert_eq!(model.unscanned_metadata_ids(), vec![sid(&model, "b.txt")]);
        assert_eq!(
            names(&model),
            vec!["a.txt", "b.txt"],
            "b is treated as no value and goes to the end"
        );
    }

    /// The background sort carries the `keys` with the metadata loaded (if put in a separate table,
    /// only the worker would return an old order).
    #[test]
    fn the_background_sort_pipeline_carries_item_metadata() {
        for descending in [false, true] {
            let spec = SortSpec::single(TITLE, descending);
            let mut sync_model = metadata_model();
            sync_model.set_sort(spec);

            let mut bg_model = metadata_model();
            let order = bg_model.sort_snapshot().sorted_order(spec);
            bg_model.apply_sorted_order(spec, order);

            assert_eq!(
                names(&bg_model),
                names(&sync_model),
                "descending={descending}"
            );
            assert_eq!(
                names(&bg_model)[1],
                if descending { "p.txt" } else { "q.txt" }
            );
        }
    }

    #[test]
    fn metadata_roles_roundtrip_config_strings() {
        for (field, s) in [
            (MetadataField::DateTaken, "date_taken"),
            (MetadataField::Dimensions, "dimensions"),
            (MetadataField::Title, "title"),
            (MetadataField::Artist, "artist"),
            (MetadataField::Album, "album"),
            (MetadataField::PageCount, "pages"),
        ] {
            let role = SortRole::Metadata(field);
            assert_eq!(role.as_config_str(), s);
            assert_eq!(SortRole::from_config_str(s), Some(role));
            assert_eq!(role.metadata_field(), Some(field));
        }
        assert_eq!(SortRole::Name.metadata_field(), None);
    }

    #[test]
    fn metadata_roles_are_groupable() {
        for field in MetadataField::ALL {
            let mut model = metadata_model();
            model.set_group_role(Some(SortRole::Metadata(field)));
            assert_eq!(model.group_role(), Some(SortRole::Metadata(field)));
        }
    }

    /// Even if the sort is by name, if the grouping criterion is metadata, the groups are rebuilt
    /// from the scan result.
    #[test]
    fn scanned_metadata_regroups_when_only_grouping_uses_metadata() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
            item("c.txt", FileType::File, 1, 0),
        ]);
        let (a, b, c) = (
            sid(&model, "a.txt"),
            sid(&model, "b.txt"),
            sid(&model, "c.txt"),
        );
        model.set_group_role(Some(SortRole::Metadata(MetadataField::Artist)));
        assert_eq!(
            model.group_spans().len(),
            1,
            "Unscanned is 1 no-value group"
        );
        assert_eq!(model.group_spans()[0].total, 3);

        // The order (a, b, c) is the same, and the headings change from "No value (3)" -> "Bob (2)
        // / No value (1)".
        assert_eq!(
            model.set_item_metadata([(a, meta_artist("Bob")), (b, meta_artist("bob")), (c, None),]),
            ViewChange::Layout
        );
        let spans = model.group_spans();
        assert_eq!(
            spans.iter().map(|s| s.total).collect::<Vec<_>>(),
            vec![2, 1],
            "Bob and bob are the same group, and no-value is at the end"
        );
        assert_eq!(names(&model), vec!["a.txt", "b.txt", "c.txt"]);
    }

    /// If the order (`view`) is the same and only the headings change, answer `Layout`; if rows
    /// moved, answer `Rows`, kept separate.
    ///
    /// Failing conditions: making a change of headings only `Unchanged` (the layout sync does not
    /// run and the headings remain stale) / making it `Rows` (the view collapses an inline rename
    /// in progress. PR#2576 review P2).
    #[test]
    fn set_item_metadata_reports_change_when_only_group_spans_change() {
        let mut model = FileItemModel::new(vec![
            item("a.txt", FileType::File, 1, 0),
            item("b.txt", FileType::File, 1, 0),
        ]);
        let (a, b) = (sid(&model, "a.txt"), sid(&model, "b.txt"));
        model.set_group_role(Some(SortRole::Metadata(MetadataField::Artist)));
        let view_before = names(&model);
        let spans_before = model.group_spans().to_vec();

        // All items have no value -> 1 group of the same artist. The order is the same.
        assert_eq!(
            model.set_item_metadata([(a, meta_artist("Bob")), (b, meta_artist("Bob"))]),
            ViewChange::Layout
        );
        assert_eq!(names(&model), view_before);
        assert_ne!(model.group_spans(), spans_before.as_slice());
        // Setting the same value again changes nothing.
        assert_eq!(
            model.set_item_metadata([(a, meta_artist("Bob")), (b, meta_artist("Bob"))]),
            ViewChange::Unchanged
        );
        // If only b is given a different artist (A first), b moves to the earlier group and rows
        // move.
        assert_eq!(
            model.set_item_metadata([(b, meta_artist("Alice"))]),
            ViewChange::Rows
        );
        assert_eq!(names(&model), vec!["b.txt", "a.txt"]);
    }

    #[test]
    fn item_at_returns_items_in_display_order() {
        // Single-sourcing (#625): item_at(i) returns the item in the same display order as data(i).
        let base = vec![
            item("banana.txt", FileType::File, 20, 200),
            item("..", FileType::ParentDir, 0, 0),
            item("adir", FileType::Directory, 0, 70),
            item("Apple.zip", FileType::File, 10, 300),
        ];
        let model = FileItemModel::new({
            let mut v = base.clone();
            sort_in_display_order(&mut v);
            v
        });
        for i in 0..model.count() {
            assert_eq!(model.item_at(i).unwrap().name, model.data(i).unwrap().name);
        }
        assert!(
            model.item_at(model.count()).is_none(),
            "Out of range is None"
        );
    }

    #[test]
    fn item_at_tracks_display_order_across_sort_and_diff() {
        // After sorting and diffs too, the order of item_at follows the display order of data()
        // (#625).
        let mut items = vec![
            item("a.txt", FileType::File, 30, 0),
            item("b.txt", FileType::File, 10, 0),
            item("c.txt", FileType::File, 20, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_sort(SortSpec::single(SortRole::Size, false));
        let by_item_at: Vec<String> = (0..model.count())
            .map(|i| model.item_at(i).unwrap().name.clone())
            .collect();
        assert_eq!(by_item_at, names(&model));

        // It keeps matching after differential insertion too.
        model.insert_item(item("d.txt", FileType::File, 15, 0));
        let by_item_at: Vec<String> = (0..model.count())
            .map(|i| model.item_at(i).unwrap().name.clone())
            .collect();
        assert_eq!(by_item_at, names(&model));
    }

    #[test]
    fn descending_size_orders_files_largest_first() {
        let items = vec![
            item("big", FileType::File, 300, 0),
            item("small", FileType::File, 100, 0),
            item("mid", FileType::File, 200, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_sort(SortSpec::single(SortRole::Size, true));
        assert_eq!(names(&model), vec!["big", "mid", "small"]);
    }

    // ---- Instant filter (#642) ----

    #[test]
    fn filter_hides_non_matching_and_count_shrinks() {
        let mut items = vec![
            item("apple.txt", FileType::File, 0, 0),
            item("banana.txt", FileType::File, 0, 0),
            item("apricot.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        assert!(!model.is_filtered());

        model.set_filter(Some("ap"));
        assert!(model.is_filtered());
        // Only "apple" and "apricot" remain, and the sort order (name ascending) is maintained.
        assert_eq!(names(&model), vec!["apple.txt", "apricot.txt"]);
        assert_eq!(model.count(), 2);
    }

    /// #2229: the held filter (`set_filter_keeping_dirs`) exempts folders from matching and always
    /// shows them -- so that even with `*.jpg` applied while held, the route to descend into and
    /// select folders remains.
    #[test]
    fn held_filter_keeps_directories_visible() {
        let mut items = vec![
            item("photos", FileType::Directory, 0, 0),
            item("a.jpg", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter_keeping_dirs("*.jpg");

        assert!(model.is_filtered());
        assert_eq!(names(&model), vec!["photos", "a.jpg"]);
    }

    /// Contrast: the temporary instant filter while typing (`set_filter`) narrows folders too as
    /// before (#2229).
    #[test]
    fn transient_filter_still_hides_directories() {
        let mut items = vec![
            item("photos", FileType::Directory, 0, 0),
            item("a.jpg", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter(Some("*.jpg"));

        assert_eq!(names(&model), vec!["a.jpg"]);
    }

    #[test]
    fn filter_is_case_insensitive_substring() {
        let mut items = vec![
            item("README.md", FileType::File, 0, 0),
            item("notes.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        // Case-insensitive, partial match.
        model.set_filter(Some("ME"));
        assert_eq!(names(&model), vec!["README.md"]);
    }

    /// #1987: the instant filter matches against the **real name**, not the spelling opened for
    /// display.
    ///
    /// If the neutralization were lifted into `ItemRoles` or the model, the `<U+202E>` visible on
    /// screen would match but one could no longer narrow by part of the real name -- the meaning of
    /// "typing what you see makes it appear" would be swapped.
    #[test]
    fn filter_matches_the_real_name_not_the_displayed_spelling() {
        let mut items = vec![
            item("photo\u{202E}gnp.exe", FileType::File, 0, 0),
            item("notes.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        // It matches by part of the real name.
        model.set_filter(Some("gnp"));
        assert_eq!(model.count(), 1);
        // It does not match by the spelling for display (a string that does not exist in the real
        // name).
        model.set_filter(Some("U+202E"));
        assert_eq!(model.count(), 0);
    }

    #[test]
    fn clearing_filter_restores_full_list() {
        let mut items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("a"));
        assert_eq!(names(&model), vec!["a.txt"]);
        // Whitespace only -> cleared.
        model.set_filter(Some("   "));
        assert!(!model.is_filtered());
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
        // Cleared with None too.
        model.set_filter(Some("a"));
        model.set_filter(None);
        assert!(!model.is_filtered());
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
    }

    #[test]
    fn filter_always_keeps_parent_dir() {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("apple.txt", FileType::File, 0, 0),
            item("zebra.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        // "zzz" matches no file, but `..` always remains.
        model.set_filter(Some("zzz"));
        assert_eq!(names(&model), vec![".."]);
        // Even with a matching term, `..` stays at the head.
        model.set_filter(Some("apple"));
        assert_eq!(names(&model), vec!["..", "apple.txt"]);
    }

    #[test]
    fn filter_preserves_sort_order_when_re_sorting() {
        let items = vec![
            item("a_big", FileType::File, 300, 0),
            item("a_small", FileType::File, 100, 0),
            item("b_mid", FileType::File, 200, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("a_"));
        // Sort by size ascending during filtering -> the matching ones line up in size order.
        model.set_sort(SortSpec::single(SortRole::Size, false));
        assert_eq!(names(&model), vec!["a_small", "a_big"]);
    }

    #[test]
    fn append_during_filter_applies_to_arrivals() {
        let mut model = FileItemModel::new(vec![item("apple.txt", FileType::File, 0, 0)]);
        model.set_filter(Some("ap"));
        // Only the matching ones of the arrivals go to the end of the visible view.
        model.append_items(vec![
            item("zebra.txt", FileType::File, 0, 0),   // does not match
            item("apricot.txt", FileType::File, 0, 0), // matches
        ]);
        assert_eq!(names(&model), vec!["apple.txt", "apricot.txt"]);
        // Clearing it makes all items in arrival order visible.
        model.set_filter(None);
        assert_eq!(names(&model), vec!["apple.txt", "zebra.txt", "apricot.txt"]);
    }

    /// #2229: even with streaming append while held, an arrived folder is exempted and goes to the
    /// end. Failing condition: the matching of `append_items` does not look at `keep_dirs` of
    /// `filter`.
    #[test]
    fn held_filter_keeps_directories_arriving_while_streaming() {
        // "apple.txt" is an existing item -- it does not match `*.jpg` and is not a folder, so at
        // the time the filter is applied it drops out of the visible set (a contrast showing that
        // the held filter exempts **only** folders).
        let mut model = FileItemModel::new(vec![item("apple.txt", FileType::File, 0, 0)]);
        model.set_filter_keeping_dirs("*.jpg");
        assert!(names(&model).is_empty());
        model.append_items(vec![
            item("zebra.txt", FileType::File, 0, 0),   // does not match
            item("photos", FileType::Directory, 0, 0), // folder: exempt, so always shown
            item("a.jpg", FileType::File, 0, 0),       // matches
        ]);
        assert_eq!(names(&model), vec!["photos", "a.jpg"]);
    }

    /// #1356: the instant filter interprets the same token grammar as search, and can narrow by
    /// conditions other than the name.
    #[test]
    fn filter_accepts_tokens_beyond_the_name() {
        let mut items = vec![
            item("work", FileType::Directory, 0, 0),
            item("a.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter(Some("type:folder"));
        assert!(model.is_filtered());
        assert_eq!(names(&model), vec!["work"]);
    }

    /// The `size:` token hides only the small items while leaving `..` (ParentDir).
    #[test]
    fn filter_size_token_hides_small_files_and_keeps_parent() {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("small.txt", FileType::File, 100, 0),
            item("big.txt", FileType::File, 5000, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter(Some("size:>1KB"));
        assert_eq!(names(&model), vec!["..", "big.txt"]);
    }

    /// The same metadata condition applies to items that arrive through `append_items` (the fast
    /// route during enumeration) as well. Failing condition: only the matching in `append_items`
    /// stays as `NameMatcher` and ignores `size:`.
    #[test]
    fn append_during_filter_applies_tokens_to_arrivals() {
        let mut model = FileItemModel::new(vec![item("existing.txt", FileType::File, 5000, 0)]);
        model.set_filter(Some("size:>1KB"));
        model.append_items(vec![
            item("small.txt", FileType::File, 100, 0), // does not match
            item("big.txt", FileType::File, 5000, 0),  // matches
        ]);
        assert_eq!(names(&model), vec!["existing.txt", "big.txt"]);
    }

    /// An input of only a dropped token (`content:x`) is "no conditions" = treated as unfiltered.
    #[test]
    fn filter_with_only_dropped_tokens_is_not_a_filter() {
        let mut items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("b.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);

        model.set_filter(Some("content:x"));
        assert!(!model.is_filtered());
        assert_eq!(names(&model), vec!["a.txt", "b.txt"]);
    }

    #[test]
    fn stable_id_and_visible_index_are_view_aware_under_filter() {
        let mut items = vec![
            item("apple.txt", FileType::File, 0, 0),
            item("banana.txt", FileType::File, 0, 0),
            item("apricot.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        let sid_apricot = model.stable_id(1).unwrap(); // The order is apple, apricot, banana
        model.set_filter(Some("ap")); // apple(0), apricot(1)
        // Display index 1 is apricot, and its stable ID does not change.
        assert_eq!(model.stable_id(1), Some(sid_apricot));
        assert_eq!(model.visible_index_of(sid_apricot), Some(1));
        // The non-matching banana is None in visible_index_of.
        let sid_banana = {
            model.set_filter(None);
            let id = model.stable_id(2).unwrap(); // banana
            model.set_filter(Some("ap"));
            id
        };
        assert_eq!(model.visible_index_of(sid_banana), None);
    }

    #[test]
    fn total_count_ignores_filter_and_parent() {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("apple.txt", FileType::File, 0, 0),
            item("banana.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        assert_eq!(model.total_count(), 2); // All items except `..`
        model.set_filter(Some("apple"));
        assert_eq!(model.count(), 2); // `..` + apple (the visible count, including the parent)
        assert_eq!(model.total_count(), 2); // Stays 2 regardless of the filter
    }

    #[test]
    fn diff_insert_and_remove_maintain_view_under_filter() {
        let items = vec![
            item("apple.txt", FileType::File, 0, 0),
            item("banana.txt", FileType::File, 0, 0),
        ];
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("ap"));
        assert_eq!(names(&model), vec!["apple.txt"]);
        // A matching new insertion appears in the visible view.
        model.insert_item(item("apex.txt", FileType::File, 0, 0));
        assert_eq!(names(&model), vec!["apex.txt", "apple.txt"]);
        // A non-matching insertion stays hidden.
        model.insert_item(item("cherry.txt", FileType::File, 0, 0));
        assert_eq!(names(&model), vec!["apex.txt", "apple.txt"]);
        // Deleting a visible item removes it from the view.
        model.remove_item("apple.txt");
        assert_eq!(names(&model), vec!["apex.txt"]);
        // Clearing shows all items (including the non-matching).
        model.set_filter(None);
        assert_eq!(names(&model), vec!["apex.txt", "banana.txt", "cherry.txt"]);
    }

    // ---- Wildcard mask (#859) ----

    /// A standard set for verifying masks (different extensions, no hierarchy).
    fn mask_model() -> FileItemModel {
        let mut items = vec![
            item("notes.txt", FileType::File, 0, 0),
            item("readme.txt", FileType::File, 0, 0),
            item("photo.jpg", FileType::File, 0, 0),
            item("photo.png", FileType::File, 0, 0),
            item("a.txt.bak", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        FileItemModel::new(items)
    }

    #[test]
    fn mask_filters_by_extension() {
        let mut model = mask_model();
        model.set_filter(Some("*.txt"));
        // It is a whole match, so "a.txt.bak" does not remain.
        assert_eq!(names(&model), vec!["notes.txt", "readme.txt"]);
        assert_eq!(model.count(), 2);
    }

    #[test]
    fn mask_question_mark_matches_single_char() {
        let mut items = vec![
            item("a.txt", FileType::File, 0, 0),
            item("ab.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("?.txt"));
        assert_eq!(names(&model), vec!["a.txt"]);
    }

    /// An input containing neither `*` nor `?` is a partial match as before (acceptance criterion).
    #[test]
    fn input_without_wildcard_stays_substring() {
        let mut model = mask_model();
        model.set_filter(Some(".txt"));
        // It is a partial match, so "a.txt.bak" also remains.
        assert_eq!(names(&model), vec!["a.txt.bak", "notes.txt", "readme.txt"]);
    }

    #[test]
    fn mask_is_case_insensitive() {
        let mut model = mask_model();
        model.set_filter(Some("*.TXT"));
        assert_eq!(names(&model), vec!["notes.txt", "readme.txt"]);
    }

    #[test]
    fn semicolon_separated_masks_are_ored() {
        let mut model = mask_model();
        model.set_filter(Some("*.jpg;*.png"));
        assert_eq!(names(&model), vec!["photo.jpg", "photo.png"]);
    }

    /// Whitespace around separators and empty elements (a trailing `;`, etc.) are skipped.
    #[test]
    fn semicolon_masks_tolerate_blanks_and_empty_segments() {
        let mut model = mask_model();
        model.set_filter(Some(" *.jpg ; ; *.png ;"));
        assert_eq!(names(&model), vec!["photo.jpg", "photo.png"]);
    }

    /// Even when separated by semicolons, each element is a whole-match mask. An element without a
    /// wildcard is an exact match.
    #[test]
    fn semicolon_segment_without_wildcard_is_exact_match() {
        let mut model = mask_model();
        model.set_filter(Some("*.png;notes.txt"));
        assert_eq!(names(&model), vec!["notes.txt", "photo.png"]);
    }

    /// Square brackets are interpreted as a character set, the same as the wildcards of batch
    /// rename (#936).
    #[test]
    fn mask_supports_char_class() {
        let mut items = vec![
            item("img1.jpg", FileType::File, 0, 0),
            item("img2.jpg", FileType::File, 0, 0),
            item("imgx.jpg", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("img[0-9]*"));
        assert_eq!(names(&model), vec!["img1.jpg", "img2.jpg"]);
    }

    /// `..` always remains even with a mask (following the behavior of #642).
    #[test]
    fn mask_always_keeps_parent_dir() {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("notes.txt", FileType::File, 0, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_filter(Some("*.zzz"));
        assert_eq!(names(&model), vec![".."]);
    }

    /// The mask also applies to the items that arrived in streaming enumeration (the same route as
    /// a partial match).
    #[test]
    fn mask_applies_to_streamed_arrivals() {
        let mut model = FileItemModel::new(vec![item("notes.txt", FileType::File, 0, 0)]);
        model.set_filter(Some("*.txt"));
        model.append_items(vec![
            item("photo.jpg", FileType::File, 0, 0), // does not match
            item("readme.txt", FileType::File, 0, 0),
        ]);
        assert_eq!(names(&model), vec!["notes.txt", "readme.txt"]);
    }

    /// A mask can be cleared and switched (`filter_query` returns the input itself).
    #[test]
    fn mask_query_is_reported_and_clearable() {
        let mut model = mask_model();
        model.set_filter(Some("  *.TXT  "));
        assert_eq!(model.filter_query(), Some("*.TXT"));
        model.set_filter(None);
        assert_eq!(model.filter_query(), None);
        assert_eq!(model.count(), 5);
    }

    // ---- The "Location" column of search results (#653 / #1303) ----

    /// A `FileItem` carrying the location (`relative_dir`). What decides the location is the
    /// enumeration side (#1303), and the model merely displays the loaded value, so the test also
    /// gives it in that form.
    fn item_located(name: &str, ft: FileType, rel: Option<&str>) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            ft,
            0,
            Some(UNIX_EPOCH),
            0,
        )
        .with_relative_dir(
            rel.and_then(|r| crate::domain::file_system::RelativeLocation::from_joined(r, '\\')),
        )
    }

    #[test]
    fn location_disabled_yields_empty_location_and_has_location_false() {
        // An ordinary list has empty location text and has_location false. It is not shown even if
        // an item has a location (whether to show the column is decided by the model's setting).
        let model = FileItemModel::new(vec![item_located("a.txt", FileType::File, Some("sub"))]);
        assert!(!model.has_location());
        assert_eq!(model.data(0).unwrap().location_text, "");
    }

    #[test]
    fn location_text_comes_from_the_item() {
        let items = vec![
            item_located("report.txt", FileType::File, None),
            item_located("a.txt", FileType::File, Some(r"reports\2024")),
            item_located("sub", FileType::Directory, Some("reports")),
        ];
        let model = FileItemModel::with_location(items, true);
        assert!(model.has_location());
        let by_name = |n: &str| {
            (0..model.count())
                .map(|i| model.data(i).unwrap())
                .find(|r| r.name == n)
                .unwrap()
        };
        // An item directly under the origin is empty (= the search origin itself).
        assert_eq!(by_name("report.txt").location_text, "");
        // A deep level is the relative name chain excluding the origin.
        assert_eq!(by_name("a.txt").location_text, r"reports\2024");
        // A folder item also represents its location folder (the parent).
        assert_eq!(by_name("sub").location_text, "reports");
    }

    /// The column is shown even if all hits are directly under the origin (location `None`). If the
    /// presence of the column were substituted by the presence of values, the column would appear
    /// only the moment a hit comes out at a deep level.
    #[test]
    fn location_column_shows_even_when_every_hit_is_directly_under_the_base() {
        let model = FileItemModel::with_location(
            vec![item_located("report.txt", FileType::File, None)],
            true,
        );
        assert!(model.has_location());
        assert_eq!(model.data(0).unwrap().location_text, "");
    }

    #[test]
    fn parent_dir_has_empty_location() {
        // `..` (ParentDir) has no location, so the location text is empty.
        let model = FileItemModel::with_location(
            vec![item_located("..", FileType::ParentDir, Some("reports"))],
            true,
        );
        assert_eq!(model.data(0).unwrap().location_text, "");
    }

    /// A simple benchmark that measures sort performance at a large count (by default run only when
    /// `--ignored` is specified). Measured with `cargo test --release -- --ignored
    /// sort_large_directory_benchmark --nocapture`.
    ///
    /// Measures both natural order (#1357) ON and OFF. With ON, one extra collation key of the name
    /// is made per item, so the cost of the sort right after enumeration and of model construction
    /// increases. These numbers are the basis for the decision to keep the switch in settings (As/R
    /// also provides OFF with the trade-off against speed made explicit).
    #[test]
    #[ignore = "For performance measurement. Not run in the normal CI"]
    fn sort_large_directory_benchmark() {
        use std::time::Instant;
        const N: usize = 1_000_000;
        for natural in [false, true] {
            let _guard = name_sort::NaturalSortGuard::set(natural);
            // Deterministic pseudo-random names (Math.random is not used). They contain digit
            // sequences, so they are subject to natural order.
            let mut items: Vec<FileItem> = (0..N)
                .map(|i| {
                    let mixed = (i.wrapping_mul(2_654_435_761)) & 0xFFFFFF;
                    item(
                        &format!("file_{mixed:06x}_{i}.dat"),
                        FileType::File,
                        (i % 1000) as u64,
                        (i % 500) as u64,
                    )
                })
                .collect();

            let t0 = Instant::now();
            sort_in_display_order(&mut items);
            let listing = t0.elapsed();

            let t1 = Instant::now();
            let mut model = FileItemModel::new(items);
            let build = t1.elapsed();

            let t2 = Instant::now();
            model.set_sort_role(SortRole::Size);
            let resort = t2.elapsed();

            println!(
                "N={N} natural={natural}: sort_in_display_order={listing:?}, \
                 FileItemModel::new={build:?}, set_sort_role(Size)={resort:?}"
            );
        }
    }

    // ============================================================
    // Group display (#880)
    // ============================================================

    /// A model with a list that has `..` grouped by name.
    fn grouped_model() -> FileItemModel {
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("apple.txt", FileType::File, 1, 0),
            item("avocado.txt", FileType::File, 2, 0),
            item("banana.txt", FileType::File, 3, 0),
            item("cherry.txt", FileType::File, 4, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        model
    }

    #[test]
    fn grouping_keeps_parent_dir_at_visible_index_zero() {
        // The convention that excludes `..` from being checked (`controller::is_protected`) judges
        // by "display index 0 and the name is `..`". If `..` entered some group by grouping, this
        // judgment would miss and `..` would become checkable.
        let model = grouped_model();
        assert_eq!(model.data(0).unwrap().name, "..");
        assert_eq!(model.leading_ungrouped(), 1);
        assert_eq!(
            model.group_spans().iter().map(|s| s.total).sum::<usize>(),
            4,
            "The `..` is not included in the total count of the group"
        );
    }

    #[test]
    fn collapsing_a_group_removes_its_items_from_the_visible_index_space() {
        // The core of this Issue's design is making collapse "remove from the model's visible
        // index". If hidden indexes remained in the visible index space, selection, key movement,
        // rectangle selection and incremental search would grab "rows that are not visible".
        let mut model = grouped_model();
        assert_eq!(model.count(), 5); // .. + a×2 + b + c
        let a_group = model
            .group_spans()
            .iter()
            .position(|s| s.total == 2)
            .expect("A group of 2 items starting with a");

        assert!(model.toggle_group_collapsed(a_group));
        assert_eq!(
            model.count(),
            3,
            "The 2 collapsed items disappear from the visible index"
        );
        assert_eq!(model.data(0).unwrap().name, "..");
        assert_eq!(model.data(1).unwrap().name, "banana.txt");
        assert!(model.group_spans()[a_group].collapsed);
        assert_eq!(
            model.group_spans()[a_group].total,
            2,
            "The count shown in the header stays the real count even when collapsed"
        );

        // Expanding returns to the original.
        assert!(model.toggle_group_collapsed(a_group));
        assert_eq!(model.count(), 5);
        assert_eq!(model.data(1).unwrap().name, "apple.txt");
    }

    #[test]
    fn collapsed_items_have_no_visible_index() {
        // The reverse lookup from stable ID -> display index returns `None`. If this returned a
        // stale index, an icon/thumbnail resolved asynchronously would be pasted onto a different
        // row.
        let mut model = grouped_model();
        let apple_id = model
            .source_id_of("apple.txt")
            .expect("The stable ID of apple");
        assert!(model.visible_index_of(apple_id).is_some());

        let a_group = model
            .group_spans()
            .iter()
            .position(|s| s.total == 2)
            .unwrap();
        model.toggle_group_collapsed(a_group);
        assert_eq!(model.visible_index_of(apple_id), None);
    }

    #[test]
    fn grouping_alone_does_not_report_the_model_as_filtered() {
        // The view looks at `is_filtered()` and shows the "0 filter matches" placeholder. Grouping
        // also uses the same `view`, so if `view.is_some()` were reused, merely collapsing all
        // groups would show "no narrowing results".
        let mut model = grouped_model();
        assert!(!model.is_filtered());
        for i in (0..model.group_spans().len()).rev() {
            model.toggle_group_collapsed(i);
        }
        assert_eq!(model.count(), 1, "Only `..` remains");
        assert!(
            !model.is_filtered(),
            "Even if everything is collapsed, it is not treated as filtered"
        );
    }

    #[test]
    fn grouping_composes_with_the_instant_filter() {
        // Narrow by the filter (#642) and then group. Items removed by the filter do not appear in
        // the group counts either.
        let mut model = grouped_model();
        model.set_filter(Some("a"));
        assert!(model.is_filtered());
        // apple / avocado / banana match (partial match). `..` always remains.
        assert_eq!(model.count(), 4);
        assert_eq!(
            model.group_spans().iter().map(|s| s.total).sum::<usize>(),
            3,
            "cherry is dropped by the filter, so it does not enter a group either"
        );
        model.set_filter(None);
        assert_eq!(model.count(), 5);
    }

    #[test]
    fn descending_sort_reverses_the_group_order() {
        // Do not create a non-monotonic order where the group headings go A->Z but the contents go
        // Z->A.
        let mut model = grouped_model();
        model.set_sort(SortSpec::single(SortRole::Name, true));
        let labels: Vec<String> = model
            .group_spans()
            .iter()
            .map(|s| s.label.clone())
            .collect();
        assert_eq!(labels, vec!["C", "B", "A"]);
        assert_eq!(
            model.data(0).unwrap().name,
            "..",
            "`..` is first even in descending order"
        );
        assert_eq!(model.data(1).unwrap().name, "cherry.txt");
    }

    #[test]
    fn changing_the_group_role_drops_the_collapsed_state() {
        // The meaning of a group key changes with the criterion, so the collapsed state is not
        // carried over when the criterion changes. If carried over, an unrelated group with the
        // same `order` value under another criterion would open still collapsed.
        let mut model = grouped_model();
        model.toggle_group_collapsed(0);
        assert!(model.group_spans()[0].collapsed);
        model.set_group_role(Some(SortRole::Size));
        assert!(
            model.group_spans().iter().all(|s| !s.collapsed),
            "After the criterion changes, all groups are in the expanded state"
        );
        assert_eq!(model.count(), 5);
    }

    #[test]
    fn clearing_the_group_role_restores_the_plain_sort_order() {
        let mut model = grouped_model();
        model.toggle_group_collapsed(0);
        model.set_group_role(None);
        assert!(model.group_spans().is_empty());
        assert_eq!(model.leading_ungrouped(), 0);
        assert_eq!(
            model.count(),
            5,
            "Items that were hidden by the collapse also come back"
        );
    }

    #[test]
    fn diff_insert_keeps_groups_contiguous() {
        // Differential insertion (#538) maintains `order` by binary search. Grouping is a
        // projection at a later stage, so this pins that groups stay contiguous after insertion (=
        // that the projection was rebuilt).
        let mut model = grouped_model();
        model.insert_item(item("almond.txt", FileType::File, 9, 0));
        let a_group = model
            .group_spans()
            .iter()
            .position(|s| s.total == 3)
            .expect("There are 3 items starting with a");
        assert_eq!(a_group, 0);
        // 3 items starting with a line up consecutively after `..`.
        let names: Vec<String> = (1..4).map(|i| model.data(i).unwrap().name).collect();
        assert_eq!(names, vec!["almond.txt", "apple.txt", "avocado.txt"]);
    }

    #[test]
    fn streaming_append_drops_grouping_until_the_listing_is_rebuilt() {
        // Streaming enumeration (#533) is a fast route that does not maintain the sort, so it does
        // not maintain groups either. If redistribution ran for every batch here, an O(n log n)
        // pass over all items would run for each batch of 256, and the UI thread would stall on a
        // large folder. The headings are attached by `set_model` at the end of enumeration.
        let mut items = vec![
            item("..", FileType::ParentDir, 0, 0),
            item("apple.txt", FileType::File, 1, 0),
        ];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        assert_eq!(model.group_spans().len(), 1, "The first batch gets groups");

        model.append_items(vec![
            item("banana.txt", FileType::File, 2, 0),
            item("almond.txt", FileType::File, 3, 0),
        ]);
        assert!(
            model.group_spans().is_empty(),
            "During enumeration the groups are collapsed and items line up in arrival order"
        );
        assert_eq!(model.leading_ungrouped(), 0);
        assert_eq!(model.count(), 4, "All arrivals are visible");
        assert_eq!(
            model.data(3).unwrap().name,
            "almond.txt",
            "Stays in arrival order"
        );
    }

    #[test]
    fn changing_the_group_role_during_streaming_restores_the_headers() {
        // The groups dropped during enumeration come back on the next operation that rebuilds the
        // projection (a criterion change, the filter). Normally `set_model` at the end of
        // enumeration swaps in a new model before that, but when the user picks a criterion during
        // enumeration, the headings are not left missing.
        let mut items = vec![item("..", FileType::ParentDir, 0, 0)];
        sort_in_display_order(&mut items);
        let mut model = FileItemModel::new(items);
        model.set_group_role(Some(SortRole::Name));
        model.append_items(vec![
            item("banana.txt", FileType::File, 1, 0),
            item("apple.txt", FileType::File, 2, 0),
        ]);
        assert!(model.group_spans().is_empty());

        model.set_group_role(Some(SortRole::Type));
        assert_eq!(
            model.group_spans().len(),
            1,
            "The extension is the same, so it is 1 group"
        );
        assert_eq!(model.leading_ungrouped(), 1, "`..` stays at the head");
    }
}
