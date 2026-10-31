//! A shared test helper for comparing the listing results of archive providers (#710).
//!
//! Verifying `list_entries` / `list_directory` boils down to "is the sequence of returned
//! `ArchiveEntry` values as expected", but `ArchiveEntry` has no `PartialEq` and also contains
//! fields such as `last_modified` that are present or absent depending on the format. As it
//! stands, it cannot be compared with a single `assert_eq!`; it ends up as a row of per-field
//! `assert!` calls, and "what was looked at when which condition held" becomes unreadable.
//!
//! So only the 5 fields to be compared are reduced to a tuple and checked by a **whole match**
//! against the expected value. The count, the order and every field fit in one `assert_eq!`, and
//! the difference appears in the failure output as it is.

use crate::domain::archive_provider::ArchiveEntry;

/// The information of one entry reduced for comparison: `(name, path, is_dir, size,
/// compressed_size)`.
///
/// `last_modified` is not included. It is `Some` or `None` depending on the format (ISO has it,
/// but an LZH whose MS-DOS time is unset gives `None`), and verifying the date-time itself is
/// left to dedicated tests.
pub type EntrySummary<'a> = (&'a str, &'a str, bool, u64, u64);

/// Reduces a listing result to a form that can be matched against the expected value.
pub fn summarize(entries: &[ArchiveEntry]) -> Vec<EntrySummary<'_>> {
    entries
        .iter()
        .map(|e| {
            (
                e.name.as_str(),
                e.path.as_str(),
                e.is_dir,
                e.size,
                e.compressed_size,
            )
        })
        .collect()
}
