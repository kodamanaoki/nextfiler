//! Bucket computation and group-boundary construction for group display (#880).
//!
//! Takes the display order (the `order` of [`FileItemModel`](super::FileItemModel) -> the
//! immediate-filter projection) as input, distributes each item into a bucket per [`SortRole`], and
//! returns the visible index list reordered into **runs contiguous per bucket** together with the
//! list of those runs ([`GroupSpan`]).
//!
//! Key points of the design:
//!
//! - **The sort body (`key_cmp` / `order`) is not touched.** `order` has the invariant "already
//!   sorted by the current sort role", and the binary search of differential insertion
//!   ([`FileItemModel::insert_item`](super::FileItemModel::insert_item)) and the background sort
//!   (#540) depend on it. Grouping is done as a **stable redistribution** after that stage, so the
//!   order within a group keeps the original sort order as it is.
//! - **`..` (`ParentDir`) belongs to no group.** It is always left at the head as a single row at
//!   visible index 0. The convention that excludes `..` from being checked
//!   (`controller::is_protected`) judges by "index 0 and the name is `..`", so breaking this would
//!   make `..` checkable.
//! - **The bucket order is defined ascending, and for a descending sort the order of the groups is
//!   reversed as a whole.** Otherwise we would get a non-monotonic order such as "the group
//!   headings go A->Z but the contents go Z->A".
//! - **The no-value group of metadata (#2570) is placed at the end in both ascending and descending
//!   order.** To match the sort, which places no-value at the end in both directions (#1385), after
//!   reversing the order of the groups for descending only the group of [`METADATA_ORDER_NONE`] is
//!   put back at the end. Whether a value exists is decided **per field**.
//! - **[`GroupKey`] is locale-independent** (the order number and lowercase text), and only the
//!   display label is locale-dependent. The collapsed state is identified by the key, so switching
//!   the language keeps the groups collapsed.

use super::SortRole;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::item_metadata::{MetadataField, MetadataSortValues};
use chrono::{DateTime, Datelike, Duration, Local};
use std::collections::HashSet;
use std::time::SystemTime;

/// The stable key of a group. Responsible for identifying the collapsed state and for the order of
/// groups relative to each other.
///
/// `order` is the ascending position of the bucket (smaller is earlier), and `text` is the
/// locale-independent lowercase text that subdivides within the same `order` (the first letter of a
/// name, an extension). The display label ([`GroupSpan::label`]) is locale-dependent and so is not
/// included in the key.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupKey {
    /// The ascending position of the bucket.
    pub order: u32,
    /// The subdivision key within the same `order` (lowercase, locale-independent). An empty string
    /// for buckets that need none.
    pub text: String,
}

impl GroupKey {
    fn new(order: u32, text: impl Into<String>) -> Self {
        Self {
            order,
            text: text.into(),
        }
    }

    /// Buckets that have no subdivision key (date bands, size bands).
    fn plain(order: u32) -> Self {
        Self::new(order, "")
    }
}

/// The visible information of one group. The view (`Layouter` / `renderer`) uses it for geometry
/// and header drawing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupSpan {
    /// The stable key. Identifies the target of the collapse toggle.
    pub key: GroupKey,
    /// The display label (formatted, locale-dependent text).
    pub label: String,
    /// The total number of items that belong to this group. The count shown in the header, even
    /// while collapsed, is this one.
    pub total: usize,
    /// Whether it is collapsed. When `true`, the items of this group do not appear in the visible
    /// index list.
    pub collapsed: bool,
}

impl GroupSpan {
    /// The number of items that appear in the visible index list (0 while collapsed).
    pub fn visible_len(&self) -> usize {
        if self.collapsed { 0 } else { self.total }
    }
}

/// The bucket order of the name group (ascending). Matches the character order of `name_lower`
/// (symbols < digits < Latin letters < kana/kanji) so that the order of the groups and the order
/// within a group do not contradict each other.
const NAME_ORDER_SYMBOL: u32 = 0;
const NAME_ORDER_DIGIT: u32 = 1;
const NAME_ORDER_ASCII_ALPHA: u32 = 2;
const NAME_ORDER_OTHER: u32 = 3;

/// The bucket order of the kind group (ascending). Directories first, then the extension (none
/// first). The same order as `key_cmp` sorting by `None` < `Some` of `ext_lower`.
const TYPE_ORDER_DIR: u32 = 0;
const TYPE_ORDER_FILE: u32 = 1;

/// The bucket order of the date group (**ascending = oldest first**). For a descending sort the
/// caller reverses it as a whole.
const DATE_ORDER_UNKNOWN: u32 = 0;
const DATE_ORDER_OLDER: u32 = 1;
const DATE_ORDER_THIS_YEAR: u32 = 2;
const DATE_ORDER_THIS_MONTH: u32 = 3;
const DATE_ORDER_LAST_WEEK: u32 = 4;
const DATE_ORDER_THIS_WEEK: u32 = 5;
const DATE_ORDER_YESTERDAY: u32 = 6;
const DATE_ORDER_TODAY: u32 = 7;

/// The bucket order of the size group (ascending = smallest first). Directories have no size and
/// form a separate slot.
const SIZE_ORDER_FOLDER: u32 = 0;
const SIZE_ORDER_EMPTY: u32 = 1;
const SIZE_ORDER_SMALL: u32 = 2;
const SIZE_ORDER_MEDIUM: u32 = 3;
const SIZE_ORDER_LARGE: u32 = 4;
const SIZE_ORDER_HUGE: u32 = 5;

/// The boundaries of the size bands (bytes). The upper limit is exclusive.
const SIZE_SMALL_MAX: u64 = 1024 * 1024; // 1 MiB
const SIZE_MEDIUM_MAX: u64 = 128 * 1024 * 1024; // 128 MiB
const SIZE_LARGE_MAX: u64 = 1024 * 1024 * 1024; // 1 GiB

/// The bucket order of the metadata group. Groups that have a value start at 0 (artist and album
/// all use [`METADATA_ORDER_VALUE`] with `text` subdividing), and no-value is always
/// [`METADATA_ORDER_NONE`] at the end. Folders use [`METADATA_ORDER_FOLDER`], which is at the head
/// in both ascending and descending order ([`group_items`] pins it).
const METADATA_ORDER_VALUE: u32 = 0;
const METADATA_ORDER_FOLDER: u32 = u32::MAX - 1;
const METADATA_ORDER_NONE: u32 = u32::MAX;

/// The bucket order of the image-size band (ascending = smallest first).
const DIMENSIONS_ORDER_SMALL: u32 = 0;
const DIMENSIONS_ORDER_MEDIUM: u32 = 1;
const DIMENSIONS_ORDER_LARGE: u32 = 2;
const DIMENSIONS_ORDER_HUGE: u32 = 3;

/// The boundaries of the image-size bands (pixel count = width x height). The upper limit is
/// **inclusive** (exactly 1920x1080 is "Medium").
const DIMENSIONS_SMALL_MAX: u64 = 640 * 480; // VGA
const DIMENSIONS_MEDIUM_MAX: u64 = 1920 * 1080; // Full HD
const DIMENSIONS_LARGE_MAX: u64 = 3840 * 2160; // 4K

/// The bucket order of the page-count band (ascending = fewest first).
const PAGES_ORDER_ONE: u32 = 0;
const PAGES_ORDER_FEW: u32 = 1;
const PAGES_ORDER_MANY: u32 = 2;
const PAGES_ORDER_LOTS: u32 = 3;

/// The boundaries of the page-count bands. The upper limit is inclusive (exactly 10 pages is "2–10
/// pages").
const PAGES_FEW_MAX: u32 = 10;
const PAGES_MANY_MAX: u32 = 100;

/// Returns the stable key of the group that `item` belongs to. `..` (`ParentDir`) belongs to no
/// group, so it gives `None`. `now` is the reference time of the date buckets, and the caller
/// captures it only once and passes it to all items (if the current time were taken for each item,
/// the moment it crossed a boundary (midnight) the items would split into "Today" and "Yesterday"
/// within the same rebuild).
///
/// `metadata` is looked at only for the metadata role (#2570). A folder gets its dedicated group
/// ([`METADATA_ORDER_FOLDER`]). A file whose `metadata` is `None` (not scanned, or scanned with no
/// value) or that has no value in that field gets the dedicated no-value group
/// ([`METADATA_ORDER_NONE`]).
pub(crate) fn group_key_of(
    item: &FileItem,
    metadata: Option<&MetadataSortValues>,
    role: SortRole,
    now: DateTime<Local>,
) -> Option<GroupKey> {
    if item.file_type == FileType::ParentDir {
        return None;
    }
    Some(match role {
        SortRole::Name => name_key(&item.name),
        SortRole::Type => type_key(item),
        SortRole::ModifiedTime => GroupKey::plain(date_order(item.last_modified, now)),
        SortRole::CreatedTime => GroupKey::plain(date_order(item.created, now)),
        SortRole::Size => GroupKey::plain(size_order(item)),
        // A folder has no value, but it is not mixed into "no value"; it is placed at the head in a
        // dedicated group (matching the sort's directories-first and the folder slot of size).
        SortRole::Metadata(_) if item.file_type.is_dir() => GroupKey::plain(METADATA_ORDER_FOLDER),
        SortRole::Metadata(field) => metadata_key(field, metadata, now),
    })
}

/// The bucket by metadata (#2570). Whether a value exists is looked at **per field**.
fn metadata_key(
    field: MetadataField,
    metadata: Option<&MetadataSortValues>,
    now: DateTime<Local>,
) -> GroupKey {
    // 0 pages (a broken or empty document) is treated as no value. Putting it in the "1 page" band
    // would make the heading false.
    let Some(values) = metadata
        .filter(|m| m.has(field))
        .filter(|m| field != MetadataField::PageCount || m.meta.page_count != Some(0))
    else {
        return GroupKey::plain(METADATA_ORDER_NONE);
    };
    match field {
        MetadataField::DateTaken => GroupKey::plain(date_order(values.meta.date_taken, now)),
        MetadataField::Title => name_key(values.lowered_text(field).unwrap_or_default()),
        MetadataField::Artist | MetadataField::Album => GroupKey::new(
            METADATA_ORDER_VALUE,
            values.lowered_text(field).unwrap_or_default(),
        ),
        MetadataField::Dimensions => {
            let px = u64::from(values.meta.width.unwrap_or(0))
                * u64::from(values.meta.height.unwrap_or(0));
            GroupKey::plain(match px {
                n if n <= DIMENSIONS_SMALL_MAX => DIMENSIONS_ORDER_SMALL,
                n if n <= DIMENSIONS_MEDIUM_MAX => DIMENSIONS_ORDER_MEDIUM,
                n if n <= DIMENSIONS_LARGE_MAX => DIMENSIONS_ORDER_LARGE,
                _ => DIMENSIONS_ORDER_HUGE,
            })
        }
        MetadataField::PageCount => GroupKey::plain(match values.meta.page_count.unwrap_or(0) {
            1 => PAGES_ORDER_ONE,
            n if n <= PAGES_FEW_MAX => PAGES_ORDER_FEW,
            n if n <= PAGES_MANY_MAX => PAGES_ORDER_MANY,
            _ => PAGES_ORDER_LOTS,
        }),
    }
}

/// The bucket by the first letter of the display name. The comparison is done on the lowercased
/// character, matching the order of `name_lower`.
fn name_key(name: &str) -> GroupKey {
    // Look at only 1 character, the first letter, lowercased. Even for a character for which
    // `to_lowercase` expands into multiple characters (e.g. 'İ'), representing it by the first 1
    // character is enough.
    let Some(first) = name.chars().next() else {
        return GroupKey::new(NAME_ORDER_OTHER, "");
    };
    let lower = first.to_lowercase().next().unwrap_or(first);
    if lower.is_ascii_digit() {
        GroupKey::plain(NAME_ORDER_DIGIT)
    } else if lower.is_ascii_alphabetic() {
        GroupKey::new(NAME_ORDER_ASCII_ALPHA, lower.to_string())
    } else if lower.is_alphanumeric() {
        // Kana, kanji, non-ASCII Latin letters, and so on. The first letter itself becomes 1 group.
        GroupKey::new(NAME_ORDER_OTHER, lower.to_string())
    } else {
        GroupKey::plain(NAME_ORDER_SYMBOL)
    }
}

/// The bucket by kind (extension). Directories are an independent group with no extension.
fn type_key(item: &FileItem) -> GroupKey {
    if item.file_type.is_dir() {
        return GroupKey::plain(TYPE_ORDER_DIR);
    }
    let ext = item
        .path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    GroupKey::new(TYPE_ORDER_FILE, ext)
}

/// The bucket order by date (ascending = oldest first). Shared by the modified time (#880) and the
/// created time (#1500), so it receives the date itself rather than a `FileItem`. An item with no
/// value gets `DATE_ORDER_UNKNOWN`.
fn date_order(at: Option<SystemTime>, now: DateTime<Local>) -> u32 {
    let Some(at) = at else {
        return DATE_ORDER_UNKNOWN;
    };
    let dt: DateTime<Local> = at.into();
    let date = dt.date_naive();
    let today = now.date_naive();
    // A future date (clock skew, a broken time in an archive) is pulled into "Today".
    if date >= today {
        return DATE_ORDER_TODAY;
    }
    if today.pred_opt() == Some(date) {
        return DATE_ORDER_YESTERDAY;
    }
    // The ISO week includes the year, so "This week" and "Last week" do not get mixed even across a
    // year boundary.
    if date.iso_week() == today.iso_week() {
        return DATE_ORDER_THIS_WEEK;
    }
    if date.iso_week() == (today - Duration::days(7)).iso_week() {
        return DATE_ORDER_LAST_WEEK;
    }
    if date.year() == today.year() {
        if date.month() == today.month() {
            return DATE_ORDER_THIS_MONTH;
        }
        return DATE_ORDER_THIS_YEAR;
    }
    DATE_ORDER_OLDER
}

/// The bucket order by size (ascending = smallest first). Directories have no size and so are an
/// independent group.
fn size_order(item: &FileItem) -> u32 {
    if item.file_type.is_dir() {
        return SIZE_ORDER_FOLDER;
    }
    match item.size {
        0 => SIZE_ORDER_EMPTY,
        n if n < SIZE_SMALL_MAX => SIZE_ORDER_SMALL,
        n if n < SIZE_MEDIUM_MAX => SIZE_ORDER_MEDIUM,
        n if n < SIZE_LARGE_MAX => SIZE_ORDER_LARGE,
        _ => SIZE_ORDER_HUGE,
    }
}

/// The display label of a group (locale-dependent). `key` is locale-independent, so only here it is
/// translated.
///
/// `first` is the metadata of the first member of the group (#2570). Used so that the headings of
/// artist and album are shown in the original spelling rather than the lowercased key.
fn group_label(key: &GroupKey, role: SortRole, first: Option<&MetadataSortValues>) -> String {
    match role {
        SortRole::Name => name_label(key),
        SortRole::Metadata(field) => metadata_label(key, field, first),
        SortRole::Type => {
            if key.order == TYPE_ORDER_DIR {
                crate::fl!("file-type-dir")
            } else if key.text.is_empty() {
                crate::fl!("file-type-file-generic")
            } else {
                crate::fl!("file-type-file", ext = key.text.to_uppercase())
            }
        }
        // The date roles (modified time #880 / created time #1500) have the same bucket meaning,
        // so they share the same heading labels.
        SortRole::ModifiedTime | SortRole::CreatedTime => date_label(key),
        SortRole::Size => match key.order {
            SIZE_ORDER_FOLDER => crate::fl!("file-type-dir"),
            SIZE_ORDER_EMPTY => crate::fl!("group-size-empty"),
            SIZE_ORDER_SMALL => crate::fl!("group-size-small"),
            SIZE_ORDER_MEDIUM => crate::fl!("group-size-medium"),
            SIZE_ORDER_LARGE => crate::fl!("group-size-large"),
            _ => crate::fl!("group-size-huge"),
        },
    }
}

/// The label of the name role. The title group (#2570) follows the same rule.
fn name_label(key: &GroupKey) -> String {
    match key.order {
        NAME_ORDER_DIGIT => crate::fl!("group-name-digits"),
        NAME_ORDER_SYMBOL => crate::fl!("group-name-symbols"),
        // Latin letters and kana/kanji are the first letter itself (ASCII is shown in uppercase).
        // If empty, `Other`.
        _ if key.text.is_empty() => crate::fl!("group-name-other"),
        _ => key.text.to_uppercase(),
    }
}

/// The label of the date role. The shooting date and time (#2570) is the same bucket, so it is
/// shared.
fn date_label(key: &GroupKey) -> String {
    match key.order {
        DATE_ORDER_TODAY => crate::fl!("group-date-today"),
        DATE_ORDER_YESTERDAY => crate::fl!("group-date-yesterday"),
        DATE_ORDER_THIS_WEEK => crate::fl!("group-date-this-week"),
        DATE_ORDER_LAST_WEEK => crate::fl!("group-date-last-week"),
        DATE_ORDER_THIS_MONTH => crate::fl!("group-date-this-month"),
        DATE_ORDER_THIS_YEAR => crate::fl!("group-date-this-year"),
        DATE_ORDER_OLDER => crate::fl!("group-date-older"),
        _ => crate::fl!("group-date-unknown"),
    }
}

/// The label of the metadata role (#2570).
fn metadata_label(
    key: &GroupKey,
    field: MetadataField,
    first: Option<&MetadataSortValues>,
) -> String {
    if key.order == METADATA_ORDER_NONE {
        return crate::fl!("group-metadata-none");
    }
    if key.order == METADATA_ORDER_FOLDER {
        return crate::fl!("file-type-dir");
    }
    match field {
        MetadataField::DateTaken => date_label(key),
        MetadataField::Title => name_label(key),
        // Show the original spelling of the first member that belongs to the same key (lowercased).
        // If it cannot be taken, the key's text.
        MetadataField::Artist | MetadataField::Album => first
            .and_then(|m| m.display_text(field))
            .unwrap_or_else(|| key.text.clone()),
        MetadataField::Dimensions => match key.order {
            DIMENSIONS_ORDER_SMALL => crate::fl!("group-dimensions-small"),
            DIMENSIONS_ORDER_MEDIUM => crate::fl!("group-dimensions-medium"),
            DIMENSIONS_ORDER_LARGE => crate::fl!("group-dimensions-large"),
            _ => crate::fl!("group-dimensions-huge"),
        },
        MetadataField::PageCount => match key.order {
            PAGES_ORDER_ONE => crate::fl!("group-pages-one"),
            PAGES_ORDER_FEW => crate::fl!("group-pages-few"),
            PAGES_ORDER_MANY => crate::fl!("group-pages-many"),
            _ => crate::fl!("group-pages-lots"),
        },
    }
}

/// The result of grouping. A pair of the visible index list (`view`) and the group boundaries
/// (`groups`).
///
/// `view` is "`..` (if any) -> the items arranged in group order", and **does not include the items
/// of collapsed groups**. By removing the collapsed items from the model's visible index space, all
/// consumers that handle indexes -- selection, checking, key movement, rectangle selection and
/// incremental search -- need not see a state where "hidden indexes are mixed in".
pub(crate) struct Grouped {
    /// The visible index list (source index).
    pub view: Vec<usize>,
    /// The group boundaries. The `..` at the head of `view` is included in no group.
    pub groups: Vec<GroupSpan>,
    /// The number of non-group rows at the head of `view` (`..`). 0 or 1.
    pub leading: usize,
}

/// Stably redistributes `base` (the source index list in display order) into contiguous runs per
/// bucket.
///
/// When `descending` is true the order of the groups is reversed (the order within a group stays
/// that of `base` = the already sorted descending order is kept). The groups whose keys are in
/// `collapsed` are excluded from `view`, but remain as a [`GroupSpan`], so the header continues to
/// be drawn.
///
/// `metadata_of` returns the scanned metadata of the item from a source index (#2570. Not looked at
/// for roles other than the metadata role).
pub(crate) fn group_items<'a>(
    items: &[FileItem],
    metadata_of: impl Fn(usize) -> Option<&'a MetadataSortValues>,
    base: &[usize],
    role: SortRole,
    descending: bool,
    collapsed: &HashSet<GroupKey>,
    now: DateTime<Local>,
) -> Grouped {
    // `..` is the head row that belongs to no group. Unless it is separated here, reversing the
    // order of the groups for descending would send it to the end.
    let mut leading = Vec::new();
    let mut keyed: Vec<(GroupKey, usize)> = Vec::with_capacity(base.len());
    for &src in base {
        match group_key_of(&items[src], metadata_of(src), role, now) {
            Some(key) => keyed.push((key, src)),
            None => leading.push(src),
        }
    }

    // It is a stable sort, so the order within the same bucket stays that of `base` (= the current
    // sort order).
    keyed.sort_by(|a, b| a.0.cmp(&b.0));

    // Merge consecutive runs of the same key into 1 group.
    let mut groups: Vec<GroupSpan> = Vec::new();
    let mut members: Vec<Vec<usize>> = Vec::new();
    for (key, src) in keyed {
        match groups.last() {
            Some(last) if last.key == key => {
                let idx = groups.len() - 1;
                groups[idx].total += 1;
                members[idx].push(src);
                // For headings of the value itself (artist, album), if spellings that differ only
                // in case are mixed, the heading would flicker each time ascending/descending is
                // switched, depending on the first member. Decide on the "minimum of the original
                // spellings", which does not depend on the order.
                if let SortRole::Metadata(field @ (MetadataField::Artist | MetadataField::Album)) =
                    role
                    && let Some(text) = metadata_of(src).and_then(|m| m.display_text(field))
                    && text < groups[idx].label
                {
                    groups[idx].label = text;
                }
            }
            _ => {
                let label = group_label(&key, role, metadata_of(src));
                let collapsed = collapsed.contains(&key);
                groups.push(GroupSpan {
                    key,
                    label,
                    total: 1,
                    collapsed,
                });
                members.push(vec![src]);
            }
        }
    }

    if descending {
        groups.reverse();
        members.reverse();
    }
    // For metadata groups, pin folders at the head in both ascending and descending, and no-value
    // at the end (matching the sort's directories-first and "no-value at the end in both
    // directions"). In ascending order they are already lined up after the value groups as FOLDER
    // -> NONE in key order, so put them back regardless of direction.
    if matches!(role, SortRole::Metadata(_)) {
        if let Some(i) = groups
            .iter()
            .position(|g| g.key.order == METADATA_ORDER_FOLDER)
        {
            let g = groups.remove(i);
            let m = members.remove(i);
            groups.insert(0, g);
            members.insert(0, m);
        }
        if let Some(i) = groups
            .iter()
            .position(|g| g.key.order == METADATA_ORDER_NONE)
        {
            let g = groups.remove(i);
            let m = members.remove(i);
            groups.push(g);
            members.push(m);
        }
    }

    let leading_len = leading.len();
    let mut view = leading;
    for (group, member) in groups.iter().zip(members) {
        if !group.collapsed {
            view.extend(member);
        }
    }

    Grouped {
        view,
        groups,
        leading: leading_len,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::path::PathBuf;
    use std::time::{Duration as StdDuration, SystemTime, UNIX_EPOCH};

    /// The reference time (local). Tests of the date buckets do not use the real time and always
    /// pass this. Using the real time would change the this-week/last-week judgment by "the day of
    /// the week the test was run" and fail on CI across a day boundary. 2026-08-05 is a Wednesday.
    fn now() -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).unwrap()
    }

    /// Returns noon of the local date `y-m-d` as a `SystemTime`.
    fn at(y: i32, m: u32, d: u32) -> Option<SystemTime> {
        let dt = Local.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap();
        let secs = dt.timestamp();
        Some(UNIX_EPOCH + StdDuration::from_secs(secs as u64))
    }

    fn file(name: &str, size: u64, modified: Option<SystemTime>) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::File,
            size,
            modified,
            0,
        )
    }

    fn dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(name),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    fn parent() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from(".."),
            FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    /// Distributes all of `items` in the order `base = 0..n`.
    fn group_all(items: &[FileItem], role: SortRole, descending: bool) -> Grouped {
        let base: Vec<usize> = (0..items.len()).collect();
        group_items(
            items,
            |_| None,
            &base,
            role,
            descending,
            &HashSet::new(),
            now(),
        )
    }

    fn labels(g: &Grouped) -> Vec<&str> {
        g.groups.iter().map(|s| s.label.as_str()).collect()
    }

    #[test]
    fn parent_dir_never_joins_a_group() {
        // If `..` were put into a group, it would move off visible index 0 and `is_protected`
        // (index 0 and the name is `..`) would stop working, making `..` checkable.
        assert_eq!(group_key_of(&parent(), None, SortRole::Name, now()), None);
        let items = vec![parent(), file("b.txt", 1, None), file("a.txt", 1, None)];
        let g = group_all(&items, SortRole::Name, false);
        assert_eq!(g.leading, 1, "`..` is the head row outside the groups");
        assert_eq!(g.view[0], 0, "`..` stays at visible index 0");
        assert_eq!(
            g.groups.iter().map(|s| s.total).sum::<usize>(),
            2,
            "The `..` is not included in the total number of groups"
        );
    }

    #[test]
    fn parent_dir_stays_first_even_when_groups_are_reversed() {
        // For descending the order of the groups is reversed, but `..` is outside the reversal.
        let items = vec![parent(), file("a.txt", 1, None), file("b.txt", 1, None)];
        let g = group_all(&items, SortRole::Name, true);
        assert_eq!(g.view[0], 0, "`..` is first even in descending order");
        assert_eq!(
            labels(&g),
            vec!["B", "A"],
            "The order of the groups is reversed"
        );
    }

    #[test]
    fn name_buckets_follow_the_ascending_name_order() {
        // Symbols < digits < Latin letters < kana/kanji. Unless this matches the character order of
        // `name_lower`, the order of the group headings and the order of the contents contradict
        // each other.
        let items = vec![
            file("あいうえお.txt", 1, None),
            file("apple.txt", 1, None),
            file("2024.txt", 1, None),
            file("_tmp.txt", 1, None),
            file("Avocado.txt", 1, None),
        ];
        let g = group_all(&items, SortRole::Name, false);
        // The label depends on the translation catalog (not initialized in unit tests), so look at
        // the order by key.
        assert_eq!(
            g.groups.iter().map(|s| s.key.clone()).collect::<Vec<_>>(),
            vec![
                GroupKey::plain(NAME_ORDER_SYMBOL),
                GroupKey::plain(NAME_ORDER_DIGIT),
                GroupKey::new(NAME_ORDER_ASCII_ALPHA, "a"),
                GroupKey::new(NAME_ORDER_OTHER, "あ"),
            ]
        );
        // Differences in case go into the same group.
        assert_eq!(g.groups[2].total, 2);
        // The labels of Latin letters and kana/kanji come out as the first letter itself without
        // going through translation (ASCII in uppercase).
        assert_eq!(labels(&g)[2], "A");
        assert_eq!(labels(&g)[3], "あ");
    }

    #[test]
    fn name_grouping_preserves_the_order_within_a_group() {
        // It is a stable distribution, so within a group the order of the sorted `base` stays as it
        // is.
        let items = vec![
            file("ant.txt", 1, None),
            file("apple.txt", 1, None),
            file("avocado.txt", 1, None),
        ];
        let g = group_all(&items, SortRole::Name, false);
        assert_eq!(g.groups.len(), 1);
        assert_eq!(g.view, vec![0, 1, 2]);
    }

    #[test]
    fn type_buckets_put_directories_in_their_own_group() {
        let items = vec![
            dir("docs"),
            file("a.txt", 1, None),
            file("readme", 1, None),
            file("b.TXT", 1, None),
        ];
        let g = group_all(&items, SortRole::Type, false);
        // Directory -> no extension -> with extension (ascending).
        assert_eq!(g.groups[0].total, 1, "A folder is an independent group");
        assert_eq!(
            g.groups[1].total, 1,
            "No extension comes before having an extension"
        );
        assert_eq!(
            g.groups[2].total, 2,
            "Extensions that differ only in case are the same group"
        );
    }

    #[test]
    fn size_buckets_separate_folders_and_empty_files() {
        let items = vec![
            dir("docs"),
            file("empty.bin", 0, None),
            file("small.bin", 1024, None),
            file("medium.bin", 8 * 1024 * 1024, None),
            file("large.bin", 512 * 1024 * 1024, None),
            file("huge.bin", 4 * 1024 * 1024 * 1024, None),
        ];
        let g = group_all(&items, SortRole::Size, false);
        assert_eq!(g.groups.len(), 6);
        assert_eq!(
            g.groups.iter().map(|s| s.total).collect::<Vec<_>>(),
            vec![1, 1, 1, 1, 1, 1]
        );
        // Boundary values have an exclusive upper limit. Exactly 1 MiB is "Medium", not "Small".
        let boundary = vec![
            file("a", SIZE_SMALL_MAX - 1, None),
            file("b", SIZE_SMALL_MAX, None),
        ];
        let g = group_all(&boundary, SortRole::Size, false);
        assert_eq!(g.groups.len(), 2, "Exactly 1 MiB is a different bucket");
    }

    #[test]
    fn date_buckets_use_the_injected_now() {
        // Based on 2026-08-05 (Wed), 1 item per bucket. Using the real time would move the
        // this-week/last-week judgment by the day of the week, and CI would fail depending on the
        // day.
        let items = [
            file("today", 1, at(2026, 8, 5)),
            file("yesterday", 1, at(2026, 8, 4)),
            file("this-week", 1, at(2026, 8, 3)), // Monday of the same ISO week
            file("last-week", 1, at(2026, 7, 30)),
            file("this-month", 1, at(2026, 7, 2)), // Not August, so not "This month"
            file("this-year", 1, at(2026, 2, 1)),
            file("older", 1, at(2020, 1, 1)),
            file("unknown", 1, None),
        ];
        let orders: Vec<u32> = items
            .iter()
            .map(|i| date_order(i.last_modified, now()))
            .collect();
        assert_eq!(orders[0], DATE_ORDER_TODAY);
        assert_eq!(orders[1], DATE_ORDER_YESTERDAY);
        assert_eq!(orders[2], DATE_ORDER_THIS_WEEK);
        assert_eq!(orders[3], DATE_ORDER_LAST_WEEK);
        assert_eq!(orders[5], DATE_ORDER_THIS_YEAR);
        assert_eq!(orders[6], DATE_ORDER_OLDER);
        assert_eq!(orders[7], DATE_ORDER_UNKNOWN);
    }

    #[test]
    fn a_future_timestamp_falls_into_today() {
        // Even if a future date comes from clock skew or a broken archive time, no dedicated bucket
        // is made; it is pulled into "Today".
        let f = file("future", 1, at(2030, 1, 1));
        assert_eq!(date_order(f.last_modified, now()), DATE_ORDER_TODAY);
    }

    /// Grouping by created time (#1500) must look at `created`. They are given values different
    /// from the modified time, so that mixing them up would change the bucket.
    #[test]
    fn created_grouping_uses_created_not_modified() {
        crate::tests::i18n::init_i18n();
        // The modified time is "Today", the created time is "Yesterday".
        let item = file("a.txt", 1, at(2026, 8, 5)).with_created(at(2026, 8, 4));
        assert_eq!(
            group_key_of(&item, None, SortRole::CreatedTime, now()),
            Some(GroupKey::plain(DATE_ORDER_YESTERDAY))
        );
        assert_eq!(
            group_key_of(&item, None, SortRole::ModifiedTime, now()),
            Some(GroupKey::plain(DATE_ORDER_TODAY))
        );

        // The heading labels share the same table as the modified time.
        let by_created = group_all(&[item], SortRole::CreatedTime, false);
        assert_eq!(
            labels(&by_created),
            vec![crate::fl!("group-date-yesterday")]
        );
    }

    /// For a FS that does not supply the created time, all items form 1 "Unknown" group (#1500).
    #[test]
    fn created_grouping_falls_into_unknown_when_unsupplied() {
        crate::tests::i18n::init_i18n();
        let items = [file("a.txt", 1, at(2026, 8, 5)), file("b.txt", 1, None)];
        assert!(items.iter().all(|i| i.created.is_none()));
        let g = group_all(&items, SortRole::CreatedTime, false);
        assert_eq!(g.groups.len(), 1);
        assert_eq!(labels(&g), vec![crate::fl!("group-date-unknown")]);
    }

    #[test]
    fn date_groups_run_oldest_first_ascending_and_newest_first_descending() {
        let items = vec![
            file("old", 1, at(2020, 1, 1)),
            file("today", 1, at(2026, 8, 5)),
        ];
        let asc = group_all(&items, SortRole::ModifiedTime, false);
        assert_eq!(asc.view, vec![0, 1], "Ascending is oldest first");
        let desc = group_all(&items, SortRole::ModifiedTime, true);
        assert_eq!(
            desc.view,
            vec![1, 0],
            "Descending reverses the order of the groups as a whole"
        );
    }

    #[test]
    fn collapsed_groups_are_removed_from_the_visible_indices_but_keep_their_header() {
        let items = vec![
            file("apple.txt", 1, None),
            file("banana.txt", 1, None),
            file("cherry.txt", 1, None),
        ];
        let base: Vec<usize> = (0..items.len()).collect();
        let mut collapsed = HashSet::new();
        collapsed.insert(name_key("banana.txt"));
        let g = group_items(
            &items,
            |_| None,
            &base,
            SortRole::Name,
            false,
            &collapsed,
            now(),
        );
        assert_eq!(
            g.view,
            vec![0, 2],
            "The items of a collapsed group disappear from the visible index"
        );
        assert_eq!(g.groups.len(), 3, "The headers remain");
        assert!(g.groups[1].collapsed);
        assert_eq!(
            g.groups[1].total, 1,
            "The count is the real count even if collapsed"
        );
        assert_eq!(g.groups[1].visible_len(), 0);
    }

    #[test]
    fn group_keys_are_locale_independent() {
        // The label is locale-dependent but the key does not change. Even if the language is
        // switched, a collapsed group stays collapsed (because it is identified by key match).
        let a = group_key_of(&file("apple.txt", 1, None), None, SortRole::Name, now()).unwrap();
        let b = group_key_of(&file("Apricot.txt", 1, None), None, SortRole::Name, now()).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.text, "a", "The key is lowercase text");
    }

    // ============================================================
    // Grouping by metadata column (#2570)
    // ============================================================

    use crate::domain::item_metadata::ItemMetadata;
    use std::sync::Arc;

    fn sv(meta: ItemMetadata) -> MetadataSortValues {
        MetadataSortValues::from(Arc::new(meta))
    }

    fn titled(t: &str) -> ItemMetadata {
        ItemMetadata {
            title: Some(t.to_string()),
            ..Default::default()
        }
    }

    fn artist(a: &str) -> ItemMetadata {
        ItemMetadata {
            artists: vec![a.to_string()],
            ..Default::default()
        }
    }

    fn sized(w: u32, h: u32) -> ItemMetadata {
        ItemMetadata {
            width: Some(w),
            height: Some(h),
            ..Default::default()
        }
    }

    fn paged(n: u32) -> ItemMetadata {
        ItemMetadata {
            page_count: Some(n),
            ..Default::default()
        }
    }

    /// Distributes in the order `base = 0..n`, taking `metas[i]` as the metadata of `items[i]`.
    fn group_meta(
        items: &[FileItem],
        metas: &[Option<MetadataSortValues>],
        field: MetadataField,
        descending: bool,
    ) -> Grouped {
        let base: Vec<usize> = (0..items.len()).collect();
        group_items(
            items,
            |i| metas[i].as_ref(),
            &base,
            SortRole::Metadata(field),
            descending,
            &HashSet::new(),
            now(),
        )
    }

    fn files(n: usize) -> Vec<FileItem> {
        (0..n).map(|i| file(&format!("f{i}"), 1, None)).collect()
    }

    fn orders(g: &Grouped) -> Vec<u32> {
        g.groups.iter().map(|s| s.key.order).collect()
    }

    /// Even if reversing the order of the groups for descending, the no-value group stays at the
    /// end.
    #[test]
    fn metadata_none_group_stays_last_in_both_directions() {
        crate::tests::i18n::init_i18n();
        let items = files(3);
        let metas = [Some(sv(paged(1))), None, Some(sv(paged(500)))];
        let asc = group_meta(&items, &metas, MetadataField::PageCount, false);
        assert_eq!(
            orders(&asc),
            vec![PAGES_ORDER_ONE, PAGES_ORDER_LOTS, METADATA_ORDER_NONE]
        );
        let desc = group_meta(&items, &metas, MetadataField::PageCount, true);
        assert_eq!(
            orders(&desc),
            vec![PAGES_ORDER_LOTS, PAGES_ORDER_ONE, METADATA_ORDER_NONE],
            "No-value is at the end even in descending order"
        );
        assert_eq!(desc.view, vec![2, 0, 1], "The view has the same order");
        assert_eq!(labels(&desc)[2], crate::fl!("group-metadata-none"));
    }

    /// Whether a value exists is per field. An item with only a title has no value for the shooting
    /// date and time.
    #[test]
    fn date_taken_grouping_is_per_field() {
        crate::tests::i18n::init_i18n();
        let items = files(2);
        let metas = [
            Some(sv(ItemMetadata {
                date_taken: at(2026, 8, 5),
                ..Default::default()
            })),
            Some(sv(titled("only a title"))),
        ];
        let g = group_meta(&items, &metas, MetadataField::DateTaken, false);
        assert_eq!(orders(&g), vec![DATE_ORDER_TODAY, METADATA_ORDER_NONE]);
        assert_eq!(labels(&g)[0], crate::fl!("group-date-today"));
        assert_eq!(labels(&g)[1], crate::fl!("group-metadata-none"));
    }

    /// Differences in case form the same group. The heading is the original spelling (the first
    /// member).
    #[test]
    fn artist_groups_merge_case_and_keep_original_label() {
        let items = files(3);
        let metas = [
            Some(sv(artist("Bob"))),
            Some(sv(artist("bob"))),
            Some(sv(artist("Alice"))),
        ];
        let g = group_meta(&items, &metas, MetadataField::Artist, false);
        assert_eq!(g.groups.len(), 2);
        assert_eq!(
            g.groups[0].key,
            GroupKey::new(METADATA_ORDER_VALUE, "alice")
        );
        assert_eq!(g.groups[1].total, 2, "Bob and bob are the same group");
        assert_eq!(labels(&g), vec!["Alice", "Bob"]);
    }

    #[test]
    fn title_groups_by_initial() {
        let items = files(4);
        let metas = [
            Some(sv(titled("Apple"))),
            Some(sv(titled("avocado"))),
            Some(sv(titled("2024 report"))),
            Some(sv(titled("あさ"))),
        ];
        let g = group_meta(&items, &metas, MetadataField::Title, false);
        assert_eq!(
            g.groups.iter().map(|s| s.key.clone()).collect::<Vec<_>>(),
            vec![
                GroupKey::plain(NAME_ORDER_DIGIT),
                GroupKey::new(NAME_ORDER_ASCII_ALPHA, "a"),
                GroupKey::new(NAME_ORDER_OTHER, "あ"),
            ]
        );
        assert_eq!(g.groups[1].total, 2);
        assert_eq!(labels(&g)[1], "A");
    }

    /// The upper limit of a band is inclusive.
    #[test]
    fn dimensions_bands_include_upper_bound() {
        crate::tests::i18n::init_i18n();
        let cases = [
            (640, 480, DIMENSIONS_ORDER_SMALL),
            (641, 480, DIMENSIONS_ORDER_MEDIUM),
            (1920, 1080, DIMENSIONS_ORDER_MEDIUM),
            (1921, 1080, DIMENSIONS_ORDER_LARGE),
            (3840, 2160, DIMENSIONS_ORDER_LARGE),
            (3841, 2160, DIMENSIONS_ORDER_HUGE),
        ];
        for (w, h, expected) in cases {
            let m = sv(sized(w, h));
            assert_eq!(
                metadata_key(MetadataField::Dimensions, Some(&m), now()),
                GroupKey::plain(expected),
                "{w}x{h}"
            );
        }
        // Only the width or only the height means no value.
        let half = sv(ItemMetadata {
            width: Some(10),
            ..Default::default()
        });
        assert_eq!(
            metadata_key(MetadataField::Dimensions, Some(&half), now()),
            GroupKey::plain(METADATA_ORDER_NONE)
        );
        let items = files(1);
        let g = group_meta(
            &items,
            &[Some(sv(sized(1920, 1080)))],
            MetadataField::Dimensions,
            false,
        );
        assert_eq!(labels(&g), vec![crate::fl!("group-dimensions-medium")]);
    }

    #[test]
    fn page_count_bands() {
        crate::tests::i18n::init_i18n();
        let cases = [
            (1, PAGES_ORDER_ONE),
            (2, PAGES_ORDER_FEW),
            (10, PAGES_ORDER_FEW),
            (11, PAGES_ORDER_MANY),
            (100, PAGES_ORDER_MANY),
            (101, PAGES_ORDER_LOTS),
        ];
        for (n, expected) in cases {
            let m = sv(paged(n));
            assert_eq!(
                metadata_key(MetadataField::PageCount, Some(&m), now()),
                GroupKey::plain(expected),
                "{n} pages"
            );
        }
        let items = files(1);
        let g = group_meta(
            &items,
            &[Some(sv(paged(11)))],
            MetadataField::PageCount,
            false,
        );
        assert_eq!(labels(&g), vec![crate::fl!("group-pages-many")]);
    }

    /// A file with no metadata (not scanned, or scanned with no value) goes into the no-value
    /// group.
    #[test]
    fn unscanned_items_fall_into_none_group() {
        crate::tests::i18n::init_i18n();
        let items = vec![file("a", 1, None), file("b", 1, None)];
        for field in MetadataField::ALL {
            let g = group_meta(&items, &[None, None], field, false);
            assert_eq!(orders(&g), vec![METADATA_ORDER_NONE], "{field:?}");
            assert_eq!(g.groups[0].total, 2);
            assert_eq!(labels(&g), vec![crate::fl!("group-metadata-none")]);
        }
    }

    /// A folder is not mixed into "no value"; in a dedicated group it is at the head in both
    /// ascending and descending (matching the sort's directories-first. A self-review finding).
    ///
    /// Failing conditions: the folder goes into the no-value group and sinks to the end / the
    /// reversal of descending sends the folder behind the value groups.
    #[test]
    fn folders_get_their_own_group_first_in_both_directions() {
        crate::tests::i18n::init_i18n();
        let items = vec![dir("d"), file("a", 1, None), file("b", 1, None)];
        let metas = [None, Some(sv(paged(3))), None];
        for descending in [false, true] {
            let g = group_meta(&items, &metas, MetadataField::PageCount, descending);
            assert_eq!(
                orders(&g),
                vec![METADATA_ORDER_FOLDER, PAGES_ORDER_FEW, METADATA_ORDER_NONE],
                "descending={descending}"
            );
            assert_eq!(g.view, vec![0, 1, 2], "descending={descending}");
            assert_eq!(labels(&g)[0], crate::fl!("file-type-dir"));
        }
    }

    /// 0 pages does not go into the "1 page" band and is no value (because the heading would be
    /// false).
    #[test]
    fn zero_pages_fall_into_none_group() {
        let m = sv(paged(0));
        assert_eq!(
            metadata_key(MetadataField::PageCount, Some(&m), now()),
            GroupKey::plain(METADATA_ORDER_NONE)
        );
    }

    /// Even if spellings that differ only in case are mixed, the heading is the same regardless of
    /// the order (ascending/descending).
    ///
    /// Failing condition: deciding the heading by the spelling of the first member -- if the order
    /// (`base`) is reversed it flickers to "bob".
    #[test]
    fn value_group_label_does_not_depend_on_member_order() {
        let items = files(2);
        let metas = [Some(sv(artist("bob"))), Some(sv(artist("Bob")))];
        for base in [vec![0, 1], vec![1, 0]] {
            let g = group_items(
                &items,
                |i| metas[i].as_ref(),
                &base,
                SortRole::Metadata(MetadataField::Artist),
                false,
                &HashSet::new(),
                now(),
            );
            assert_eq!(labels(&g), vec!["Bob"], "base={base:?}");
        }
    }
}
