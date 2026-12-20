//! Items of one transfer that would land on the same name, in unattended mode (#3388).
//!
//! The results are read back from real folders, because what has to hold is that no content is lost.
//! **If the collision is missed under Skip, the shell shows its confirmation and the test hangs**
//! instead of failing.

use super::*;
use crate::domain::file_system::{ArrivedBelow, MergedArrivals, NativeCopyOutcome, UnfinishedKind};
use crate::domain::job_ui::UnattendedPolicy::{self, KeepBoth, KeepNewer, Overwrite, Skip};
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::query::set_case_sensitive;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const SETTLED: [UnattendedPolicy; 3] = [Overwrite, Skip, KeepNewer];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Copy,
    Move,
}

/// A temp dir holding an empty destination `d`. `put` creates the sources next to it.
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

    /// Creates a file modified `days` ago.
    fn put(&self, rel: &str, text: &str, days: u64) -> PathBuf {
        let path = self.at(rel);
        std::fs::create_dir_all(path.parent().unwrap()).expect("parent");
        std::fs::write(&path, text).expect("write");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| {
                f.set_modified(SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60))
            })
            .expect("set the time");
        path
    }

    /// Creates a case-sensitive folder. `false` where the attribute cannot be set.
    fn case_sensitive(&self, rel: &str) -> bool {
        std::fs::create_dir_all(self.at(rel)).expect("folder");
        let set = set_case_sensitive(&self.at(rel), true);
        if !set {
            eprintln!("skipped: cannot set the case-sensitive attribute here");
        }
        set
    }

    /// `path=content` of every file and `path\` of every empty folder below `rel`, sorted.
    fn tree(&self, rel: &str) -> Vec<String> {
        fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).expect("read_dir") {
                let path = entry.expect("entry").path();
                let name = path.strip_prefix(root).unwrap().display().to_string();
                if !path.is_dir() {
                    found.push(format!(
                        "{name}={}",
                        std::fs::read_to_string(&path).unwrap()
                    ));
                } else if std::fs::read_dir(&path).unwrap().next().is_none() {
                    found.push(format!("{name}\\"));
                } else {
                    walk(root, &path, found);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.at(rel), &self.at(rel), &mut found);
        found.sort();
        found
    }

    fn run(&self, mode: Mode, policy: UnattendedPolicy, srcs: &[PathBuf]) -> NativeCopyOutcome {
        self.run_to(&self.at("d"), mode, policy, srcs)
    }

    fn run_to(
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
        result.unwrap_or_else(|e| panic!("{mode:?} {policy:?}: {e:?}"));
        outcome
    }
}

/// The sources listed because another item took the name. No other kind of row is expected.
fn left(outcome: &NativeCopyOutcome) -> Vec<PathBuf> {
    outcome
        .unfinished
        .iter()
        .map(|row| {
            assert_eq!(row.kind, UnfinishedKind::SameNameInTransfer, "{row:?}");
            row.src.clone()
        })
        .collect()
}

/// #3401: the opened source folders that tell names apart by case are named, also when the move
/// removed them as empty. Fails when: they are asked after the move, every opened folder is named,
/// or the rule of the destination is taken for that of the source.
#[test]
fn the_opened_folders_that_tell_names_apart_are_named() {
    for mode in [Mode::Copy, Mode::Move] {
        let f = Fixture::new();
        if !f.case_sensitive("s/exact") || !f.case_sensitive("d/plain") {
            return;
        }
        for dir in ["exact", "plain"] {
            f.put(&format!("s/{dir}/a.txt"), "a", 1);
            std::fs::create_dir_all(f.at(&format!("d/{dir}"))).expect("folder");
        }
        let srcs = [f.at("s/exact"), f.at("s/plain")];
        let outcome = f.run(mode, UnattendedPolicy::Skip, &srcs);
        assert_eq!(outcome.exact_opened, vec![f.at("s/exact")], "{mode:?}");
        assert_eq!(f.at("s/exact").exists(), matches!(mode, Mode::Copy));
    }
}

/// `\\localhost\C$\…`, which the shell treats as another volume than `C:`. `None` where the
/// administrative share cannot be reached.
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

/// Fails when: one of two items with the same name is lost, is carried under another name, or stays
/// behind without a row.
#[test]
fn the_first_of_two_is_carried_and_the_other_is_listed() {
    for mode in [Mode::Copy, Mode::Move] {
        for policy in SETTLED {
            let f = Fixture::new();
            let first = f.put(r"x\a.txt", "first", 1);
            let second = f.put(r"y\a.txt", "second", 5);
            let outcome = f.run(mode, policy, &[first.clone(), second.clone()]);

            assert_eq!(f.tree("d"), ["a.txt=first"], "{mode:?} {policy:?}");
            assert_eq!(f.tree("y"), ["a.txt=second"], "{mode:?} {policy:?}");
            assert_eq!(first.exists(), mode == Mode::Copy, "{mode:?} {policy:?}");
            assert_eq!(left(&outcome), [second], "{mode:?} {policy:?}");
            assert_eq!(outcome.dests.len(), 1);
            assert!(!outcome.dests[0].overwrote, "nothing was there before");
        }
    }
}

/// Fails when: the order of submission decides under "Keep the newer one", or the older one is
/// overwritten.
#[test]
fn keep_newer_carries_the_newest_whatever_the_order() {
    for mode in [Mode::Copy, Mode::Move] {
        for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0]] {
            let f = Fixture::new();
            let files = [
                f.put(r"x\a.txt", "old", 9),
                f.put(r"y\a.txt", "newest", 1),
                f.put(r"z\a.txt", "middle", 5),
            ];
            let outcome = f.run(mode, KeepNewer, &order.map(|i| files[i].clone()));
            assert_eq!(f.tree("d"), ["a.txt=newest"], "{mode:?} {order:?}");
            assert!(files[0].exists() && files[2].exists());
            assert_eq!(left(&outcome).len(), 2);
        }
    }
}

/// Fails when: case variants are not taken for one name in an ordinary folder, or are in one that
/// distinguishes case.
#[test]
fn case_variants_collide_only_where_the_destination_ignores_case() {
    for mode in [Mode::Copy, Mode::Move] {
        for policy in SETTLED {
            let f = Fixture::new();
            if !f.case_sensitive("s") || !f.case_sensitive("cs") {
                return;
            }
            let srcs = [f.put(r"s\a.txt", "lower", 1), f.put(r"s\A.txt", "upper", 5)];
            let outcome = f.run(mode, policy, &srcs);
            assert_eq!(f.tree("d"), ["a.txt=lower"], "{mode:?} {policy:?}");
            assert_eq!(left(&outcome), [srcs[1].clone()]);

            let srcs = [f.put(r"s\b.txt", "lower", 1), f.put(r"s\B.txt", "upper", 5)];
            let outcome = f.run_to(&f.at("cs"), mode, policy, &srcs);
            assert_eq!(f.tree("cs"), ["B.txt=upper", "b.txt=lower"]);
            assert!(left(&outcome).is_empty());
        }
    }
}

/// `İ` and `i` + U+0307 share a lowercase form and coexist in an ordinary folder.
///
/// Fails when: names are compared by lowercasing.
#[test]
fn names_that_windows_tells_apart_are_both_carried() {
    let f = Fixture::new();
    let srcs = [f.put("x\\\u{130}", "1", 1), f.put("y\\i\u{307}", "2", 1)];
    let outcome = f.run(Mode::Move, Overwrite, &srcs);
    assert_eq!(f.tree("d").len(), 2);
    assert!(left(&outcome).is_empty());
}

/// Fails when: the second folder is left behind as a whole, or a colliding file in it is lost. The
/// folders that a move empties have to go, and the one that still holds a file has to stay.
#[test]
fn folders_of_the_same_name_are_merged() {
    for mode in [Mode::Copy, Mode::Move] {
        for policy in SETTLED {
            let f = Fixture::new();
            f.put(r"x\box\a.txt", "first", 1);
            f.put(r"x\box\sub\1.txt", "1", 1);
            f.put(r"y\box\a.txt", "second", 5);
            f.put(r"y\box\sub\2.txt", "2", 1);
            let outcome = f.run(mode, policy, &[f.at(r"x\box"), f.at(r"y\box")]);

            let merged = [r"box\a.txt=first", r"box\sub\1.txt=1", r"box\sub\2.txt=2"];
            assert_eq!(f.tree("d"), merged, "{mode:?} {policy:?}");
            assert_eq!(left(&outcome), [f.at(r"y\box\a.txt")]);
            // What a retry needs to put the file back into `box`.
            assert_eq!(outcome.unfinished[0].rel_dir, ["box"]);
            assert_eq!(outcome.unfinished[0].top_src, f.at(r"y\box"));
            if mode == Mode::Move {
                assert_eq!(f.tree("x"), Vec::<String>::new());
                assert_eq!(f.tree("y"), [r"box\a.txt=second"]);
            }
        }
    }
}

/// Fails when: the rule for items of one transfer also protects what was at the destination before.
#[test]
fn an_item_that_was_there_before_is_still_treated_by_the_setting() {
    for (policy, expected, rows) in [
        (Overwrite, "first", 1),
        (Skip, "there", 2),
        (KeepNewer, "there", 2),
    ] {
        let f = Fixture::new();
        let there = f.put(r"d\box\a.txt", "there", 0);
        f.put(r"x\box\a.txt", "first", 3);
        f.put(r"y\box\a.txt", "second", 5);
        f.put(r"y\box\b.txt", "b", 5);
        let outcome = f.run(Mode::Move, policy, &[f.at(r"x\box"), f.at(r"y\box")]);
        assert_eq!(std::fs::read_to_string(there).unwrap(), expected);
        assert_eq!(outcome.unfinished.len(), rows, "{:?}", outcome.unfinished);
        assert!(f.at(r"d\box\b.txt").exists(), "{policy:?}");
        assert!(f.at(r"y\box\a.txt").exists(), "{policy:?}");
    }
}

/// Fails when: names that collide further down in one submitted folder are missed, or the folder
/// created for them takes over the case-sensitivity of the source or loses its hidden attribute.
#[test]
fn a_collision_inside_a_copied_folder_is_found() {
    for policy in SETTLED {
        let f = Fixture::new();
        if !f.case_sensitive(r"s\box\deep") {
            return;
        }
        f.put(r"s\box\deep\a.txt", "lower", 5);
        f.put(r"s\box\deep\A.txt", "upper", 1);
        f.put(r"s\box\other\c.txt", "c", 1);
        let hidden = f.at(r"s\box\deep");
        crud::set_attributes_masked(&hidden, 0x2, 0x2).expect("hide");
        let outcome = f.run(Mode::Copy, policy, &[f.at(r"s\box")]);

        let got = f.tree("d");
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(left(&outcome).len(), 1);
        assert_eq!(outcome.unfinished[0].rel_dir, ["box", "deep"]);
        if policy == KeepNewer {
            assert_eq!(got[0], r"box\deep\A.txt=upper");
        }
        assert_eq!(
            query::directory_name_equivalence(&f.at(r"d\box\deep"), &[]),
            crate::domain::file_system::NameEquivalence::IgnoreCaseAsWindows
        );
        use std::os::windows::fs::MetadataExt;
        let created = std::fs::metadata(f.at(r"d\box\deep")).expect("created");
        assert_ne!(created.file_attributes() & 0x2, 0, "hidden");
    }
}

/// A move to another volume copies and deletes, so the collision inside is real there.
///
/// Fails when: the volume is not looked at, and the content of one of the two is lost.
#[test]
fn a_collision_inside_a_folder_moved_to_another_volume_is_found() {
    for policy in SETTLED {
        let f = Fixture::new();
        let Some(dest) = over_the_share(&f.at("d")) else {
            return;
        };
        if !f.case_sensitive(r"s\box") {
            return;
        }
        f.put(r"s\box\a.txt", "lower", 1);
        f.put(r"s\box\A.txt", "upper", 5);
        let outcome = f.run_to(&dest, Mode::Move, policy, &[f.at(r"s\box")]);

        assert_eq!(f.tree("d").len(), 1);
        assert_eq!(f.tree("s").len(), 1);
        assert_eq!(left(&outcome).len(), 1);
        let content = |tree: Vec<String>| tree[0].rsplit('=').next().unwrap().to_string();
        assert_ne!(content(f.tree("d")), content(f.tree("s")));
    }
}

/// Within a volume the folder is renamed with both files in it.
///
/// Fails when: it is taken apart although nothing collides, so that the move cannot be undone.
#[test]
fn a_folder_moved_within_the_volume_keeps_both() {
    let f = Fixture::new();
    if !f.case_sensitive(r"s\box") {
        return;
    }
    f.put(r"s\box\a.txt", "lower", 1);
    f.put(r"s\box\A.txt", "upper", 5);
    let outcome = f.run(Mode::Move, Overwrite, &[f.at(r"s\box")]);
    assert_eq!(f.tree("d").len(), 2);
    assert_eq!(outcome.dests.len(), 1);
    assert_eq!(outcome.dests[0].src, f.at(r"s\box"));
}

/// Fails when: a folder without any collision is opened. Its children would be recorded instead of
/// itself, and the transfer could not be undone.
#[test]
fn a_folder_without_a_collision_is_carried_whole() {
    for mode in [Mode::Copy, Mode::Move] {
        for policy in SETTLED {
            let f = Fixture::new();
            f.put(r"s\box\a.txt", "a", 1);
            f.put(r"s\other\a.txt", "a", 1);
            let srcs = [f.at(r"s\box"), f.at(r"s\other")];
            let outcome = f.run(mode, policy, &srcs);
            let carried: Vec<PathBuf> = outcome.dests.iter().map(|d| d.src.clone()).collect();
            assert_eq!(carried, srcs, "{mode:?} {policy:?}");
        }
    }
}

/// Fails when: the item placed first is removed by one of the other kind, or the other one is not
/// listed.
#[test]
fn a_file_and_a_folder_of_the_same_name_do_not_replace_each_other() {
    for mode in [Mode::Copy, Mode::Move] {
        for policy in SETTLED {
            for folder_first in [false, true] {
                let f = Fixture::new();
                f.put(r"x\n\in.txt", "in", 1);
                f.put(r"y\n", "file", 1);
                let mut srcs = [f.at(r"y\n"), f.at(r"x\n")];
                if folder_first {
                    srcs.reverse();
                }
                let outcome = f.run(mode, policy, &srcs);
                let expected = if folder_first {
                    r"n\in.txt=in"
                } else {
                    "n=file"
                };
                assert_eq!(f.tree("d"), [expected], "{mode:?} {policy:?}");
                assert_eq!(left(&outcome), [srcs[1].clone()]);
            }
        }
    }
}

/// One of the selected files is in the destination folder already.
///
/// Fails when: the other one overwrites it and it is reported as left at its place.
#[test]
fn an_item_already_at_the_destination_is_not_overwritten() {
    for policy in [Overwrite, KeepNewer] {
        let f = Fixture::new();
        let here = f.put(r"d\a.txt", "here", 5);
        let other = f.put(r"x\a.txt", "other", 1);
        let handling = transfer::ConflictHandling::unattended(policy);
        // The shell may report the one in place as failed, as it does without the other.
        let (outcome, _) = transfer::move_items_partial(
            &[other.clone(), here.clone()],
            None,
            &f.at("d"),
            None,
            None,
            None,
            handling,
        );
        assert_eq!(f.tree("d"), ["a.txt=here"], "{policy:?}");
        assert_eq!(f.tree("x"), ["a.txt=other"], "{policy:?}");
        assert!(outcome.unfinished.iter().any(|row| row.src == other));
    }
}

/// Fails when: "Keep both" stops carrying both.
#[test]
fn keep_both_still_carries_both() {
    let f = Fixture::new();
    let srcs = [f.put(r"x\a.txt", "1", 1), f.put(r"y\a.txt", "2", 1)];
    let outcome = f.run(Mode::Move, KeepBoth, &srcs);
    assert_eq!(f.tree("d").len(), 2);
    assert!(outcome.unfinished.is_empty());
}

/// Fails when: the look into the folders cannot be stopped, or something was carried before it.
#[test]
fn a_cancel_before_the_transfer_carries_nothing() {
    let f = Fixture::new();
    f.put(r"s\box\a.txt", "a", 1);
    let cancelled = std::sync::atomic::AtomicBool::new(true);
    let (_, result) = transfer::copy_items_partial(
        &[f.at(r"s\box")],
        None,
        &f.at("d"),
        None,
        None,
        Some(&cancelled),
        transfer::ConflictHandling::unattended(Overwrite),
        false,
    );
    assert!(matches!(result, Err(AppError::OperationCancelled)));
    assert!(f.tree("d").is_empty());
}

/// Fails when: folders that hold nothing are removed at the source without having been created at the
/// destination. `sub` is only opened, so nothing at all goes to the shell.
#[test]
fn empty_folders_of_the_same_name_are_not_lost() {
    for mode in [Mode::Copy, Mode::Move] {
        for policy in SETTLED {
            let f = Fixture::new();
            std::fs::create_dir_all(f.at(r"x\box\sub")).unwrap();
            std::fs::create_dir_all(f.at(r"y\box\sub")).unwrap();
            let outcome = f.run(mode, policy, &[f.at(r"x\box"), f.at(r"y\box")]);
            assert_eq!(f.tree("d"), [r"box\sub\"], "{mode:?} {policy:?}");
            assert!(left(&outcome).is_empty());
            assert_eq!(f.at(r"x\box").exists(), mode == Mode::Copy);
            assert_eq!(f.at(r"y\box").exists(), mode == Mode::Copy);
        }
    }
}

/// Fails when: a folder that could not be created at the destination is reported as carried, or is
/// removed at the source.
#[test]
fn empty_folders_stay_when_the_destination_folder_cannot_be_created() {
    let f = Fixture::new();
    std::fs::create_dir_all(f.at(r"x\box")).unwrap();
    std::fs::create_dir_all(f.at(r"y\box")).unwrap();
    let dest = f.at("d");
    let icacls = |args: &[&str]| {
        let out = std::process::Command::new("icacls")
            .arg(&dest)
            .args(args)
            .output();
        assert!(out.expect("icacls").status.success(), "{args:?}");
    };
    icacls(&["/deny", "*S-1-1-0:(AD,WD)"]);
    let (outcome, result) = transfer::move_items_partial(
        &[f.at(r"x\box"), f.at(r"y\box")],
        None,
        &dest,
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(Overwrite),
    );
    icacls(&["/remove:d", "*S-1-1-0"]);
    assert!(f.tree("d").is_empty());
    assert!(f.at(r"x\box").exists() && f.at(r"y\box").exists());
    assert!(result.is_err());
    assert_eq!(outcome.unfinished.len(), 2, "{:?}", outcome.unfinished);
}

/// Fails when: an item is taken for another one because the destination was reached through a link, so
/// that it is overwritten and listed as left at its place.
#[test]
fn an_item_already_at_the_destination_is_recognized_through_a_junction() {
    let f = Fixture::new();
    let here = f.put(r"d\a.txt", "here", 5);
    let other = f.put(r"x\a.txt", "other", 1);
    crate::tests::links::make_junction(&f.at("link"), &f.at("d"));
    let _ = transfer::move_items_partial(
        &[other, here],
        None,
        &f.at("link"),
        None,
        None,
        None,
        transfer::ConflictHandling::unattended(Overwrite),
    );
    assert_eq!(f.tree("d"), ["a.txt=here"]);
    assert_eq!(f.tree("x"), ["a.txt=other"]);
}

/// `inner` is carried twice, inside `outer` and by itself, to places with different rules.
///
/// Fails when: what was found for one destination is taken over for the other.
#[test]
fn a_folder_carried_to_two_places_is_judged_for_each() {
    for inner_first in [false, true] {
        let f = Fixture::new();
        if !f.case_sensitive(r"s\outer\inner") || !f.case_sensitive(r"d\outer\inner") {
            return;
        }
        f.put(r"s\outer\inner\a.txt", "lower", 1);
        f.put(r"s\outer\inner\A.txt", "upper", 5);
        let mut srcs = [f.at(r"s\outer"), f.at(r"s\outer\inner")];
        if inner_first {
            srcs.reverse();
        }
        let outcome = f.run(Mode::Copy, Overwrite, &srcs);
        assert_eq!(f.tree(r"d\outer\inner").len(), 2, "{inner_first}");
        assert_eq!(f.tree(r"d\inner").len(), 1, "{inner_first}");
        assert_eq!(left(&outcome).len(), 1, "{inner_first}");
    }
}

/// `F` and `f` are merged, so what is below one of them goes to a destination spelled differently from
/// the one it was looked at for.
///
/// Fails when: a collision below the folder whose spelling gave way is missed.
#[test]
fn a_collision_below_merged_case_variants_is_found() {
    for policy in SETTLED {
        let f = Fixture::new();
        for rel in [r"s\outer", r"s\outer\F\upper\in", r"s\outer\f\lower\in"] {
            if !f.case_sensitive(rel) {
                return;
            }
        }
        for dir in [r"s\outer\F\upper\in", r"s\outer\f\lower\in"] {
            f.put(&format!(r"{dir}\a.txt"), "1", 1);
            f.put(&format!(r"{dir}\A.txt"), "2", 5);
        }
        let outcome = f.run(Mode::Copy, policy, &[f.at(r"s\outer")]);
        assert_eq!(f.tree("d").len(), 2, "{policy:?} {:?}", f.tree("d"));
        assert_eq!(left(&outcome).len(), 2, "{policy:?}");
    }
}

/// #3429: what the shell copied into a folder that was there before is named with its real landing —
/// also in a new subfolder, and in an existing one of another case — and what it skipped is not. Nor is
/// what `box`, submitted beside its own parent folder, brought elsewhere. A folder that was created names
/// nothing. A move names the new subfolder as carried in one piece instead of what is in it (#3446).
///
/// Fails when: the skipped file is listed, the spelling of the source is taken for the landing, or the
/// destination is not looked at.
#[test]
fn the_items_that_arrived_below_a_merged_folder_are_named() {
    for mode in [Mode::Copy, Mode::Move] {
        let f = Fixture::new();
        for rel in ["new.txt", "old.txt", r"box\n.txt", r"sub\deep\m.txt"] {
            f.put(&format!(r"s\F\{rel}"), "sent", 3);
        }
        f.put(r"s\G\g.txt", "sent", 3);
        f.put(r"d\F\old.txt", "kept", 1);
        f.put(r"d\F\BOX\other.txt", "kept", 1);
        f.put(r"d\box\other.txt", "kept", 1);

        let mut srcs = vec![f.at(r"s\F"), f.at(r"s\G")];
        if mode == Mode::Copy {
            srcs.push(f.at(r"s\F\box"));
        }
        let outcome = f.run(mode, KeepNewer, &srcs);
        let [named] = outcome.merged_arrivals.as_slice() else {
            panic!("{mode:?}: {:?}", outcome.merged_arrivals);
        };
        assert_eq!(
            (&named.src, named.whole),
            (&f.at(r"s\F"), false),
            "{mode:?}"
        );
        let mut pairs = named.below.clone();
        pairs.sort();
        let folders: Vec<_> = pairs.extract_if(.., |p| p.dest.is_dir()).collect();
        let pairs: Vec<_> = pairs.into_iter().map(|p| (p.src, p.dest)).collect();
        let pair = |src: &str, dest: &str| (f.at(src), f.at(dest));
        let mut want = vec![
            pair(r"s\F\box\n.txt", r"d\F\BOX\n.txt"),
            pair(r"s\F\new.txt", r"d\F\new.txt"),
        ];
        if mode == Mode::Copy {
            want.push(pair(r"s\F\sub\deep\m.txt", r"d\F\sub\deep\m.txt"));
        } else {
            let below = |src: &str, dest: &str, whole| ArrivedBelow {
                src: f.at(src),
                dest: f.at(dest),
                whole,
            };
            assert_eq!(
                folders,
                [
                    below(r"s\F\box", r"d\F\BOX", false),
                    below(r"s\F\sub", r"d\F\sub", true),
                ]
            );
        }
        assert_eq!(pairs, want, "{mode:?}");
    }
}

/// #3429 (PR#3445 review): `Box` and `box` merge into two folders of those names. Each names only its
/// own children, with the names on the disk. Fails when: the item is looked up with case folded only.
#[test]
fn the_items_that_arrived_below_case_twins_are_kept_apart() {
    use crate::domain::file_system::FileSystem;
    for (mode, twins_first) in [
        (Mode::Copy, false),
        (Mode::Copy, true),
        (Mode::Move, false),
        (Mode::Move, true),
    ] {
        let f = Fixture::new();
        if !f.case_sensitive("s") || !f.case_sensitive("d") {
            return;
        }
        for dir in ["Box", "box"] {
            f.put(&format!(r"s\{dir}\f.txt"), dir, 3);
            f.put(&format!(r"d\{dir}\f.txt"), "kept", 30);
        }
        let mut srcs = [f.at(r"s\Box"), f.at(r"s\box")];
        if twins_first {
            srcs.reverse();
        }
        let outcome = f.run(mode, Overwrite, &srcs);
        assert_eq!(f.tree("d"), [r"Box\f.txt=Box", r"box\f.txt=box"]);
        let fs = crate::infrastructure::local_filesystem::LocalFileSystem::new();
        for MergedArrivals { src, below, .. } in outcome.merged_arrivals.iter() {
            let dir = src.file_name().unwrap();
            let [child] = below.as_slice() else {
                panic!("{mode:?} {twins_first}: {below:?}");
            };
            let want = (src.join("f.txt"), f.at("d").join(dir).join("f.txt"));
            assert_eq!(
                (&child.src, &child.dest),
                (&want.0, &want.1),
                "{twins_first}"
            );
            assert_eq!(
                fs.get_item(&f.at("d").join(dir)).unwrap().name,
                *dir.to_str().unwrap()
            );
        }
        assert_eq!(outcome.merged_arrivals.len(), 2, "{twins_first}");
    }
}

/// #3429 (PR#3445 review): only `Box` merges, and `box` is created beside it. The file of `box` is not
/// named for `Box`, whose own `f.txt` was gone from the source. Fails when: only the items that merged
/// are candidates for the owner.
#[test]
fn the_items_that_arrived_below_a_created_case_twin_are_not_named() {
    for created_first in [false, true] {
        let f = Fixture::new();
        if !f.case_sensitive("s") || !f.case_sensitive("d") {
            return;
        }
        f.put(r"s\Box\sibling.txt", "Box", 3);
        f.put(r"s\box\f.txt", "box", 3);
        f.put(r"d\Box\f.txt", "kept", 30);
        let mut srcs = [f.at(r"s\Box"), f.at(r"s\box")];
        if created_first {
            srcs.reverse();
        }
        let outcome = f.run(Mode::Copy, Overwrite, &srcs);
        assert_eq!(
            f.tree("d"),
            [r"Box\f.txt=kept", r"Box\sibling.txt=Box", r"box\f.txt=box"]
        );
        let [named] = outcome.merged_arrivals.as_slice() else {
            panic!("{created_first}: {:?}", outcome.merged_arrivals);
        };
        assert_eq!(named.src, f.at(r"s\Box"), "{created_first}");
        let pairs: Vec<_> = named.below.iter().map(|p| (&p.src, &p.dest)).collect();
        assert_eq!(
            pairs,
            [(&f.at(r"s\Box\sibling.txt"), &f.at(r"d\Box\sibling.txt"))],
            "{created_first}"
        );
    }
}

/// #3446: a merge in which nothing arrived is still named, with nothing below it, and a move names the
/// merged folders that tell names apart by case, which it removes. Fails when: such a merge cannot be told
/// from a route that notes nothing, or the folders are asked after the move.
#[test]
fn a_move_names_an_empty_merge_and_its_exact_folders() {
    let f = Fixture::new();
    f.put(r"s\F\old.txt", "sent", 3);
    f.put(r"d\F\old.txt", "kept", 1);
    let outcome = f.run(Mode::Move, KeepNewer, &[f.at(r"s\F")]);
    let want = MergedArrivals {
        src: f.at(r"s\F"),
        whole: false,
        below: Vec::new(),
    };
    assert_eq!(outcome.merged_arrivals, [want]);

    if !f.case_sensitive(r"s\G\exact") || !f.case_sensitive(r"s\G\whole") {
        return;
    }
    f.put(r"s\G\exact\a.txt", "sent", 3);
    f.put(r"s\G\whole\a.txt", "sent", 3);
    f.put(r"d\G\exact\b.txt", "kept", 1);
    let outcome = f.run(Mode::Move, KeepNewer, &[f.at(r"s\G")]);
    assert!(!f.at(r"s\G").exists());
    assert_eq!(outcome.exact_opened, [f.at(r"s\G\exact")]);
}
