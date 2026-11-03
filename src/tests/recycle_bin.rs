//! Handles the items a test sent to the **real Recycle Bin** in a form that can be reclaimed even
//! when the test fails or is interrupted (#1786).
//!
//! # Why centralize
//!
//! Sending to the Recycle Bin can only be verified with the real API (whether the result of
//! throwing the shell's `IFileOperation` with `FOF_ALLOWUNDO` really lands in the Recycle Bin,
//! and whether `$R` can be captured, i.e. whether Undo works). So the tests use the
//! **developer's real Recycle Bin**. Using it cannot be avoided, but **sending and leaving it**
//! leaves one item behind on every run.
//!
//! That is what had happened. At cleanup time the Recycle Bin held 9 kinds × 10 items, made up of
//! 4 places in `reparse_point_tests`, 4 places in `local_filesystem::tests` and 1 place in
//! `tests/local_filesystem_test` — **none of them has cleanup on the success route**, so every
//! `cargo test` run grew the bin monotonically by 9 items. On top of that,
//! `shell_action::live_shell_tests` put its cleanup on the **last line of the success route**, so
//! only the runs that failed at an `assert!` in the middle left items behind (the filing of
//! #1786 pointed at this one place).
//!
//! **This defect does not turn a test red.** No number of green runs can detect it, so it keeps
//! progressing for months until a person looks into the real Recycle Bin. It is exactly the same
//! shape as #1708 (the sibling of the settings directly under `%TEMP%`) recurring.
//!
//! # Rule
//!
//! **When a test sends to the Recycle Bin, it goes through [`Recycled`].** The cleanup runs in
//! `Drop`, not through a return value, so it is done even when an `assert!` in the middle fails,
//! when a `?` returns early, or when another test panics (the same pattern as #1690, where making
//! the gate an `mpsc::Receiver` means the cleanup holds on drop even after a panic).
//!
//! This rule is bound by the scan in `tests/recycle_bin_residue_test.rs`.
//!
//! # Where the scan cannot bind (#1920 / #1929)
//!
//! **Neither this rule nor the scan reaches a Recycle Bin send that happens outside the test,
//! inside the code under test.** A cross-FS move is "copy, then delete the source", and that
//! delete is `delete_items` inside `JobManager` (`jobs.rs`), i.e. a send to the Recycle Bin. It is
//! production code, so it cannot be a target of the scan (making it one would turn the product's
//! own implementation into a violation), and the captured `$R` path is thrown away there, so
//! there is nothing to hand to [`Recycled`]. In measurement, two tests for modification-time
//! preservation left 63 each of `top` and `a.txt` in the real Recycle Bin by this route.
//!
//! That is handled by [`SweptTempDir`]. Instead of material to hold, it matches on whether the
//! Recycle Bin side's "original location" is under its own temporary directory. It closes at the
//! **exit (i.e. where the leftovers sit), not by counting and closing the entrances**, so even if
//! the same loophole grows on another route, the same single mechanism catches it.
//!
//! **And the sweep cannot be chosen** (#1929). In #1920 the temporary directory that sweeps was
//! handed out by a separate function, but that **bet on the writer choosing the right one**: if
//! someone writing a new move test that passes two real FSs picks a plain temporary directory,
//! neither the scan nor `the_sanctioned_guard_is_alive` reacts, and the leftovers grow
//! monotonically again. #1920 itself had progressed to 149 items in exactly that shape, so there
//! is no reason to make the same bet once more. **The only entrance this module hands out is
//! [`temp_dir`]**, and what it returns is always the type that sweeps.
//!
//! (The leftovers grow with every run, so the counts that appear in this doc — 126 / 127 / 149 —
//! are **all values counted at different points in time**. Their magnitude means nothing.)
//!
//! # The hole that remains
//!
//! **What is bound is only "the entrance this module hands out".** If one calls a plain
//! [`tempfile::tempdir`], no sweep is attached, and neither the scan of
//! `tests/recycle_bin_residue_test.rs` nor `tests/temp_file_ownership_test.rs` (which forbids only
//! `NamedTempFile::new(`) reacts — the same failure that #1929 closed can be built again by
//! changing the name of the thing one picks. Moreover `docs/dev/development/testing_strategy.md`
//! recommends `tempfile::tempdir()` for the infra tests, so **that is what a writer naturally
//! picks** (a caveat about the Recycle Bin was added to the same section).
//!
//! Closing this mechanically would mean taking on the 456 plain temporary directories in the whole
//! repository. A form narrowed to "`tempfile::tempdir()` inside a file that builds a real FS"
//! would go back to the false positives of #1682, so it was not adopted. **Writing down that the
//! hole exists is the honest handling available now.**
//!
//! # Runs whose whole process was killed (#1935)
//!
//! `Drop` cannot save a forced termination of the process (a kill on timeout, an abort on a double
//! panic). So the name of the temporary directory that [`temp_dir`] creates carries
//! [`TEMP_DIR_PREFIX`] and the PID, which makes the leftovers **recognizable afterwards as one's
//! own**. The Recycle Bin keeps the "original location" of an item, so this single mark identifies
//! the leftovers of every site without rewriting the file names per fixture.
//!
//! At the time of #1786 this stopped at being able to tell them apart, but **if they can be told
//! apart, they can be reclaimed**. Once per process, [`temp_dir`] looks in `%TEMP%` for temporary
//! directories that "carry the mark, are not its own, and have a PID whose process no longer
//! exists", and cleans them up together with their Recycle Bin items ([`reap_orphans`]). It
//! **cleans up only when it can state that the process is gone**, so the temporary directories of
//! a `cargo test` running in another session are not targets.
//!
//! **The user's items are still out of scope.** Only what was "sent from a marked location" is
//! deleted, and the evidence for that is the Recycle Bin side's "original location". Only the
//! retry from a note (the #1969 section below) has no "original location", so it instead checks
//! **whether it is the same entity as when it was noted** ([`Noted`]).
//!
//! # A `$I` that could not be deleted is noted (#1969)
//!
//! In a run where the paired `$I` could not be deleted after the `$R` was (another process has it
//! open without delete sharing), **that orphaned `$I` appears in no enumeration** — the shell
//! makes an item only when `$I` and `$R` are both present as a pair, so neither
//! [`sweep_bin_complaint`], nor the user's Recycle Bin, nor `SHQueryRecycleBin` can find it (the
//! measurement of #1964). [`reap_orphans`] names the `$R`, so it does not reach this either.
//!
//! So **the path is noted at the moment the delete fails**. The place for it is
//! [`orphan_note_dir`] — its name has the form that [`reap_orphans`] picks up (mark + PID), so the
//! next run picks it up as is, and the first stage of [`reap_one`] ([`retry_noted_metadata`])
//! deletes again. When the record becomes empty, the note destination is cleaned up with it.
//!
//! **It is the same shape as #1935** — "if they can be told apart, they can be reclaimed". That
//! one is for a killed run, this one for a `$I` that could not be deleted because of a sharing
//! violation, and both **hand the next run material to name the leftovers**.
//!
//! The note holds **raw UTF-16LE separated by NUL** ([`encode_notes`]). The `$I` name inherits only
//! the extension from the original name, so writing it as text would collapse a lone surrogate and
//! point at **a different file** (#1563 / #1785). The record read back goes through two stages
//! every time, [`metadata_is_purgeable`] (shape) and [`noted_identity`] (identity) — the safety
//! valve remains the single place [`recycled_metadata_path`], with "is it the one that noted it"
//! added there.
//!
//! # Reclaiming does not use the `undelete` verb (#1922)
//!
//! Reclaiming is not "restore to the original location" but **deleting the `$I` paired with the
//! `$R` with plain `std::fs`**. This is because the shell's verb execution registers with the
//! progress aggregation (class `OperationStatusWindow`) and there is no way to suppress that — in
//! the middle of `cargo test`, "N running actions" appeared on the developer's screen (8 measured
//! in one full `--lib` run). `IFileOperation` can be suppressed with `FOF_SILENT`, but the verb
//! has no flag corresponding to it (the measurement is in the doc of
//! [`shell_action::items_deleted_under`]).
//!
//! **From the viewpoint of reclaiming it is equivalent.** The restored entity was deleted right
//! afterwards anyway, so the restoring step added nothing to the check.
//!
//! **The number of tests that hit the verb in the default `cargo test` is 0** (#2683). Even after
//! #1922, 4 tests that call `restore_items` themselves created one progress window each on every
//! run. The check of the real `undelete` has been moved to 2 manually run (`#[ignore]`) tests —
//! `the_undelete_verb_restores_a_plain_and_a_lone_surrogate_row` in
//! `shell_action::live_shell_tests`, and
//! `tests::the_undelete_verb_leaves_the_pair_metadata_behind`, which pins the Windows behavior
//! that a restore leaves the paired `$I` behind. The 3 tests that hit the verb in
//! `shell_action_delete_probe` are `#[ignore]` as well. **This 0 is guarded by
//! `tests/shell_verb_test_ignored_test.rs`** — adding a test that hits the verb without
//! `#[ignore]` turns it red.
//!
//! **Because it deletes directly under the Recycle Bin, the safety valve is placed in a single
//! place, [`recycled_metadata_path`].**
//!
//! # Price
//!
//! The Recycle Bin is **enumerated** to choose the targets. So **the cost of one run is
//! proportional to the contents of the user's Recycle Bin** — it grows with the size of the bin
//! (in #1571, enumerating 8170 items took hundreds of ms to seconds).
//!
//! This price is the cost of "using the real Recycle Bin", not something the guard added — whatever
//! was sent must be cleaned up by somebody. **When adding Recycle Bin sends, be aware that each
//! one adds this cost every time.**
//!
//! However, the [`Recycled`] side **no longer pays the enumeration** (#1922). It can delete the
//! `$R` path it holds as is, so no enumeration for matching is needed — that was the part which, in
//! the earlier measurement (a Recycle Bin of 115 items), took 72–783 ms per restore and about +1.4
//! seconds in the wall clock of the whole `cargo test --lib`.
//!
//! **The sweep cannot be said to be the same.** [`temp_dir`] pays one enumeration even in a run
//! that sent nothing (the price of dropping the opt-in in #1929). Measuring with 0 / 40 / 120 / 280
//! items put into the same Recycle Bin, a sweep with 0 hits costs **about 0.10 ms per item with
//! almost 0 intercept** — 40–100 µs for an empty bin and 26–30 ms for 280 items. It is charged
//! once for every time `cargo test --lib` creates a temporary directory (41, helpers included), so
//! **the cost is directly proportional to the number of items in the user's Recycle Bin**.
//!
//! **If the Recycle Bin is empty it does not show in the wall clock.** Measuring `cargo test --lib`
//! three times each gave 5.00 / 5.03 / 4.72 seconds (before the change of #1929) against 5.32 /
//! 4.86 / 5.09 seconds (after), and the difference is buried in the run-to-run variation. **It
//! becomes visible only after the Recycle Bin exceeds several hundred items**, and even then the
//! fix is "empty the Recycle Bin", not "put the guard back to opt-in".
//!
//! **The main part of this cost is that the sweep side pays the enumeration even with 0 hits**; the
//! part that was spent on the hit items (restore at 85 ms per item in the measurement of #1929)
//! disappeared in #1922. What is spent is the enumeration and reading the properties of all items,
//! and that is the same amount whatever one does, as long as the targets are chosen.
//!
//! With #1953 the `read_dir` of `$Recycle.Bin\<SID>` was added **twice, on both sides of the
//! enumeration**. That too is proportional to the number of items, but it is an order of magnitude
//! smaller than the shell's enumeration and property reading (1–3 ms per call with 510 entries on
//! the development machine). Only in a run where the Recycle Bin moved during the enumeration is
//! it measured again, up to [`STABLE_COUNT_ATTEMPTS`] times, until the counts agree (the doc of
//! [`sweep_bin_complaint`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::domain::error::AppError;
use crate::domain::file_system::{DeleteOutcome, TrashedItem, WritableFileSystem};
use crate::infrastructure::local_filesystem::{LocalFileSystem, shell_action};
use crate::infrastructure::user_sid::current_user_sid;
use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, STILL_ACTIVE};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// The mark put in the name of the temporary directory of a test that uses the Recycle Bin.
///
/// It is there to tell, from the Recycle Bin's "original location", the leftovers of a run whose
/// whole process was killed so that `Drop` did not run.
pub const TEMP_DIR_PREFIX: &str = "nextfiler_test_";

/// A plain temporary directory with the mark and the PID in its name. **No sweep is attached.**
///
/// It is not public. That an entrance handing out a temporary directory that does not sweep exists
/// at all is the defect of #1929, and `the_sanctioned_guard_is_alive` in
/// `tests/recycle_bin_residue_test.rs` binds that.
fn marked_temp_dir() -> tempfile::TempDir {
    try_marked_temp_dir().expect("failed to create the temporary directory for the test")
}

/// The **non-failing version** of [`marked_temp_dir`]. The shape of the name is decided in this
/// one place.
///
/// It is separate for the sake of [`orphan_note_dir`] — that is called from inside `Drop`, so it
/// cannot panic (the doc of [`Recycled::drop`]). If the shape of the name (the spelling that
/// [`orphan_pid`] can pick up) were written in 2 places, fixing only one would leave the next run
/// unable to pick up the leftovers.
fn try_marked_temp_dir() -> Option<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix(&format!("{TEMP_DIR_PREFIX}{}_", std::process::id()))
        .tempdir()
        .ok()
}

/// The temporary directory of a test that uses the Recycle Bin. **The only entrance this module
/// hands out** (#1929).
///
/// Its name carries [`TEMP_DIR_PREFIX`] and the PID (#1786), and when it is dropped it sweeps the
/// items that entered the Recycle Bin **from under it** (#1920). The material to be sent to the
/// Recycle Bin must **always be created under this** — with a plain [`tempfile::TempDir::new`] the
/// name is an indistinguishable `.tmpXXXXXX`, so the source of a run left behind by a kill cannot
/// be known, and no sweep is attached either.
///
/// # Do not let the caller choose the sweep
///
/// In #1920 the type that sweeps was handed out by a separate function (`swept_temp_dir`). But
/// **once the choice of which to use is left to the writer, a run that chose wrongly silently
/// grows the leftovers** — the Recycle Bin sends inside a job cannot be bound by the scan, so it
/// does not even turn red. So the entrance was made one and the choice was removed.
///
/// The price (one enumeration even in a run that sent nothing) is in the "Price" section of the
/// module doc.
///
/// What the test sends to the Recycle Bin itself is held by [`Recycled`]. Both may happen — the
/// sweep moves only "what is still in the Recycle Bin", so what an earlier-dropped [`Recycled`]
/// already restored is not a target.
///
/// # COM initialization is required
///
/// The sweep goes through the enumeration of the Recycle Bin and the reading of properties, so
/// **use it in a test that has set up a `ComScope`** (it fails with `CO_E_NOTINITIALIZED` already
/// at the resolution of the property key; measured). A forgotten setup is made to **panic at
/// construction** — carried over into `Drop`, the only thing that can report is the `eprintln!` of
/// [`FAILURE_MARKER`], and it falls toward the side where **the leftovers silently grow**. That is
/// exactly the same ending as #1786 / #1920, so it is turned red where it can be turned red.
pub fn temp_dir() -> SweptTempDir {
    // Fail a run that forgot to set up COM **here**. Carried over to `Drop`, only an `eprintln!`
    // can be emitted.
    shell_action::deleted_from_key()
        .expect("failed to prepare the sweep (is a `ComScope` set up?)");
    reap_orphans_once();
    SweptTempDir {
        temp: Some(marked_temp_dir()),
    }
}

/// Reclaims the leftovers of failed runs (#1935). Runs **only once per process**.
///
/// Running it every time a temporary directory is created would not pick up more (the targets are
/// the leftovers of runs before this one, and they do not grow during this run). The cost is as
/// in [`reap_orphans`] below.
fn reap_orphans_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    once_behind_the_gate(&ONCE, reap_orphans);
}

/// Runs `once` **inside** [`ENUM_GATE`] (#1980).
///
/// # The lock order is one-way: `ENUM_GATE` → `Once`
///
/// [`reap_orphans`] goes through [`sweep_bin_complaint`], so it needs [`ENUM_GATE`]. Written
/// naively as `ONCE.call_once(reap_orphans)`, the order taken is reversed depending on the route:
///
/// - the side that holds the `Once` and waits for the `read` of `ENUM_GATE` (the thread that
///   called [`temp_dir`] first)
/// - the side that holds the `write` of `ENUM_GATE` and waits for the `Once` (a test that calls
///   [`temp_dir`] after taking [`EnumGateExclusive`])
///
/// When these two interlock, **every [`temp_dir`] stops** (measured: with 4 marks of dead PIDs it
/// hung in 2 of 3 runs. It is green with `--test-threads=1`, and green without marks —
/// [`reap_orphans`] calls [`reap_one`] only when leftovers are found, so it appears **only in the
/// run after a failed run**).
///
/// So **holding the gate is made the condition for entering the `Once`**. Then, to be "inside the
/// `Once`", one either holds the `read` (= cannot take the `write`), or holds the `write` itself
/// (= there is nobody to wait for) — **a state where the side waiting for the `Once` stays holding
/// the gate cannot be built, structurally**.
///
/// A thread holding the `write` is passed through by [`enum_gate_shared`], so instead of waiting
/// it **runs `once` itself**. The sweep inside it passes through the same mark.
///
/// # A finished run does not touch the gate
///
/// The short-circuit of [`std::sync::Once::is_completed`] is **for cost** (correctness does not
/// need it). Without it, for as long as a test that holds the `write` for a long time
/// ([`a_sweep_that_cannot_see_every_item_keeps_its_temp_dir`]) runs, every concurrent
/// [`temp_dir`] would be made to wait at construction.
///
/// [`a_sweep_that_cannot_see_every_item_keeps_its_temp_dir`]: tests::a_sweep_that_cannot_see_every_item_keeps_its_temp_dir
/// [`EnumGateExclusive`]: tests::EnumGateExclusive
fn once_behind_the_gate(once: &std::sync::Once, body: impl FnOnce()) {
    if once.is_completed() {
        return;
    }
    let _gate = enum_gate_shared();
    once.call_once(body);
}

/// Cleans up, together with their Recycle Bin items, the temporary directories left by a **run that
/// is no longer running** (#1935).
///
/// # Why a third stage is needed
///
/// [`Recycled`] and [`SweptTempDir`] both run in `Drop`, so **neither reaches a run whose whole
/// process went down** (a kill on timeout, an abort on a double panic). At the time of #1786 this
/// stopped at putting a mark and the PID in the name, on the reasoning "it cannot be cleaned up in
/// principle, so make it recognizable afterwards as one's own" — but **if they can be told apart,
/// they can be reclaimed**.
///
/// The state reported in #1935 (the temporary directory remained with its contents, and only 1 of
/// the 3 items sent is in the Recycle Bin) matches exactly this shape — a run that went down
/// **in the middle of** deleting the `$R` items that [`Recycled::drop`] holds. It could not be
/// reproduced even in 1,136 rounds under load, so it cannot be asserted, but **the lack of a stage
/// that picks up a failed run is itself the hole**.
///
/// # Three conditions decide whose leftovers they are
///
/// 1. the name is `<TEMP_DIR_PREFIX><pid>_…` (the shape [`marked_temp_dir`] creates)
/// 2. `<pid>` is not our own
/// 3. the **process of `<pid>` was confirmed not to exist** ([`process_exists`])
///
/// 3 is needed — deleting the temporary directory of a `cargo test` in another session that is
/// **running right now** would break that other test. The decision falls toward "clean up only
/// when it can state the process is gone", so if the PID has been reused, the cleanup is merely
/// skipped.
///
/// There is no room to drag in the user's items (only what was sent from a place carrying the
/// mark of 1 is deleted).
///
/// # Price
///
/// Normally just one enumeration of `%TEMP%`. **The Recycle Bin is enumerated only when leftovers
/// are found**, so as long as things are tidy no additional cost is incurred (enumerating the
/// Recycle Bin is proportional to its contents; #1571).
fn reap_orphans() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(orphan_pid) else {
            continue;
        };
        if pid == std::process::id() || process_exists(pid) {
            continue;
        }
        if let Some(complaint) = reap_one(&entry.path()) {
            eprintln!("{FAILURE_MARKER} {complaint} in a failed run (will retry on the next run)");
        }
    }
}

/// Reclaims the leftovers of one run — deletes again the noted `$I`, deletes the Recycle Bin part,
/// then removes the temporary directory itself.
///
/// There are two callers — [`reap_orphans`] (any state a failed run left) and
/// [`SweptTempDir::drop`] (the `TempDir` it owns). Only the counterpart differs and the procedure
/// is the same, so it is **placed in one place** (#1952). `SweptTempDir::drop` used to write the
/// same two stages itself, but it dropped only the "keep" decision below — the field's `TempDir`
/// removed the directory right afterwards, so there was no way to write it.
///
/// # Independent of the state of the original location (#1922)
///
/// It used to **empty the contents before restoring**. A restore (the `undelete` verb) shows the
/// shell's overwrite confirmation modally when the same name has been recreated at the original
/// location, so the conflicting thing had to be deleted first. Now that the sweep is a direct
/// deletion of `$R`/`$I`, the Recycle Bin side never looks at the original location — neither the
/// stage that empties it nor the stage that skips a run that could not empty it is needed.
///
/// **The Recycle Bin side is deleted first.** Even if the removal ([`remove_dir_complaint`])
/// fails, the Recycle Bin leftovers are already gone. In the reverse order, a run whose removal
/// failed would leave the whole Recycle Bin side behind.
///
/// # A run that could not be fully reclaimed keeps the directory
///
/// When the Recycle Bin side could not be fully deleted (the `$R` is open in another process
/// without delete sharing, or the enumeration of the Recycle Bin failed temporarily), it must not
/// go on to the removal. The only material by which [`reap_orphans`] can name the `$R` is "a
/// marked directory in `%TEMP%`", so **if the mark is deleted first, no stage can pick it up from
/// the next run on even after the lock is released** (only the one line of [`FAILURE_MARKER`]
/// remains). Some runs were merely a case of the shell being busy for a moment, so the material
/// for naming is left in place for the next run.
///
/// # Return the text and leave the `eprintln!` to the caller
///
/// For the same reason as [`remove_dir_complaint`] — **to test it where it can be turned red**. If
/// it were written to standard error from inside `Drop` or `Once`, the "keep" decision above could
/// not be asserted (printing the mark is itself the correct behavior in such a run, so
/// [`FAILURE_MARKER`] would be mixed in with every test).
///
/// It does not panic even on failure. It is called from inside `temp_dir()` (i.e. in the middle of
/// the test body) and from inside [`SweptTempDir::drop`], and a panic in the latter would either
/// hide the original failure or abort with a double panic.
fn reap_one(dir: &Path) -> Option<String> {
    // **Run both** (#1969). The retry of the `$I` that the previous run could not fully delete and
    // the sweep of the Recycle Bin have different counterparts, so there is no reason to skip one
    // because the other failed — skipping would drag in the deletable leftovers that follow (the
    // same reason as "do not cut off at one failure" in [`sweep_bin_complaint`], stated at the
    // granularity of the stage).
    let complaints: Vec<String> = [retry_noted_metadata(dir), sweep_bin_complaint(dir)]
        .into_iter()
        .flatten()
        .collect();
    if !complaints.is_empty() {
        // **Do not go on to the removal.** Leave the mark and entrust it to the next run (the
        // section above).
        return Some(complaints.join(" / "));
    }
    remove_dir_complaint(dir)
}

/// The `$I…` paired with a `$R…` (the metadata of the original path and the deletion time).
/// **`None` unless it has a shape that may be deleted.**
///
/// # This is the only safety valve (#1922)
///
/// The sweep dropped the `undelete` verb and now deletes `$R`/`$I` with plain `std::fs` (the doc of
/// [`shell_action::items_deleted_under`]). The counterpart is the **user's real Recycle Bin**, so
/// "is it a shape that may be deleted" is decided in this one place, and when `None` is returned
/// the caller does **nothing**. All three requirements must be met:
///
/// 1. The parent's parent is `$Recycle.Bin` (i.e. the shape `…\$Recycle.Bin\<SID>\$R…`).
/// 2. That `$Recycle.Bin` is **directly under the root of a volume**.
/// 3. The file name starts with `$R`.
///
/// With only one of 1 and 3, there are shapes that slip through — "**under** a `$R` folder inside
/// the Recycle Bin" (the contents of a deleted folder that cannot be restored; the doc of
/// `shell_filesystem`) satisfies only 1, and a file the user happened to name `$R…` satisfies only
/// 3. 2 is needed because looking at the names alone lets a **disguise pass** such as
/// `C:\Temp\$Recycle.Bin\work\$RA.txt`.
///
/// The current inputs ([`TrashedItem::trash`] and the enumeration of `shell_action`) all come from
/// the real Recycle Bin, so there is no route that reaches 2, but **as long as it calls itself
/// the only safety valve, it is closed by shape**. If this becomes too strict and rejects the
/// real Recycle Bin, the `$R` would remain and
/// [`the_guard_takes_the_item_back_out_of_the_recycle_bin`] would turn red immediately (it does
/// not end up silently giving up the cleanup).
///
/// [`TrashedItem::trash`]: crate::domain::file_system::TrashedItem::trash
/// [`the_guard_takes_the_item_back_out_of_the_recycle_bin`]: tests::the_guard_takes_the_item_back_out_of_the_recycle_bin
///
/// # The spelling is handled as raw UTF-16 (#1563 / #1785)
///
/// A `$R` name inherits **only the extension** from the original name, so an extension that is not
/// valid UTF-16 comes in here. Folding it into a `String` changes the spelling and **can build a
/// `$I` that points at a different file**.
fn recycled_metadata_path(trash: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let parent = trash.parent()?;
    let bin = parent.parent()?;
    if !bin
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("$Recycle.Bin"))
    {
        return None;
    }
    // It must be directly under the root of a volume. The parent of `C:\` is `None`, so this is
    // checked by whether the walk up reaches that far.
    if bin.parent()?.parent().is_some() {
        return None;
    }
    let mut name: Vec<u16> = trash.file_name()?.encode_wide().collect();
    if name.first() != Some(&(b'$' as u16)) || name.get(1) != Some(&(b'R' as u16)) {
        return None;
    }
    name[1] = b'I' as u16;
    Some(parent.join(std::ffi::OsString::from_wide(&name)))
}

/// Deletes the Recycle Bin entity (`$R…`) and its paired `$I…` **without going through the
/// shell** (#1922).
///
/// Whether the shape may be deleted is decided by [`recycled_metadata_path`] — on `None` it
/// **touches nothing**.
///
/// The return value is **the path whose presence this pair should check**. The caller reads it
/// again with [`in_bin`] and decides by **its own way of folding** (the doc of [`in_bin`], "the
/// answer reverses depending on the question") — if the decision were finished here, it would not
/// fit one of [`sweep_bin_complaint`], which wants to fold with `!= Some(false)`, and
/// [`Recycled::drop`], which wants to fold with `== Some(true)`.
///
/// **Which of `$R` and `$I` is returned depends on how far it got**:
///
/// - the shape was wrong and nothing was touched → `$R` (it is still there as it was)
/// - the `$R` could not be fully deleted → `$R` (the `$I` is left as in the section below, so the
///   report is one per pair)
/// - the `$R` is surely gone → `$I` (**if this is missed, an "unrestorable item" stays
///   permanently**)
///
/// # The `$I` is deleted only when the `$R` is surely gone
///
/// **A `$R` without its `$I` does not appear in the shell's enumeration** (the enumeration reads
/// the `$I` side). So in the reverse order, a run in which the deletion of the `$R` failed (a
/// non-shared handle of another process, access denied) would leave **leftovers that no stage can
/// ever pick up again** — neither the retry of [`sweep_bin_complaint`], nor [`reap_orphans`] of
/// the next run, nor the user opening the Recycle Bin reaches them. In the days of restoring, even
/// a failure left the pair together, so the next sweep could pick it up again. **It falls in the
/// direction that does not lose reclaimability.**
///
/// # The reverse leftover cannot be picked up again either (refuted in #1964)
///
/// This used to say "the reverse direction (the `$R` is gone and only the `$I` remains) can be
/// picked up again. The enumeration reads the `$I`, so the item stays visible, and the next sweep
/// passes the same `$R` path to this function", but that is **wrong**. **The shell's enumeration
/// makes an item only when the `$I` and the `$R` are both present as a pair** — the flip side of
/// the section above; the orphaned `$I` side does not appear either. Measured (development
/// machine, non-elevated): with 40 `$I` files in the Recycle Bin, `Shell.NameSpace(0xa).Items()`
/// gives **0 items**, and `SHQueryRecycleBin("C:\")` gives **`items=0 size=0`**.
/// [`sweep_bin_complaint`] can never build that `$R` path again.
///
/// **Even so, the order can stay as above.** The direction above (the `$R` could not be deleted,
/// so the `$I` is left) **leaves the pair together** even on failure, so it keeps appearing in the
/// enumeration and the next sweep can pick it up again — **reclaimability remains only in this
/// direction**. What remains in the reverse direction is one `$I` of about 193 bytes, which is
/// less harmful than the `$R` (the entity itself) remaining.
///
/// The reverse leftover is not deleted automatically, so **it is returned to the caller in a form
/// a person can pick up** (dropping this decision was the review finding of PR#1950) —
/// [`reap_one`] keeps the marked directory, and [`Recycled::drop`] puts the path in
/// [`FAILURE_MARKER`].
///
/// **On top of that, a retry is possible** (#1969). The caller is [`purge_and_note`]: if the
/// returned `$I` remains, it is noted, and [`retry_noted_metadata`] of the next run deletes it
/// again. **The contract of this function is not changed** — the invariant of the order stays in
/// this one place (the same shape as #1952).
fn purge_recycled(trash: &Path) -> PathBuf {
    let Some(meta) = recycled_metadata_path(trash) else {
        return trash.to_path_buf();
    };
    remove_entry(trash);
    if in_bin(trash) != Some(false) {
        // If it cannot be stated that it is gone, the `$I` is left (the section above).
        return trash.to_path_buf();
    }
    remove_entry(&meta);
    meta
}

/// [`purge_recycled`] with the **noting of a `$I` that could not be deleted** added (#1969).
///
/// There are two callers ([`Recycled::drop`] and [`sweep_bin_complaint`]) and **both go through
/// this** — the decision of whether to note is placed in one place, like the order in
/// [`purge_recycled`] (the same shape as #1952). If it were copied by hand, the person changing
/// the rule could fix only one of them.
///
/// # The condition for noting
///
/// When the return value has moved to the `$I` (= the `$R` is surely gone) and **it cannot be
/// stated that it is gone**. Falling to the "cannot state" side (`!= Some(false)`) follows the rule
/// of [`in_bin`]; an extra note only makes [`retry_noted_metadata`] of the next run see `NotFound`
/// and drop it from the record, but missing one means **no stage can ever pick it up again**
/// (the measurement of #1964).
///
/// # The call on the sweep side cannot be bound by a test
///
/// Failure can be injected only on the [`Recycled`] route — if the `$I` is gripped, the shell's
/// enumeration loses sight of the whole item, so [`sweep_bin_complaint`] cannot reach
/// [`purge_recycled`] (the measurement of
/// [`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`]). Even if that one line were
/// put back to [`purge_recycled`], **all the tests would stay green**, so
/// `tests/recycle_bin_residue_test.rs` binds it **by count** (`purge_recycled` appears once from
/// the definition and here, `purge_and_note` at the definition and 2 call sites). What a test
/// cannot measure is held down by the scan.
///
/// [`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`]: tests::once_the_data_file_is_gone_the_readback_moves_to_the_metadata
///
/// # A run where the noting itself failed
///
/// It only emits the text with [`FAILURE_MARKER`]. The leftover itself is reported separately by
/// the caller (the `eprintln!` of [`Recycled::drop`] and the complaint of [`sweep_bin_complaint`]),
/// so what is emitted here is the second-stage notice that "**even the retry route cannot be
/// used**". It happens only in an environment where not even a directory can be created in
/// `%TEMP%`, and in that case the sweep side has gone down earlier.
fn purge_and_note(trash: &Path) -> PathBuf {
    let check = purge_recycled(trash);
    if check != trash
        && in_bin(&check) != Some(false)
        && let Some(complaint) = note_orphan_metadata(&check)
    {
        eprintln!("{FAILURE_MARKER} {complaint}");
    }
    check
}

/// The name of the file in which a `$I` that could not be deleted is noted (directly under
/// [`orphan_note_dir`]).
const ORPHAN_NOTE_FILE: &str = "orphan-metadata";

/// The draft for the replacement (the "one of them always remains" section of [`write_notes`]).
/// **Placed in the same directory** — across volumes [`std::fs::rename`] becomes a copy and the
/// atomicity is lost.
const ORPHAN_NOTE_STAGE: &str = "orphan-metadata.new";

/// Serializes the reading and writing of the notes.
///
/// [`Recycled::drop`] runs concurrently from **different threads of the same process**, so
/// overlapping writes would split the spelling of one entry in the middle. The appending side
/// appends, so **appends do not break each other**, but they cannot overlap with the write-back of
/// [`retry_noted_metadata`] (that one is a replacement).
static NOTE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One note — the path of a `$I` and **its identity at the time it was noted**.
///
/// # Why the path alone is not enough
///
/// The record stays in `%TEMP%` until the next run (i.e. for any number of days). If in the
/// meantime the orphaned `$I` disappears by another route (the user's manual work, a cleanup with
/// administrator rights) and **a `$I` with the same spelling is recreated by the user's deletion**,
/// a retry that relies on the path alone deletes the user's `$I` — the result is exactly what was
/// measured in #1964: the user's `$R` becomes orphaned, appears neither in the shell nor in
/// `SHQueryRecycleBin`, and an item for which neither "Restore" nor "Empty Recycle Bin" works
/// stays permanently. The names of `$R`/`$I` have only 6 characters + the extension, so **once a
/// name is free, the spelling can be taken again**.
///
/// To make "the user's items are still out of scope" of the module doc hold on the retry route as
/// well, **only "the same entity as the one that noted it" may be deleted**. The evidence is the
/// creation time, which [`noted_identity`] takes — the route of parsing the contents of the `$I`
/// (the original path) is not taken (in v1/v2 the layouts differ, and it is the side that #1953
/// deliberately avoided).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Noted {
    path: PathBuf,
    /// Nanoseconds since the UNIX epoch. A counterpart whose creation time cannot be obtained is
    /// not noted ([`noted_identity`]).
    created: u128,
}

/// The identity (creation time) of that `$I`. **`None` if it cannot be obtained.**
///
/// In a run where it cannot be obtained, one must not note it as "no identity" — the retry side
/// could not verify the identity, and the danger above would come straight back. It falls toward
/// skipping the noting (the leftover itself is reported separately by the caller).
fn noted_identity(meta: &Path) -> Option<u128> {
    std::fs::symlink_metadata(meta)
        .ok()
        .filter(std::fs::Metadata::is_file)?
        .created()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

/// The directory where the notes go. Created **only in a run where it becomes necessary**
/// (#1969).
///
/// # Why it is not inside the temporary directory
///
/// The main route that creates an orphaned `$I` is [`Recycled::drop`], and **the guard does not
/// know the temporary directory** — all it holds is `(original path, path in the Recycle Bin)`.
/// Moreover, failure injection works only on this route (the section on the measurement in
/// [`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`]); on the side of
/// [`sweep_bin_complaint`], the shell drops an item whose `$I` is gripped from the enumeration, so
/// it does not reach [`purge_recycled`]. **A place both can reach is decided as one.**
///
/// The name has the shape [`try_marked_temp_dir`] creates (`<TEMP_DIR_PREFIX><pid>_…`), so
/// **[`reap_orphans`] of the next run picks it up as is** — the three conditions "carries the mark,
/// is not its own, and has a PID whose process no longer exists" apply to the note destination
/// as they are, and [`reap_one`] on what was picked up retries with [`retry_noted_metadata`]. No
/// new stage is needed.
///
/// It is released with [`tempfile::TempDir::keep`] because it must not vanish on `Drop` (if it
/// vanished the record would be lost with it and the hole of #1969 would come straight back).
/// **Cleaning it up is the job of [`reap_one`] in the run where the record became empty**, where
/// it is treated like any other marked directory.
///
/// [`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`]: tests::once_the_data_file_is_gone_the_readback_moves_to_the_metadata
fn orphan_note_dir() -> Option<&'static Path> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| try_marked_temp_dir().map(tempfile::TempDir::keep))
        .as_deref()
}

/// Notes an orphaned `$I`. **Returns the text** (`None` if it could be written).
///
/// # **Append** without reading
///
/// It must not take the form of reading, adding and writing back. Putting "empty if unreadable" in
/// between means **a single failed read erases all the notes made so far** — the counterpart is a
/// `$I` that appears in no enumeration, so an erased record can never be picked up again. With an
/// append, the existing record is not touched, so the room for that accident disappears from the
/// structure.
///
/// Duplicates are not looked at here (the reading side, [`retry_noted_metadata`], folds them).
/// The same `$I` is noted twice only when runs that could not fully delete it follow one another.
fn note_orphan_metadata(meta: &Path) -> Option<String> {
    let Some(created) = noted_identity(meta) else {
        return Some(format!(
            "could not get the identity of the orphaned `$I` (the next run cannot retry): {}",
            meta.display()
        ));
    };
    let Some(dir) = orphan_note_dir() else {
        return Some(format!(
            "could not create the note destination of the orphaned `$I` (the next run cannot \
             retry): {}",
            meta.display()
        ));
    };
    let note = Noted {
        path: meta.to_path_buf(),
        created,
    };
    let _lock = NOTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    append_note(dir, &note)
}

/// **Appends** one note. **Returns the text** (`None` if it could be written).
///
/// If the directory is missing it is recreated — in the run where the record became empty,
/// [`reap_one`] removes it together with [`orphan_note_dir`], so by the time the next failure
/// comes in the same process it is gone.
fn append_note(dir: &Path, note: &Noted) -> Option<String> {
    use std::io::Write;

    let file = dir.join(ORPHAN_NOTE_FILE);
    if let Err(e) = std::fs::create_dir_all(dir) {
        return Some(format!(
            "could not create the note destination (the next run cannot retry): {} ({e})",
            dir.display()
        ));
    }
    let write = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&file)
        .and_then(|mut f| f.write_all(&encode_notes(std::slice::from_ref(note))));
    write.err().map(|e| {
        format!(
            "could not note the orphaned `$I` (the next run cannot retry): {} ({e})",
            file.display()
        )
    })
}

/// Deletes the noted `$I` files again (#1969). **Returns the text if it could not be fully
/// deleted.**
///
/// The first stage of [`reap_one`]. The counterpart is "a `$I` that the previous run could not
/// delete in [`purge_recycled`]", which **appears in no enumeration** (the section "The reverse
/// leftover cannot be picked up again either" of [`purge_recycled`]), so there is no way to pick
/// it up other than naming it from the noted side.
///
/// # Two stages decide whether the counterpart may be deleted
///
/// The record was written by the previous run, but its place is just a file in `%TEMP%`. If we
/// trusted the writer, a broken or tampered record would become the input of `remove_entry` as it
/// is.
///
/// 1. **Shape** — run it through [`metadata_is_purgeable`] (the safety valve stays the single place
///    [`recycled_metadata_path`])
/// 2. **Identity** — [`noted_identity`] must match the one at the time it was noted (the doc of
///    [`Noted`])
///
/// 2 is needed because, while the record remains, **a `$I` with the same spelling can be recreated
/// by the user's deletion**. If it were deleted by shape alone, "the user's items are still out of
/// scope" of the module doc would fail to hold on this route only.
///
/// # A record that will never be hit again is dropped
///
/// A record of the wrong shape (rejected by 1) and a record that had become something else
/// (rejected by 2) are **not touched, and also dropped from the record**. Since there is nothing
/// to aim at, keeping them would only make the next run emit the same complaint, and **the note
/// destination would never vanish from `%TEMP%`** — which is the very thing #1708 / #1920 exist to
/// prevent. The role of informing a person is held by the one line of [`FAILURE_MARKER`] (the path
/// goes there too).
///
/// # What has vanished is also dropped from the record
///
/// If not dropped, the record grows monotonically and **the marked directory stays even after the
/// cleanup**. In a run where everything has vanished, the record file itself is removed, so if the
/// remaining 2 stages of [`reap_one`] pass, the note destination is cleaned up too.
fn retry_noted_metadata(dir: &Path) -> Option<String> {
    let _lock = NOTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let file = dir.join(ORPHAN_NOTE_FILE);
    let bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        // No note is the normal case (it is created only in a run that failed).
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            return Some(format!(
                "could not read the noted `$I` (the orphaned `$I` stays in the Recycle Bin): {} \
                 ({e})",
                file.display()
            ));
        }
    };

    let mut left: Vec<Noted> = Vec::new();
    let mut refused: Vec<PathBuf> = Vec::new();
    let mut stale: Vec<PathBuf> = Vec::new();
    for note in dedup_notes(decode_notes(&bytes)) {
        if !metadata_is_purgeable(&note.path) {
            refused.push(note.path);
            continue;
        }
        match in_bin(&note.path) {
            // Already gone = cleaned up. Dropping it from the record is enough.
            Some(false) => continue,
            // Could not be measured. Do not aim at it; leave it for the next run.
            None => {
                left.push(note);
                continue;
            }
            Some(true) => {}
        }
        if noted_identity(&note.path) != Some(note.created) {
            stale.push(note.path);
            continue;
        }
        remove_entry(&note.path);
        if in_bin(&note.path) != Some(false) {
            left.push(note);
        }
    }

    let mut reasons: Vec<String> = Vec::new();
    if !left.is_empty() {
        let paths: Vec<&PathBuf> = left.iter().map(|n| &n.path).collect();
        reasons.push(format!(
            "could not delete the noted `$I`: remaining {paths:?}"
        ));
    }
    if !refused.is_empty() {
        reasons.push(format!(
            "there are notes that are not a `$I` of the Recycle Bin (dropped untouched): {refused:?}"
        ));
    }
    if !stale.is_empty() {
        reasons.push(format!(
            "there are `$I` files that differ from when they were noted (dropped untouched): \
             {stale:?}"
        ));
    }
    if let Some(why) = write_notes(dir, &left) {
        reasons.push(why);
    }
    (!reasons.is_empty()).then(|| reasons.join(" / "))
}

/// Folds duplicates of the same `$I`. **The first one is kept.**
///
/// The appending side ([`note_orphan_metadata`]) does not look at duplicates (it appends without
/// reading), so if runs that could not fully delete it follow one another, the same path is lined
/// up. Folding including the identity would leave both the old and new entries of the same path and
/// **one of them would always be `stale`** — the one written first is the right one, so it is
/// folded by path.
fn dedup_notes(notes: Vec<Noted>) -> Vec<Noted> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    notes
        .into_iter()
        .filter(|note| seen.insert(note.path.clone()))
        .collect()
}

/// Whether that `$I` may be handed to [`remove_entry`] (#1969).
///
/// **The safety valve stays the single place [`recycled_metadata_path`].** This does not write
/// the decision itself; it passes the path with the second code unit of the `$I` put back to `R`
/// through that function and looks at **whether the round trip returns the same spelling**. The 3
/// requirements there (the parent's parent is `$Recycle.Bin` / it is directly under the root of a
/// volume / the name starts with `$R`) take effect as they are, so loosening cannot loosen only one
/// of them.
///
/// The round trip is also for the spelling (#1563 / #1785) — the `$I` name inherits only the
/// extension from the original name, so a lone surrogate gets in. An implementation going through
/// `String` would change the spelling on the round trip and answer that a **path pointing at a
/// different file** may be deleted.
fn metadata_is_purgeable(meta: &Path) -> bool {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    let Some(parent) = meta.parent() else {
        return false;
    };
    let Some(name) = meta.file_name() else {
        return false;
    };
    let mut name: Vec<u16> = name.encode_wide().collect();
    if name.first() != Some(&(b'$' as u16)) || name.get(1) != Some(&(b'I' as u16)) {
        return false;
    }
    name[1] = b'R' as u16;
    let data = parent.join(std::ffi::OsString::from_wide(&name));
    recycled_metadata_path(&data).as_deref() == Some(meta)
}

/// **Replaces** the notes. If empty, removes the record file itself. **Returns the text** (`None`
/// if it could be written).
///
/// Only [`retry_noted_metadata`] calls it — the appending side goes through [`append_note`] (the
/// reason it is not made a read-and-write-back is in the doc of [`note_orphan_metadata`]).
///
/// If the directory is missing it is recreated — in the run where the record became empty,
/// [`reap_one`] removes it together with [`orphan_note_dir`], so by the time the next failure
/// comes in the same process it is gone.
///
/// # **Either the old or the new record always remains** (the review finding of PR#1979)
///
/// [`std::fs::write`] must not be applied directly to the destination — it **truncates and then
/// writes**, so an I/O error in the middle or the end of the process drops part or all of the
/// "`$I` files that are not yet deleted". The counterpart of a dropped record appears in no
/// enumeration, so it **can never be picked up again** (the very reason this function exists is
/// lost). Moreover the reclaiming also targets killed runs, so that window can really be hit.
///
/// So it writes everything to the same directory as [`ORPHAN_NOTE_STAGE`] and then overlays it with
/// [`std::fs::rename`] (on Windows this becomes `MOVEFILE_REPLACE_EXISTING`, so the destination is
/// only ever **either still the old one or the new one**). It is placed in the same directory so
/// that it does not cross volumes; across them `rename` becomes a copy and the atomicity is lost.
///
/// The appending side ([`append_note`]) does not need this care. An append does not touch the
/// existing record, and the tail that was cut off in the middle is discarded by [`decode_notes`].
fn write_notes(dir: &Path, notes: &[Noted]) -> Option<String> {
    let file = dir.join(ORPHAN_NOTE_FILE);
    if notes.is_empty() {
        return match std::fs::remove_file(&file) {
            Ok(()) => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => Some(format!(
                "could not delete the emptied notes: {} ({e})",
                file.display()
            )),
        };
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        return Some(format!(
            "could not create the note destination (the next run cannot retry): {} ({e})",
            dir.display()
        ));
    }
    let staged = dir.join(ORPHAN_NOTE_STAGE);
    let replaced =
        std::fs::write(&staged, encode_notes(notes)).and_then(|()| std::fs::rename(&staged, &file));
    if let Err(e) = replaced {
        // Do not leave a draft that could not be fully written. **The destination was not
        // touched**, so the old record is as it was.
        let _ = std::fs::remove_file(&staged);
        return Some(format!(
            "could not note the orphaned `$I` (the next run cannot retry): {} ({e})",
            file.display()
        ));
    }
    None
}

/// The spelling of the notes — **raw UTF-16LE lined up, separated by NUL** (#1563 / #1785).
///
/// One note is the two fields `path` `NUL` `decimal creation time` `NUL`, and they are chained.
///
/// The `$I` name inherits only the extension from the original name, so a spelling that is not
/// valid UTF-16 goes in as it is. Written as text (i.e. going through `String`), it collapses to
/// `U+FFFD`, and what is read back points at a **different file**. NUL is chosen as the separator
/// because it is the only code unit that can be stated never to appear in a path (a newline cannot
/// be in a file name either, but if the reason for using it as a separator is the same "cannot
/// appear", the stronger one is taken).
fn encode_notes(notes: &[Noted]) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;

    let mut out: Vec<u8> = Vec::new();
    for note in notes {
        let created = note.created.to_string();
        let fields = note
            .path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .chain(created.encode_utf16())
            .chain(std::iter::once(0));
        for unit in fields {
            out.extend_from_slice(&unit.to_le_bytes());
        }
    }
    out
}

/// The inverse of [`encode_notes`]. **A tail that was not fully written is discarded.**
///
/// The record of a run that went down in the middle may lack the last NUL. Read as it is, it would
/// produce an entry pointing at **the first half of the original path**, so it is cut at the point
/// where the terminators line up. **A tail with only one of the fields is also discarded** —
/// producing a record that lacks the identity would make the second stage of
/// [`retry_noted_metadata`] meaningless.
///
/// A field that cannot be read as a creation time **drops that one entry** (the shape check is held
/// separately by [`metadata_is_purgeable`], but what can be dropped here is dropped).
fn decode_notes(bytes: &[u8]) -> Vec<Noted> {
    use std::os::windows::ffi::OsStringExt;

    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    let end = units
        .iter()
        .rposition(|unit| *unit == 0)
        .map_or(0, |i| i + 1);
    let fields: Vec<&[u16]> = units[..end].split(|unit| *unit == 0).collect();
    fields
        .as_chunks::<2>()
        .0
        .iter()
        .filter_map(|pair| {
            let path = PathBuf::from(std::ffi::OsString::from_wide(pair[0]));
            if path.as_os_str().is_empty() {
                return None;
            }
            let created = String::from_utf16(pair[1]).ok()?.parse().ok()?;
            Some(Noted { path, created })
        })
        .collect()
}

/// The name of the Recycle Bin directory directly under the root of a volume.
///
/// The safety valve of [`recycled_metadata_path`] also looks at the spelling itself, but **that
/// one decides and this one builds**, so the directions are opposite and the constant is not
/// shared (so that loosening one does not loosen the other along with it).
const RECYCLE_BIN_DIR: &str = "$Recycle.Bin";

/// The root (`C:\`) of the volume where `root` is. `None` if it cannot be determined.
///
/// **This is the one place that decides the volume of `root`** (#1953). If the population of the
/// shell enumeration ([`shell_action::DeletedUnder::on_volume`]) and the plain `read_dir` looked at
/// different volumes, the matching would be meaningless, so it is passed to
/// [`shell_action::items_deleted_under`] as well, without letting that function derive it.
fn volume_root(root: &Path) -> Option<&Path> {
    root.ancestors()
        .last()
        .filter(|p| !p.as_os_str().is_empty())
}

/// The part of the `volume`'s Recycle Bin that belongs to **this user**
/// (`<volume>\$Recycle.Bin\<SID>`).
///
/// Narrowing by SID is the point. Directly under `$Recycle.Bin` there is one directory per user,
/// but the shell's enumeration returns only one's own, so counting other users' parts as well makes
/// the matching always disagree (i.e. the sweep would read "could not look" every time).
fn user_recycle_bin(volume: &Path) -> Option<PathBuf> {
    Some(volume.join(RECYCLE_BIN_DIR).join(current_user_sid()?))
}

/// The names of the `$I…` files paired with a `$R…` in `dir` (= this user's Recycle Bin) (#1953).
///
/// # Why only "the ones that are paired" are counted
///
/// What appears in the shell's enumeration is only an item for which the `$I` and the `$R` are
/// **both** present. In a measurement on the development machine there were 506 `$I` files and 3
/// `$R` files, and the shell returned 3 items — 503 `$I` files without a `$R` remained (the
/// leftovers of runs where the deletion of the `$I` failed after the `$R` was deleted; the section
/// on the order in [`purge_recycled`]). Counting plain `$I` files and matching them would be
/// **off by 500 even in normal times**.
///
/// # The spelling is held as raw UTF-16 (#1563 / #1785)
///
/// The `$R`/`$I` names inherit **only the extension** from the original name, so an extension that
/// is not valid UTF-16 comes in here. Folding into `String` would make separate items look like
/// the same name and mistake the number of pairs.
fn paired_metadata_names(dir: &Path) -> std::io::Result<HashSet<Vec<u16>>> {
    use std::os::windows::ffi::OsStrExt;

    let entries = match std::fs::read_dir(dir) {
        Ok(it) => it,
        // The Recycle Bin directory is created when something is first sent to that volume. If it
        // is absent, no item has been sent either = there are 0 pairs, and this is **not a case of
        // being unable to measure**.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(e) => return Err(e),
    };
    let names: Vec<Vec<u16>> = entries
        .flatten()
        .map(|e| e.file_name().encode_wide().collect())
        .collect();
    Ok(paired_metadata(&names))
}

/// The decision of [`paired_metadata_names`] itself. Returns those `$I…` whose paired `$R…` is in
/// the list.
///
/// If the first 2 code units are `$I` (the case of the `I` does not matter) and the name with the
/// second replaced by `R` / `r` is in the list, it is a pair. **Nothing but that replacement is
/// changed, not even one code unit** — the OS creates the two of a pair at the same time, so the
/// rest is the same spelling, and folding there would mistake it for a different item.
fn paired_metadata(names: &[Vec<u16>]) -> HashSet<Vec<u16>> {
    const DOLLAR: u16 = b'$' as u16;
    let all: HashSet<&[u16]> = names.iter().map(Vec::as_slice).collect();
    names
        .iter()
        .filter(|name| {
            name.len() >= 2
                && name[0] == DOLLAR
                && (name[1] == b'I' as u16 || name[1] == b'i' as u16)
        })
        .filter(|name| {
            b"Rr".iter().any(|marker| {
                let mut mate = (*name).clone();
                mate[1] = u16::from(*marker);
                all.contains(mate.as_slice())
            })
        })
        .cloned()
        .collect()
}

/// Calls [`paired_metadata_names`] and puts the reason for a failure into `error`, **overwriting**.
///
/// One sweep calls it up to [`STABLE_COUNT_ATTEMPTS`] times × 2, so pushing into a `Vec` would line
/// up the same reason. One reason is enough (the counterpart that cannot be read and the cause are
/// the same every time).
fn count_pairs(bin: Option<&Path>, error: &mut Option<String>) -> Option<HashSet<Vec<u16>>> {
    match paired_metadata_names(bin?) {
        Ok(names) => Some(names),
        Err(e) => {
            *error = Some(format!("could not count the Recycle Bin directly: {e}"));
            None
        }
    }
}

/// The number of attempts to find a round in which "the number of pairs is the same before and
/// after the enumeration" (#1953).
///
/// Each attempt enumerates the Recycle Bin again, so **a miss is expensive** (an enumeration is
/// proportional to its contents; #1571). The Recycle Bin moves only when another thread happened to
/// send or delete in exactly that window, so a few attempts are enough. A round that does not
/// agree even after using them all skips the matching — leaving the mark every time by reading it
/// as "could not look" is more expensive than entrusting it to the next run.
const STABLE_COUNT_ATTEMPTS: usize = 3;

/// The gate that makes a sweep and a "test that hides an item from the enumeration" mutually
/// exclusive (#1953).
///
/// The "there is an item that could not be looked at" decision looks at the **whole volume** (it is
/// built that way because it cannot be identified which temporary directory an item belongs to;
/// the doc of [`sweep_bin_complaint`]). That means that with just one test running that grips a
/// `$I`, **even unrelated sweeps that fail at the same time uniformly leave the mark** — leftovers
/// are scattered in `%TEMP%`, and [`FAILURE_MARKER`] gets mixed into the output, which destroys the
/// meaning of the diagnosis "when this mark appears, leftovers exist". There are 30 calls of
/// `temp_dir()` in the whole test binary, so in a concurrent run one of them is hit almost every
/// time.
///
/// **Sweeps may run side by side** (they do not break each other's decisions), so it is an
/// `RwLock`: a sweep takes `read` and the hiding side takes `write`.
///
/// # Only the sweep is stopped, not the Recycle Bin (#2443)
///
/// Even while holding `write`, **the sides that move the Recycle Bin** — the sends and reclaims of
/// [`Recycled`], the Recycle Bin sends inside a job, and a `cargo test` of another process — keep
/// running. So the sweep of the hiding side can also hit "skip if the before and after do not
/// agree" of [`sweep_bin_complaint`] (in a full `--lib` measurement, of 61 sweeps the mismatches
/// between before and after were 11–32 per run, and there were also runs that skipped after 3 in a
/// row failed to agree). Even putting the senders into the gate would not reach the inside of jobs
/// and other processes — so **the skipped runs are made distinguishable** ([`UNSETTLED_SWEEPS`]),
/// and the hiding side's test redoes just that run.
static ENUM_GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());

thread_local! {
    /// Whether this thread holds [`ENUM_GATE`] — **on either the `read` or the `write` side**.
    ///
    /// Counting only one side is not enough (#1980). If it enters [`reap_orphans`] while holding
    /// `read`, the [`sweep_bin_complaint`] inside it takes `read` again on the same thread — the
    /// `std` `RwLock` prefers writers, so a single waiting `write` is enough to **stop itself**.
    static ENUM_GATE_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// The number of times [`sweep_bin_complaint`] on this thread **skipped the matching** because
    /// the before and after counts did not agree (#2443). Only the runs that [`settle`] finished
    /// with [`Settlement::Moved`] are counted.
    ///
    /// A skipped run is designed to read "there was no item that could not be looked at", so the
    /// mark does not remain even if an item is hidden. That is the correct behavior, and it is
    /// counted here so that the hiding side's test **does not mistake it for the result of the
    /// decision**. It is thread-local because the `drop(swept)` of the hiding side runs on its own
    /// thread, which keeps the sweeps of other concurrent tests from getting mixed in.
    static UNSETTLED_SWEEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The shared side of [`ENUM_GATE`]. **A thread that already holds it does not take it again**
/// ([`ENUM_GATE_HELD`]).
///
/// The hiding side's test drops its own [`SweptTempDir`] while still gripping a `$I` — if it went
/// to take `read` there, the `RwLock` would self-deadlock. The same goes for the side that came in
/// through [`once_behind_the_gate`]: it must not take it again inside the `read` held on the
/// outside.
struct SharedGate(Option<std::sync::RwLockReadGuard<'static, ()>>);

impl Drop for SharedGate {
    fn drop(&mut self) {
        if self.0.is_none() {
            // A run that did not take it (the outside holds it). The mark belongs to the outside,
            // so it is not touched.
            return;
        }
        // Lower the mark first (the same reason as [`EnumGateExclusive::drop`]).
        ENUM_GATE_HELD.with(|held| held.set(false));
        self.0 = None;
    }
}

/// The shared lock for one sweep.
fn enum_gate_shared() -> SharedGate {
    if ENUM_GATE_HELD.with(std::cell::Cell::get) {
        return SharedGate(None);
    }
    let guard = ENUM_GATE.read().unwrap_or_else(|e| e.into_inner());
    ENUM_GATE_HELD.with(|held| held.set(true));
    SharedGate(Some(guard))
}

/// Whether the counts before and after the enumeration agreed (the answer of [`settle`]).
#[derive(Debug, PartialEq, Eq)]
enum Settlement {
    /// Before and after matched. The value is the number of pairs (the population of the
    /// matching).
    Settled(usize),
    /// Before and after disagreed in all [`STABLE_COUNT_ATTEMPTS`] attempts (the Recycle Bin kept
    /// moving).
    Moved,
    /// One of them could not be counted (the complaint is piled up separately by the caller).
    Uncounted,
}

/// Repeats `measure` (one round of counting before → enumerating → counting after) up to
/// [`STABLE_COUNT_ATTEMPTS`] times until before and after agree (#1953). The `Err` of `measure` is
/// returned as it is.
///
/// **[`UNSETTLED_SWEEPS`] counts only the runs that ended with [`Settlement::Moved`]** (#2443). A
/// run that could not count ([`Settlement::Uncounted`]) is on the side that emits a complaint and
/// leaves the mark, so it is a different thing from "skipped and removed". The decision and the
/// counting are placed in the same function so that the condition of the counting is bound on its
/// own ([`tests::settling_counts_only_the_attempts_that_ran_out`]).
fn settle<E>(
    mut measure: impl FnMut() -> Result<(Option<HashSet<Vec<u16>>>, Option<HashSet<Vec<u16>>>), E>,
) -> Result<Settlement, E> {
    for _ in 0..STABLE_COUNT_ATTEMPTS {
        match measure()? {
            (Some(b), Some(a)) if b == a => return Ok(Settlement::Settled(b.len())),
            // A run that could not count is cut off — it would keep failing for the same reason.
            (None, _) | (_, None) => return Ok(Settlement::Uncounted),
            // The Recycle Bin moved during the enumeration. **That difference is not "could not
            // look"**, so measure again.
            (Some(_), Some(_)) => {}
        }
    }
    UNSETTLED_SWEEPS.with(|n| n.set(n.get() + 1));
    Ok(Settlement::Moved)
}

/// Deletes the Recycle Bin items whose "original location" is under `root` (#1920 / #1922).
/// **Returns a complaint if it could not fully reclaim.**
///
/// The selecting is done by [`shell_action::items_deleted_under`] and the deleting by
/// [`purge_recycled`].
///
/// **It does not cut off at one failure** ([`purge_recycled`] swallows failures). Cutting off would
/// drag in the deletable items that follow, and the leftovers would not decrease.
///
/// **Whether it is gone is read again from the entity, not from the return value** (#1935 /
/// #1920). Without this, the sweep would claim "success" with the leftovers still in the Recycle
/// Bin, and the tests would stay green while the leftovers grow one by one.
///
/// # The direction of folding "could not measure" reverses depending on the question
///
/// Whether to return a complaint is decided by **`!= Some(false)`** (the "cannot state that it is
/// gone" side). The caller [`reap_one`] bets on this answer for "whether to keep the marked
/// directory", and **if one is missed, the leftovers can never be picked up again**. On the other
/// hand, the report of [`Recycled::drop`] folds by `== Some(true)` (putting out the mark for a run
/// that merely could not measure cannot be told apart from real leftovers). The same [`in_bin`] is
/// used in the opposite direction — this rule is in the doc of [`in_bin`].
///
/// # Do not read 0 hits as "there was nothing to sweep" (#1953)
///
/// An item whose `$I` is open in another process **vanishes from the shell's enumeration together
/// with the item** (it vanishes not only with `share_mode(0)` but even when `FILE_SHARE_READ` is
/// allowed; measured). Only 0 hits are returned, so read as is, the sweep would do nothing and
/// return `None`, and [`reap_one`] would remove the marked temporary directory — the only material
/// by which [`reap_orphans`] can name the `$R` is that mark, so **it can never be picked up again
/// even after the lock is released**.
///
/// **The absence of a counterpart that does not appear in the enumeration cannot be proven**, so
/// instead of asking the shell, it counts `$Recycle.Bin\<SID>` with a plain `read_dir` and matches
/// that against the count the shell returned. If there is a difference, it is known that "there is
/// an item that could not be looked at" — **even without being able to identify which temporary
/// directory it belongs to, the decision not to drop the mark can be made**. It never touches a
/// user's item by mistake (what it deletes is, as before, only under `root`).
///
/// What is counted is only "the `$I` paired with a `$R`" ([`paired_metadata_names`]).
///
/// ## The decision covers the whole volume, so what stops is everything too
///
/// While there is one item that cannot be looked at, **even sweeps unrelated to that item** skip
/// the removal. When the gripping counterpart goes away, the next run picks everything up again,
/// so it normally heals itself, but **if it is gripped permanently, the leftovers in `%TEMP%` grow
/// with every run, and [`reap_orphans`] cannot pick them up either** (each leftover costs up to
/// [`STABLE_COUNT_ATTEMPTS`] shell enumerations, so startup gets heavy too). It is not a matter of
/// "only the mark remains" — that is the price of this decision.
///
/// In a run where a test grips a `$I` itself, [`ENUM_GATE`] stops the other sweeps, so this
/// collateral does not happen inside `cargo test`.
///
/// ## It counts twice, before and after the enumeration, and takes **only the runs that agree**
///
/// In `cargo test --lib`, **other threads of the same process** send to and delete from the
/// Recycle Bin concurrently. Counting only once on one side would make the items added / deleted
/// during the enumeration appear directly as a difference:
///
/// - count first and enumerate later → an item that **vanished** in between turns into "could not
///   look" (a false positive).
/// - enumerate first and count later → an item that was **added** in between turns into it just
///   the same.
///
/// **Taking the intersection of before and after is not enough.** The intersection drops "an item
/// that appeared in the middle" from the population, but the shell side
/// ([`shell_action::DeletedUnder::on_volume`]) counts that item — the difference cancels by one,
/// and an **item that truly could not be looked at is overlooked**. Since the sets counted on the
/// left and right cannot be made the same, the correct thing is to give no answer for a run that
/// moved.
///
/// So it counts twice around the enumeration and uses **only the runs where before and after
/// agree** for the matching (if they disagree, it measures again up to [`STABLE_COUNT_ATTEMPTS`]
/// times). A run that agrees means the Recycle Bin did not move during the enumeration, so the
/// difference is exactly the number of items that "exist but did not come out in the enumeration".
///
/// ## Delete only after the counting is done
///
/// [`purge_recycled`] deletes the pair from the Recycle Bin, so deleting first would make one's own
/// item drop out of the second count and create a difference.
fn sweep_bin_complaint(root: &Path) -> Option<String> {
    // Wait while the hiding side is running ([`ENUM_GATE`]). The decision looks at the whole
    // volume, so running side by side would make even unrelated sweeps leave the mark.
    let _gate = enum_gate_shared();
    let Some(volume) = volume_root(root) else {
        return Some(format!(
            "could not determine the volume on which to count the leftovers (the leftovers stay \
             in the Recycle Bin): {}",
            root.display()
        ));
    };

    let mut reasons: Vec<String> = Vec::new();
    // The counterpart to match against. In an environment where the SID cannot be obtained the
    // matching is given up, but **a complaint is raised** — "could not measure" is not folded
    // into "fine" (the same direction as the rule of [`in_bin`]). Unlike the "original location
    // cannot be read" that can occur per item ([`shell_action::items_deleted_under`]), this
    // happens only once per process and only when the environment is broken.
    let bin = match user_recycle_bin(volume) {
        Some(dir) => Some(dir),
        None => {
            reasons.push("could not get the SID of this user".to_string());
            None
        }
    };

    // Count before and after the enumeration and use only **a run where before and after agree**
    // for the matching (the section above).
    let mut count_error: Option<String> = None;
    let mut found: Option<shell_action::DeletedUnder> = None;
    let settlement = settle(|| {
        let before = count_pairs(bin.as_deref(), &mut count_error);
        let got = shell_action::items_deleted_under(root, volume).map_err(|e| {
            format!(
                "could not select the leftovers from the Recycle Bin (the leftovers stay in the \
                 Recycle Bin): {e:?} / {}",
                root.display()
            )
        })?;
        let after = count_pairs(bin.as_deref(), &mut count_error);
        // Some runs redo the enumeration, so **what to delete uses the last measured run**.
        found = Some(got);
        Ok((before, after))
    });
    let settlement = match settlement {
        Ok(s) => s,
        Err(complaint) => return Some(complaint),
    };
    let found = found.expect("the attempt count is at least 1, so the loop always runs once");
    if let Some(why) = count_error {
        reasons.push(why);
    }
    // **A run that did not agree skips the matching** (read as 0 = there was no item that could not
    // be looked at).
    //
    // This module repeatedly makes "do not fold could-not-measure into fine" a rule, but here it
    // **falls the other way**. A disagreement happens when the Recycle Bin is moving, and that
    // happens more easily the longer the enumeration is (= the bigger the user's Recycle Bin) —
    // falling to the complaint side would make **every sweep leave the mark every time** on such a
    // machine, and the leftovers in `%TEMP%` would grow monotonically. That is the very thing the
    // sweep exists to prevent (#1708 / #1920). The cost of the skipping side is "overlooking it
    // for that run only", and the next run picks it up again.
    let blind = match settlement {
        Settlement::Settled(pairs) => pairs.saturating_sub(found.on_volume),
        Settlement::Moved | Settlement::Uncounted => 0,
    };

    // What to read again is returned by [`purge_recycled`] — for a pair whose `$R` is gone, the
    // `$I` side becomes the leftover. A `$I` that could not be deleted is noted by
    // [`purge_and_note`], so the next run can retry (#1969).
    let checks: Vec<PathBuf> = found.paths.iter().map(|p| purge_and_note(p)).collect();
    let left: Vec<&PathBuf> = checks.iter().filter(|p| in_bin(p) != Some(false)).collect();

    if !left.is_empty() {
        reasons.push(format!(
            "could not delete from the Recycle Bin: remaining {left:?}"
        ));
    }
    if found.unresolved > 0 {
        reasons.push(format!(
            "{} entity paths could not be resolved",
            found.unresolved
        ));
    }
    if blind > 0 {
        reasons.push(format!(
            "{blind} items could not be seen by the shell's enumeration (their `$I` is gripped)"
        ));
    }
    (!reasons.is_empty()).then(|| {
        format!(
            "could not fully reclaim the leftovers ({}): {}",
            reasons.join(" / "),
            root.display()
        )
    })
}

/// Deletes one item according to its kind. A failure is swallowed — the caller reads again whether
/// it is gone.
///
/// The kind is looked at with `symlink_metadata` (following a link would drag in the entity;
/// #1402).
fn remove_entry(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    let _ = if meta.file_type().is_symlink() {
        std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
    } else if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
}

/// Extracts the PID from `<TEMP_DIR_PREFIX><pid>_<random>`. `None` if it is not of this shape.
///
/// It requires the trailing `_` too — the prefix that [`marked_temp_dir`] passes has that shape, so
/// without the `_` the boundary between the random part that `tempfile` appends and the PID is not
/// determined. **What has no determined boundary is treated as not one's own leftovers** (it does
/// not go off to delete something ambiguous).
fn orphan_pid(name: &str) -> Option<u32> {
    let (pid, _) = name.strip_prefix(TEMP_DIR_PREFIX)?.split_once('_')?;
    pid.parse().ok()
}

/// Whether the process with that PID is still running. **`false` only when it can be stated that it
/// is gone** (#1935).
///
/// # Being able to open it is not evidence that it is running
///
/// Even for a process that has exited, `OpenProcess` succeeds as long as **someone still holds a
/// handle to the process object** (measured; it could be opened even after a `wait` on
/// `cmd /c exit`). Reading "it exists" just because it could be opened would mean the leftovers of
/// a failed run are never cleaned up. So it looks as far as the exit code and answers that it is
/// running only for `STILL_ACTIVE`.
///
/// # When in doubt, "it exists"
///
/// "It is gone" is not the only reason `OpenProcess` fails (permissions, protected processes). Only
/// a nonexistent PID returns `ERROR_INVALID_PARAMETER`, so any other failure, and the case where
/// the exit code could not be obtained, is read as "it exists" — if it falls toward **skipping**
/// the cleanup, then even a wrong decision does not break somebody else's running test.
fn process_exists(pid: u32) -> bool {
    // SAFETY: `OpenProcess` returns a failure as a `Result`. A handle that succeeded is closed on
    // the spot.
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(handle) => {
            let mut code = 0u32;
            // SAFETY: A valid handle that `OpenProcess` just returned. `code` is a valid write
            //         destination. `GetExitCodeProcess` can be queried with
            //         `PROCESS_QUERY_LIMITED_INFORMATION`.
            let running = match unsafe { GetExitCodeProcess(handle, &mut code) } {
                Ok(()) => code == STILL_ACTIVE.0 as u32,
                Err(_) => true,
            };
            // SAFETY: A valid handle that was in use until just now.
            unsafe {
                let _ = CloseHandle(handle);
            }
            running
        }
        Err(e) => e.code() != windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0),
    }
}

/// Removes a temporary directory. **Returns the text of a complaint if it remained** (`None` if it
/// was cleaned up).
///
/// The `Drop` of `tempfile::TempDir` also calls `remove_dir_all`, but **its failure is swallowed**,
/// so even if the returned entity stays in `%TEMP%` nobody notices (the same shape as #1708). By
/// doing the removal itself and returning the result, it lets the caller decide whether to report.
///
/// Returning the text and leaving the `eprintln!` to the caller is **so that it can be tested where
/// it can be turned red** — if it were written to standard error from inside `Drop`, whether it was
/// emitted could not be asserted.
fn remove_dir_complaint(root: &Path) -> Option<String> {
    match std::fs::remove_dir_all(root) {
        Ok(()) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(format!(
            "could not remove the temporary directory (the leftovers stay in %TEMP%): {} ({e})",
            root.display()
        )),
    }
}

/// The temporary directory that [`temp_dir`] returns. When it is dropped it sweeps the items that
/// entered the Recycle Bin **from under it** (#1920).
///
/// The only entrance that creates it is [`temp_dir`], and this module does not hand out a
/// temporary directory that does not sweep (#1929). The route of calling a plain
/// [`tempfile::tempdir`] directly cannot be bound (the "The hole that remains" of the module doc).
///
/// # Why [`Recycled`] is not enough
///
/// [`Recycled`] holds the return value (the `$R` path) of a `delete_items` that **the test itself
/// called**. But a cross-FS move is "copy, then delete the source", and that delete happens inside
/// `JobManager` (`jobs.rs`) — and as the comment there says, "the path in the Recycle Bin is not
/// used for Undo", so **the captured result is thrown away there**. Nothing to hold is handed to
/// the test side.
///
/// The scan of `tests/recycle_bin_residue_test.rs` does not reach it either. That one checks that
/// "the test does not write a plain `delete_items`", and calls inside production code are out of
/// scope (making them a target would turn the product's own implementation into a violation). It
/// was **an unknown loophole in the net of #1786**; in measurement, 63 each of `top` and `a.txt`
/// had piled up in the real Recycle Bin.
///
/// # Matching is by the "original location"
///
/// There is no material to hold, so instead it selects by whether the Recycle Bin side's "original
/// location" (`System.Recycle.DeletedFrom`) is under this temporary directory. The name carries
/// [`TEMP_DIR_PREFIX`] and the PID (#1786), so **there is no room to drag in the user's items** —
/// in measurement too, the user's own 48 items in the same Recycle Bin were outside the range.
///
/// # Why the field is an `Option` (#1952)
///
/// **In a run that could not fully reclaim, it must be possible to stop the removal.** The only
/// material by which [`reap_orphans`] can name the `$R` is "a marked directory in `%TEMP%`", so
/// removing it before everything is deleted means no stage can pick it up from the next run on even
/// after the lock is released (the doc of [`reap_one`]).
///
/// With a plain `TempDir` as the field, that was not possible — when its own `Drop::drop` ends, the
/// field is dropped and runs `remove_dir_all` on the same place, and `tempfile` swallows the
/// failure. There is no way to stop it from `&mut self`. So it is an `Option`, and the `TempDir`
/// that was `take()`n is released with [`tempfile::TempDir::keep`] only in a run where a complaint
/// came out (`keep` consumes the `TempDir`, returns the path, and **does not delete**).
///
/// # The order is decided by the procedure of `drop`
///
/// The order "delete the Recycle Bin side, then remove the temporary directory" is held by the
/// procedure after the `take()` — since that is enclosed in one place inside `Drop`
/// ([`reap_one`]), the user side cannot get the arrangement wrong, as before. The order is needed
/// because, reversed, a run that could not remove would leave the whole Recycle Bin side behind
/// (since #1922, when the sweep became a direct deletion of `$R`/`$I`, even the reverse order can
/// no longer **move the leftovers to `%TEMP%`**; in the days of restoring that was a step back to
/// #1708).
///
/// **The removal itself is done on its own** (#1935). If left to `TempDir`, `tempfile` swallows the
/// failure of `remove_dir_all`, and nobody notices even when the leftovers remain in `%TEMP%`. The
/// field is kept for ownership (the name, the mark for killed runs) and for the "stop the removal"
/// above.
///
/// # COM initialization is required
///
/// See the doc of [`temp_dir`] (a forgotten setup panics at construction).
///
/// # Do not panic in `Drop`
///
/// Same as [`Recycled`]. Even on failure it only attaches [`FAILURE_MARKER`] and does an
/// `eprintln!`.
pub struct SweptTempDir {
    /// An `Option` because `Drop` does a `take()`. The reason is in the type's doc, "Why the field
    /// is an `Option`".
    temp: Option<tempfile::TempDir>,
}

impl SweptTempDir {
    /// The path of the temporary directory. The same as [`tempfile::TempDir::path`].
    pub fn path(&self) -> &Path {
        self.temp
            .as_ref()
            .expect("contents were taken outside `Drop` (only `drop` does the `take`)")
            .path()
    }
}

impl Drop for SweptTempDir {
    fn drop(&mut self) {
        let Some(temp) = self.temp.take() else {
            return;
        };
        let root = temp.path().to_path_buf();
        // The reclaiming procedure itself is the same as [`reap_one`] (delete the Recycle Bin side
        // → remove the temporary directory), so call that. Only the counterpart differs — that one
        // is any state a failed run left, this one is the `TempDir` it owns.
        if let Some(complaint) = reap_one(&root) {
            eprintln!(
                "{FAILURE_MARKER} {complaint} (leaving the mark and entrusting it to the next run)"
            );
            // **Stop the removal** (#1952). Dropping `temp` here would run `remove_dir_all` and
            // erase the only material by which [`reap_orphans`] can name the `$R`. `keep`
            // consumes the `TempDir`, returns the path, and does not delete.
            let _ = temp.keep();
        }
    }
}

/// A guard that holds the items sent to the Recycle Bin and always reclaims them in `Drop`.
///
/// # Reclaiming procedure
///
/// 1. Delete every `$R` it holds, **without narrowing by presence**, together with its paired `$I`
///    using [`purge_recycled`]
/// 2. **Verify against the entity that it is really gone from the Recycle Bin**, and emit
///    [`FAILURE_MARKER`] if anything remains
///
/// 2 is needed (#1935). 1 swallows failures, so looking only at the return value lets a case
/// **pass silently with the item still in the Recycle Bin**. The sweep side
/// ([`sweep_bin_complaint`]) had been measuring against the entity since #1920, but this side did
/// not have it.
///
/// # Do not exclude restored items (#1964)
///
/// 1 used to narrow to only "what is still in the Recycle Bin". **A restore deletes only the `$R`**
/// — the same Windows behavior as Explorer's "Restore" — and the paired `$I` remains in the
/// Recycle Bin, so a run in which the test called `restore_items` itself dropped out of that
/// narrowing entirely. An orphaned `$I` does not appear in the shell's enumeration, so neither
/// [`sweep_bin_complaint`] nor the user can see it, and `SHQueryRecycleBin` does not count it
/// either ⇒ **it grows monotonically until a person deletes it by hand**. Only this guard, which
/// holds the `$R` path, can ask for the pair.
///
/// Dropping the narrowing is fine because [`purge_recycled`] handles an input without a `$R`
/// correctly as it is — **the invariant of the order stays in that one place** (the same shape as
/// #1952).
///
/// # The `undelete` verb is not used (#1922)
///
/// It used to be "return it to the original location with `restore_items` → delete the entity that
/// came back". The restoring step **added nothing to the check since it was deleted right
/// afterwards anyway**, and instead created one shell progress window each time (the module doc,
/// "Reclaiming does not use the `undelete` verb"). Since it is now a direct deletion, the room for
/// depending on the declaration order of `TempDir` (a step back to #1708) is gone with it.
///
/// # Do not panic in `Drop`
///
/// Even if reclaiming fails, it does not panic; it attaches [`FAILURE_MARKER`] and does an
/// `eprintln!`. A panic inside `Drop` would **hide the original failure (the test's assert)** or
/// abort with a double panic. "Whether the reclaiming really works" is checked separately by the
/// tests of [`crate::tests::recycle_bin`].
pub struct Recycled {
    /// The `(original path, path in the Recycle Bin)` pairs that could be captured. If empty,
    /// `Drop` does nothing.
    trashed: Vec<TrashedItem>,
}

/// The mark written to standard error when reclaiming failed (so that a person can pick it out of
/// the `cargo test` output).
pub const FAILURE_MARKER: &str = "[recycle-bin-residue]";

impl Recycled {
    /// Calls [`WritableFileSystem::delete_items`] and **returns the guard regardless of the
    /// result**.
    ///
    /// The return value is `(guard, return value of delete_items)`. So that the contract of the
    /// code under test (`Ok` / `Err` and the captured count) can be seen as it is, the result is
    /// returned unfolded.
    ///
    /// # Limit
    ///
    /// On `Err`, `delete_items` **returns no material** (`Result` puts "success" and "results" in
    /// the same slot; #1764). So in the case "it returned with an error but some went into the
    /// Recycle Bin", this guard has nothing to hold. A test that builds that shape should use
    /// [`send_partial`](Self::send_partial).
    pub fn send(
        fs: &LocalFileSystem,
        paths: &[PathBuf],
    ) -> (Self, Result<Vec<TrashedItem>, AppError>) {
        let result = fs.delete_items(paths, None, None, None, None);
        let trashed = result.as_ref().map(Clone::clone).unwrap_or_default();
        (Self { trashed }, result)
    }

    /// The [`WritableFileSystem::delete_items_partial`] version (for tests that look at the partial
    /// failure of #1764).
    ///
    /// The return value is `(guard, results, return value)`. Even on failure the results (= the
    /// material for restoring) are returned, so the guard can hold the side that went into the
    /// Recycle Bin **even in a run that ended with an error**.
    pub fn send_partial(
        fs: &LocalFileSystem,
        paths: &[PathBuf],
    ) -> (Self, DeleteOutcome, Result<(), AppError>) {
        let (outcome, result) = fs.delete_items_partial(paths, None, None, None, None);
        let guard = Self {
            trashed: outcome.trashed.clone(),
        };
        (guard, outcome, result)
    }

    /// The paths in the Recycle Bin that it holds.
    pub fn trash_paths(&self) -> Vec<PathBuf> {
        self.trashed.iter().map(|t| t.trash.clone()).collect()
    }
}

impl Drop for Recycled {
    fn drop(&mut self) {
        // **Apply to everything it holds, without narrowing by presence** (#1964). It used to
        // narrow to only "what is still in the Recycle Bin" and return early, but
        // [`purge_recycled`] is also needed in a run where the `$R` is gone — a run where the test
        // restored it itself, or permanently deleted it with the `delete` verb. **A restore deletes
        // only the `$R`, and the paired `$I` stays in the Recycle Bin** (the same Windows behavior
        // as Explorer's "Restore").
        //
        // **No stage can pick up that leftover.** The shell's enumeration makes an item only when
        // the `$I` and the `$R` are both present as a pair, so an orphaned `$I` appears neither in
        // [`sweep_bin_complaint`] nor in the user's Recycle Bin, and is not included in the count
        // or size of `SHQueryRecycleBin` either ⇒ neither the automatic deletion by the capacity
        // limit nor "Empty Recycle Bin" works on it (measured). [`reap_orphans`] names the `$R`, so
        // it does not reach this either. **Only this guard, which holds the `$R` path, can ask for
        // the pair.**
        //
        // The narrowing can be dropped because [`purge_recycled`] handles an input without a `$R`
        // correctly as it is — `remove_entry` swallows the absence and goes on, and
        // `in_bin($R) == Some(false)` falls through to the deletion of the `$I`. **The invariant of
        // the order ("the `$I` is deleted only when the `$R` is surely gone") stays in that one
        // place.** Copying it here would let the person changing the rule fix only one of them (the
        // same shape as #1952). [`sweep_bin_complaint`] also passes things without narrowing.
        //
        // It does not cut off at one failure. [`purge_recycled`] swallows failures, so the rest are
        // always hit too. What to read again is its return value — for a pair whose `$R` is gone,
        // the `$I` side becomes the leftover.
        //
        // A `$I` that could not be deleted is noted by [`purge_and_note`] (#1969). **This is the
        // main route that creates an orphaned `$I`** — it does not go through the enumeration, so
        // it reaches [`purge_recycled`] even when the `$I` is gripped. [`reap_orphans`] of the next
        // run picks up the note destination, and [`retry_noted_metadata`] deletes it again.
        let checks: Vec<PathBuf> = self
            .trashed
            .iter()
            .map(|t| purge_and_note(&t.trash))
            .collect();
        // **Do not treat the return value as the results** (#1935). Whether it is gone is read
        // again from the entity — [`purge_recycled`] swallows failures, so omitting this would let
        // leftovers pass silently.
        //
        // It reports only when the item "surely exists" (`== Some(true)`). Putting out the mark for
        // a run that merely could not measure would make it indistinguishable from real leftovers
        // — this **folds in the opposite direction** from the narrowing above.
        let left: Vec<&PathBuf> = checks.iter().filter(|p| in_bin(p) == Some(true)).collect();
        if !left.is_empty() {
            eprintln!(
                "{FAILURE_MARKER} could not delete from the Recycle Bin (the leftovers stay in \
                 the Recycle Bin): {left:?}"
            );
        }
    }
}

/// Whether this `$R` is still in the Recycle Bin. `None` if the check itself failed (#1935).
///
/// Presence is looked at with `symlink_metadata` (`exists()` follows links, so if the `$R` of a
/// link item is a broken link it answers "absent" and misses the leftover).
///
/// # The direction of folding "could not measure" reverses depending on the question
///
/// - **Which `$R` to apply to** is not decided by presence. Both [`Recycled::drop`] and
///   [`sweep_bin_complaint`] pass what they hold to [`purge_recycled`] without narrowing — an
///   extra application only makes `remove_entry` return quietly with `NotFound`, but a miss leaves
///   a leftover. Once only `Drop` narrowed with `!= Some(false)`, and restored items (the `$R` is
///   gone and only the paired `$I` remains) dropped out of it entirely (#1964).
/// - When deciding **whether the `$I` may be deleted**, it falls to the "present" side (the
///   `!= Some(false)` of [`purge_recycled`]). As long as it cannot be stated that the `$R` is gone,
///   the `$I` is left — in the reverse order, leftovers that no stage can pick up would be made.
/// - When deciding **whether to report the leftovers**, it falls to the "absent" side
///   (`== Some(true)`). Putting out the mark for a run that merely could not measure would make it
///   indistinguishable from real leftovers.
///
/// Folding into a single `is_ok()` predicate cannot express these two directions at once (the same
/// reason `shell_action::vanished` returns an `Option<bool>`).
fn in_bin(trash: &Path) -> Option<bool> {
    match std::fs::symlink_metadata(trash) {
        Ok(_) => Some(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::com_scope::ComScope;

    /// Once the guard is dropped, nothing remains in the Recycle Bin or in `%TEMP%`.
    ///
    /// The scan test (`tests/recycle_bin_residue_test.rs`) says only "the forbidden shape is not
    /// there", so it would stay green even if the guard's body were emptied. So that it does not go
    /// **green while protecting nothing**, this checks here that the reclaiming really works.
    #[test]
    fn the_guard_takes_the_item_back_out_of_the_recycle_bin() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("guard_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let trash = {
            let (guard, result) =
                Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
            result.expect("it can be sent to the Recycle Bin");
            assert!(!file.exists(), "premise: the entity that was sent is gone");
            let trash = guard.trash_paths();
            assert_eq!(
                trash.len(),
                1,
                "the path in the Recycle Bin was not captured (#563)"
            );
            assert!(trash[0].exists(), "premise: the $R is in the Recycle Bin");
            trash
        };

        assert!(
            !trash[0].exists(),
            "it stays in the Recycle Bin even after the guard is dropped: {:?}",
            trash[0]
        );
        // **Look as far as the paired `$I`** (#1922). If only the `$R` were looked at, a mutation
        // that dropped the line deleting the `$I` would pass green, and one more "item that cannot
        // be restored even when opened" would pile up in the user's real Recycle Bin on every run —
        // the same shape as the "defect that does not turn the test red" that #1786 / #1920 named.
        let meta = recycled_metadata_path(&trash[0])
            .expect("the captured `$R` should have a shape that may be deleted");
        assert_eq!(
            in_bin(&meta),
            Some(false),
            "the paired `$I` stays in the Recycle Bin: {}",
            meta.display()
        );
    }

    /// Reclaims even when unwinding from a panic (this is the difference from the form that puts
    /// the cleanup in a return value).
    ///
    /// **It causes one intended panic, so with `--nocapture` the panic line is mixed into the
    /// output.** It is not red (the message is made to say so). It is not silenced with `set_hook`
    /// because there is only one hook for the whole process, and it would swallow even the real
    /// panics of other tests running concurrently.
    #[test]
    fn the_guard_takes_it_back_even_when_the_test_panics() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("panic_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let trash = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&trash);
        let file_in = file.clone();
        let caught = std::panic::catch_unwind(move || {
            let (guard, result) = Recycled::send(&LocalFileSystem::new(), &[file_in]);
            result.expect("it can be sent to the Recycle Bin");
            *seen.lock().expect("lock") = guard.trash_paths();
            panic!("intended panic (a check that the cleanup of #1786 runs on drop). Not red");
        });
        assert!(caught.is_err(), "premise: it panicked");

        let trash = trash.lock().expect("lock").clone();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );
        assert!(
            !trash[0].exists(),
            "it stays in the Recycle Bin even though it unwound from the panic: {:?}",
            trash[0]
        );
        // A restore is not involved, so nothing returns to the original location. What is looked
        // at here is the `$R` and `$I` side.
        let meta = recycled_metadata_path(&trash[0])
            .expect("the captured `$R` should have a shape that may be deleted");
        assert_eq!(
            in_bin(&meta),
            Some(false),
            "the paired `$I` remains: {}",
            meta.display()
        );
    }

    /// An item sent **without handing over a guard** is also swept by the temporary directory side
    /// (#1920).
    ///
    /// The plain `delete_items` here is not a reproduction of a violation but a reproduction of the
    /// **Recycle Bin send that happens inside the code under test** (the source deletion of the
    /// cross-FS move in `jobs.rs`). The shape in which no `$R` path is handed to the test side is
    /// made as the smallest shape that can be built inside this file alone.
    ///
    /// It sends both a direct child and a nested one. `is_under` has two branches, "the same" and
    /// "under", so with only one of them an implementation that dropped the other would pass green.
    ///
    /// **It also checks that the temporary directory is gone.** Looking only at the Recycle Bin
    /// side would let a shape that dropped the removal (not calling `remove_dir_complaint`, or
    /// leaving it to `TempDir` and swallowing the failure) pass green — the leftovers would stay in
    /// `%TEMP%` (a step back to #1708).
    #[test]
    fn the_sweep_takes_back_what_the_code_under_test_recycled() {
        let _com = ComScope::new();
        let root;
        let trash = {
            let swept = temp_dir();
            root = swept.path().to_path_buf();
            let nested = swept.path().join("src");
            std::fs::create_dir(&nested).expect("create_dir");
            let at_root = swept.path().join("sweep_probe.txt");
            let in_nested = nested.join("sweep_probe.txt");
            std::fs::write(&at_root, b"x").expect("write");
            std::fs::write(&in_nested, b"x").expect("write");

            let trashed = LocalFileSystem::new()
                .delete_items(&[at_root, in_nested], None, None, None, None)
                .expect("it can be sent to the Recycle Bin");
            assert_eq!(
                trashed.len(),
                2,
                "the paths in the Recycle Bin were not captured (#563)"
            );
            let trash: Vec<PathBuf> = trashed.iter().map(|t| t.trash.clone()).collect();
            assert!(
                trash.iter().all(|p| p.exists()),
                "premise: the $R files are in the Recycle Bin: {trash:?}"
            );
            trash
        };

        let left: Vec<&PathBuf> = trash.iter().filter(|p| p.exists()).collect();
        assert!(
            left.is_empty(),
            "they stay in the Recycle Bin even after the sweep is dropped: {left:?}"
        );
        assert!(
            !root.exists(),
            "the temporary directory stays in %TEMP% (the removal was dropped): {}",
            root.display()
        );
    }

    /// Sweeps even when unwinding from a panic (the same reason and the same shape as
    /// [`Recycled`]).
    ///
    /// **It causes one intended panic, so with `--nocapture` the panic line is mixed into the
    /// output.**
    #[test]
    fn the_sweep_runs_even_when_the_test_panics() {
        let _com = ComScope::new();
        let trash = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&trash);
        let caught = std::panic::catch_unwind(move || {
            let swept = temp_dir();
            let file = swept.path().join("sweep_panic_probe.txt");
            std::fs::write(&file, b"x").expect("write");
            let trashed = LocalFileSystem::new()
                .delete_items(std::slice::from_ref(&file), None, None, None, None)
                .expect("it can be sent to the Recycle Bin");
            *seen.lock().expect("lock") = trashed.iter().map(|t| t.trash.clone()).collect();
            panic!("intended panic (a check that the sweep of #1920 runs on drop). Not red");
        });
        assert!(caught.is_err(), "premise: it panicked");

        let trash = trash.lock().expect("lock").clone();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );
        assert!(
            !trash[0].exists(),
            "it stays in the Recycle Bin even though it unwound from the panic: {:?}",
            trash[0]
        );
    }

    /// **It does not touch anything outside its range.**
    ///
    /// The sweep deals with the user's real Recycle Bin. In measurement too, the same Recycle Bin
    /// that held 127 test leftovers held 48 of the user's own items. A mutation of the kind **where
    /// the filter does not work and everything is swept** (swallowing `is_under`, ignoring `root`)
    /// is not caught by the other 2 tests — those stay green even if the sweep works too much.
    ///
    /// On the other hand, a mutation of the **range boundary**, such as mixing up prefixes, is not
    /// caught here (siblings of `temp_dir` have names of the same length, so they never stand in a
    /// prefix relation). That is held by
    /// `sweep_tests::the_scope_is_the_directory_itself_and_below_it_only` of `shell_action`.
    #[test]
    fn the_sweep_leaves_everything_outside_its_own_directory() {
        let _com = ComScope::new();
        // Send from a different temporary directory. The cleanup is held by [`Recycled`], so even
        // if the sweep does nothing it does not become a leftover.
        let outside = temp_dir();
        let file = outside.path().join("outsider.txt");
        std::fs::write(&file, b"x").expect("write");
        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );

        drop(temp_dir());

        assert!(
            trash[0].exists(),
            "it swept an item outside its own temporary directory: {:?}",
            trash[0]
        );
    }

    /// The presence of a `$R` is answered with 3 values — **"absent" and "could not measure" are
    /// not put in the same slot** (#1935).
    ///
    /// Folded into a single `is_ok()`, the narrowing of `Drop` (a run that cannot measure also goes
    /// to restore) and the report of leftovers (a run that cannot measure is not reported) **could
    /// not be folded in opposite directions**.
    #[test]
    fn presence_in_the_bin_tells_absent_apart_from_unmeasurable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let there = dir.path().join("there.txt");
        std::fs::write(&there, b"x").expect("write");

        assert_eq!(in_bin(&there), Some(true), "what is there is there");
        assert_eq!(
            in_bin(&dir.path().join("missing.txt")),
            Some(false),
            "what is not there is not there"
        );
        // Not "absent" but "the query did not hold" — a spelling that cannot be handed to Win32
        // (containing a NUL) becomes an `Err` that is not `NotFound`. A mutation that folds this
        // into `Some(false)` is not caught by the 2 above.
        assert_eq!(
            in_bin(Path::new("C:\\nextfiler_\0_probe")),
            None,
            "it answers \"absent\" for what could not be measured"
        );
    }

    /// If it cannot be removed, **it returns a complaint** (it does not silently leave it in
    /// `%TEMP%`).
    ///
    /// The `Drop` of `tempfile::TempDir` swallows the failure of `remove_dir_all`, so leaving
    /// everything to it makes the leftovers silently remain (the shape of #1708). It makes the
    /// removal happen while a handle that does not allow sharing is open, and checks that the
    /// failure becomes words.
    #[test]
    fn a_directory_that_cannot_be_removed_comes_back_as_a_complaint() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let locked = dir.path().join("locked.txt");
        std::fs::write(&locked, b"x").expect("write");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked)
            .expect("it can be opened without sharing");

        let complaint = remove_dir_complaint(dir.path());
        assert!(
            complaint.is_some_and(|c| c.contains(&dir.path().display().to_string())),
            "it could not be removed but no complaint came out"
        );

        drop(held);
        assert_eq!(
            remove_dir_complaint(dir.path()),
            None,
            "it could be removed but a complaint came out"
        );
        assert_eq!(
            remove_dir_complaint(dir.path()),
            None,
            "already being absent is not a failure (deleting twice is not a complaint)"
        );
    }

    /// The decision of a shape that may be deleted (#1922). **There are 2 requirements, and one of
    /// them alone does not pass.**
    ///
    /// The counterpart is the user's real Recycle Bin, so if this loosens, the sweep deletes
    /// outside its range. The range side (`is_under`) is held by `sweep_tests` of `shell_action`,
    /// so this looks at the **shape**.
    #[test]
    fn only_a_recycle_bin_entry_named_dollar_r_can_be_purged() {
        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");

        assert_eq!(
            recycled_metadata_path(&bin.join("$RABCDEF.txt")),
            Some(bin.join("$IABCDEF.txt")),
            "`$R` → `$I` replaces only the 2nd character of the name"
        );

        // A shape that satisfies only 1. **Under** a `$R` folder inside the Recycle Bin (the
        // contents of a deleted folder) falls here — for the same reason it has no `undelete` verb,
        // it has no paired `$I` either.
        assert_eq!(
            recycled_metadata_path(&bin.join("$RABCDEF").join("inner.txt")),
            None,
            "an item that is inside the Recycle Bin but not directly under a `$R` must not be deleted"
        );
        assert_eq!(
            recycled_metadata_path(&bin.join("desktop.ini")),
            None,
            "an item that does not start with `$R` must not be deleted"
        );

        // A shape that satisfies only 2. Judging by the name alone would go off to delete a `$R…`
        // that the user made.
        assert_eq!(
            recycled_metadata_path(Path::new(r"C:\Temp\work\$RABCDEF.txt")),
            None,
            "a `$R…` outside the Recycle Bin must not be deleted"
        );
        assert_eq!(
            recycled_metadata_path(Path::new(r"C:\$RABCDEF.txt")),
            None,
            "a shape without a parent's parent (directly under a drive) does not pass either"
        );
        assert_eq!(
            recycled_metadata_path(Path::new(r"C:\Temp\$Recycle.Bin\work\$RABCDEF.txt")),
            None,
            "a disguise with only the name `$Recycle.Bin` (not directly under the root) must not pass"
        );

        assert_eq!(
            recycled_metadata_path(&Path::new(r"C:\$RECYCLE.BIN\S-1-5-21-1").join("$RA.txt")),
            Some(Path::new(r"C:\$RECYCLE.BIN\S-1-5-21-1").join("$IA.txt")),
            "the spelling of the Recycle Bin is case-insensitive (the spelling the shell returns is not uniform)"
        );
    }

    /// **The safety valve is wired in** (#1922).
    ///
    /// The 2 tests above look only at the pure function [`recycled_metadata_path`], so a mutation
    /// that removes the gate from [`purge_recycled`] and calls `remove_entry` unconditionally
    /// **passes entirely green** — from inside `Drop` it goes off to delete outside the Recycle
    /// Bin, and the actual harm is the deletion of the user's files. The scan
    /// (`tests/recycle_bin_residue_test.rs`) also looks only at the spelling being present.
    ///
    /// So **it actually calls it and checks that nothing is deleted**. The confusing name `$R…` is
    /// used so that a mutation that decides by the name alone (the shape that drops requirements 1
    /// and 2) also fails here.
    #[test]
    fn purging_refuses_a_path_that_is_not_a_recycle_bin_entry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outsider = dir.path().join("$RLOOKALIKE.txt");
        std::fs::write(&outsider, b"x").expect("write");

        let check = purge_recycled(&outsider);

        assert!(
            outsider.exists(),
            "it deleted a file outside the Recycle Bin: {}",
            outsider.display()
        );
        assert_eq!(
            check, outsider,
            "it removed an untouched item from what is read again (it can no longer be picked up as a leftover)"
        );
    }

    /// A `$I` can be built even from an extension that is not valid UTF-16 (#1563 / #1785).
    ///
    /// A `$R` name inherits **only the extension** from the original name, so a lone surrogate gets
    /// in here. An implementation that folds into `String` changes the spelling and produces a
    /// **`$I` that points at a different file**.
    #[test]
    fn a_lone_surrogate_extension_keeps_its_spelling_in_the_metadata_name() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");
        let mut wide: Vec<u16> = "$RABCDEF.".encode_utf16().collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let trash = bin.join(std::ffi::OsString::from_wide(&wide));

        let meta = recycled_metadata_path(&trash)
            .expect("it is directly under a `$R`, so it can be built");
        let got: Vec<u16> = meta.file_name().expect("file_name").encode_wide().collect();
        let mut want = wide.clone();
        want[1] = b'I' as u16;
        assert_eq!(
            got, want,
            "the spelling changed (a `$I` that points at a different file)"
        );
        assert!(
            got.contains(&0xD83D),
            "the lone surrogate was dropped (an implementation that folded into `String`)"
        );
    }

    /// Extracts the PID from a temporary directory name. **A name whose boundary is not determined
    /// is not read as one's own leftovers.**
    #[test]
    fn only_a_marked_name_with_a_pid_names_an_orphan() {
        assert_eq!(
            orphan_pid(&format!("{TEMP_DIR_PREFIX}4242_aBcDeF")),
            Some(4242)
        );
        assert_eq!(
            orphan_pid("nextfiler_4242_aBcDeF"),
            None,
            "the mark differs"
        );
        assert_eq!(
            orphan_pid(&format!("{TEMP_DIR_PREFIX}4242")),
            None,
            "without a separator the boundary with the random part is not determined"
        );
        assert_eq!(
            orphan_pid(&format!("{TEMP_DIR_PREFIX}abc_aBcDeF")),
            None,
            "the PID is not a number"
        );
        assert_eq!(
            orphan_pid(".tmpAbCdEf"),
            None,
            "a plain temporary directory"
        );
    }

    /// The gate that serializes the tests that call the reaper directly.
    ///
    /// [`reap_orphans`] deletes "directories of dead PIDs" across **all of** `%TEMP%`. If a test
    /// that calls the reaper and a test that builds leftovers to show to the reaper run
    /// concurrently, **the latter is deleted by the former in the middle of building** (a `write`
    /// fails with `NotFound`). It cannot be made a form that counts the side holding the shared
    /// resource (`%TEMP%` belongs to nobody), so the calling side is not run side by side.
    ///
    /// The Recycle Bin is held by a different gate ([`ENUM_GATE`]) — that one keeps sweeps side by
    /// side and excludes only the hiding side, so the granularity differs from this one.
    fn reaper_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The gate that serializes the tests that touch the notes ([`orphan_note_dir`]) (#1969).
    ///
    /// There is one place per process, so **if building and reclaiming overlap, the other's record
    /// is deleted**. It is separate from [`reaper_lock`] because the counterpart differs (that one
    /// covers all of `%TEMP%`); merging them would make unrelated tests wait on each other.
    ///
    /// # Take it **before** [`ENUM_GATE`]
    ///
    /// A test that holds this gate uses [`temp_dir`] — its [`SweptTempDir::drop`] goes through
    /// [`sweep_bin_complaint`], which takes the shared lock of [`ENUM_GATE`]. So if a test that
    /// "holds [`ENUM_GATE`] and then waits for this" and a test that "holds this and then waits for
    /// [`ENUM_GATE`]" run side by side, **the order is reversed and both stop** (measured;
    /// `cargo test` did not come back for 20 minutes). **The order of taking is fixed with this
    /// one first.**
    fn note_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Reads the notes (for tests). It is here so that **"empty if unreadable" is not placed in
    /// production** — if the appending side went through that form, a single failed read would
    /// erase the whole record (the doc of [`note_orphan_metadata`]).
    fn noted(dir: &Path) -> Vec<Noted> {
        std::fs::read(dir.join(ORPHAN_NOTE_FILE)).map_or_else(|_| Vec::new(), |b| decode_notes(&b))
    }

    /// Only the noted paths.
    fn noted_paths(dir: &Path) -> Vec<PathBuf> {
        noted(dir).into_iter().map(|n| n.path).collect()
    }

    /// The exclusive side of [`ENUM_GATE`]. While it is held, **the sweeps of other threads wait**.
    ///
    /// Only the sweep of its own thread (the `Drop` of the hiding test's own [`SweptTempDir`]) is
    /// let through — without that it would self-deadlock. [`enum_gate_shared`] holds that decision.
    ///
    /// # [`temp_dir`] may be called while holding this (#1980)
    ///
    /// The reaper's `Once` is run by [`once_behind_the_gate`] **only inside the gate**, so the
    /// state "holding the `write` and waiting for the `Once`" does not occur — this thread does not
    /// wait and runs it itself. The gate is fixed to come first in the order, so it can be written
    /// without worrying about the order of taking.
    struct EnumGateExclusive(Option<std::sync::RwLockWriteGuard<'static, ()>>);

    impl EnumGateExclusive {
        fn acquire() -> Self {
            let guard = ENUM_GATE.write().unwrap_or_else(|e| e.into_inner());
            ENUM_GATE_HELD.with(|held| held.set(true));
            Self(Some(guard))
        }
    }

    impl Drop for EnumGateExclusive {
        fn drop(&mut self) {
            // Lower the mark first. In the reverse order, a window would open in which the sweep of
            // its own thread passes through the gate right after the lock is released.
            ENUM_GATE_HELD.with(|held| held.set(false));
            self.0.take();
        }
    }

    /// **The reaper runs inside [`ENUM_GATE`]** (#1980).
    ///
    /// In the reverse — the form that holds the `Once` and then waits for the gate — it interlocks
    /// with the side that holds the `write` and waits for the `Once`, and **every [`temp_dir`]
    /// stops** (the doc of [`once_behind_the_gate`]).
    ///
    /// # Measure the order itself, without building a real cycle
    ///
    /// Reproducing the cycle would require catching "while the reaper is running", but the `Once`
    /// is baked by the first [`temp_dir`] in the process — which test runs first is not decided.
    /// Even meeting up with 2 threads with a deadline, **a miss would go green**, and a mutation
    /// that missed would hang the whole test binary and drag in the remaining tests.
    ///
    /// So it hands in its own `Once` and looks at **whether the gate is held at the point the body
    /// runs**. A mutation that moves `call_once` outside the gate and a mutation that stops taking
    /// the gate both fail here.
    ///
    /// It looks at both the mark ([`ENUM_GATE_HELD`]) and the real lock — with the mark alone, a
    /// shape that "sets the mark but does not take the lock" would slip through, and although the
    /// re-entry of the sweep (taking `read` again) would stop, the exclusion against the hiding
    /// side would be gone. `try_write` always fails if it holds a `read` itself, so it **never
    /// turns red** because of the circumstances of other threads (it only falls to green).
    #[test]
    fn the_reaper_runs_behind_the_shared_gate() {
        let once = std::sync::Once::new();
        let mut held_mark = false;
        let mut locked = false;
        once_behind_the_gate(&once, || {
            held_mark = ENUM_GATE_HELD.with(std::cell::Cell::get);
            locked = ENUM_GATE.try_write().is_err();
        });

        assert!(once.is_completed(), "premise: the body did not run");
        assert!(
            held_mark,
            "the gate mark is not set when the reaper's body runs (the sweep takes `read` again and stops itself)"
        );
        assert!(
            locked,
            "the mark is set but the gate is not held (the exclusion against the hiding side is gone)"
        );
        assert!(
            !ENUM_GATE_HELD.with(std::cell::Cell::get),
            "the mark remains although the gate was released (from now on this thread's sweeps pass through the gate)"
        );
    }

    /// **A [`SharedGate`] that passed through does not lower the outer mark** (#1980).
    ///
    /// As a result of making the mark be lowered in [`Drop`], **`Drop` also runs in a run that did
    /// not take it** — a branch that did not exist back when it returned an
    /// `Option<RwLockReadGuard>`. Lowering the mark without passing through here makes the outer
    /// mark (of [`EnumGateExclusive`]) vanish:
    ///
    /// 1. [`EnumGateExclusive`] holds the `write` and sets the mark
    /// 2. [`temp_dir`] on the same thread passes through [`enum_gate_shared`], and its `Drop`
    ///    lowers the mark
    /// 3. The following [`SweptTempDir::drop`] cannot read the mark, goes to take the `read` and
    ///    **stops itself**
    ///
    /// **It hangs instead of failing**, so this branch is not caught by
    /// [`the_reaper_runs_behind_the_shared_gate`] above (that one passes only the side that took
    /// it). The scan (`tests/recycle_bin_residue_test.rs`) counts only the number of occurrences,
    /// so it does not reach it either.
    ///
    /// It can be measured in a form that neither waits nor sets a deadline — **just look at the
    /// mark itself**.
    #[test]
    fn a_pass_through_gate_leaves_the_outer_mark_alone() {
        let _hidden = EnumGateExclusive::acquire();
        {
            let inner = enum_gate_shared();
            assert!(
                inner.0.is_none(),
                "it takes `read` again although the outside holds it (an `RwLock` self-deadlocks)"
            );
        }
        assert!(
            ENUM_GATE_HELD.with(std::cell::Cell::get),
            "the gate that passed through lowered the outer mark (from now on this thread's sweeps go to take `read` and stop)"
        );
    }

    /// **Being able to open it is not evidence that it is running** (#1935).
    ///
    /// Even for a process that has exited, `OpenProcess` succeeds as long as someone still holds a
    /// handle to the process object. By measuring while **holding the `Child` without dropping
    /// it**, that state is built deterministically — a mutation of `Ok(handle) => true` (not
    /// looking at the exit code) fails here.
    ///
    /// **`0` is not used** — `OpenProcess(0)` returns `ERROR_INVALID_PARAMETER`, but that is "PID 0
    /// is invalid" and is not a sample of "the answer for a PID that does not exist".
    #[test]
    fn a_finished_process_is_not_reported_as_running() {
        assert!(
            process_exists(std::process::id()),
            "our own process is not found"
        );

        let (finished, pid) = finished_process();
        assert!(
            !process_exists(pid),
            "a process that has exited is treated as existing"
        );
        drop(finished);
    }

    /// A process that has exited, and its PID.
    ///
    /// **While the returned `Child` is held, the process object is not released.** Until it is
    /// dropped it remains a sample of "the handle can be opened but it is not running". A reuse of
    /// the PID does not happen while it is held either.
    fn finished_process() -> (std::process::Child, u32) {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .expect("cmd can be started");
        let pid = child.id();
        child.wait().expect("the exit can be waited for");
        (child, pid)
    }

    /// A process that keeps running, and its PID. When done with the sample,
    /// [`std::process::Child::kill`].
    ///
    /// `pause` waits for standard input, so it does not end as long as it is held with the pipe
    /// connected.
    fn running_process() -> (std::process::Child, u32) {
        let child = std::process::Command::new("cmd")
            .args(["/c", "pause"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("cmd can be started");
        let pid = child.id();
        (child, pid)
    }

    /// **The next run reclaims the leftovers of a failed run** (#1935).
    ///
    /// `Drop` does not reach a run whose whole process went down. Here a state is built in which
    /// "items have gone into the Recycle Bin from a temporary directory with the name of a PID that
    /// no longer exists", and it checks that the reaper cleans up both the Recycle Bin and
    /// `%TEMP%`.
    ///
    /// Going through [`Recycled`] for sending is a **safety net** — even if the reaper misses, the
    /// guard restores at the end of the test, so leftovers are not piled up in the real Recycle
    /// Bin.
    #[test]
    fn the_reaper_takes_back_what_a_run_that_died_left_behind() {
        let _com = ComScope::new();
        // Make the `Once` fire before building. The reaper runs once per process, at the first
        // `temp_dir()`, so if it fires after the leftovers are placed it deletes them in the middle
        // of building.
        drop(temp_dir());
        let _serial = reaper_lock();

        let (finished, dead) = finished_process();
        let orphan = std::env::temp_dir().join(format!("{TEMP_DIR_PREFIX}{dead}_reapprobe"));
        std::fs::create_dir_all(&orphan).expect("create_dir_all");
        let file = orphan.join("reap_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );

        // Let go here. The reaper picks it up only after it has confirmed that the process is gone.
        drop(finished);
        reap_orphans();

        assert_eq!(
            in_bin(&trash[0]),
            Some(false),
            "the leftovers of a failed run stay in the Recycle Bin: {:?}",
            trash[0]
        );
        assert!(
            !orphan.exists(),
            "the temporary directory of a failed run stays in %TEMP%: {}",
            orphan.display()
        );
    }

    /// **A run that could not fully reclaim keeps the marked directory** (#1922 / #1935).
    ///
    /// The only material by which [`reap_orphans`] can name the `$R` is "a marked directory in
    /// `%TEMP%`", so removing it before everything is deleted means **no stage can pick it up from
    /// the next run on even after the lock is released** — a permanent leftover stays in the
    /// Recycle Bin, and the test stays green.
    ///
    /// It opens the `$R` **without delete sharing** to make the sweep fail. The default of
    /// `std::fs` includes `FILE_SHARE_DELETE`, so without an explicit `share_mode(0)` the deletion
    /// goes through as usual.
    ///
    /// [`reap_one`] is called directly (not via [`reap_orphans`]) so that the complaint is received
    /// **as a return value** and asserted. If it became an `eprintln!`, [`FAILURE_MARKER`] would
    /// also appear in a correct run and could not be told apart from real leftovers.
    #[test]
    fn a_run_whose_bin_residue_survives_keeps_its_directory() {
        use std::os::windows::fs::OpenOptionsExt;

        let _com = ComScope::new();
        drop(temp_dir());
        let _serial = reaper_lock();

        let orphan =
            std::env::temp_dir().join(format!("{TEMP_DIR_PREFIX}{}_keepprobe", std::process::id()));
        std::fs::create_dir_all(&orphan).expect("create_dir_all");
        let file = orphan.join("keep_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        // Declare the guard first — it is dropped **after** `locked`, so it reclaims once the lock
        // is released.
        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );

        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&trash[0])
            .expect("the `$R` can be opened without delete sharing");

        let complaint = reap_one(&orphan);

        assert!(
            complaint.is_some(),
            "the sweep claims success although it could not delete (the `$R` is in the Recycle Bin)"
        );
        assert_eq!(
            in_bin(&trash[0]),
            Some(true),
            "premise: the locked `$R` is still in the Recycle Bin"
        );
        assert!(
            orphan.exists(),
            "it deleted the marked directory although it had not fully reclaimed (the next run can no longer pick it up): {}",
            orphan.display()
        );

        drop(locked);
        let _ = std::fs::remove_dir_all(&orphan);
    }

    /// **A run in which the sweep could not fully reclaim keeps its own temporary directory**
    /// (#1952).
    ///
    /// The same defect as the [`reap_one`] side above was in [`SweptTempDir::drop`] too — back when
    /// the `TempDir` was held as a plain field, it was dropped right after `drop` finished and ran
    /// `remove_dir_all` on the same place, so **there was no option to keep it**. Once the mark is
    /// gone, [`reap_orphans`] cannot name the `$R`, and it can never be picked up again even after
    /// the lock is released.
    ///
    /// The complaint cannot be received as a return value (it is `Drop`, so it becomes the
    /// `eprintln!` of [`FAILURE_MARKER`]). Instead it **measures against the entity** — that the
    /// directory remains, and that its name has a shape [`reap_orphans`] can pick up
    /// ([`orphan_pid`]). Whether a PID is alive or dead does not change until the next run, so that
    /// part is held by [`the_reaper_takes_back_what_a_run_that_died_left_behind`].
    ///
    /// That it is removed in a run that fully reclaimed is looked at by
    /// [`the_sweep_takes_back_what_the_code_under_test_recycled`] (no step back to #1708).
    ///
    /// **`Drop` emitting one line of [`FAILURE_MARKER`] is the correct behavior in this test.**
    #[test]
    fn a_sweep_that_cannot_finish_keeps_its_temp_dir() {
        use std::os::windows::fs::OpenOptionsExt;

        let _com = ComScope::new();

        let swept = temp_dir();
        let root = swept.path().to_path_buf();
        let file = root.join("swept_keep_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        // This guard holds the cleanup of the `$R`. So that it is dropped after `locked` is let go,
        // the declaration is placed here (= before `locked`).
        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );

        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&trash[0])
            .expect("the `$R` can be opened without delete sharing");

        // Drop it while holding the lock. Left to the declaration order, `locked` would be released
        // first and the sweep would succeed.
        drop(swept);

        assert_eq!(
            in_bin(&trash[0]),
            Some(true),
            "premise: the locked `$R` is still in the Recycle Bin"
        );
        assert!(
            root.exists(),
            "it removed the temporary directory although it had not fully reclaimed (the next run can no longer pick it up): {}",
            root.display()
        );
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .expect("the temporary directory name can be read");
        assert_eq!(
            orphan_pid(name),
            Some(std::process::id()),
            "the directory that was kept does not have a shape [`reap_orphans`] can pick up: {name}"
        );

        drop(locked);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// **Skips are counted only in a run that used up its attempts without the before and after
    /// agreeing** (#2443).
    ///
    /// [`a_sweep_that_cannot_see_every_item_keeps_its_temp_dir`] uses this count to tell "a run
    /// that skipped and removed" from "a regression that removed although they agreed". If runs
    /// that agreed were counted too, a real regression would be swallowed by the redo and fail with
    /// a different text, and if a skip were missed in the count, the flakiness would just come back
    /// and nobody would notice — neither can be built deterministically with the real Recycle Bin,
    /// so the decision is bound here.
    ///
    /// The count is thread-local, and in this standalone thread no other sweep runs, so the
    /// increment is deterministic.
    #[test]
    fn settling_counts_only_the_attempts_that_ran_out() {
        type Pairs = Option<HashSet<Vec<u16>>>;
        let set = |names: &[&str]| -> Pairs {
            Some(names.iter().map(|n| n.encode_utf16().collect()).collect())
        };
        // Returns the given pairs in order and counts how many times it was called.
        let run = |script: Vec<(Pairs, Pairs)>| {
            let mut script = script.into_iter();
            let mut calls = 0;
            let before = UNSETTLED_SWEEPS.with(std::cell::Cell::get);
            let got = settle(|| -> Result<_, ()> {
                calls += 1;
                Ok(script.next().expect("it measured more times than expected"))
            })
            .expect("measure does not fail");
            let counted = UNSETTLED_SWEEPS.with(std::cell::Cell::get) - before;
            (got, calls, counted)
        };

        assert_eq!(
            run(vec![(set(&["$IA"]), set(&["$IA"]))]),
            (Settlement::Settled(1), 1, 0),
            "a run that agreed on the first attempt"
        );
        assert_eq!(
            run(vec![
                (set(&["$IA"]), set(&["$IA", "$IB"])),
                (set(&["$IA", "$IB"]), set(&["$IA", "$IB"])),
            ]),
            (Settlement::Settled(2), 2, 0),
            "a run that measured again and agreed is not counted"
        );
        // Even with the same number of items, if the contents were swapped they do not agree (fails
        // under a mutation that compares by length).
        let swapped: Vec<(Pairs, Pairs)> = (0..STABLE_COUNT_ATTEMPTS)
            .map(|_| (set(&["$IA"]), set(&["$IB"])))
            .collect();
        assert_eq!(
            run(swapped),
            (Settlement::Moved, STABLE_COUNT_ATTEMPTS, 1),
            "only a run that used up its attempts is counted, once"
        );
        assert_eq!(
            run(vec![(None, set(&["$IA"]))]),
            (Settlement::Uncounted, 1, 0),
            "a run that could not count is cut off and is not counted as a skip"
        );

        // A failure of `measure` is returned as it is and not counted.
        let before = UNSETTLED_SWEEPS.with(std::cell::Cell::get);
        assert_eq!(
            settle(|| Err::<(Pairs, Pairs), _>("enumeration failed")),
            Err("enumeration failed")
        );
        assert_eq!(UNSETTLED_SWEEPS.with(std::cell::Cell::get), before);
    }

    /// **A run in which an item is hidden from the enumeration keeps the marked temporary
    /// directory** (#1953).
    ///
    /// An item whose `$I` is open in another process **vanishes from the shell's enumeration
    /// together with the item**. From the sweep it looks like 0 hits, indistinguishable from "there
    /// was nothing to sweep" — removing it as is would erase the material by which [`reap_orphans`]
    /// can name the `$R`, and it could never be picked up again even after the lock is released.
    ///
    /// What is hidden is **the `$I` of the item it sent itself**. The cleanup of the `$R` is held
    /// by [`Recycled`] (it deletes the path it holds directly, so it does not go through the
    /// enumeration = it is not affected by the lock).
    ///
    /// In the second half it releases the lock and calls [`reap_one`], and checks as far as **being
    /// reclaimed in a run after the release**. Omitting this would let an implementation that
    /// "always leaves the mark" — i.e. a step back to #1708, where the leftovers in `%TEMP%` grow
    /// monotonically — slip through.
    ///
    /// **`Drop` emitting one line of [`FAILURE_MARKER`] is the correct behavior in this test.**
    ///
    /// # A run that skipped the matching is redone (#2443)
    ///
    /// [`ENUM_GATE`] stops only the other sweeps, and **the sides that move the Recycle Bin are not
    /// stopped** (the doc there, "Only the sweep is stopped, not the Recycle Bin"). If the before
    /// and after counts do not agree in all [`STABLE_COUNT_ATTEMPTS`] attempts, the sweep skips the
    /// matching and removes, as designed — that is the shape that failed just once in a full
    /// `--lib`. It is a different thing from the regression this test guards against (removing
    /// **although they agreed**), so it is told apart with [`UNSETTLED_SWEEPS`], and only the
    /// skipped runs are tried up to `UNSETTLED_ATTEMPTS` times, the first included. **Redoing
    /// without telling them apart would swallow even a real regression**, so a run that removed
    /// although they agreed fails on the first attempt.
    #[test]
    fn a_sweep_that_cannot_see_every_item_keeps_its_temp_dir() {
        use std::os::windows::fs::OpenOptionsExt;

        /// The upper limit of attempts (the first included). One skip is 3 mismatches in a row, and
        /// even in a full `--lib` it happens only a few times per run, so if it continues 5 times
        /// the environment is one where the Recycle Bin keeps moving.
        const UNSETTLED_ATTEMPTS: usize = 5;

        // While a `$I` is gripped, **even sweeps that drop concurrently uniformly leave the mark**,
        // so the other sweeps are stopped before hiding ([`ENUM_GATE`]).
        let _hidden = EnumGateExclusive::acquire();
        let _com = ComScope::new();

        let mut attempt = 0;
        // Bindings are dropped in reverse order, so `_guard` is placed before `locked` (the same
        // reason as the declaration order inside the loop).
        let (_guard, locked, root, trash, meta) = loop {
            attempt += 1;
            let swept = temp_dir();
            let root = swept.path().to_path_buf();
            let file = root.join("enum_blind_probe.txt");
            std::fs::write(&file, b"x").expect("write");

            // This guard holds the cleanup of the `$R`. So that it is dropped after `locked` is let
            // go, the declaration is placed here (= before `locked`).
            let (guard, result) =
                Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
            result.expect("it can be sent to the Recycle Bin");
            let trash = guard.trash_paths();
            assert_eq!(
                trash.len(),
                1,
                "the path in the Recycle Bin was not captured"
            );
            let meta = recycled_metadata_path(&trash[0])
                .expect("the captured `$R` should have a shape that may be deleted");

            let locked = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&meta)
                .expect("the `$I` can be opened without delete sharing");

            // Premise: in this state the shell's enumeration returns no item. If this breaks (= it
            // comes to appear in the enumeration), this test is measuring something else.
            let volume = volume_root(&root).expect("the volume of the temporary directory");
            let hidden = shell_action::items_deleted_under(&root, volume)
                .expect("the Recycle Bin can be enumerated");
            assert!(
                hidden.paths.is_empty(),
                "premise: it does not appear in the shell's enumeration while the `$I` is gripped: {:?}",
                hidden.paths
            );

            // Drop it while holding the lock. Left to the declaration order, `locked` would be
            // released first and the sweep would succeed.
            let unsettled_before = UNSETTLED_SWEEPS.with(std::cell::Cell::get);
            drop(swept);
            let unsettled = UNSETTLED_SWEEPS.with(std::cell::Cell::get) > unsettled_before;

            if root.exists() || !unsettled {
                break (guard, locked, root, trash, meta);
            }
            // A run that skipped and removed. The `$R`/`$I` are deleted after `guard` releases its
            // grip.
            assert!(
                attempt < UNSETTLED_ATTEMPTS,
                "the before and after counts did not agree {UNSETTLED_ATTEMPTS} times in a row (the Recycle Bin keeps moving)"
            );
            drop(locked);
            drop(guard);
        };

        assert!(
            root.exists(),
            "it removed the temporary directory although there is an item that could not be looked at (the next run can no longer pick it up): {}",
            root.display()
        );
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .expect("the temporary directory name can be read");
        assert_eq!(
            orphan_pid(name),
            Some(std::process::id()),
            "the directory that was kept does not have a shape [`reap_orphans`] can pick up: {name}"
        );

        // Once released, [`reap_one`], which corresponds to the next run, reclaims everything.
        drop(locked);
        assert_eq!(
            reap_one(&root),
            None,
            "it could not reclaim although the lock was released: {}",
            root.display()
        );
        assert!(
            !root.exists(),
            "the temporary directory remains although everything was reclaimed: {}",
            root.display()
        );
        assert_eq!(
            in_bin(&trash[0]),
            Some(false),
            "the $R stays in the Recycle Bin"
        );
        assert_eq!(
            in_bin(&meta),
            Some(false),
            "the $I stays in the Recycle Bin"
        );
    }

    /// The decision of a pair looks at the **spelling as it is** (#1953 / #1563).
    ///
    /// What should be counted is only "the items that appear in the shell's enumeration" = those
    /// where the `$I` and the `$R` are both present. A real Recycle Bin holds hundreds of `$I`
    /// files without a `$R` (506 against 3 in the measurement on the development machine), so
    /// without narrowing by pairs it would be **off by hundreds even in normal times**.
    ///
    /// An extension with a lone surrogate (#1563) collapses to `U+FFFD` when it goes through
    /// `String`, and **separate items look like the same name**. Here the matching is done on raw
    /// UTF-16.
    #[test]
    fn only_a_metadata_file_that_has_its_data_file_counts_as_a_pair() {
        /// Builds a `$I…` / `$R…`. `ext` is raw UTF-16 (it may contain a lone surrogate).
        fn name(marker: char, stem: &str, ext: &[u16]) -> Vec<u16> {
            let mut wide: Vec<u16> = format!("${marker}{stem}").encode_utf16().collect();
            wide.extend_from_slice(ext);
            wide
        }
        let txt: Vec<u16> = ".txt".encode_utf16().collect();
        // Extensions that contain exactly one lone surrogate. Folded into `String`, these two would
        // become the same spelling.
        let lead_a = vec![u16::from(b'.'), 0xD800];
        let lead_b = vec![u16::from(b'.'), 0xD801];

        let names = vec![
            name('I', "AAAAAA", &txt), // the pair is complete
            name('R', "AAAAAA", &txt),
            // no `$R` (a leftover that does not appear in the enumeration)
            name('I', "BBBBBB", &txt),
            name('R', "CCCCCC", &txt), // no `$I` (does not appear in the enumeration)
            name('I', "DDDDDD", &lead_a), // the pair is complete (lone surrogate)
            name('R', "DDDDDD", &lead_a),
            // the paired extension is a **different** lone surrogate = not a pair
            name('I', "EEEEEE", &lead_a),
            name('R', "EEEEEE", &lead_b),
            name('I', "FFFFFF", &txt), // a pair even if the case of the marker differs
            name('r', "FFFFFF", &txt),
            "desktop.ini".encode_utf16().collect(),
        ];

        assert_eq!(
            paired_metadata(&names),
            HashSet::from([
                name('I', "AAAAAA", &txt),
                name('I', "DDDDDD", &lead_a),
                name('I', "FFFFFF", &txt),
            ]),
            "the decision of a pair does not look at the spelling as it is (if the count is off, the matching of the sweep breaks)"
        );
    }

    /// **The place counted by hand matches the place where the shell actually puts the item**
    /// (#1953).
    ///
    /// The matching counts `<volume>\$Recycle.Bin\<SID>` with a plain `read_dir`. Even if the SID
    /// or the volume is mistaken, it **merely counts a directory that does not exist**, so the
    /// number of pairs becomes 0, no difference appears, and the sweep silently goes back to the
    /// old behavior (= the state in which #1953 is not fixed). This is the only place that can turn
    /// it red.
    #[test]
    fn the_bin_we_count_by_hand_is_where_the_shell_puts_the_item() {
        use std::os::windows::ffi::OsStrExt;

        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("bin_dir_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );

        let volume = volume_root(dir.path()).expect("the volume of the temporary directory");
        let bin = user_recycle_bin(volume).expect("the SID of this user can be obtained");

        // There is no guarantee that the case of the spelling agrees between the shell and us, so
        // compare by identity (#958).
        let parent = trash[0].parent().expect("the parent of the `$R`");
        assert!(
            crate::infrastructure::path_identity::same_path(parent, &bin),
            "the place counted by hand differs from the shell's place: counted {} / placed {}",
            bin.display(),
            parent.display()
        );

        // Counting that place by hand, the `$I` of the item just sent is seen as a pair.
        let meta = recycled_metadata_path(&trash[0])
            .expect("the captured `$R` should have a shape that may be deleted");
        let meta_name: Vec<u16> = meta
            .file_name()
            .expect("the name of the `$I`")
            .encode_wide()
            .collect();
        assert!(
            paired_metadata_names(&bin)
                .expect("the Recycle Bin can be counted directly")
                .contains(&meta_name),
            "the `$I` of the item that was sent is not counted as a pair: {}",
            meta.display()
        );
    }

    /// **Once the `$R` is gone, what is read again moves to the paired `$I`** (the review finding
    /// of PR#1950).
    ///
    /// If the decision that the reclaiming is complete looked only at the `$R`, in a run where the
    /// `$I` remained the sweep would claim success and [`reap_one`] would delete the marked
    /// directory — an "item that cannot be restored even when opened" would stay in the Recycle
    /// Bin, and with no mark no stage of the next run could pick it up.
    ///
    /// # It is not measured end to end here because the route differs (corrected in #1969)
    ///
    /// This used to say "that state cannot be built", but **that was wrong**. The 2 ways that were
    /// ruled out are:
    ///
    /// - If the `$I` is opened to stop the deletion, **the shell's enumeration loses sight of the
    ///   whole item** — even if `FILE_SHARE_READ` is allowed, the `paths` of
    ///   [`shell_action::items_deleted_under`] is empty (read sharing alone is not enough). Not
    ///   even the `$R` is selected, so it does not enter this branch.
    /// - Placing a delete-deny ACE on the `$I` still lets it be deleted. This is because
    ///   `FILE_DELETE_CHILD` on the parent (`$Recycle.Bin\<SID>`) takes effect, and touching that
    ///   would **change the ACL of the user's Recycle Bin**.
    ///
    /// The first is **only a matter of the enumeration route ([`sweep_bin_complaint`])**.
    /// [`Recycled`] holds the `$R` path directly, so it does not go through the enumeration, and if
    /// it is dropped while gripping the `$I`, the `$R` is deleted and only the deletion of the `$I`
    /// fails with a sharing violation. Measured (development machine, non-elevated): the `$R` is
    /// `Some(false)`, the return value is the `$I`, and that `$I` is `Some(true)`; it is deleted
    /// once the lock is released. **An orphaned `$I` can be built deterministically.**
    ///
    /// That end-to-end check is held by
    /// [`a_metadata_that_could_not_be_removed_is_retried_by_the_next_run`]. This one is a step that
    /// pins the contract of [`purge_recycled`] — "if the `$R` is surely gone, return the `$I`" —
    /// directly, and the upper layers ([`sweep_bin_complaint`] / [`Recycled::drop`]) read this
    /// return value again as is with [`in_bin`].
    ///
    /// Note that the first measurement — that an item whose `$I` cannot be read vanishes entirely
    /// from `items_deleted_under` — is itself a separate hole, which #1953 took on. The sweep does
    /// not only ask the shell but also counts `$Recycle.Bin\<SID>` by hand and matches against it
    /// (the doc of [`sweep_bin_complaint`]).
    ///
    /// [`a_metadata_that_could_not_be_removed_is_retried_by_the_next_run`]: a_metadata_that_could_not_be_removed_is_retried_by_the_next_run
    #[test]
    fn once_the_data_file_is_gone_the_readback_moves_to_the_metadata() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("meta_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );
        let meta = recycled_metadata_path(&trash[0])
            .expect("the captured `$R` should have a shape that may be deleted");
        assert_eq!(
            in_bin(&meta),
            Some(true),
            "premise: the paired `$I` is in the Recycle Bin"
        );

        let check = purge_recycled(&trash[0]);

        assert_eq!(
            check, meta,
            "the `$R` is gone but what is read again did not move to the `$I` (the remaining `$I` cannot be picked up)"
        );
        assert_eq!(in_bin(&trash[0]), Some(false), "the `$R` is not gone");
        assert_eq!(in_bin(&meta), Some(false), "the `$I` is not gone");
    }

    /// Even for an item **the test restored itself**, the paired `$I` is not left behind (#1964).
    ///
    /// A restore deletes only the `$R` — the same as Explorer's "Restore" — so the paired `$I`
    /// stays in the Recycle Bin (the measurement with a real `undelete` is the manually run
    /// [`the_undelete_verb_leaves_the_pair_metadata_behind`]). The earlier guard narrowed to only
    /// those where [`in_bin`] is `!= Some(false)`, so that item dropped out of the reclaiming
    /// targets entirely. **If the narrowing is put back, this test turns red.**
    ///
    /// # The restored state is built with `rename` (#2683)
    ///
    /// A real `undelete` shows a shell progress window and there is no way to suppress it (the doc
    /// of [`shell_action::items_deleted_under`]). What the guard looks at is **only the final
    /// state** "there is no `$R` and there is a `$I`", so the same state is built by
    /// `std::fs::rename`-ing the `$R` to the original path.
    ///
    /// # No other stage can measure it instead
    ///
    /// An orphaned `$I` **does not appear in the shell's enumeration** (the enumeration makes an
    /// item only when the `$I` and the `$R` are both present as a pair). So [`sweep_bin_complaint`]
    /// cannot see it, and since it is not included in the count of `SHQueryRecycleBin`, neither the
    /// automatic deletion by the capacity limit nor "Empty Recycle Bin" works on it. **Only the
    /// guard that holds the `$R` path can ask for the pair** — this is the only measuring point.
    ///
    /// # Fix the premises first
    ///
    /// Before the `drop` it asserts that "the `$R` is gone and the `$I` remains". Even if the
    /// reclaiming is stopped the premises pass, and only the last line turns red.
    #[test]
    fn the_guard_removes_the_metadata_of_an_item_the_test_restored() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("restore_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );
        let meta = recycled_metadata_path(&trash[0])
            .expect("the captured `$R` should have a shape that may be deleted");

        // Build only the final state of a restore (put the `$R` back to the original path and leave
        // the `$I` untouched).
        std::fs::rename(&trash[0], &file).expect("the `$R` can be put back to the original path");
        assert!(
            file.exists(),
            "premise: the entity is back at the original location"
        );
        assert_eq!(in_bin(&trash[0]), Some(false), "premise: the `$R` is gone");
        assert_eq!(
            in_bin(&meta),
            Some(true),
            "premise: the paired `$I` remains"
        );

        drop(guard);

        assert_eq!(
            in_bin(&meta),
            Some(false),
            "the paired `$I` of the restored item stayed in the Recycle Bin (it does not appear in the enumeration, so nobody can pick it up): {}",
            meta.display()
        );
    }

    /// **A real `undelete` deletes only the `$R` and leaves the paired `$I`** — the final state
    /// that the test above builds with `rename` is Windows' own behavior (the premise of #1964;
    /// moved to manual execution in #2683).
    ///
    /// **If that changes, what must be protected changes too** (so that it does not stay green with
    /// the premise broken). It is manually run (`#[ignore]`) because executing the verb shows a
    /// shell progress window and there is no way to suppress it (the doc of
    /// [`shell_action::items_deleted_under`]). When the way `undelete` is called changes, run it by
    /// hand:
    ///
    /// ```text
    /// cargo test --lib -- --ignored the_undelete_verb_leaves_the_pair_metadata_behind
    /// ```
    #[test]
    #[ignore = "run manually because the shell progress window (OperationStatusWindow) appears (#2683)"]
    fn the_undelete_verb_leaves_the_pair_metadata_behind() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let file = dir.path().join("undelete_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );
        let meta = recycled_metadata_path(&trash[0])
            .expect("the captured `$R` should have a shape that may be deleted");

        // Restore by passing the `$R` path to the production entrance.
        let (outcome, restored) = shell_action::restore_items(&trash[0..1], None);
        restored.expect("it can be restored");
        assert!(
            outcome.restored_any,
            "premise: it reports that it was put back"
        );
        assert!(
            file.exists(),
            "premise: the entity is back at the original location"
        );
        assert_eq!(
            in_bin(&trash[0]),
            Some(false),
            "premise: the `$R` is gone by the restore"
        );
        assert_eq!(
            in_bin(&meta),
            Some(true),
            "premise: the paired `$I` remains"
        );

        drop(guard);

        assert_eq!(
            in_bin(&meta),
            Some(false),
            "the paired `$I` of the restored item stayed in the Recycle Bin (it does not appear in the enumeration, so nobody can pick it up): {}",
            meta.display()
        );
    }

    /// **It does not touch a run that is running** — the evidence is whether the PID is alive.
    ///
    /// It shares the same Recycle Bin and the same `%TEMP%` with the `cargo test` of other
    /// sessions, so cleaning up by the mark alone without looking at liveness **would break a
    /// running test**. What guards this is [`process_exists`], so it measures with a PID that is
    /// **not our own and alive** — with our own PID, it short-circuits at the preceding `pid ==
    /// std::process::id()`, and a mutation that removes the liveness decision entirely would slip
    /// through.
    #[test]
    fn the_reaper_leaves_a_running_run_alone() {
        let _com = ComScope::new();
        drop(temp_dir());
        let _serial = reaper_lock();

        let (mut running, alive) = running_process();
        assert_ne!(
            alive,
            std::process::id(),
            "premise: a PID that is not our own"
        );
        let theirs = std::env::temp_dir().join(format!("{TEMP_DIR_PREFIX}{alive}_aliveprobe"));
        std::fs::create_dir_all(&theirs).expect("create_dir_all");
        let file = theirs.join("alive_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        reap_orphans();

        let survived = file.exists();
        let _ = running.kill();
        let _ = running.wait();
        let _ = std::fs::remove_dir_all(&theirs);
        assert!(
            survived,
            "it deleted the temporary directory of a run that is running: {}",
            file.display()
        );
    }

    /// The name of a temporary directory carries the mark and the PID (to trace the source of a run
    /// left behind by a kill).
    ///
    /// **A `ComScope` is required.** The sweep is no longer opt-in (#1929), so even this test,
    /// which looks only at the name, pulls in COM at construction.
    #[test]
    fn the_temp_dir_carries_the_marker_and_the_pid() {
        let _com = ComScope::new();
        let dir = temp_dir();
        let name = dir
            .path()
            .file_name()
            .expect("it has a name")
            .to_string_lossy()
            .to_string();
        assert!(
            name.starts_with(TEMP_DIR_PREFIX),
            "the mark is not attached: {name}"
        );
        assert!(
            name.contains(&std::process::id().to_string()),
            "the PID is not included: {name}"
        );
    }

    /// **The next run picks up again a `$I` that could not be deleted** (#1969). One test that
    /// measures end to end.
    ///
    /// # Failure can be injected only here
    ///
    /// If a `$I` is gripped without delete sharing, the shell's enumeration loses sight of the
    /// whole item — so via [`sweep_bin_complaint`] it does not reach [`purge_recycled`] (not even
    /// the `$R` is selected). **[`Recycled`] holds the `$R` path directly, so it does not go
    /// through the enumeration**, and only this route can deterministically build "the `$R` is gone
    /// but the `$I` could not be deleted". The doc of
    /// [`once_the_data_file_is_gone_the_readback_moves_to_the_metadata`] said "cannot be built"
    /// because it had counted only the enumeration route.
    ///
    /// # Three things are looked at in a row
    ///
    /// 1. **Was it noted** — if dropped, an orphaned `$I` can be picked up by no stage (the
    ///    measurement of #1964)
    /// 2. **Is the record kept while it is still gripped** — dropping it although it was not
    ///    deleted means the next run cannot pick it up (the same bet as "a run that could not fully
    ///    reclaim keeps the directory" of [`reap_one`])
    /// 3. **Once released, is everything deleted and the note destination cleaned up with it** — if
    ///    it remains, leftovers sit in `%TEMP%`
    ///
    /// With only 1, an implementation that "writes but does not delete" passes green, and with only
    /// 3, an implementation that "discards the record although it could not delete" passes.
    ///
    /// **`Drop` emitting [`FAILURE_MARKER`] is the correct behavior in this test.**
    #[test]
    fn a_metadata_that_could_not_be_removed_is_retried_by_the_next_run() {
        use std::os::windows::fs::OpenOptionsExt;

        // **[`note_lock`] comes first** (the doc there, "Take it before [`ENUM_GATE`]"). In the
        // reverse order the order is reversed against a test that "holds [`note_lock`] and then
        // waits for [`ENUM_GATE`] in a sweep", and both stop.
        let _lock = note_lock();
        // While a `$I` is gripped, even sweeps that drop concurrently uniformly leave the mark
        // ([`ENUM_GATE`]).
        let _hidden = EnumGateExclusive::acquire();
        let _com = ComScope::new();

        let dir = temp_dir();
        let file = dir.path().join("orphan_note_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );
        let meta = recycled_metadata_path(&trash[0])
            .expect("the captured `$R` should have a shape that may be deleted");
        assert_eq!(
            in_bin(&meta),
            Some(true),
            "premise: the paired `$I` is in the Recycle Bin"
        );

        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&meta)
            .expect("the `$I` can be opened without delete sharing");

        drop(guard);

        // Premise: the injection is working (the `$R` is gone and only the `$I` remains, orphaned).
        // If this breaks, this test is measuring something else.
        assert_eq!(in_bin(&trash[0]), Some(false), "premise: the `$R` is gone");
        assert_eq!(
            in_bin(&meta),
            Some(true),
            "premise: the `$I` that is gripped has not been deleted"
        );

        let notes = orphan_note_dir()
            .expect("the note destination can be created")
            .to_path_buf();
        assert!(
            noted_paths(&notes).contains(&meta),
            "the orphaned `$I` was not noted (the next run cannot name it): {}",
            meta.display()
        );

        // A run that is still gripping. **The record must not be dropped although it was not
        // deleted.**
        assert!(
            retry_noted_metadata(&notes).is_some(),
            "the retry claims success although nothing was deleted"
        );
        assert!(
            noted_paths(&notes).contains(&meta),
            "the record was dropped although the retry failed (the next run can no longer pick it up)"
        );

        drop(locked);

        // A run that was released = it corresponds to the next run. [`reap_orphans`] picks up a
        // mark of this shape and calls [`reap_one`], so it measures at the same entrance as that.
        assert_eq!(
            reap_one(&notes),
            None,
            "it could not reclaim although the lock was released: {}",
            notes.display()
        );
        assert_eq!(
            in_bin(&meta),
            Some(false),
            "the noted `$I` stays in the Recycle Bin: {}",
            meta.display()
        );
        assert!(
            !notes.exists(),
            "the note destination stays in %TEMP% although everything was reclaimed: {}",
            notes.display()
        );
    }

    /// If the shape of a note is wrong, **it is not touched** (#1969).
    ///
    /// The record was written by the previous run, but its place is just a file in `%TEMP%`. If we
    /// trusted the writer, a broken record would become the input of [`remove_entry`] as it is —
    /// the counterpart is the user's real Recycle Bin, so it lines up shapes that pretend to be a
    /// `$Recycle.Bin` (the 3 requirements listed by the safety valve of #1922) and checks that
    /// **none of them is deleted**.
    ///
    /// A record with nothing to aim at is **dropped**. Keeping it would only make the next run emit
    /// the same complaint, and the note destination would never vanish from `%TEMP%` (the doc of
    /// [`retry_noted_metadata`]). The role of informing a person is held by the one line of the
    /// complaint, so it also checks **that a complaint comes out**.
    #[test]
    fn a_noted_path_that_is_not_a_recycle_bin_metadata_is_never_removed() {
        let _lock = note_lock();

        let dir = marked_temp_dir();
        // A plain file outside the Recycle Bin.
        let outsider = dir.path().join("user_file.txt");
        // A disguise that matches only the names (`$Recycle.Bin` is not directly under the root of
        // a volume).
        let fake_bin = dir.path().join("$Recycle.Bin").join("S-1-5-21-1");
        std::fs::create_dir_all(&fake_bin).expect("create_dir_all");
        let disguised = fake_bin.join("$Iabcdef.txt");
        // The shape matches but it is not a `$I` (even if a `$R` is noted, it is not deleted).
        let data = fake_bin.join("$Rabcdef.txt");
        for path in [&outsider, &disguised, &data] {
            std::fs::write(path, b"x").expect("write");
        }
        let records: Vec<Noted> = [&outsider, &disguised, &data]
            .into_iter()
            .map(|path| Noted {
                path: path.clone(),
                created: noted_identity(path)
                    .expect("it was just created, so the creation time can be obtained"),
            })
            .collect();
        assert_eq!(
            write_notes(dir.path(), &records),
            None,
            "the notes can be placed"
        );

        let complaint = retry_noted_metadata(dir.path());

        // **Look first at the fact that nothing was deleted.** It weighs more than whether a
        // complaint came out — a mutation that lets the safety valve through fails both asserts,
        // but looking at the complaint first buries the "deleted" one behind it, and the failure
        // text stops naming the actual harm (measured).
        for path in [&outsider, &disguised, &data] {
            assert!(
                path.exists(),
                "it deleted something that is not a `$I` of the Recycle Bin: {}",
                path.display()
            );
        }
        assert!(
            complaint.is_some(),
            "a note of the wrong shape is passed through silently (the clue for a person to follow disappears)"
        );
        assert_eq!(
            noted(dir.path()),
            Vec::new(),
            "it kept a record that will never be hit again (the note destination would never vanish from %TEMP%)"
        );
    }

    /// A `$I` that has become **something other than what it was when noted** is not touched
    /// (#1969).
    ///
    /// # Why the shape alone is not enough
    ///
    /// The record remains until the next run (i.e. for any number of days). If in the meantime the
    /// orphaned `$I` disappears by another route and **a `$I` with the same spelling is recreated
    /// by the user's deletion**, a retry that looks only at the shape deletes the user's `$I` — the
    /// orphaned user's `$R` appears neither in the shell nor in `SHQueryRecycleBin`, so neither
    /// "Restore" nor "Empty Recycle Bin" works on it (the measurement of #1964). The names of
    /// `$R`/`$I` have only 6 characters + the extension, so once a name is free the spelling can be
    /// taken again.
    ///
    /// **It measures with an item of the real Recycle Bin.** It wants to see that the identity
    /// stage exists past the point where the shape check ([`metadata_is_purgeable`]) is fully
    /// passed, so a shape that pretends to be a `$Recycle.Bin` would be rejected before that. To
    /// make only the identity disagree, it notes with the creation time shifted.
    #[test]
    fn a_noted_metadata_that_is_no_longer_the_same_file_is_never_removed() {
        let _lock = note_lock();
        let _com = ComScope::new();

        let dir = temp_dir();
        let file = dir.path().join("stale_note_probe.txt");
        std::fs::write(&file, b"x").expect("write");

        let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
        result.expect("it can be sent to the Recycle Bin");
        let trash = guard.trash_paths();
        assert_eq!(
            trash.len(),
            1,
            "the path in the Recycle Bin was not captured"
        );
        let meta = recycled_metadata_path(&trash[0])
            .expect("the captured `$R` should have a shape that may be deleted");
        let created =
            noted_identity(&meta).expect("it was just sent, so the creation time can be obtained");

        // A record whose shape is genuine and only whose identity disagrees. This is the appearance
        // of **a run in which the user's deletion took the same spelling**.
        let sink = marked_temp_dir();
        let stale = Noted {
            path: meta.clone(),
            created: created + 1,
        };
        assert_eq!(
            write_notes(sink.path(), std::slice::from_ref(&stale)),
            None,
            "the notes can be placed"
        );
        assert!(
            metadata_is_purgeable(&meta),
            "premise: the shape check passes (it reaches the identity stage)"
        );

        let complaint = retry_noted_metadata(sink.path());

        assert_eq!(
            in_bin(&meta),
            Some(true),
            "it deleted a `$I` that differs from when it was noted (it could delete a user's item): {}",
            meta.display()
        );
        assert!(
            complaint.is_some(),
            "a different thing is passed through silently"
        );
        assert_eq!(
            noted(sink.path()),
            Vec::new(),
            "it kept a record that will never be hit again"
        );
    }

    /// A second note does not clobber the first (#1969).
    ///
    /// The appending side **does not read and write back** (the doc of [`note_orphan_metadata`]).
    /// With the form that reads, adds and writes back, in a run that went through "empty if
    /// unreadable" even once, **all the records made so far vanish** — the counterpart is a `$I`
    /// that appears in no enumeration, so a vanished record can never be picked up again. This pins
    /// the very fact that it fell to appending (a mutation that goes back to `truncate` fails
    /// here).
    ///
    /// When the same path is noted twice, **the one written first is the right one**
    /// ([`dedup_notes`]). If the latter won, the identity at the time of noting would be
    /// overwritten and the second stage of [`retry_noted_metadata`] would always fall to `stale`.
    #[test]
    fn a_second_note_does_not_clobber_the_first() {
        let _lock = note_lock();

        let dir = marked_temp_dir();
        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");
        let first = Noted {
            path: bin.join("$IFIRST0.txt"),
            created: 11,
        };
        let second = Noted {
            path: bin.join("$ISECOND.txt"),
            created: 22,
        };

        assert_eq!(
            append_note(dir.path(), &first),
            None,
            "the first can be written"
        );
        assert_eq!(
            append_note(dir.path(), &second),
            None,
            "the second can be written"
        );

        assert_eq!(
            noted(dir.path()),
            vec![first.clone(), second.clone()],
            "the second clobbered the first (it is back to the read-and-write-back form)"
        );

        // The second time for the same path. **What is kept is the one written first** (the
        // identity at the time of noting).
        let again = Noted {
            path: first.path.clone(),
            created: 99,
        };
        assert_eq!(
            append_note(dir.path(), &again),
            None,
            "the duplicate can be written"
        );
        assert_eq!(
            dedup_notes(noted(dir.path())),
            vec![first, second],
            "the duplicate was not folded (if the latter won, the identity would be overwritten and it would always be judged a different thing)"
        );
    }

    /// In a run where the replacement failed, **the old record remains as it was** (the review
    /// finding of PR#1979).
    ///
    /// With the form that applies [`std::fs::write`] directly to the destination, the truncate runs
    /// first, so at the moment the write fails the "`$I` files that are not yet deleted" are lost —
    /// their counterparts appear in no enumeration, so they **can never be picked up again**. The
    /// window in which they are lost is really hit (the reclaiming also targets killed runs).
    ///
    /// # Injecting the failure
    ///
    /// It is not possible to kill the process in the middle, but it is possible to **fail only the
    /// writing of the draft** — if a directory is created with the name of [`ORPHAN_NOTE_STAGE`],
    /// [`std::fs::write`] always fails. An implementation that writes directly to the destination
    /// would have lost the old record by this point.
    #[test]
    fn a_replacement_that_fails_leaves_the_previous_notes_intact() {
        let _lock = note_lock();

        let dir = marked_temp_dir();
        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");
        let old = Noted {
            path: bin.join("$IOLD000.txt"),
            created: 7,
        };
        assert_eq!(
            write_notes(dir.path(), std::slice::from_ref(&old)),
            None,
            "the old record can be placed"
        );

        // Block the place of the draft with a directory. From now on `write_notes` always fails.
        std::fs::create_dir(dir.path().join(ORPHAN_NOTE_STAGE)).expect("create_dir");
        let new = Noted {
            path: bin.join("$INEW000.txt"),
            created: 8,
        };

        let complaint = write_notes(dir.path(), std::slice::from_ref(&new));

        assert!(
            complaint.is_some(),
            "it claims success although it could not write"
        );
        assert_eq!(
            noted(dir.path()),
            vec![old],
            "the old record was lost in a run where the replacement failed (a `$I` not yet deleted can never be picked up again)"
        );
    }

    /// The notes round-trip **the spelling as it is** (#1969 / #1563 / #1785).
    ///
    /// The `$I` name inherits only the extension from the original name, so a lone surrogate gets
    /// in here. An implementation that writes it as text collapses to `U+FFFD`, and what is read
    /// back points at a **different file** — this is a route that becomes the input of
    /// [`remove_entry`] as it is, so the spelling must not change.
    ///
    /// It also checks that a tail that was not fully written (the last NUL is missing) is
    /// discarded. If it were not discarded, the record of a run that went down in the middle would
    /// become an entry pointing at **the first half of the original path**.
    #[test]
    fn a_lone_surrogate_extension_survives_the_note_file() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};

        let bin = Path::new(r"C:\$Recycle.Bin\S-1-5-21-1");
        let mut wide: Vec<u16> = "$IABCDEF.".encode_utf16().collect();
        wide.push(0xD83D);
        wide.extend("txt".encode_utf16());
        let surrogate = Noted {
            path: bin.join(std::ffi::OsString::from_wide(&wide)),
            created: 1_700_000_000_123_456_789,
        };
        let plain = Noted {
            path: bin.join("$IZZZZZZ.txt"),
            created: 42,
        };

        let bytes = encode_notes(std::slice::from_ref(&surrogate));
        let both = encode_notes(&[surrogate.clone(), plain.clone()]);
        assert_eq!(
            decode_notes(&both),
            vec![surrogate.clone(), plain],
            "the spelling or the identity changed in the round trip (an implementation that folded into `String`)"
        );
        let got: Vec<u16> = decode_notes(&both)[0]
            .path
            .file_name()
            .expect("file_name")
            .encode_wide()
            .collect();
        assert!(
            got.contains(&0xD83D),
            "the lone surrogate was dropped: {got:04X?}"
        );

        // A record lacking the last NUL (2 bytes) = a run that was not fully written.
        assert_eq!(
            decode_notes(&both[..both.len() - 2]),
            vec![surrogate],
            "it made an entry out of an unterminated fragment (it points at the first half of the original path)"
        );
        // A run that did not reach the identity field. **Do not make a record of only the path**
        // (the second stage would lose its meaning).
        assert_eq!(
            decode_notes(&bytes[..bytes.len() - 2]),
            Vec::new(),
            "it made an entry out of a record that lacks the identity"
        );
    }
}
