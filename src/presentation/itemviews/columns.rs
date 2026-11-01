//! Column registry (#887). Defines columns not as a fixed enum but as **data** (a static table of
//! [`ColumnDef`]), and gathers the label, cell value supply, sort role, default width, config
//! string and toggleability here.
//!
//! Formerly, every time a column was added, 6 or more `match`es had to be hand-edited: the
//! `Column` enum, `ItemRoles`, `SortRole`, the settings string map, the renderer, and the
//! layouter's default columns. With this registry, just adding one [`ColumnDef`] line to
//! [`BUILTIN_COLUMNS`] brings the label / value supply / sort / default width / config key all
//! into place (all that is needed is to write one closure in `value` that pulls the value from
//! [`ItemRoles`](crate::application::item_model::ItemRoles)).
//!
//! The column identifier [`ColumnId`] is a lightweight value wrapping a `&'static str`, and it
//! doubles as the string form persisted to the config (the keys of `ViewProperties.visible_columns`
//! / `ViewProperties.column_widths`) and as a `HashMap` key.

use crate::application::item_model::{ItemRoles, SortRole};
use crate::application::roles_updater::RoleKind;
use crate::domain::item_metadata::MetadataField;

/// The stable ID of a column (#887). Internally a `&'static str`; since it satisfies
/// `Copy`/`Hash`/`Eq` it can also be used as a key of the column width map.
/// [`as_str`](Self::as_str) returns the stable string for config persistence (= the inner str).
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub struct ColumnId(pub &'static str);

impl ColumnId {
    /// The stable string for config persistence and the column width map key (= the inner
    /// `&'static str`).
    pub fn as_str(self) -> &'static str {
        self.0
    }
}

/// The definition of one column (#887). Gathers the label, cell value supply, sortability and
/// default width into one record.
pub struct ColumnDef {
    /// The stable ID (doubles as the config string and the column width map key).
    pub id: ColumnId,
    /// The i18n message ID. The `fl!` macro takes literals only, so a dynamic key is resolved with
    /// [`tr`](crate::infrastructure::i18n::tr).
    pub label_key: &'static str,
    /// The default column width (96dpi logical px). The caller applies DPI scaling.
    pub default_width: i32,
    /// Whether the text is right-aligned (the Size column, etc.).
    pub right_aligned: bool,
    /// The sort role applied by a click (#540). `None` for a column that does not support sorting
    /// (Location, #653).
    pub sort_role: Option<SortRole>,
    /// Takes out the cell text of this column from the row data [`ItemRoles`].
    ///
    /// Not used for a column whose [`resolved_role`](Self::resolved_role) is `Some` (a column
    /// whose value cannot be derived synchronously from `FileItem`). Those are implemented to
    /// always return an empty string.
    pub value: fn(&ItemRoles) -> &str,
    /// Whether this is a basic column the user can toggle in the header menu (#836). The Location
    /// column (#653) is `false` because it is a separate axis that comes and goes automatically
    /// with search results. The order within [`BUILTIN_COLUMNS`] doubles as the **canonical
    /// order** of the toggleable basic columns (Name first).
    pub toggleable: bool,
    /// Whether it is shown by default in a newly opened folder (#1105). Even if
    /// [`toggleable`](Self::toggleable) is true, when this is false it does not appear until the
    /// user adds it in the header menu. An axis for enabling a column that involves I/O for every
    /// item (the "Status" column) only in the folders that need it.
    pub default_visible: bool,
    /// Whether the value is filled by asynchronous role resolution
    /// ([`crate::application::roles_updater`]) (#1105).
    ///
    /// With `None`, [`value`](Self::value) supplies the cell text synchronously from the row data
    /// (the conventional columns). With `Some(kind)`, the value cannot be derived from `FileItem`
    /// and needs I/O per item, so the resolved result is stored in the view's side table (keyed
    /// by stable ID) and looked up from there when drawing. It works the same way as a resolved
    /// icon landing in `icon_overrides`, and is submitted only while the column is visible.
    pub resolved_role: Option<RoleKind>,
    /// The order in which this column is hidden when the pane is narrow and the sum of the column
    /// widths exceeds the client width (#1422). **The smaller the value, the earlier it is
    /// hidden.** `None` is a column that is never hidden (the Name column). Values do not repeat
    /// across columns. Independent of the manual visible set (`visible_columns`), an axis that
    /// only takes the column out of drawing temporarily.
    pub hide_priority: Option<u8>,
}

/// The display name column (`ItemRoles.name`). The Name column is referenced by a constant because
/// it is special-cased: required, first, and exempt from toggling.
pub const NAME: ColumnId = ColumnId("name");
/// The size column (`ItemRoles.size_text`).
pub const SIZE: ColumnId = ColumnId("size");
/// The kind column (`ItemRoles.type_text`).
pub const TYPE: ColumnId = ColumnId("type");
/// The modified time column (`ItemRoles.modified_text`).
pub const MODIFIED: ColumnId = ColumnId("modified");
/// The created time column (`ItemRoles.created_text`, #1500). The value can be derived
/// synchronously from the enumeration, but it is hidden by default because **some FSes have no
/// such concept and cannot supply it** (S3, SFTP/FTP, archives, Dropbox; #1748).
pub const CREATED: ColumnId = ColumnId("created");
/// The cloud sync status column (#1105). The value is filled by asynchronous role resolution
/// (`RoleKind::SyncStatus`), so `ItemRoles` has no corresponding field. Hidden by default.
pub const STATUS: ColumnId = ColumnId("status");
/// The `Zone.Identifier` zone column (#1373). The value comes from asynchronous role resolution
/// (`RoleKind::ZoneId`). Hidden by default.
pub const ZONE: ColumnId = ColumnId("zone");
/// The tag column (`ItemRoles.tags_text`, #1317). The value can be derived synchronously, but its
/// source is outside the FS (the tag store), so `RowDecorator` fills it into `ItemRoles`. Hidden
/// by default.
pub const TAGS: ColumnId = ColumnId("tags");
/// The date taken column (`System.Photo.DateTaken`, #1385). The value comes from asynchronous role
/// resolution (`RoleKind::Metadata`). The image size, title, artist, album and page count columns
/// below are the same, and hidden by default.
pub const DATE_TAKEN: ColumnId = ColumnId("date_taken");
/// The image size column (`System.Image.HorizontalSize` / `VerticalSize`, #1385).
pub const DIMENSIONS: ColumnId = ColumnId("dimensions");
/// The title column (`System.Title`, #1385).
pub const TITLE: ColumnId = ColumnId("title");
/// The artist column (`System.Music.Artist`, #1385).
pub const ARTIST: ColumnId = ColumnId("artist");
/// The album column (`System.Music.AlbumTitle`, #1385).
pub const ALBUM: ColumnId = ColumnId("album");
/// The page count column (`System.Document.PageCount`, #1385).
pub const PAGES: ColumnId = ColumnId("pages");
/// The location column (`ItemRoles.location_text`). An automatic axis that appears only when
/// search results (`search://`) are shown (#653).
pub const LOCATION: ColumnId = ColumnId("location");

/// The definition table of the built-in columns (#887). The order is "the canonical order of the
/// basic columns (Name→Size→Type→Modified→Created→Status→Zone→Tags→the 6 metadata columns)", with
/// the automatic-axis Location column at the end.
/// When adding a column, add one [`ColumnDef`] line here.
static BUILTIN_COLUMNS: &[ColumnDef] = &[
    ColumnDef {
        id: NAME,
        label_key: "label-col-name",
        default_width: 240,
        right_aligned: false,
        sort_role: Some(SortRole::Name),
        value: |r| &r.name,
        toggleable: true,
        default_visible: true,
        resolved_role: None,
        // The Name column is never hidden (#1422).
        hide_priority: None,
    },
    ColumnDef {
        id: SIZE,
        label_key: "label-col-size",
        default_width: 100,
        right_aligned: true,
        sort_role: Some(SortRole::Size),
        value: |r| &r.size_text,
        toggleable: true,
        default_visible: true,
        resolved_role: None,
        hide_priority: Some(12),
    },
    ColumnDef {
        id: TYPE,
        label_key: "label-col-type",
        default_width: 120,
        right_aligned: false,
        sort_role: Some(SortRole::Type),
        value: |r| &r.type_text,
        toggleable: true,
        default_visible: true,
        resolved_role: None,
        hide_priority: Some(11),
    },
    ColumnDef {
        id: MODIFIED,
        label_key: "label-col-modified",
        default_width: 152,
        right_aligned: false,
        sort_role: Some(SortRole::ModifiedTime),
        value: |r| &r.modified_text,
        toggleable: true,
        default_visible: true,
        resolved_role: None,
        hide_priority: Some(13),
    },
    ColumnDef {
        id: CREATED,
        label_key: "label-col-created",
        // The same format as the modified time (`%Y/%m/%d %H:%M`), so the same width suffices.
        default_width: 152,
        right_aligned: false,
        sort_role: Some(SortRole::CreatedTime),
        value: |r| &r.created_text,
        toggleable: true,
        // Not shown by default. Explorer / Files also hide "Created" by default, and since there
        // are FSes that cannot supply it (it only ever becomes `----` on S3, SFTP/FTP, archives
        // and Dropbox), there is little value in making it a default.
        default_visible: false,
        // The value can be derived synchronously from the enumeration result (`FileItem.created`).
        // It does not go through the asynchronous resolution route.
        resolved_role: None,
        hide_priority: Some(10),
    },
    ColumnDef {
        id: STATUS,
        label_key: "label-col-status",
        // Keep the longest label from being cut off at the default width. The ja
        // `このデバイスで常に使用可能` is 13 full-width characters (about 165px measured, converted
        // to 96dpi), and the en "Always available on this device" is 31 characters, about 195px.
        // A cell subtracts `CELL_PADDING` on both sides (4px each), so the default width is set
        // with some margin over these.
        default_width: 224,
        right_aligned: false,
        // Not sortable. The value arrives later through asynchronous resolution, so rows that are
        // still unresolved at the moment of the click would be mixed in.
        sort_role: None,
        // The value cannot be derived from `ItemRoles`. Drawing looks it up from the resolved side
        // table (`resolved_role`).
        value: |_| "",
        toggleable: true,
        // Not shown by default because the shell property store is opened for every item (#1105).
        default_visible: false,
        resolved_role: Some(RoleKind::SyncStatus),
        hide_priority: Some(8),
    },
    ColumnDef {
        id: ZONE,
        label_key: "label-col-zone",
        // Keep the longest label from being cut off at the default width. The ja
        // `ローカル イントラネット` is 12 characters (about 150px measured, converted to 96dpi), and
        // the en "Restricted sites" is 16 characters, about 100px. A cell subtracts `CELL_PADDING`
        // on both sides (4px each), so the default width is set with some margin over these.
        default_width: 160,
        right_aligned: false,
        // Not sortable. The value arrives later through asynchronous resolution, so rows that are
        // still unresolved at the moment of the click would be mixed in.
        sort_role: None,
        // The value cannot be derived from `ItemRoles`. Drawing looks it up from the resolved side
        // table (`resolved_role`).
        value: |_| "",
        toggleable: true,
        // Not shown by default because the Zone.Identifier stream is opened for every item (#1373).
        default_visible: false,
        resolved_role: Some(RoleKind::ZoneId),
        hide_priority: Some(7),
    },
    ColumnDef {
        id: TAGS,
        label_key: "label-col-tags",
        default_width: 160,
        right_aligned: false,
        // Not sortable. The value is "a string chaining the attached tag names in definition
        // order", and sorting it in dictionary order gives no meaningful order (among rows with the
        // same first tag, they would be ordered by the second tag name). Viewing things grouped by
        // tag is the job of the aggregated view (#1318).
        sort_role: None,
        value: |r| &r.tags_text,
        toggleable: true,
        // Not shown by default because it would only be an empty column for a user who uses no
        // tags at all.
        default_visible: false,
        // The value can be derived synchronously (the tag store is in memory). It does not go
        // through the asynchronous resolution route.
        resolved_role: None,
        hide_priority: Some(9),
    },
    ColumnDef {
        id: DATE_TAKEN,
        label_key: "label-col-date-taken",
        default_width: 152,
        right_aligned: false,
        // Can be sorted by the metadata value (#1385). An item with no value goes last in both
        // ascending and descending order, and sorting reads every unscanned file of the folder
        // being shown (`MetadataSortController`).
        sort_role: Some(SortRole::Metadata(MetadataField::DateTaken)),
        // The value cannot be derived from `ItemRoles`. Drawing looks it up from the resolved side
        // table (`resolved_role`).
        value: |_| "",
        toggleable: true,
        // Not shown by default because a property handler reads the file body for every item
        // (#1385).
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(6),
    },
    ColumnDef {
        id: DIMENSIONS,
        label_key: "label-col-dimensions",
        default_width: 110,
        right_aligned: false,
        // Can be sorted by the metadata value (#1385). An item with no value goes last in both
        // ascending and descending order, and sorting reads every unscanned file of the folder
        // being shown (`MetadataSortController`).
        sort_role: Some(SortRole::Metadata(MetadataField::Dimensions)),
        // The value cannot be derived from `ItemRoles`. Drawing looks it up from the resolved side
        // table (`resolved_role`).
        value: |_| "",
        toggleable: true,
        // Not shown by default because a property handler reads the file body for every item
        // (#1385).
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(5),
    },
    ColumnDef {
        id: TITLE,
        label_key: "label-col-title",
        default_width: 200,
        right_aligned: false,
        // Can be sorted by the metadata value (#1385). An item with no value goes last in both
        // ascending and descending order, and sorting reads every unscanned file of the folder
        // being shown (`MetadataSortController`).
        sort_role: Some(SortRole::Metadata(MetadataField::Title)),
        // The value cannot be derived from `ItemRoles`. Drawing looks it up from the resolved side
        // table (`resolved_role`).
        value: |_| "",
        toggleable: true,
        // Not shown by default because a property handler reads the file body for every item
        // (#1385).
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(4),
    },
    ColumnDef {
        id: ARTIST,
        label_key: "label-col-artist",
        default_width: 160,
        right_aligned: false,
        // Can be sorted by the metadata value (#1385). An item with no value goes last in both
        // ascending and descending order, and sorting reads every unscanned file of the folder
        // being shown (`MetadataSortController`).
        sort_role: Some(SortRole::Metadata(MetadataField::Artist)),
        // The value cannot be derived from `ItemRoles`. Drawing looks it up from the resolved side
        // table (`resolved_role`).
        value: |_| "",
        toggleable: true,
        // Not shown by default because a property handler reads the file body for every item
        // (#1385).
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(3),
    },
    ColumnDef {
        id: ALBUM,
        label_key: "label-col-album",
        default_width: 160,
        right_aligned: false,
        // Can be sorted by the metadata value (#1385). An item with no value goes last in both
        // ascending and descending order, and sorting reads every unscanned file of the folder
        // being shown (`MetadataSortController`).
        sort_role: Some(SortRole::Metadata(MetadataField::Album)),
        // The value cannot be derived from `ItemRoles`. Drawing looks it up from the resolved side
        // table (`resolved_role`).
        value: |_| "",
        toggleable: true,
        // Not shown by default because a property handler reads the file body for every item
        // (#1385).
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(2),
    },
    ColumnDef {
        id: PAGES,
        label_key: "label-col-pages",
        default_width: 80,
        right_aligned: true,
        // Can be sorted by the metadata value (#1385). An item with no value goes last in both
        // ascending and descending order, and sorting reads every unscanned file of the folder
        // being shown (`MetadataSortController`).
        sort_role: Some(SortRole::Metadata(MetadataField::PageCount)),
        // The value cannot be derived from `ItemRoles`. Drawing looks it up from the resolved side
        // table (`resolved_role`).
        value: |_| "",
        toggleable: true,
        // Not shown by default because a property handler reads the file body for every item
        // (#1385).
        default_visible: false,
        resolved_role: Some(RoleKind::Metadata),
        hide_priority: Some(1),
    },
    ColumnDef {
        id: LOCATION,
        label_key: "label-col-location",
        default_width: 260,
        right_aligned: false,
        sort_role: None,
        value: |r| &r.location_text,
        toggleable: false,
        // A separate axis that appears automatically only in search results. Outside the visible
        // column set (#836).
        default_visible: false,
        resolved_role: None,
        hide_priority: Some(14),
    },
];

/// The order in which columns are hidden when there is not enough width (#1422). The smaller the
/// value, the earlier it is hidden. `None` is for a column that is never hidden (the Name column)
/// and for an unknown ID. The priority of keeping is Name > Location > Modified > Size > Type >
/// Created > Tags > Status > Zone > Date taken > Dimensions > Title > Artist > Album > Pages
/// (#1385. The metadata columns are hidden by default, and a user who showed them can let them go
/// first in a narrow pane).
pub fn hide_priority(id: ColumnId) -> Option<u8> {
    column_def(id).and_then(|d| d.hide_priority)
}

/// Looks up a column definition by ID. `None` for an unknown ID.
pub fn column_def(id: ColumnId) -> Option<&'static ColumnDef> {
    BUILTIN_COLUMNS.iter().find(|d| d.id == id)
}

/// Toggleable column ↔ the command id of the header's column selection menu (#836 / #1105 /
/// #1317).
///
/// The header menu is not yet driven by the registry, and its items are lined up by hand per
/// column (the "not supported" of #887). **Setting `toggleable: true` alone does not make a
/// column showable** — without a menu item and a command branch, the user can never show that
/// column. The correspondence is gathered in this one place, and
/// `every_toggleable_column_has_a_menu_command` turns a gap red.
///
/// The menu-building side (`main_window_actions`) looks up this table to build the items. The
/// command branch (`command_handler::view`) stays individual because `dispatch_commands!`
/// requires literal ids, but a gap there is caught by `every_command_id_reaches_a_handler`.
pub fn toggle_command_id(id: ColumnId) -> Option<usize> {
    use crate::presentation::components::menu;
    match id {
        NAME => Some(menu::IDM_VIEW_COL_NAME),
        SIZE => Some(menu::IDM_VIEW_COL_SIZE),
        TYPE => Some(menu::IDM_VIEW_COL_TYPE),
        MODIFIED => Some(menu::IDM_VIEW_COL_MODIFIED),
        CREATED => Some(menu::IDM_VIEW_COL_CREATED),
        STATUS => Some(menu::IDM_VIEW_COL_STATUS),
        ZONE => Some(menu::IDM_VIEW_COL_ZONE),
        TAGS => Some(menu::IDM_VIEW_COL_TAGS),
        DATE_TAKEN => Some(menu::IDM_VIEW_COL_DATE_TAKEN),
        DIMENSIONS => Some(menu::IDM_VIEW_COL_DIMENSIONS),
        TITLE => Some(menu::IDM_VIEW_COL_TITLE),
        ARTIST => Some(menu::IDM_VIEW_COL_ARTIST),
        ALBUM => Some(menu::IDM_VIEW_COL_ALBUM),
        PAGES => Some(menu::IDM_VIEW_COL_PAGES),
        _ => None,
    }
}

/// Restores a column ID from a config string (the inverse of [`ColumnId::as_str`]). `None` for an
/// unknown string.
pub fn column_by_config_str(s: &str) -> Option<ColumnId> {
    BUILTIN_COLUMNS.iter().find(|d| d.id.0 == s).map(|d| d.id)
}

/// The position within the registry. `None` for an unknown ID.
///
/// Used to fold "which columns are lined up now, in what order" into a small value (the identity
/// check of the column elements exposed to assistive technology, #1223). Comparing string IDs
/// as they are would need allocation, so it is reduced to an index into the fixed table.
pub fn column_index(id: ColumnId) -> Option<usize> {
    BUILTIN_COLUMNS.iter().position(|d| d.id == id)
}

/// The number of columns in the registry. Used to know the upper bound of the values
/// [`column_index`] can return.
pub fn column_count() -> usize {
    BUILTIN_COLUMNS.len()
}

/// Returns the IDs of **all** columns in the registry, in definition order.
///
/// Unlike [`toggleable_columns`], it also includes the automatically coming-and-going Location
/// column (#653). It is the control set when checking "only this column does ...", and when one
/// column is added that column automatically becomes a check target as well (with a table that
/// lists column names by hand, a new column would silently bypass the check).
pub fn all_columns() -> impl Iterator<Item = ColumnId> {
    BUILTIN_COLUMNS.iter().map(|d| d.id)
}

/// Returns the IDs of the toggleable basic columns in canonical order (#836). Name is first. It is
/// the set lined up in the header's column selection menu, and **not the default visible column
/// set** (the default is [`default_columns`]).
pub fn toggleable_columns() -> impl Iterator<Item = ColumnId> {
    BUILTIN_COLUMNS
        .iter()
        .filter(|d| d.toggleable)
        .map(|d| d.id)
}

/// Returns, in canonical order, the columns shown first in a folder with no saved settings
/// (#1105).
///
/// The set of [`toggleable_columns`] minus the columns whose `default_visible` is false (the
/// "Status" column). Toggleability and default display are separated so that a column involving
/// I/O for every item can be made "showable but not shown by default".
pub fn default_columns() -> impl Iterator<Item = ColumnId> {
    BUILTIN_COLUMNS
        .iter()
        .filter(|d| d.toggleable && d.default_visible)
        .map(|d| d.id)
}

/// Whether the value of this column is filled by asynchronous role resolution (#1105). With
/// `Some(kind)`, drawing looks it up from the view's resolved side table, and `kind` is submitted
/// only while the column is visible.
pub fn resolved_role(id: ColumnId) -> Option<RoleKind> {
    column_def(id).and_then(|d| d.resolved_role)
}

/// The correspondence between the metadata columns (#1385) and the [`MetadataField`] each
/// represents. The single source for the side that distributes the resolution result of
/// `RoleKind::Metadata` to the 6 columns (`handle_role_resolved`) and for [`metadata_field`].
pub const METADATA_COLUMNS: [(ColumnId, MetadataField); 6] = [
    (DATE_TAKEN, MetadataField::DateTaken),
    (DIMENSIONS, MetadataField::Dimensions),
    (TITLE, MetadataField::Title),
    (ARTIST, MetadataField::Artist),
    (ALBUM, MetadataField::Album),
    (PAGES, MetadataField::PageCount),
];

/// For a metadata column, the field it represents. `None` otherwise.
pub fn metadata_field(id: ColumnId) -> Option<MetadataField> {
    METADATA_COLUMNS
        .iter()
        .find(|(c, _)| *c == id)
        .map(|(_, f)| *f)
}

/// The column ID corresponding to a sort role (used to decide the position of the sort indicator,
/// #540). `None` if there is none.
pub fn column_for_sort_role(role: SortRole) -> Option<ColumnId> {
    BUILTIN_COLUMNS
        .iter()
        .find(|d| d.sort_role == Some(role))
        .map(|d| d.id)
}

/// The localized header label of a column. For an unknown ID, returns the ID string as is.
///
/// Because the label is held as **data** (`label_key`), it uses the dynamically resolving
/// [`tr`](crate::infrastructure::i18n::tr) rather than the `fl!` macro (literals only, key
/// existence checked at compile time). As a trade-off, a typo or omission in `label_key` still
/// builds, and the ID string is shown as is at run time. When adding a column, always add the
/// corresponding key to `assets/i18n/{en,ja}/nextfiler.ftl`.
pub fn column_label(id: ColumnId) -> String {
    match column_def(id) {
        Some(d) => crate::infrastructure::i18n::tr(d.label_key),
        None => id.0.to_string(),
    }
}

/// Takes out the cell text of this column from the row data [`ItemRoles`]. An empty string for an
/// unknown ID.
pub fn cell_text(id: ColumnId, roles: &ItemRoles) -> &str {
    match column_def(id) {
        Some(d) => (d.value)(roles),
        None => "",
    }
}

/// The click sort role of a column (#540). `None` for a column that does not support sorting (the
/// Location column #653, the Status column #1105) and for an unknown ID.
pub fn sort_role(id: ColumnId) -> Option<SortRole> {
    column_def(id).and_then(|d| d.sort_role)
}

/// The default width of a column (96dpi logical px). An unknown ID falls back to a wide default
/// equivalent to the Name column.
pub fn default_width(id: ColumnId) -> i32 {
    column_def(id).map(|d| d.default_width).unwrap_or(240)
}

/// The right-alignment attribute of a column's text. Left-aligned for an unknown ID.
pub fn right_aligned(id: ColumnId) -> bool {
    column_def(id).map(|d| d.right_aligned).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_hideable_column_has_a_priority_except_name() {
        let mut seen = std::collections::HashSet::new();
        for id in all_columns() {
            let p = hide_priority(id);
            if id == NAME {
                assert_eq!(p, None, "the Name column is never hidden");
            } else {
                let p = p.unwrap_or_else(|| panic!("{} has no hide_priority", id.as_str()));
                assert!(
                    seen.insert(p),
                    "priority {p} of {} is duplicated",
                    id.as_str()
                );
            }
        }
    }

    #[test]
    fn hide_priority_orders_metadata_first_zone_next_and_location_last() {
        let p = |id| hide_priority(id).unwrap();
        // The metadata columns (#1385) are hidden first. Among them: Pages < Album < Artist <
        // Title < Dimensions < Date taken.
        assert!(p(PAGES) < p(ALBUM) && p(ALBUM) < p(ARTIST) && p(ARTIST) < p(TITLE));
        assert!(p(TITLE) < p(DIMENSIONS) && p(DIMENSIONS) < p(DATE_TAKEN));
        assert!(p(DATE_TAKEN) < p(ZONE));
        assert!(p(ZONE) < p(STATUS) && p(STATUS) < p(TAGS) && p(TAGS) < p(CREATED));
        assert!(p(CREATED) < p(TYPE) && p(TYPE) < p(SIZE) && p(SIZE) < p(MODIFIED));
        assert!(p(MODIFIED) < p(LOCATION));
    }

    #[test]
    fn config_str_roundtrips_all_builtins() {
        // Every built-in column round-trips through as_str → column_by_config_str (stability of
        // config persistence).
        for id in [
            NAME, SIZE, TYPE, MODIFIED, CREATED, STATUS, ZONE, TAGS, DATE_TAKEN, DIMENSIONS, TITLE,
            ARTIST, ALBUM, PAGES, LOCATION,
        ] {
            assert_eq!(column_by_config_str(id.as_str()), Some(id));
        }
        // Pin the stable string values (changing them makes existing configs unreadable).
        assert_eq!(NAME.as_str(), "name");
        assert_eq!(MODIFIED.as_str(), "modified");
        assert_eq!(CREATED.as_str(), "created");
        assert_eq!(STATUS.as_str(), "status");
        assert_eq!(ZONE.as_str(), "zone");
        // The config strings of the metadata columns (#1385) are pinned too.
        assert_eq!(DATE_TAKEN.as_str(), "date_taken");
        assert_eq!(DIMENSIONS.as_str(), "dimensions");
        assert_eq!(TITLE.as_str(), "title");
        assert_eq!(ARTIST.as_str(), "artist");
        assert_eq!(ALBUM.as_str(), "album");
        assert_eq!(PAGES.as_str(), "pages");
        assert_eq!(LOCATION.as_str(), "location");
        // Unknown, empty and capitalized strings give None.
        assert_eq!(column_by_config_str("bogus"), None);
        assert_eq!(column_by_config_str(""), None);
        assert_eq!(column_by_config_str("Name"), None);
    }

    #[test]
    fn column_index_is_unique_and_bounded_by_the_registry() {
        let ids = [
            NAME, SIZE, TYPE, MODIFIED, CREATED, STATUS, ZONE, TAGS, DATE_TAKEN, DIMENSIONS, TITLE,
            ARTIST, ALBUM, PAGES, LOCATION,
        ];
        let mut seen = Vec::new();
        for id in ids {
            let index = column_index(id).expect("a built-in column can always be looked up");
            assert!(
                index < column_count(),
                "the index of {id:?} is out of range"
            );
            assert!(
                !seen.contains(&index),
                "the index of {id:?} collides with another"
            );
            seen.push(index);
        }
        // Every column is enumerated (when a column is added to the registry, add it to this test
        // too).
        assert_eq!(seen.len(), column_count());
        assert_eq!(column_index(ColumnId("bogus")), None);
    }

    /// A toggleable column always has a menu command id (#1317).
    ///
    /// Setting `toggleable: true` alone does not make a column showable — without a header menu
    /// item and a command branch, the user can never show that column. If one were satisfied with
    /// just adding a line to the registry, "columns that are defined but cannot be shown" would
    /// silently increase, so this turns it red.
    #[test]
    fn every_toggleable_column_has_a_menu_command() {
        let mut seen = Vec::new();
        for id in toggleable_columns() {
            let cmd =
                toggle_command_id(id).unwrap_or_else(|| panic!("{id:?} has no menu command id"));
            assert!(
                !seen.contains(&cmd),
                "the command id of {id:?} collides with another column"
            );
            seen.push(cmd);
        }
        // A column that cannot be toggled (the Location column) has no command.
        assert_eq!(toggle_command_id(LOCATION), None);
        assert_eq!(toggle_command_id(ColumnId("bogus")), None);
    }

    #[test]
    fn toggleable_columns_are_canonical_base_set() {
        // The toggleable columns are in the canonical order Name→Size→Type→Modified→Created→
        // Status→Zone→Tags→the 6 metadata columns, and exclude the Location column (#836 / #653 /
        // #1317 / #1500 / #1373 / #1385).
        let cols: Vec<ColumnId> = toggleable_columns().collect();
        assert_eq!(
            cols,
            vec![
                NAME, SIZE, TYPE, MODIFIED, CREATED, STATUS, ZONE, TAGS, DATE_TAKEN, DIMENSIONS,
                TITLE, ARTIST, ALBUM, PAGES
            ]
        );
        assert!(!cols.contains(&LOCATION));
    }

    /// The default display is narrower than the toggleable columns. The "Status" column (#1105)
    /// involves I/O for every item, the "Zone" column (#1373) likewise involves I/O for every
    /// item, the "Tags" column (#1317) would only be an empty column if no tags are used, and the
    /// "Created" column (#1500) is supplied by only a limited set of FSes, so they are lined up in
    /// the menu but not shown at first.
    #[test]
    fn default_columns_exclude_the_optional_columns() {
        let defaults: Vec<ColumnId> = default_columns().collect();
        assert_eq!(defaults, vec![NAME, SIZE, TYPE, MODIFIED]);
        let toggleable: Vec<ColumnId> = toggleable_columns().collect();
        for hidden in [
            CREATED, STATUS, ZONE, TAGS, DATE_TAKEN, DIMENSIONS, TITLE, ARTIST, ALBUM, PAGES,
        ] {
            assert!(toggleable.contains(&hidden), "{hidden:?}");
            assert!(!defaults.contains(&hidden), "{hidden:?}");
        }
        // The default set is a subset of the toggleable columns and also keeps the canonical order.
        assert!(defaults.iter().all(|c| toggleable.contains(c)));
    }

    /// The columns resolved asynchronously are only "Status", "Zone" and the 6 metadata columns.
    /// The other columns get their values synchronously from `ItemRoles`.
    #[test]
    fn only_the_status_zone_and_metadata_columns_are_resolved_asynchronously() {
        assert_eq!(resolved_role(STATUS), Some(RoleKind::SyncStatus));
        assert_eq!(resolved_role(ZONE), Some(RoleKind::ZoneId));
        for (id, _) in METADATA_COLUMNS {
            assert_eq!(resolved_role(id), Some(RoleKind::Metadata), "{id:?}");
        }
        // Tags (#1317) have their source outside the FS, but the value can be obtained
        // synchronously from the in-memory store (`RowDecorator` fills it into `ItemRoles`), so
        // they do not go through the asynchronous resolution route.
        for id in [NAME, SIZE, TYPE, MODIFIED, CREATED, TAGS, LOCATION] {
            assert_eq!(resolved_role(id), None, "{id:?}");
        }
    }

    /// The "Zone" column is hidden by default, is among the toggleable columns, and has an
    /// asynchronous resolution role (#1373).
    #[test]
    fn zone_column_is_toggleable_hidden_by_default_and_resolved_asynchronously() {
        assert_eq!(resolved_role(ZONE), Some(RoleKind::ZoneId));
        assert!(!default_columns().collect::<Vec<_>>().contains(&ZONE));
        assert!(toggleable_columns().collect::<Vec<_>>().contains(&ZONE));
    }

    /// A column resolved asynchronously does not use `value`. It must be an empty string so that
    /// row data is not looked up by mistake.
    #[test]
    fn resolved_columns_supply_no_synchronous_text() {
        let roles = ItemRoles {
            name: "a.txt".into(),
            size_text: "1,234".into(),
            ..Default::default()
        };
        assert_eq!(cell_text(STATUS, &roles), "");
        assert_eq!(cell_text(ZONE, &roles), "");
        for (id, _) in METADATA_COLUMNS {
            assert_eq!(cell_text(id, &roles), "", "{id:?}");
        }
    }

    /// The table of metadata columns (#1385): each of the 6 columns corresponds to a different
    /// field, and together they cover every kind of field. Only the page count is right-aligned.
    #[test]
    fn metadata_columns_map_one_to_one_onto_fields() {
        let mut fields: Vec<MetadataField> = METADATA_COLUMNS.iter().map(|(_, f)| *f).collect();
        fields.sort_by_key(|f| MetadataField::ALL.iter().position(|a| a == f));
        assert_eq!(fields, MetadataField::ALL.to_vec());
        for (id, field) in METADATA_COLUMNS {
            assert_eq!(metadata_field(id), Some(field));
            let def = column_def(id).expect("registered");
            assert_eq!(def.right_aligned, id == PAGES, "{id:?}");
            assert_eq!(def.sort_role, Some(SortRole::Metadata(field)), "{id:?}");
        }
        assert_eq!(metadata_field(NAME), None);
        assert_eq!(metadata_field(ZONE), None);
    }

    /// The label keys of the 6 columns are defined in both the en and ja ftl (#1385). Labels use
    /// dynamic key resolution (`tr`), and the test's i18n loader is uninitialized, i.e. it returns
    /// the ID as is, so a missing key cannot be detected from the resolved result. Look at the ftl
    /// body directly.
    #[test]
    fn metadata_column_labels_exist_in_both_catalogs() {
        const EN: &str = include_str!("../../../assets/i18n/en/nextfiler.ftl");
        const JA: &str = include_str!("../../../assets/i18n/ja/nextfiler.ftl");
        for (id, _) in METADATA_COLUMNS {
            let key = column_def(id).unwrap().label_key;
            for (name, catalog) in [("en", EN), ("ja", JA)] {
                assert!(
                    catalog.lines().any(|l| l.starts_with(&format!("{key} ="))),
                    "{key} is missing from {name}"
                );
            }
        }
    }

    #[test]
    fn sort_role_maps_columns_and_location_is_unsortable() {
        // The Location column (#653), the Status column (#1105), the Zone column (#1373) and the
        // Tags column (#1317) have no sort role. The other 5 columns return the corresponding
        // role. The 6 metadata columns are covered by `metadata_columns_are_sortable`.
        assert_eq!(sort_role(LOCATION), None);
        assert_eq!(sort_role(STATUS), None);
        assert_eq!(sort_role(ZONE), None);
        assert_eq!(sort_role(TAGS), None);
        assert_eq!(sort_role(NAME), Some(SortRole::Name));
        assert_eq!(sort_role(SIZE), Some(SortRole::Size));
        assert_eq!(sort_role(TYPE), Some(SortRole::Type));
        assert_eq!(sort_role(MODIFIED), Some(SortRole::ModifiedTime));
        assert_eq!(sort_role(CREATED), Some(SortRole::CreatedTime));
    }

    /// The 6 metadata columns (#1385) each have a different `SortRole::Metadata(field)`, and can
    /// be traced from the role back to the column (the position of the sort indicator, and the
    /// round trip of a header click).
    #[test]
    fn metadata_columns_are_sortable() {
        let mut roles = Vec::new();
        for (id, field) in METADATA_COLUMNS {
            let role = SortRole::Metadata(field);
            assert_eq!(sort_role(id), Some(role), "{id:?}");
            assert_eq!(column_for_sort_role(role), Some(id), "{id:?}");
            roles.push(role);
        }
        for (i, a) in roles.iter().enumerate() {
            for b in &roles[i + 1..] {
                assert_ne!(a, b, "a different role per column");
            }
        }
    }

    #[test]
    fn column_for_sort_role_is_inverse_of_sort_role() {
        for role in [
            SortRole::Name,
            SortRole::Size,
            SortRole::Type,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
        ] {
            let id = column_for_sort_role(role).expect("every sort role maps to a column");
            assert_eq!(sort_role(id), Some(role));
        }
    }

    #[test]
    fn cell_text_pulls_each_columns_value() {
        let roles = ItemRoles {
            name: "a.txt".into(),
            size_text: "1,234".into(),
            type_text: "TXT".into(),
            modified_text: "2026/05/30 12:00".into(),
            created_text: "2026/01/02 09:30".into(),
            location_text: "reports\\2024".into(),
            ..Default::default()
        };
        assert_eq!(cell_text(NAME, &roles), "a.txt");
        assert_eq!(cell_text(SIZE, &roles), "1,234");
        assert_eq!(cell_text(TYPE, &roles), "TXT");
        assert_eq!(cell_text(MODIFIED, &roles), "2026/05/30 12:00");
        // It must not be mixed up with the modified time (the format is the same, so the values
        // are made different to tell them apart).
        assert_eq!(cell_text(CREATED, &roles), "2026/01/02 09:30");
        assert_eq!(cell_text(LOCATION, &roles), "reports\\2024");
    }

    #[test]
    fn default_width_and_alignment_from_registry() {
        assert_eq!(default_width(NAME), 240);
        assert_eq!(default_width(SIZE), 100);
        assert!(right_aligned(SIZE));
        assert!(!right_aligned(NAME));
    }
}
