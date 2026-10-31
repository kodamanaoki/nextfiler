//! State of removable drives (#1495).
//!
//! What it holds is pure state only, and it does no I/O. The decision "can it be removed" is
//! blocking-capable I/O (opening a volume, enumerating devices), so a background thread
//! investigates it and writes the result here. The UI thread only reads here (the read is only a
//! memory reference through a `Mutex`).
//!
//! It holds two sets.
//!
//! - `ejectable`: the drive letters judged removable, and the device nodes that are the removal
//!   targets (looked at by the enabling condition of the command).
//! - `ejecting`: the letters for which removal is being requested (or has been requested and the
//!   drive is awaited to disappear). File watching looks at this and does not set up watching under
//!   such a drive (so that the directory handles NextFiler itself holds do not make removal be
//!   refused). The disconnection of network drives (#1378) also uses this mark for the same reason
//!   (so as not to cause `ERROR_OPEN_FILES` ourselves).
//!
//! The exclusion is per **drive letter**, so a watch that opens the same volume through a mount
//! onto a folder (`C:\mnt\usb`) or an alias of `subst` is not removed (in that case it is refused
//! as "in use").

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, Prefix};
use std::sync::{LazyLock, Mutex};

/// If `path` is any of `E:\…` / `e:` / `\\?\E:\…`, its drive letter (uppercase).
/// `None` for UNC and relative paths. No I/O.
pub fn drive_letter_of_path(path: &Path) -> Option<char> {
    match path.components().next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::Disk(b) | Prefix::VerbatimDisk(b) => Some((b as char).to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    }
}

/// The state of removable drives and of drives being removed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DriveEjectRegistry {
    /// Removable drive letter -> the device node (DEVINST) that becomes the target of the removal
    /// request.
    ///
    /// The node is held in order to look up **other letters hanging off the same device**. A USB
    /// disk with two partitions (`E:` and `F:`) or a multi-slot card reader comes off entirely with
    /// the removal of one letter. If one side's watch is left, NextFiler itself would make the
    /// removal be refused as "in use".
    ejectable: BTreeMap<char, u32>,
    ejecting: BTreeSet<char>,
}

impl DriveEjectRegistry {
    /// Replaces the whole set of removable drive letters and the pairs of their removal-target
    /// nodes.
    pub fn set_ejectable(&mut self, drives: impl IntoIterator<Item = (char, u32)>) {
        self.ejectable = drives
            .into_iter()
            .map(|(c, node)| (c.to_ascii_uppercase(), node))
            .collect();
    }

    /// Whether `letter` has been judged removable.
    pub fn is_ejectable(&self, letter: char) -> bool {
        self.ejectable.contains_key(&letter.to_ascii_uppercase())
    }

    /// The letters hanging off the same device node as `letter` (including itself, ascending).
    /// For a letter whose judgment is not finished or that cannot be removed, only itself.
    pub fn group_of(&self, letter: char) -> Vec<char> {
        let letter = letter.to_ascii_uppercase();
        match self.ejectable.get(&letter) {
            Some(node) => self
                .ejectable
                .iter()
                .filter(|(_, n)| *n == node)
                .map(|(c, _)| *c)
                .collect(),
            None => vec![letter],
        }
    }

    /// Marks all letters of the device containing `letter` as being removed, and returns those
    /// letters. If any of them is already being removed, does nothing and returns `None` (rejects a
    /// double request).
    pub fn begin_ejecting(&mut self, letter: char) -> Option<Vec<char>> {
        let group = self.group_of(letter);
        if group.iter().any(|c| self.ejecting.contains(c)) {
            return None;
        }
        self.ejecting.extend(group.iter().copied());
        Some(group)
    }

    /// Clears the being-removed mark (pass the letters returned by
    /// [`begin_ejecting`](Self::begin_ejecting)).
    pub fn end_ejecting(&mut self, letters: &[char]) {
        for c in letters {
            self.ejecting.remove(&c.to_ascii_uppercase());
        }
    }

    /// Whether `path` is under a drive being removed. Always false for UNC and relative paths.
    pub fn is_ejecting_path(&self, path: &Path) -> bool {
        drive_letter_of_path(path).is_some_and(|c| self.ejecting.contains(&c))
    }

    /// Removes drive letters that no longer exist from the being-removed set (removal completed, or
    /// pulled out after a failure).
    pub fn retain_ejecting_present(&mut self, present: impl IntoIterator<Item = char>) {
        let present: BTreeSet<char> = present
            .into_iter()
            .map(|c| c.to_ascii_uppercase())
            .collect();
        self.ejecting.retain(|c| present.contains(c));
    }
}

/// The state of the whole process. Shared by the background thread's judgment results (writes) and
/// the UI thread's references (reads).
///
/// It is not held per window (`WindowState`) because the devices are common to all windows and the
/// judgment thread does not belong to a window, and the exclusion while being removed must take
/// effect on the watches of **all windows** (if even one watch of another window remains, it is
/// refused).
static REGISTRY: LazyLock<Mutex<DriveEjectRegistry>> =
    LazyLock::new(|| Mutex::new(DriveEjectRegistry::default()));

/// A lock poison (a panic in another thread) does not corrupt the state, which is a simple set, so
/// it is absorbed and execution continues.
fn with<R>(f: impl FnOnce(&mut DriveEjectRegistry) -> R) -> R {
    let mut guard = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Replaces the whole set of removable drive letters and target nodes (from a background thread).
pub fn set_ejectable(drives: impl IntoIterator<Item = (char, u32)>) {
    with(|r| r.set_ejectable(drives));
}

/// Whether `letter` has been judged removable (may be read from the UI thread).
pub fn is_ejectable_drive(letter: char) -> bool {
    with(|r| r.is_ejectable(letter))
}

/// Marks all letters of the device containing `letter` as being removed. `None` if it is already
/// being removed.
pub fn begin_ejecting(letter: char) -> Option<Vec<char>> {
    with(|r| r.begin_ejecting(letter))
}

/// Clears the being-removed mark.
pub fn end_ejecting(letters: &[char]) {
    with(|r| r.end_ejecting(letters));
}

/// Whether `path` is under a drive being removed (looked at by the decision to attach file
/// watching).
pub fn is_ejecting_path(path: &Path) -> bool {
    with(|r| r.is_ejecting_path(path))
}

/// Removes drive letters that no longer exist from the being-removed set.
pub fn retain_ejecting_present(present: impl IntoIterator<Item = char>) {
    with(|r| r.retain_ejecting_present(present));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rejects a double request. If it could not be rejected, removal would run twice on the same
    /// drive.
    #[test]
    fn begin_ejecting_twice_is_refused() {
        let mut r = DriveEjectRegistry::default();
        assert_eq!(r.begin_ejecting('E'), Some(vec!['E']));
        assert_eq!(r.begin_ejecting('E'), None);
        assert_eq!(r.begin_ejecting('e'), None, "case is treated as the same");
    }

    /// Only the matching drive's subtree is regarded as being removed. Other drives, UNC and
    /// relative paths are not swept in.
    #[test]
    fn ejecting_path_matches_only_that_drive() {
        let mut r = DriveEjectRegistry::default();
        r.begin_ejecting('E');
        assert!(r.is_ejecting_path(Path::new(r"E:\x")));
        assert!(r.is_ejecting_path(Path::new(r"e:\")));
        assert!(r.is_ejecting_path(Path::new(r"\\?\E:\x")));
        assert!(!r.is_ejecting_path(Path::new(r"F:\")));
        assert!(!r.is_ejecting_path(Path::new(r"\\server\share")));
        assert!(!r.is_ejecting_path(Path::new(r"relative\x")));
    }

    #[test]
    fn end_ejecting_releases() {
        let mut r = DriveEjectRegistry::default();
        r.begin_ejecting('E');
        r.end_ejecting(&['E']);
        assert!(!r.is_ejecting_path(Path::new(r"E:\x")));
        assert!(
            r.begin_ejecting('E').is_some(),
            "it can be requested again after release"
        );
    }

    /// Only the letters that were pulled out and no longer exist are removed, and letters that
    /// still exist remain.
    #[test]
    fn retain_present_drops_removed_letters() {
        let mut r = DriveEjectRegistry::default();
        r.begin_ejecting('E');
        r.begin_ejecting('F');
        r.retain_ejecting_present(['C', 'F']);
        assert!(!r.is_ejecting_path(Path::new(r"E:\")));
        assert!(r.is_ejecting_path(Path::new(r"F:\")));
    }

    #[test]
    fn set_ejectable_replaces_whole_set() {
        let mut r = DriveEjectRegistry::default();
        r.set_ejectable([('E', 1), ('F', 2)]);
        assert!(r.is_ejectable('E') && r.is_ejectable('f'));
        r.set_ejectable([('G', 3)]);
        assert!(!r.is_ejectable('E') && !r.is_ejectable('F'));
        assert!(r.is_ejectable('G'));
    }

    /// Another partition of the same device also becomes being removed together. If only one side
    /// did, NextFiler's own watch that has the other open would make the removal be refused.
    #[test]
    fn ejecting_marks_every_letter_of_the_same_device() {
        let mut r = DriveEjectRegistry::default();
        r.set_ejectable([('E', 7), ('F', 7), ('G', 9)]);
        assert_eq!(r.begin_ejecting('E'), Some(vec!['E', 'F']));
        assert!(
            r.is_ejecting_path(Path::new(r"F:\x")),
            "F: of the same device is also excluded"
        );
        assert!(
            !r.is_ejecting_path(Path::new(r"G:\x")),
            "a different device is not swept in"
        );
        assert_eq!(
            r.begin_ejecting('F'),
            None,
            "a double request on the same device is also rejected"
        );
        r.end_ejecting(&['E', 'F']);
        assert!(!r.is_ejecting_path(Path::new(r"F:\x")));
    }

    /// A letter whose judgment is not finished (not in the cache) makes only itself being removed.
    #[test]
    fn unknown_letter_groups_alone() {
        let mut r = DriveEjectRegistry::default();
        r.set_ejectable([('F', 7)]);
        assert_eq!(r.begin_ejecting('E'), Some(vec!['E']));
    }

    #[test]
    fn drive_letter_of_path_accepts_disk_forms_only() {
        assert_eq!(drive_letter_of_path(Path::new(r"e:\a\b")), Some('E'));
        assert_eq!(drive_letter_of_path(Path::new(r"\\?\E:\a")), Some('E'));
        assert_eq!(drive_letter_of_path(Path::new(r"\\server\share\a")), None);
        assert_eq!(drive_letter_of_path(Path::new(r"a\b")), None);
    }
}
