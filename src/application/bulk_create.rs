//! Name building for bulk file creation (#2678) and the checks before creating.
//!
//! A name is "prefix + zero-padded number + suffix + extension". The idea of the numbering follows
//! the bulk rename counter token `{counter}` (#937 / #1386; [`crate::application::rename_tokens`])
//! -- the digit count is the **minimum** width of the zero padding, and a number that overflows it
//! is not truncated.
//!
//! Each number is different, so names never collide within the same batch. The checks look at only
//! two things: "does it collide with an existing name" and "is it a spelling that can be created".
//!
//! The set of existing names is passed in by the caller ([`ExistingNames`]). No I/O is done here --
//! a local physical folder includes SMB shares, and calling `exists` for every name can freeze the
//! UI for tens of seconds (`project_ui_thread_stall`). An existing file that is not in the set is
//! counted as a failure by the exclusive creation of the create job, without changing the existing
//! file.

use crate::application::batch_rename::MAX_ZERO_PAD_WIDTH;
use std::collections::HashSet;

/// The maximum number of files that can be created at once.
///
/// Without a limit, a single mistyped digit could submit the creation of hundreds of thousands of
/// files. The preview also builds a row per file, so the count is capped here.
pub const MAX_BULK_CREATE_COUNT: usize = 1000;

/// The name format and count for bulk creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkCreateSpec {
    /// The string placed before the number.
    pub prefix: String,
    /// The string placed after the number (before the extension).
    pub suffix: String,
    /// An extension with a leading dot (`".txt"`) or empty. Pass a value that went through
    /// [`normalize_extension`].
    pub extension: String,
    /// The first number.
    pub start: u64,
    /// The minimum width of the zero padding (`0` means no zero padding). Capped at
    /// [`MAX_ZERO_PAD_WIDTH`].
    pub width: usize,
    /// The number of files to create (1 to [`MAX_BULK_CREATE_COUNT`]).
    pub count: usize,
}

/// The reason the format itself cannot be accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkCreateSpecError {
    /// The count is 0 or exceeds the limit.
    CountOutOfRange,
    /// Advancing from the start value by the count overflows the number past `u64`.
    NumberOverflow,
}

/// The verdict for one name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkNameStatus {
    /// It can be created.
    Create,
    /// It collides with an existing name.
    Exists,
    /// It would not be a Windows file name (unusable characters, a reserved device name, a trailing
    /// dot or space, too long).
    Invalid,
}

/// One row of the preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BulkNamePlanEntry {
    pub name: String,
    pub status: BulkNameStatus,
}

/// The set of names that already exist in the destination. Matched case-insensitively (the identity
/// of names on Windows).
#[derive(Debug, Clone, Default)]
pub struct ExistingNames(HashSet<String>);

impl ExistingNames {
    pub fn from_names<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self(
            names
                .into_iter()
                .map(|n| n.as_ref().to_lowercase())
                .collect(),
        )
    }

    pub fn contains(&self, name: &str) -> bool {
        self.0.contains(&name.to_lowercase())
    }
}

/// Aligns the extension the user typed to the form `".txt"`. Trims surrounding whitespace and adds
/// the dot if missing. Empty (including a lone dot) becomes empty.
pub fn normalize_extension(input: &str) -> String {
    let trimmed = input.trim();
    let body = trimmed.trim_start_matches('.');
    if body.is_empty() {
        String::new()
    } else {
        format!(".{body}")
    }
}

impl BulkCreateSpec {
    /// Returns the names to create in numeric order.
    pub fn names(&self) -> Result<Vec<String>, BulkCreateSpecError> {
        if self.count == 0 || self.count > MAX_BULK_CREATE_COUNT {
            return Err(BulkCreateSpecError::CountOutOfRange);
        }
        // A format whose last number overflows is not accepted. Saturating it, like the counter of
        // bulk rename, would make the same number repeat at the limit and break the module doc's
        // "names do not collide within a batch" -- the preview would show every row as "create",
        // while the job would drop the second and later ones with `AlreadyExists`.
        if self.start.checked_add(self.count as u64 - 1).is_none() {
            return Err(BulkCreateSpecError::NumberOverflow);
        }
        let width = self.width.min(MAX_ZERO_PAD_WIDTH);
        Ok((0..self.count)
            .map(|i| {
                let n = self.start + i as u64;
                format!(
                    "{}{n:0width$}{}{}",
                    self.prefix, self.suffix, self.extension
                )
            })
            .collect())
    }
}

/// Builds the names from the format and checks them one by one.
///
/// Unusable spellings are checked first ([`is_generatable_name`]) -- even if a name also collides
/// with an existing one, the fact that it cannot be created tells the user how to fix it.
///
/// [`is_generatable_name`]: crate::domain::file_name::is_generatable_name
pub fn plan(
    spec: &BulkCreateSpec,
    existing: &ExistingNames,
) -> Result<Vec<BulkNamePlanEntry>, BulkCreateSpecError> {
    Ok(spec
        .names()?
        .into_iter()
        .map(|name| {
            let status = if !crate::domain::file_name::is_generatable_name(&name) {
                BulkNameStatus::Invalid
            } else if existing.contains(&name) {
                BulkNameStatus::Exists
            } else {
                BulkNameStatus::Create
            };
            BulkNamePlanEntry { name, status }
        })
        .collect())
}

/// Whether it is fine to run exactly as previewed. False if even one row cannot be created.
///
/// It is not made to create only what can be created -- the count of the preview the user saw would
/// diverge from the result, and a numbering with missing numbers would silently remain.
pub fn is_executable(plan: &[BulkNamePlanEntry]) -> bool {
    !plan.is_empty() && plan.iter().all(|e| e.status == BulkNameStatus::Create)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(prefix: &str, start: u64, width: usize, count: usize) -> BulkCreateSpec {
        BulkCreateSpec {
            prefix: prefix.to_string(),
            suffix: String::new(),
            extension: ".txt".to_string(),
            start,
            width,
            count,
        }
    }

    #[test]
    fn names_pad_and_join_parts() {
        let s = BulkCreateSpec {
            suffix: "_draft".to_string(),
            ..spec("memo_", 9, 3, 3)
        };
        assert_eq!(
            s.names().unwrap(),
            vec![
                "memo_009_draft.txt",
                "memo_010_draft.txt",
                "memo_011_draft.txt"
            ]
        );
        // A width of 0 means no zero padding. If the extension is empty, it is not appended.
        let s = BulkCreateSpec {
            extension: String::new(),
            ..spec("a", 1, 0, 2)
        };
        assert_eq!(s.names().unwrap(), vec!["a1", "a2"]);
    }

    /// A number beyond the width is not truncated (the same as the counter of bulk rename).
    #[test]
    fn width_overflow_keeps_digits() {
        assert_eq!(
            spec("f", 99, 2, 2).names().unwrap(),
            vec!["f99.txt", "f100.txt"]
        );
    }

    /// A format whose numbers overflow is rejected (saturating would repeat the same name, and the
    /// preview and the result would diverge). It is accepted if the last number is exactly the
    /// limit.
    #[test]
    fn overflowing_numbers_are_rejected_instead_of_repeating() {
        assert_eq!(
            spec("f", u64::MAX, 0, 2).names(),
            Err(BulkCreateSpecError::NumberOverflow)
        );
        assert_eq!(
            plan(&spec("f", u64::MAX - 1, 0, 3), &ExistingNames::default()),
            Err(BulkCreateSpecError::NumberOverflow)
        );
        let names = spec("f", u64::MAX - 1, 0, 2).names().unwrap();
        assert_ne!(names[0], names[1]);
    }

    #[test]
    fn exists_is_case_insensitive_and_marked() {
        let existing = ExistingNames::from_names(["MEMO_02.TXT", "other.txt"]);
        let p = plan(&spec("memo_", 1, 2, 3), &existing).unwrap();
        let statuses: Vec<_> = p.iter().map(|e| e.status).collect();
        assert_eq!(
            statuses,
            vec![
                BulkNameStatus::Create,
                BulkNameStatus::Exists,
                BulkNameStatus::Create
            ]
        );
        assert!(!is_executable(&p));
    }

    #[test]
    fn reserved_or_trailing_dot_is_invalid() {
        let existing = ExistingNames::default();
        // `COM` + 1 is the reserved device name `COM1` (it cannot be created even with an
        // extension).
        let p = plan(&spec("COM", 1, 1, 2), &existing).unwrap();
        assert_eq!(p[0].status, BulkNameStatus::Invalid);
        // `COM10` is not a reserved name.
        assert_eq!(
            plan(&spec("COM", 10, 1, 1), &existing).unwrap()[0].status,
            BulkNameStatus::Create
        );
        // If the extension is empty and the suffix ends with `.`, the normal namespace drops the
        // trailing dot.
        let s = BulkCreateSpec {
            suffix: ".".to_string(),
            extension: String::new(),
            ..spec("a", 1, 0, 1)
        };
        assert_eq!(
            plan(&s, &existing).unwrap()[0].status,
            BulkNameStatus::Invalid
        );
        // Unusable characters.
        assert_eq!(
            plan(&spec("a?", 1, 0, 1), &existing).unwrap()[0].status,
            BulkNameStatus::Invalid
        );
    }

    /// A name that both collides with an existing one and cannot be created is reported as "cannot
    /// be created" (that is what tells how to fix it).
    #[test]
    fn invalid_wins_over_exists() {
        let existing = ExistingNames::from_names(["com1.txt"]);
        assert_eq!(
            plan(&spec("COM", 1, 0, 1), &existing).unwrap()[0].status,
            BulkNameStatus::Invalid
        );
    }

    #[test]
    fn count_bounds_rejected() {
        let existing = ExistingNames::default();
        assert_eq!(
            plan(&spec("a", 1, 0, 0), &existing),
            Err(BulkCreateSpecError::CountOutOfRange)
        );
        assert_eq!(
            plan(&spec("a", 1, 0, MAX_BULK_CREATE_COUNT + 1), &existing),
            Err(BulkCreateSpecError::CountOutOfRange)
        );
        assert_eq!(
            plan(&spec("a", 1, 0, MAX_BULK_CREATE_COUNT), &existing)
                .unwrap()
                .len(),
            MAX_BULK_CREATE_COUNT
        );
    }

    #[test]
    fn executable_only_when_every_row_creates() {
        let existing = ExistingNames::default();
        assert!(is_executable(
            &plan(&spec("a", 1, 0, 3), &existing).unwrap()
        ));
        assert!(!is_executable(&[]));
    }

    #[test]
    fn normalize_extension_adds_a_single_dot() {
        assert_eq!(normalize_extension("txt"), ".txt");
        assert_eq!(normalize_extension(" .md "), ".md");
        assert_eq!(normalize_extension("..cfg"), ".cfg");
        assert_eq!(normalize_extension(""), "");
        assert_eq!(normalize_extension("."), "");
    }
}
