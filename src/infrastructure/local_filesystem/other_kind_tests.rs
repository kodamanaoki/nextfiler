//! A file and a folder with the same name, one at the source and one at the destination (#3409).
//!
//! The results are read back from real folders, because what has to hold is that nothing at the
//! destination is lost. With "Overwrite" the shell deleted a file that was in the way of a folder,
//! and the file was not in the Recycle Bin.

use super::*;
use crate::domain::file_system::{
    FailureDetail, NativeCopyOutcome, UnfinishedItem, UnfinishedKind,
};
use crate::domain::job_ui::UnattendedPolicy::{self, KeepBoth, KeepNewer, Overwrite, Skip};
use crate::infrastructure::com_scope::ComScope;
use std::path::{Path, PathBuf};

const POLICIES: [UnattendedPolicy; 4] = [Overwrite, KeepNewer, Skip, KeepBoth];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Copy,
    Move,
}

/// A temp dir holding the sources in `s` and the destination `d`.
struct Fixture {
    root: tempfile::TempDir,
    _com: ComScope,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::TempDir::new().expect("temp dir");
        std::fs::create_dir(root.path().join("d")).expect("destination");
        Self {
            root,
            _com: ComScope::new(),
        }
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    fn put(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).expect("parent");
        std::fs::write(&path, text).expect("write");
        path
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.at(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    /// The outcome, whatever the result: a listed failure makes it `Err(ItemsNotTransferred)`.
    fn run(
        &self,
        dest: &Path,
        mode: Mode,
        policy: UnattendedPolicy,
        srcs: &[PathBuf],
    ) -> NativeCopyOutcome {
        let handling = transfer::ConflictHandling::unattended(policy);
        let (outcome, result) = match mode {
            Mode::Copy => {
                transfer::copy_items_partial(srcs, None, dest, None, None, None, handling, false)
            }
            Mode::Move => {
                transfer::move_items_partial(srcs, None, dest, None, None, None, handling)
            }
        };
        if let Err(e) = &result {
            assert!(
                matches!(e, AppError::ItemsNotTransferred(_)),
                "{mode:?} {policy:?}: {e:?}"
            );
        }
        outcome
    }

    /// The destination, directly and over `\\localhost\C$\…` (which the shell treats as another
    /// volume). The second is left out where the administrative share cannot be reached.
    fn destinations(&self) -> Vec<PathBuf> {
        let mut found = vec![self.at("d")];
        found.extend(over_the_share(&self.at("d")));
        found
    }
}

fn over_the_share(path: &Path) -> Option<PathBuf> {
    let text = path.to_str()?;
    let (drive, rest) = text.split_once(":\\")?;
    let share = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
    if !share.is_dir() {
        eprintln!("skipped: the administrative share cannot be reached");
        return None;
    }
    Some(share)
}

fn is_other_kind_row(row: &UnfinishedItem) -> bool {
    matches!(
        &row.kind,
        UnfinishedKind::Failed {
            detail: FailureDetail::Localized {
                key: "transfer-report-detail-other-kind",
                ..
            }
        }
    )
}

/// What has to hold for the source item `src`, which met an item of the other kind.
fn check_rows(outcome: &NativeCopyOutcome, policy: UnattendedPolicy, src: &Path, label: &str) {
    match policy {
        Overwrite | KeepNewer => {
            assert_eq!(
                outcome.unfinished.len(),
                1,
                "{label}: {:?}",
                outcome.unfinished
            );
            let row = &outcome.unfinished[0];
            assert!(is_other_kind_row(row), "{label}: {row:?}");
            assert_eq!(row.src, src, "{label}");
        }
        Skip => {
            assert!(
                outcome
                    .unfinished
                    .iter()
                    .any(|row| row.src == src && row.kind == UnfinishedKind::Skipped),
                "{label}: {:?}",
                outcome.unfinished
            );
        }
        // Carried under another name.
        KeepBoth => assert!(
            outcome.unfinished.is_empty(),
            "{label}: {:?}",
            outcome.unfinished
        ),
    }
}

/// Fails when: a file in the way of a folder is deleted (the shell did so with "Overwrite" for a
/// copy and for a move to another volume), the folder is created in its place, the source of a move
/// is lost, or the row is missing or gives another reason.
#[test]
fn a_folder_onto_a_file_leaves_both() {
    for mode in [Mode::Copy, Mode::Move] {
        for policy in POLICIES {
            let f = Fixture::new();
            for dest in f.destinations() {
                let label = format!("{mode:?} {policy:?} {dest:?}");
                let _ = std::fs::remove_dir_all(f.at("s"));
                f.put(r"s\box\a.txt", "in the folder");
                let _ = std::fs::remove_dir_all(f.at("d"));
                f.put(r"d\box", "KEEP");
                let src = f.at(r"s\box");

                let outcome = f.run(&dest, mode, policy, std::slice::from_ref(&src));

                assert!(f.at(r"d\box").is_file(), "{label}");
                assert_eq!(f.read(r"d\box"), "KEEP", "{label}");
                if policy == KeepBoth {
                    continue;
                }
                assert_eq!(f.read(r"s\box\a.txt"), "in the folder", "{label}");
                assert_eq!(
                    std::fs::read_dir(f.at("d")).unwrap().count(),
                    1,
                    "{label}: nothing else is created"
                );
                check_rows(&outcome, policy, &src, &label);
            }
        }
    }
}

/// Fails when: a folder in the way of a file loses its content, or the row gives the text Windows
/// finds for the number (about the "NapAgent service") instead of the reason.
#[test]
fn a_file_onto_a_folder_leaves_both() {
    for mode in [Mode::Copy, Mode::Move] {
        for policy in POLICIES {
            let f = Fixture::new();
            for dest in f.destinations() {
                let label = format!("{mode:?} {policy:?} {dest:?}");
                let _ = std::fs::remove_dir_all(f.at("s"));
                let src = f.put(r"s\note.txt", "the file");
                let _ = std::fs::remove_dir_all(f.at("d"));
                f.put(r"d\note.txt\keep.txt", "KEEP");

                let outcome = f.run(&dest, mode, policy, std::slice::from_ref(&src));

                assert_eq!(f.read(r"d\note.txt\keep.txt"), "KEEP", "{label}");
                if policy == KeepBoth {
                    continue;
                }
                assert_eq!(f.read(r"s\note.txt"), "the file", "{label}");
                check_rows(&outcome, policy, &src, &label);
            }
        }
    }
}

/// Fails when: inside a folder that is merged, a file in the way of a folder is deleted, or the
/// merge stops overwriting the other files ("Overwrite").
#[test]
fn a_collision_inside_a_merged_folder_leaves_both() {
    for mode in [Mode::Copy, Mode::Move] {
        let f = Fixture::new();
        for dest in f.destinations() {
            let label = format!("{mode:?} {dest:?}");
            let _ = std::fs::remove_dir_all(f.at("s"));
            f.put(r"s\merge\x\b.txt", "in the folder");
            f.put(r"s\merge\y.txt", "NEW");
            f.put(r"s\merge\deep\z.txt", "NEW-DEEP");
            let _ = std::fs::remove_dir_all(f.at("d"));
            f.put(r"d\merge\x", "KEEP");
            f.put(r"d\merge\y.txt", "OLD");
            f.put(r"d\merge\deep\z.txt", "OLD-DEEP");
            f.put(r"d\merge\deep\only.txt", "ONLY");
            let src = f.at(r"s\merge");

            let outcome = f.run(&dest, mode, Overwrite, std::slice::from_ref(&src));

            assert_eq!(f.read(r"d\merge\x"), "KEEP", "{label}");
            assert_eq!(f.read(r"d\merge\y.txt"), "NEW", "{label}");
            assert_eq!(f.read(r"d\merge\deep\z.txt"), "NEW-DEEP", "{label}");
            assert_eq!(f.read(r"d\merge\deep\only.txt"), "ONLY", "{label}");
            assert_eq!(f.read(r"s\merge\x\b.txt"), "in the folder", "{label}");
            assert_eq!(
                f.at(r"s\merge\y.txt").exists(),
                mode == Mode::Copy,
                "{label}"
            );
            assert_eq!(
                outcome.unfinished.len(),
                1,
                "{label}: {:?}",
                outcome.unfinished
            );
            assert!(is_other_kind_row(&outcome.unfinished[0]), "{label}");
            assert_eq!(outcome.unfinished[0].src, f.at(r"s\merge\x"), "{label}");
        }
    }
}
