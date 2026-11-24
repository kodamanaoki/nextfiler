//! The descriptors that carry the Mark of the Web of the files the shell does not mark (#3260).
//!
//! `CFSTR_ZONEIDENTIFIER` marks the first descriptor only, and only when it is a file. For every
//! other file a descriptor named `<file>:Zone.Identifier` is offered, whose body the shell writes
//! to that stream (measured on NTFS; it is not a documented contract). Rules:
//!
//! - **They come after all the entries.** The shell creates the files in descriptor order, and a
//!   stream written first creates an empty file that then conflicts with its own body. It also keeps
//!   the index of every body the same whether or not the streams are offered, so a body request can
//!   never be answered with another file.
//! - A stream whose body was not taken is refused ([`BodiesTaken`]): when the user keeps the
//!   existing file on a conflict, the shell skips the body and asks for the stream all the same,
//!   which would mark the file that was kept.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use super::VirtualEntry;
use crate::domain::zone_identifier::ZoneId;

const STREAM_SUFFIX: &str = ":Zone.Identifier";

/// The characters that fit in `cFileName` (the last element is the NUL).
const MAX_NAME: usize = 259;

/// The indexes of the entries that get a stream descriptor, in the order of the descriptors.
///
/// A file whose stream name does not fit in `cFileName` gets none (a truncated name would be
/// another file), nor does the first entry, which `CFSTR_ZONEIDENTIFIER` marks.
pub(super) fn targets(entries: &[VirtualEntry]) -> impl Iterator<Item = usize> + '_ {
    entries
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, e)| !e.is_dir && stream_name_fits(e))
        .map(|(i, _)| i)
}

/// The entry whose mark the descriptor `index` carries. `None` when `index` is an entry itself or
/// out of range.
pub(super) fn target_of(entries: &[VirtualEntry], index: usize) -> Option<usize> {
    targets(entries).nth(index.checked_sub(entries.len())?)
}

/// The descriptors of the streams, to append after `entries`.
pub(super) fn descriptors(entries: &[VirtualEntry]) -> Vec<VirtualEntry> {
    targets(entries)
        .map(|i| VirtualEntry {
            path: entries[i].path.clone(),
            rel_name: stream_name(&entries[i]),
            // The length does not depend on the zone, which is one digit.
            size: Some(ZoneId::Internet.stream_body().len() as u64),
            is_dir: false,
            export: None,
        })
        .collect()
}

/// Whether the stream name fits in `cFileName`. It runs for every entry on every stream request, so
/// the name is not built for it (the UTF-16 length is at most the UTF-8 one).
fn stream_name_fits(entry: &VirtualEntry) -> bool {
    let limit = MAX_NAME - STREAM_SUFFIX.len();
    entry.rel_name.len() <= limit || entry.rel_name.encode_utf16().count() <= limit
}

fn stream_name(entry: &VirtualEntry) -> String {
    format!("{}{STREAM_SUFFIX}", entry.rel_name)
}

/// How many times the body of each entry was handed over and not yet followed by its stream.
///
/// It is counted, not flagged, because one clipboard object can be pasted several times, also at
/// once: a body taken by one paste must not let another mark a file it kept. What is left when the
/// last running transfer ends is dropped ([`clear`](Self::clear)).
#[derive(Default)]
pub(super) struct BodiesTaken(Mutex<HashMap<usize, u32>>);

impl BodiesTaken {
    pub(super) fn record(&self, entry: usize) {
        *self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(entry)
            .or_default() += 1;
    }

    pub(super) fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Whether a body of `entry` is waiting for its stream. Takes it when so.
    pub(super) fn take(&self, entry: usize) -> bool {
        let mut taken = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match taken.get_mut(&entry) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(rel: &str, is_dir: bool) -> VirtualEntry {
        VirtualEntry {
            path: PathBuf::from(rel),
            rel_name: rel.to_string(),
            size: Some(1),
            is_dir,
            export: None,
        }
    }

    /// Fails when a folder or the first file gets a stream, or a nested file gets none.
    #[test]
    fn every_file_but_the_first_entry_gets_a_stream() {
        let entries = [
            entry("a.txt", false),
            entry("dir", true),
            entry(r"dir\b.exe", false),
            entry("c.exe", false),
        ];
        let names: Vec<_> = descriptors(&entries)
            .into_iter()
            .map(|e| e.rel_name)
            .collect();
        assert_eq!(
            names,
            [r"dir\b.exe:Zone.Identifier", "c.exe:Zone.Identifier"]
        );
        assert_eq!(target_of(&entries, 3), None);
        assert_eq!(target_of(&entries, 4), Some(2));
        assert_eq!(target_of(&entries, 5), Some(3));
        assert_eq!(target_of(&entries, 6), None);
    }

    /// Fails when a name that would be truncated is offered, or one that just fits is not.
    #[test]
    fn a_stream_name_that_does_not_fit_is_left_out() {
        let fits = "n".repeat(MAX_NAME - STREAM_SUFFIX.len());
        let entries = [
            entry("a", false),
            entry(&format!("{fits}n"), false),
            entry(&fits, false),
        ];
        assert_eq!(targets(&entries).collect::<Vec<_>>(), [2]);
        assert_eq!(target_of(&entries, 3), Some(2));
    }

    /// Fails when a body lets more than one stream through.
    #[test]
    fn one_body_lets_one_stream_through() {
        let taken = BodiesTaken::default();
        assert!(!taken.take(1));
        taken.record(1);
        assert!(!taken.take(2));
        assert!(taken.take(1));
        assert!(!taken.take(1));
    }
}
