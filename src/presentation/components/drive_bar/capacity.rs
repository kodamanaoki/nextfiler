//! The free-space display of the DriveBar (#881).
//!
//! It is shown in two places:
//!
//! - **Dropdown items**: each drive gets "free / total" alongside, so that capacities can be
//!   compared without switching drives (the status bar, #680, can only show the current
//!   drive). A popup menu cannot have a tooltip per item, so it is expressed as a right-aligned
//!   column separated by `\t`.
//! - **The tooltip of the island (field)**: the capacity of the selected drive. It can be read
//!   on hover while the dropdown is collapsed. For a local drive it also names the file system
//!   (#3378), which explains why links, streams, permissions or large files do not work there.
//!
//! The query (`GetDiskFreeSpaceExW`, then `GetVolumeInformationW` for a local drive) is not
//! polled continuously; it runs only when the dropdown is opened and when a hover starts (the
//! user-operation milestones that correspond to Issue #881's "update on navigation and on job
//! completion"). A drive whose capacity cannot be obtained (no media, a disconnected network
//! drive, etc.) falls back to showing only the drive name without the capacity. **When a drive
//! that was once obtained can no longer be obtained, it is removed from the cache**
//! ([`finish_probe`]). Leaving it would keep showing the old numbers of a drive that is gone.
//!
//! Queries to the same drive are limited to **one at a time** ([`begin_probe`]). A hover runs
//! on every leave and re-entry of the island, so without the limit, merely moving the mouse back
//! and forth over a slow drive would pile up threads without bound. In addition, the drive
//! configuration carries a **generation** (advanced by [`clear_cache`]), and if a hot-plug
//! rebuild happens during a query, the result of the old worker is discarded. Without that, when
//! a drive letter is reassigned to a different device, the capacity of the old device would come
//! back.
//!
//! # Not blocking the UI thread (measured)
//!
//! **`GetDiskFreeSpaceExW` is not necessarily fast.** On a real machine, a network drive
//! (`\\NAS\Share`) took **5,841ms when connected and cold** (1ms when warm) (a local fixed disk
//! and an optical drive without media were both 0ms).
//! What `with_fail_critical_errors` suppresses is only the "Please insert a disk" dialog and the
//! wait on **disconnected** drives (the same NAS while disconnected returns `ERROR_NOT_READY` in
//! 390µs; without the wrapper it does not return for tens of seconds), and it **cannot suppress
//! the slowness of a connected drive**. If all drives were queried synchronously on the UI
//! thread, the app would freeze for several seconds the moment the dropdown is opened.
//!
//! So the queries are issued to a background thread. **Only the dropdown waits** ([`PROBE_BUDGET`]
//! is the limit; the menu strings must be fixed on the spot), while hover and selection changes
//! use [`Duration::ZERO`], i.e. fire and forget. A drive that did not make it shows no capacity,
//! and a value that returns late lands in the cache and appears from the next time on (the
//! capacity does not change on a scale of seconds, so showing it one time late is no problem).

use super::state::DriveBarState;
use crate::infrastructure::volume_labels::local_file_system_name;
use crate::presentation::components::tooltip::Tooltip;
use crate::presentation::utils::{disk_free_total, format_disk_free_total, spawn_disk_probe};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// The upper limit for waiting on the results of the background threads when the dropdown is
/// opened. The menu strings must be fixed on the spot, so only here do we wait a little. A
/// local fixed disk was measured at 0ms, so with a normal drive configuration there is never any
/// waiting. Only a slow remote drive is cut off at this limit and is deferred to the next
/// display.
pub(crate) const PROBE_BUDGET: Duration = Duration::from_millis(400);

/// What one query learned about a drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DriveInfo {
    /// The free bytes.
    free: u64,
    /// The total capacity in bytes.
    total: u64,
    /// The file system name (`NTFS`, `exFAT`, ...). `None` for a network drive and when the name
    /// could not be obtained (#3378). It is kept together with the capacity, so it is removed
    /// and discarded with it when a drive is gone or its letter is reassigned.
    file_system: Option<String>,
}

/// Queries `drive` and reflects the results in the cache (synchronous; runs on the worker of
/// [`probe`]). See [`query_drive_with`] for `on_capacity`.
fn query_drive(cache: &CapacityCache, drive: &str, generation: u64, on_capacity: impl FnOnce()) {
    query_drive_with(
        cache,
        drive,
        generation,
        || disk_free_total(Path::new(drive)),
        || local_file_system_name(drive),
        on_capacity,
    );
}

/// The order of [`query_drive`], with the queries to the OS received as arguments.
///
/// **The capacity is reflected, and `on_capacity` is called, before the name is asked for.** The
/// dropdown waits for the capacity only, so a slow name query must not use up its budget and
/// leave the row without a capacity that has already been obtained (#3378).
///
/// When the capacity cannot be obtained, the name is not asked for: nothing is shown for that
/// drive. `on_capacity` is called in that case too, after the old value has been removed.
fn query_drive_with(
    cache: &CapacityCache,
    drive: &str,
    generation: u64,
    capacity: impl FnOnce() -> Option<(u64, u64)>,
    file_system: impl FnOnce() -> Option<String>,
    on_capacity: impl FnOnce(),
) {
    let Some((free, total)) = capacity() else {
        finish_probe(cache, drive, None, generation);
        on_capacity();
        return;
    };
    store_capacity(cache, drive, (free, total), generation);
    on_capacity();
    let info = DriveInfo {
        free,
        total,
        file_system: file_system(),
    };
    finish_probe(cache, drive, Some(info), generation);
}

/// The shared state that the background threads write and the UI thread reads.
#[derive(Default)]
pub(crate) struct CapacityState {
    /// Drive string → [`DriveInfo`]. **A drive whose query failed is not put in**
    /// ([`finish_probe`] below removes it).
    values: HashMap<String, DriveInfo>,
    /// The drives being queried. A mark so that duplicate workers are not started for the same
    /// drive.
    in_flight: HashSet<String>,
    /// The generation of the drive configuration. Advanced by [`clear_cache`]. A worker carries
    /// the generation from its start, and on completion reflects the result **only if it
    /// matches**.
    ///
    /// Without it, if a drive letter is reassigned to a different device by hot plug (#661)
    /// while a slow drive is being queried, **the capacity of the old device comes back after
    /// the clear**.
    generation: u64,
}

pub(crate) type CapacityCache = Arc<Mutex<CapacityState>>;

pub(crate) fn new_cache() -> CapacityCache {
    CapacityCache::default()
}

/// Whether a query for `drive` may be started. If it can be started, the mark is set and **the
/// generation at that time** is returned.
///
/// **`None` if a query is already in progress** (no duplicate start). A hover happens on every
/// leave and re-entry of the island, so without setting the mark, merely moving the mouse back
/// and forth over a remote drive of the 5.8-second class would pile up threads waiting on the
/// same `GetDiskFreeSpaceExW` without bound.
///
/// Pass the returned generation as is to [`finish_probe`].
fn begin_probe(cache: &CapacityCache, drive: &str) -> Option<u64> {
    let mut state = cache.lock().ok()?;
    if !state.in_flight.insert(drive.to_string()) {
        return None;
    }
    Some(state.generation)
}

/// Reflects the capacity while the file system name is still being queried. The mark of
/// [`begin_probe`] stays until [`finish_probe`], and a stale generation is ignored as it is there.
///
/// The name of the previous query is kept until then. If it were cleared, a hover that reads the
/// cache at this moment would show a tooltip without the name although it is known.
fn store_capacity(cache: &CapacityCache, drive: &str, (free, total): (u64, u64), generation: u64) {
    let Ok(mut state) = cache.lock() else {
        return;
    };
    if state.generation != generation {
        return;
    }
    let file_system = state
        .values
        .get(drive)
        .and_then(|info| info.file_system.clone());
    state.values.insert(
        drive.to_string(),
        DriveInfo {
            free,
            total,
            file_system,
        },
    );
}

/// Reflects the query result and clears the mark of [`begin_probe`].
///
/// **A drive that could not be obtained is removed from the cache.** If it were merely not
/// updated, a drive that once succeeded would keep showing its old capacity even after it was
/// disconnected, its media was ejected or a transient error occurred, which breaks the contract
/// "a drive that cannot be obtained gets the name only / no tooltip".
///
/// **If the generation has advanced, it does nothing.** What that worker saw was a different
/// drive configuration from the current one, so writing the value would bring back the capacity
/// of an old device that was supposed to be removed. It does not touch the mark either —
/// [`clear_cache`] flushed the marks along with it, and the mark that exists now belongs to a
/// **new** query (clearing it would break the invariant of one at a time).
fn finish_probe(cache: &CapacityCache, drive: &str, probed: Option<DriveInfo>, generation: u64) {
    let Ok(mut state) = cache.lock() else {
        return;
    };
    if state.generation != generation {
        return;
    }
    match probed {
        Some(value) => {
            state.values.insert(drive.to_string(), value);
        }
        None => {
            state.values.remove(drive);
        }
    }
    state.in_flight.remove(drive);
}

/// Clears the mark of a query whose thread could not be started. **It does not touch the
/// value** — the query did not fail, so there is no reason to remove a known capacity.
fn cancel_probe(cache: &CapacityCache, drive: &str, generation: u64) {
    if let Ok(mut state) = cache.lock()
        && state.generation == generation
    {
        state.in_flight.remove(drive);
    }
}

/// Empties the cache and advances the generation. Called when the drive configuration is rebuilt
/// (`clear_drives` for hot plug, #661).
///
/// The same drive letter can be reassigned to a different device, so carrying the values over
/// would show **the capacity of a different device**. The in-progress marks are flushed too. If
/// they were left, a new query could not be started until the worker for the old device
/// finished. By advancing the generation, that old worker also becomes unable to write its
/// result back later.
pub(crate) fn clear_cache(cache: &CapacityCache) {
    if let Ok(mut state) = cache.lock() {
        state.values.clear();
        state.in_flight.clear();
        state.generation = state.generation.wrapping_add(1);
    }
}

/// A snapshot of the current values of the cache.
fn snapshot(cache: &CapacityCache) -> HashMap<String, DriveInfo> {
    cache
        .lock()
        .map(|state| state.values.clone())
        .unwrap_or_default()
}

/// Queries the capacities of `drives` on background threads, reflects those that returned within
/// `budget` into the cache, and then returns a snapshot of the whole cache. **The UI thread
/// waits only for this limit.**
///
/// If `budget` is [`Duration::ZERO`], it does not wait at all; it fires off the threads and
/// returns the cache as it is at that moment. **Passive triggers** such as hover and selection
/// synchronization use this (the UI must not freeze for hundreds of ms just because the mouse
/// passes by). The values lag by one beat, but the capacity does not change on a scale of
/// seconds.
///
/// A thread that was cut off may be left alone. The result is read only through the cache, so
/// even if it completes late, it merely lands in the next display and does no harm. Moving to a
/// background thread and applying `with_fail_critical_errors` are delegated to
/// [`spawn_disk_probe`].
pub(crate) fn probe(
    drives: &[String],
    cache: &CapacityCache,
    budget: Duration,
) -> HashMap<String, DriveInfo> {
    let (tx, rx) = mpsc::channel();
    let mut spawned = 0usize;
    for drive in drives {
        // Skip a drive that is already being queried. The in-progress worker puts the value in the
        // cache.
        let Some(generation) = begin_probe(cache, drive) else {
            continue;
        };
        let key = drive.clone();
        let worker_drive = drive.clone();
        let worker_cache = Arc::clone(cache);
        let worker_tx = tx.clone();
        // Moving to a background thread and applying `with_fail_critical_errors` are handled by
        // `spawn_disk_probe` (the single source shared with the status bar, #1192).
        let spawned_ok = spawn_disk_probe(
            move || {
                query_drive(&worker_cache, &worker_drive, generation, || {
                    let _ = worker_tx.send(());
                });
            },
            |()| {},
        );
        if spawned_ok {
            spawned += 1;
        } else {
            // If it could not be started, clear the mark. Left in place, that drive would never
            // be queried again.
            cancel_probe(cache, &key, generation);
        }
    }
    drop(tx); // Release our sending end so that recv returns right away once all workers are gone.

    let deadline = Instant::now() + budget;
    for _ in 0..spawned {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if rx.recv_timeout(remaining).is_err() {
            break;
        }
    }

    snapshot(cache)
}

/// Converts the cached free space and total capacity into text ("Free 120.5 GB / 465.8 GB").
/// A drive that has not been obtained gives `None` (= no capacity is shown).
pub(crate) fn capacity_text(cache: &HashMap<String, DriveInfo>, drive: &str) -> Option<String> {
    let info = cache.get(drive)?;
    Some(format_disk_free_total(info.free, info.total))
}

/// The display string of a dropdown item (pure).
///
/// `MF_STRING` of `AppendMenuW` **right-aligns** everything after `\t` as the accelerator
/// column, so the drive names and the capacities line up vertically. A drive whose capacity
/// cannot be obtained gets the drive name only (adding `\t` would merely leave a gap for the
/// empty right column).
pub(crate) fn menu_item_text(drive: &str, capacity: Option<&str>) -> String {
    match capacity {
        Some(cap) => format!("{drive}\t{cap}"),
        None => drive.to_string(),
    }
}

/// The tooltip string of the island (pure). An **empty string** when the capacity cannot be
/// obtained.
///
/// Making it empty means the tooltip itself is not shown. Without a capacity, only the same
/// content as the island's label (the drive name) would remain, and it would be mere noise that
/// shows the same string on every hover.
///
/// Without a file system name (a network drive, or a failed query), the text is the drive name
/// and the capacity only (#3378).
pub(crate) fn tooltip_text(
    drive: &str,
    file_system: Option<&str>,
    capacity: Option<&str>,
) -> String {
    match (capacity, file_system) {
        (Some(cap), Some(fs)) => crate::fl!(
            "drive-bar-tooltip-fs",
            drive = drive,
            fs = fs,
            capacity = cap
        ),
        (Some(cap), None) => crate::fl!("drive-bar-tooltip", drive = drive, capacity = cap),
        (None, _) => String::new(),
    }
}

/// Re-sets the tooltip with the capacity of the selected drive (the rectangle is the whole
/// client area of the island). Does nothing when nothing is selected or tooltip creation
/// failed.
///
/// **This route never makes the UI thread wait even 1ms.** When `restart_probe` is `true`
/// (hover start / selection change), it only fires off a background query in preparation for
/// the next time, and the display uses the cache as it is at that moment. A hover happens even
/// when the mouse merely passes by, so waiting here would stutter on every pass-through. With
/// `false` (resize) it does not even start a thread — because resizes arrive continuously
/// during a drag.
///
/// The value appears even on the first hover because the selection commit at startup
/// (`select_drive_from_path`) has already fired the same query. A local fixed disk was measured
/// at 0ms, so by the time the user hovers it is already in the cache.
pub(crate) fn refresh_tooltip(state: &DriveBarState, window: HWND, restart_probe: bool) {
    let Ok(mut slot) = state.tooltip.try_borrow_mut() else {
        return;
    };
    let Some(tooltip) = slot.as_mut() else {
        return;
    };
    let Some(drive) = state.selected_drive() else {
        return;
    };

    let cache = if restart_probe {
        probe(
            std::slice::from_ref(&drive),
            &state.capacities,
            Duration::ZERO,
        )
    } else {
        snapshot(&state.capacities)
    };

    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(window, &mut rect);
    }
    let file_system = cache
        .get(&drive)
        .and_then(|info| info.file_system.as_deref());
    let text = tooltip_text(
        &drive,
        file_system,
        capacity_text(&cache, &drive).as_deref(),
    );
    tooltip.set_tool(0, rect, &text);
}

/// Creates the tooltip tied to the island (one tool). `None` on failure (only the capacity
/// display is lost).
pub(crate) fn create_tooltip(parent: HWND, target: HWND) -> Option<Tooltip> {
    Tooltip::new(parent, target, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(free: u64, total: u64, file_system: Option<&str>) -> DriveInfo {
        DriveInfo {
            free,
            total,
            file_system: file_system.map(str::to_string),
        }
    }

    #[test]
    fn menu_item_puts_capacity_in_the_right_aligned_column() {
        // Everything after `\t` is the right-aligned column. Do not insert a separator of our own
        // between the drive name and the capacity.
        assert_eq!(
            menu_item_text("C:\\", Some("空き 120.5 GB / 全体 465.8 GB")),
            "C:\\\t空き 120.5 GB / 全体 465.8 GB"
        );
    }

    #[test]
    fn menu_item_without_capacity_is_the_bare_drive() {
        // An optical drive without media, a disconnected network drive. Adding `\t` would merely
        // leave a gap for the empty right column, so it is not added.
        assert_eq!(menu_item_text("E:\\", None), "E:\\");
    }

    #[test]
    fn tooltip_is_empty_without_capacity() {
        // An empty string means no tooltip is shown (avoids duplicating the same content as the
        // island's label).
        assert!(tooltip_text("E:\\", None, None).is_empty());
        assert!(tooltip_text("E:\\", Some("NTFS"), None).is_empty());
    }

    #[test]
    fn capacity_text_is_none_for_a_drive_that_never_answered() {
        // A drive that did not return within the budget / failed to be obtained does not land in
        // the cache. The display side takes "no value" at face value and falls back to the drive
        // name only.
        let cache = HashMap::from([("C:\\".to_string(), info(1, 2, None))]);
        assert!(capacity_text(&cache, "L:\\").is_none());
        assert!(capacity_text(&cache, "C:\\").is_some());
    }

    #[test]
    fn probe_returns_within_the_budget_even_when_a_drive_hangs() {
        // The real property is that even with a slow drive, the UI thread waits only for
        // PROBE_BUDGET. On a real machine a network drive takes 5.8 seconds when cold, and
        // running it synchronously would freeze the app for that time. Mix in many nonexistent
        // drive letters and check that it cuts off within the budget even if the returns are
        // slow.
        let drives: Vec<String> = ('A'..='Z').map(|c| format!("{c}:\\")).collect();
        let cache = new_cache();
        let started = Instant::now();
        let _ = probe(&drives, &cache, PROBE_BUDGET);
        let elapsed = started.elapsed();
        assert!(
            elapsed < PROBE_BUDGET * 3,
            "waited far beyond the budget: {elapsed:?}"
        );
    }

    #[test]
    fn probe_with_zero_budget_does_not_wait() {
        // Hover and selection synchronization go through this route. It returns immediately after
        // firing off the workers and does not make the UI thread wait (the UI must not freeze for
        // hundreds of ms every time the mouse passes over the island).
        let drives: Vec<String> = ('A'..='Z').map(|c| format!("{c}:\\")).collect();
        let cache = new_cache();
        let started = Instant::now();
        let _ = probe(&drives, &cache, Duration::ZERO);
        let elapsed = started.elapsed();
        assert!(
            elapsed < PROBE_BUDGET,
            "waited despite a zero budget: {elapsed:?}"
        );
    }

    #[test]
    fn failed_probe_drops_the_previous_value() {
        // When a drive that once succeeded gets disconnected, has its media ejected or hits a
        // transient error, the old capacity must not be kept. If it were merely not updated, the
        // contract "a drive that cannot be obtained gets the name only" would break, and the old
        // numbers of a drive that is gone would keep being shown.
        let cache = new_cache();
        let generation = begin_probe(&cache, "L:\\").expect("the first one can start");
        finish_probe(&cache, "L:\\", Some(info(10, 20, None)), generation);
        assert_eq!(snapshot(&cache).get("L:\\"), Some(&info(10, 20, None)));

        let generation = begin_probe(&cache, "L:\\").expect("can start again after completion");
        finish_probe(&cache, "L:\\", None, generation);
        assert!(
            !snapshot(&cache).contains_key("L:\\"),
            "the old capacity remains after the failed query"
        );
    }

    #[test]
    fn a_probe_without_a_file_system_name_drops_the_previous_name() {
        // Other media in the same drive (no hot-plug rebuild of the list) whose name cannot be
        // obtained must not keep the name of the old media (#3378).
        let cache = new_cache();
        let generation = begin_probe(&cache, "E:\\").expect("can start");
        finish_probe(&cache, "E:\\", Some(info(1, 2, Some("exFAT"))), generation);
        let generation = begin_probe(&cache, "E:\\").expect("can start again");
        finish_probe(&cache, "E:\\", Some(info(3, 4, None)), generation);
        assert_eq!(snapshot(&cache).get("E:\\"), Some(&info(3, 4, None)));
    }

    #[test]
    fn query_names_the_file_system_of_the_system_drive() {
        // The worker really asks for the name together with the capacity (#3378).
        let cache = new_cache();
        let generation = begin_probe(&cache, "C:\\").expect("can start");
        query_drive(&cache, "C:\\", generation, || {});
        let values = snapshot(&cache);
        let info = values.get("C:\\").expect("C: always has a capacity");
        assert!(info.file_system.is_some(), "{info:?}");
    }

    #[test]
    fn the_capacity_is_reflected_before_the_name_is_asked_for() {
        // A slow name query must not use up the budget of the dropdown: at the time the name is
        // asked for, the capacity is in the cache and the waiting side has been told.
        let cache = new_cache();
        let generation = begin_probe(&cache, "E:\\").expect("can start");
        finish_probe(&cache, "E:\\", Some(info(1, 2, Some("exFAT"))), generation);

        let generation = begin_probe(&cache, "E:\\").expect("can start again");
        let told = std::cell::Cell::new(false);
        query_drive_with(
            &cache,
            "E:\\",
            generation,
            || Some((3, 4)),
            || {
                assert!(told.get(), "the dropdown still waits for the name");
                // The known name stays until the new answer comes.
                assert_eq!(
                    snapshot(&cache).get("E:\\"),
                    Some(&info(3, 4, Some("exFAT")))
                );
                assert!(
                    begin_probe(&cache, "E:\\").is_none(),
                    "a second query started while the name is being queried"
                );
                Some("FAT32".to_string())
            },
            || told.set(true),
        );
        assert_eq!(
            snapshot(&cache).get("E:\\"),
            Some(&info(3, 4, Some("FAT32")))
        );
        assert!(begin_probe(&cache, "E:\\").is_some(), "the mark was left");
    }

    #[test]
    fn a_failed_capacity_removes_the_value_before_the_waiting_side_is_told() {
        let cache = new_cache();
        let generation = begin_probe(&cache, "E:\\").expect("can start");
        finish_probe(&cache, "E:\\", Some(info(1, 2, Some("exFAT"))), generation);
        let generation = begin_probe(&cache, "E:\\").expect("can start again");
        let told = std::cell::Cell::new(false);
        query_drive_with(
            &cache,
            "E:\\",
            generation,
            || None,
            || panic!("the name of a drive without a capacity was asked for"),
            || {
                assert!(!snapshot(&cache).contains_key("E:\\"));
                told.set(true);
            },
        );
        assert!(told.get());
    }

    #[test]
    fn a_stale_worker_cannot_store_its_capacity_early() {
        // The early reflection of the capacity checks the generation like the final one.
        let cache = new_cache();
        let stale = begin_probe(&cache, "E:\\").expect("can start");
        clear_cache(&cache);
        query_drive_with(
            &cache,
            "E:\\",
            stale,
            || Some((1, 2)),
            || {
                assert!(!snapshot(&cache).contains_key("E:\\"));
                None
            },
            || {},
        );
        assert!(!snapshot(&cache).contains_key("E:\\"));
    }

    #[test]
    fn begin_probe_rejects_a_drive_already_in_flight() {
        // A hover comes on every leave and re-entry of the island. Without the mark, merely moving
        // the mouse back and forth over a remote drive of the 5.8-second class would pile up
        // threads for the same query without bound.
        let cache = new_cache();
        let generation = begin_probe(&cache, "L:\\").expect("the first one can start");
        assert!(
            begin_probe(&cache, "L:\\").is_none(),
            "no duplicate start while in progress"
        );
        assert!(
            begin_probe(&cache, "C:\\").is_some(),
            "a different drive can start independently"
        );

        finish_probe(&cache, "L:\\", None, generation);
        assert!(
            begin_probe(&cache, "L:\\").is_some(),
            "can start again after completion"
        );
    }

    #[test]
    fn stale_worker_cannot_resurrect_a_value_after_a_rebuild() {
        // A scene where, during the query of a slow E:, the list is rebuilt by WM_DEVICECHANGE and
        // E: is assigned to a different device again. If the old worker later writes its success
        // back, **the capacity of the different device** that was supposed to be removed comes
        // back. It must not be able to write back once the generation has advanced.
        let cache = new_cache();
        let stale = begin_probe(&cache, "E:\\").expect("can start");
        clear_cache(&cache);
        finish_probe(&cache, "E:\\", Some(info(1, 2, Some("NTFS"))), stale);
        assert!(
            !snapshot(&cache).contains_key("E:\\"),
            "a worker of the old generation resurrected the value"
        );
    }

    #[test]
    fn rebuild_lets_a_new_probe_start_without_waiting_for_the_stale_one() {
        // If `clear_cache` left the marks, a new query could not be started until the slow worker
        // for the old device finished. The marks must be flushed along with it.
        let cache = new_cache();
        let stale = begin_probe(&cache, "E:\\").expect("can start");
        clear_cache(&cache);
        let fresh = begin_probe(&cache, "E:\\").expect("can start right away after the rebuild");
        assert_ne!(stale, fresh, "the generation has not advanced");

        // The completion of the old worker must not clear the mark of the **new** query
        // (clearing it would run a second query on the same drive and break the invariant of
        // one at a time).
        finish_probe(&cache, "E:\\", Some(info(1, 2, Some("NTFS"))), stale);
        assert!(
            begin_probe(&cache, "E:\\").is_none(),
            "the completion of the old generation cleared the mark of the new query"
        );
    }

    #[test]
    fn clear_cache_drops_values_for_reassigned_drive_letters() {
        // On a hot-plug rebuild (`clear_drives`), the same drive letter can be assigned to a
        // different device again. Carrying the value over would show the capacity of the
        // different device.
        let cache = new_cache();
        let generation = begin_probe(&cache, "E:\\").expect("can start");
        finish_probe(&cache, "E:\\", Some(info(1, 2, Some("NTFS"))), generation);
        clear_cache(&cache);
        assert!(!snapshot(&cache).contains_key("E:\\"));
    }

    #[test]
    fn probe_keeps_earlier_cache_entries() {
        // The foundation for a value that returned late, missing the budget, to appear "the next
        // time it is opened". An entry that is already in the cache is always included in the
        // snapshot returned by a follower probe. To avoid depending on how long the workers take
        // to finish (so that load does not make it flaky), the target drive list is verified
        // empty.
        let cache = new_cache();
        let generation = begin_probe(&cache, "Z:\\").expect("can start");
        finish_probe(&cache, "Z:\\", Some(info(10, 20, None)), generation);
        let carried = probe(&[], &cache, Duration::ZERO);
        assert_eq!(
            carried.get("Z:\\"),
            Some(&info(10, 20, None)),
            "an existing cache entry disappeared"
        );
    }

    #[test]
    fn tooltip_interpolates_both_drive_and_capacity() {
        // We are checking interpolation, so actually load the i18n (if uninitialized, the
        // message-id is returned as is, and a dropped argument would go unnoticed).
        crate::tests::i18n::init_i18n();

        // The word order and separators change with the language of the environment (en/ja), so
        // check not the wording but that **both arguments appear**. The capacity is passed as an
        // already-formatted opaque string, so a sentinel is enough.
        let text = tooltip_text("C:\\", None, Some("<capacity>"));
        assert!(text.contains("C:\\"), "the drive name is missing: {text}");
        assert!(
            text.contains("<capacity>"),
            "the capacity is missing: {text}"
        );
    }

    #[test]
    fn tooltip_puts_the_file_system_between_the_drive_and_the_capacity() {
        crate::tests::i18n::init_i18n();

        let text = tooltip_text("C:\\", Some("<fs>"), Some("<capacity>"));
        let position = |part: &str| {
            text.find(part)
                .unwrap_or_else(|| panic!("{part} is missing: {text}"))
        };
        assert!(
            position("C:\\") < position("<fs>") && position("<fs>") < position("<capacity>"),
            "{text}"
        );

        // Without a name, the text is the one before #3378: no empty column is left.
        let without = tooltip_text("C:\\", None, Some("<capacity>"));
        assert_eq!(text.replacen("<fs>  —  ", "", 1), without);
    }
}
