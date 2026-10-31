//! File type summary (#1467) -- counts the items of the list by extension.
//!
//! The status bar only says up to "N items / M selected, S bytes", so it could not answer "what is
//! the breakdown of these 30,000 items" or "which kind is eating the capacity". This is a pure
//! aggregation that **only folds the already enumerated [`FileItem`]s** and does no I/O at all. The
//! scan volume is the number of items, so it can be called synchronously from the UI thread (unlike
//! #39, which counts what is under them -- that needs enumeration, so it is a job).
//!
//! # Counting conventions
//!
//! - **`..` is not counted.** Leaving it out of both count and size is the same rule as the status
//!   bar's selection summary
//!   ([`summarize_selection`](crate::presentation::utils::summarize_selection)), because `..` is
//!   not part of the contents of where you are.
//! - **Folders are put together in one row and their size is not counted.** The `FileItem::size`
//!   the list holds is merely the size of the folder itself (0 on many FSs), and adding it would
//!   make "all folders are empty" appear. Counting what is under them is the job of the folder size
//!   calculation (#39), and the display side shows "not counted" instead of a total.
//! - **The extension is taken from the real name** ([`FileItem::extension_str`]). Taking it from
//!   `path` would, on an FS with flat IDs such as Google Drive / Box, look at `gdrive://{id}`, and
//!   the extension would vanish entirely (the same reason as #650 / #865).
//! - **Case is folded.** Showing `.JPG` and `.jpg` in separate rows would split the same kind into
//!   two places, and the total could not be read.
//!
//! Groups (executable / image / ...) are looked up from [`FileTypeGroup`]. If the extension table
//! were copied here, the accident of updating only one side and slipping through (the pattern of
//! #866) would occur.

use crate::domain::FileItem;
use crate::domain::file_system::FileType;
use crate::domain::file_type_group::FileTypeGroup;
use std::collections::HashMap;

/// Heading of a summary row.
///
/// `Ord` is derived because it is used as the final tie-break of the sort (folder -> no extension
/// -> lexicographic order of the extension). It exists so that rows with the same count and size do
/// not swap between runs; for the display order itself see the doc of [`FileTypeSummary::rows`].
#[derive(Clone, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub enum SummaryKey {
    /// Folders (put together in one row regardless of kind).
    Folder,
    /// A file without an extension (`README` / `.gitignore` etc.).
    NoExtension,
    /// The extension (lowercase, no dot).
    Extension(String),
}

/// One summary row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeSummaryRow {
    pub key: SummaryKey,
    /// The extension group. `None` for an extension that is not in the table and for "no
    /// extension".
    pub group: Option<FileTypeGroup>,
    pub count: usize,
    /// The total size. Always 0 for the folder row (not counted; see the module documentation).
    pub size: u64,
}

/// The whole summary result.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileTypeSummary {
    /// Rows in display order. **The folder row is pinned to the top**, and the rest are sorted by
    /// size descending -> count descending -> [`SummaryKey`] ascending.
    ///
    /// The folder goes first to match the order of the list (folders first), and it also avoids the
    /// folder row, whose size is not counted, sinking to the bottom of the size-descending order
    /// and reading as "the folder is 0 bytes".
    pub rows: Vec<TypeSummaryRow>,
    /// The number of items counted (includes folders; does not include `..`).
    pub total_count: usize,
    /// The total size (files only).
    pub total_size: u64,
    /// The number of folders (the same value as the first row of `rows`; if 0 there is no such row
    /// at all).
    pub folder_count: usize,
}

impl FileTypeSummary {
    /// Whether nothing was counted.
    pub fn is_empty(&self) -> bool {
        self.total_count == 0
    }

    /// The proportion `size` makes up of the total (0.0 to 1.0). 0.0 if the total is 0 bytes.
    ///
    /// The division is in this one place so that each display side does not need to worry about
    /// division by zero.
    pub fn size_ratio(&self, size: u64) -> f64 {
        if self.total_size == 0 {
            return 0.0;
        }
        size as f64 / self.total_size as f64
    }
}

/// Folds a sequence of items and aggregates it. `..` is not counted (see the module documentation).
///
/// The list's model can be scanned by reference (`for_each_item`), so this takes an iterator of
/// references without cloning `FileItem`.
pub fn summarize<'a>(items: impl Iterator<Item = &'a FileItem>) -> FileTypeSummary {
    let mut folder_count = 0usize;
    let mut total_count = 0usize;
    let mut total_size = 0u64;
    // Extension -> (count, size). The number of rows is at most "the number of kinds of extension
    // that appeared in that folder".
    let mut files: HashMap<SummaryKey, (usize, u64)> = HashMap::new();

    for item in items {
        if item.file_type == FileType::ParentDir {
            continue;
        }
        total_count += 1;
        if item.is_dir() {
            folder_count += 1;
            continue;
        }
        let key = match item.extension_str() {
            Some(ext) if !ext.is_empty() => SummaryKey::Extension(ext.to_lowercase()),
            // `Path::extension` treats `.gitignore` as having no extension (a leading dot is
            // not a separator). The same treatment applies when it would be empty, as in `foo.`.
            _ => SummaryKey::NoExtension,
        };
        let entry = files.entry(key).or_insert((0, 0));
        entry.0 += 1;
        // The sizes of the list come from the FS, so a situation where the total overflows u64 does
        // not occur in reality. Still, it saturates so as not to create a difference where only the
        // debug build fails at the moment of overflow.
        entry.1 = entry.1.saturating_add(item.size);
        total_size = total_size.saturating_add(item.size);
    }

    let mut rows: Vec<TypeSummaryRow> = files
        .into_iter()
        .map(|(key, (count, size))| TypeSummaryRow {
            group: group_of(&key),
            key,
            count,
            size,
        })
        .collect();
    // Size descending -> count descending -> key ascending. The final key comparison is so that the
    // order of tied rows does not fluctuate between runs (the iteration order of a `HashMap` is
    // otherwise undefined).
    rows.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a.key.cmp(&b.key))
    });
    if folder_count > 0 {
        rows.insert(
            0,
            TypeSummaryRow {
                key: SummaryKey::Folder,
                group: Some(FileTypeGroup::Folder),
                count: folder_count,
                size: 0,
            },
        );
    }

    FileTypeSummary {
        rows,
        total_count,
        total_size,
        folder_count,
    }
}

/// The extension group corresponding to the heading of a row.
fn group_of(key: &SummaryKey) -> Option<FileTypeGroup> {
    match key {
        SummaryKey::Folder => Some(FileTypeGroup::Folder),
        SummaryKey::NoExtension => None,
        SummaryKey::Extension(ext) => FileTypeGroup::for_extension(ext),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// `path` is made an **opaque identifier without an extension** (imitating the flat ID of
    /// Google Drive / Box). If the aggregation looked at `path`, all the extension rows would
    /// vanish and this would fail.
    fn item(name: &str, file_type: FileType, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("gdrive://{}", name.len())),
            file_type,
            size,
            None,
            0,
        )
    }

    fn file(name: &str, size: u64) -> FileItem {
        item(name, FileType::File, size)
    }

    fn dir(name: &str) -> FileItem {
        // The list can hold a value even for a folder (used to verify that it is not counted).
        item(name, FileType::Directory, 4096)
    }

    fn parent() -> FileItem {
        item("..", FileType::ParentDir, 999)
    }

    fn row<'a>(summary: &'a FileTypeSummary, key: &SummaryKey) -> &'a TypeSummaryRow {
        summary
            .rows
            .iter()
            .find(|r| &r.key == key)
            .unwrap_or_else(|| panic!("no row for {key:?}: {:?}", summary.rows))
    }

    #[test]
    fn counts_files_by_extension() {
        let items = [file("a.txt", 10), file("b.txt", 20), file("c.pdf", 100)];
        let s = summarize(items.iter());

        assert_eq!(s.total_count, 3);
        assert_eq!(s.total_size, 130);
        let txt = row(&s, &SummaryKey::Extension("txt".into()));
        assert_eq!((txt.count, txt.size), (2, 30));
        let pdf = row(&s, &SummaryKey::Extension("pdf".into()));
        assert_eq!((pdf.count, pdf.size), (1, 100));
    }

    #[test]
    fn extension_case_is_folded() {
        // If `.JPG` and `.jpg` appeared in separate rows, the same kind would be split into two
        // places and the total could not be read.
        let items = [file("a.JPG", 1), file("b.jpg", 2), file("c.Jpg", 4)];
        let s = summarize(items.iter());

        assert_eq!(
            s.rows.len(),
            1,
            "should be put together in one row: {:?}",
            s.rows
        );
        let jpg = row(&s, &SummaryKey::Extension("jpg".into()));
        assert_eq!((jpg.count, jpg.size), (3, 7));
    }

    #[test]
    fn files_without_extension_share_one_row() {
        // `.gitignore` is not "extension gitignore" (a leading dot is not a separator).
        let items = [
            file("README", 1),
            file(".gitignore", 2),
            file("trailing.", 4),
        ];
        let s = summarize(items.iter());

        assert_eq!(
            s.rows.len(),
            1,
            "should be put together in one row: {:?}",
            s.rows
        );
        let none = row(&s, &SummaryKey::NoExtension);
        assert_eq!((none.count, none.size), (3, 7));
        assert_eq!(none.group, None);
    }

    #[test]
    fn folders_are_one_row_and_carry_no_size() {
        // Adding the folder size the list holds would make "all folders are empty" appear (the
        // domain of #39).
        let items = [dir("src"), dir("docs"), file("a.txt", 10)];
        let s = summarize(items.iter());

        assert_eq!(s.folder_count, 2);
        assert_eq!(s.total_count, 3);
        assert_eq!(
            s.total_size, 10,
            "the size of a folder does not go into the total"
        );
        let folders = row(&s, &SummaryKey::Folder);
        assert_eq!((folders.count, folders.size), (2, 0));
    }

    #[test]
    fn parent_dir_is_not_counted() {
        let items = [parent(), file("a.txt", 10)];
        let s = summarize(items.iter());

        assert_eq!(s.total_count, 1);
        assert_eq!(s.total_size, 10);
        assert_eq!(s.folder_count, 0, "`..` is not counted as a folder either");
        assert_eq!(s.rows.len(), 1);
    }

    #[test]
    fn folder_row_comes_first_even_though_it_has_no_size() {
        let items = [file("big.bin", 1000), dir("src")];
        let s = summarize(items.iter());

        assert_eq!(
            s.rows.first().map(|r| &r.key),
            Some(&SummaryKey::Folder),
            "mixing it into size descending sinks the folder row to the bottom and reads as \"0 bytes\""
        );
    }

    #[test]
    fn rows_are_ordered_by_size_then_count_then_key() {
        let items = [
            file("a.txt", 10),
            file("b.txt", 10),
            file("c.zip", 500),
            // Ties in size and count go by the lexicographic order of the extension (not to
            // fluctuate with the iteration order of a `HashMap`).
            file("d.aaa", 20),
            file("e.bbb", 20),
        ];
        let s = summarize(items.iter());

        let keys: Vec<&SummaryKey> = s.rows.iter().map(|r| &r.key).collect();
        assert_eq!(
            keys,
            vec![
                &SummaryKey::Extension("zip".into()),
                &SummaryKey::Extension("txt".into()),
                &SummaryKey::Extension("aaa".into()),
                &SummaryKey::Extension("bbb".into()),
            ]
        );
    }

    #[test]
    fn group_comes_from_the_shared_table() {
        // A gatekeeper that it looks up from `FileTypeGroup` without copying the extension table
        // (copying it is the pattern of #866).
        let items = [file("a.jpg", 1), file("b.zip", 1), file("c.unknownext", 1)];
        let s = summarize(items.iter());

        assert_eq!(
            row(&s, &SummaryKey::Extension("jpg".into())).group,
            Some(FileTypeGroup::Image)
        );
        assert_eq!(
            row(&s, &SummaryKey::Extension("zip".into())).group,
            Some(FileTypeGroup::Archive)
        );
        assert_eq!(
            row(&s, &SummaryKey::Extension("unknownext".into())).group,
            None,
            "an extension not in the table has no group"
        );
    }

    #[test]
    fn size_ratio_handles_an_all_zero_listing() {
        // Do not divide by zero for a folder of only 0-byte files.
        let items = [file("a.txt", 0), file("b.txt", 0)];
        let s = summarize(items.iter());

        assert_eq!(s.total_size, 0);
        assert_eq!(s.size_ratio(0), 0.0);
    }

    #[test]
    fn size_ratio_is_the_share_of_the_total() {
        let items = [file("a.txt", 25), file("b.zip", 75)];
        let s = summarize(items.iter());

        assert!((s.size_ratio(25) - 0.25).abs() < f64::EPSILON);
    }

    #[test]
    fn an_empty_listing_yields_no_rows() {
        let s = summarize([].iter());

        assert!(s.is_empty());
        assert!(s.rows.is_empty());
    }

    #[test]
    fn totals_saturate_instead_of_overflowing() {
        // Do not create a difference where only the debug build fails.
        let items = [file("a.bin", u64::MAX), file("b.bin", 10)];
        let s = summarize(items.iter());

        assert_eq!(s.total_size, u64::MAX);
        assert_eq!(row(&s, &SummaryKey::Extension("bin".into())).size, u64::MAX);
    }
}
