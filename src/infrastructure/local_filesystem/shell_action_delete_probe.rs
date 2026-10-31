//! A live check that measures the Recycle Bin `delete` verb by **actually running it** (#1765,
//! `#[ignore]`, not run in CI).
//!
//! The results judgment of `delete_recycle_bin_items` rests on the premise that "by the time
//! `InvokeCommand` returns, the body of the removed item (`$R…`) is already gone". That premise is
//! unguaranteed runtime behavior, so this file lets us confirm directly that it has not changed.
//!
//! `live_shell_tests` (in the same directory) does **not run** `delete` because this verb's
//! confirmation dialog cannot be suppressed even by `CMIC_MASK_FLAG_NO_UI`, so an automatic run
//! stops there. Here we get past it by finding the dialog from another thread and pressing a
//! button. **Before pressing, we check that the text contains the probe's own file name, and if it
//! does not we always stop with "No"** — a gatekeeper so that the contents of the user's Recycle
//! Bin are never touched, which cannot be dropped as long as `delete` is run automatically.
//!
//! To run:
//!
//! ```text
//! cargo test --lib delete_probe -- --ignored --nocapture --test-threads=1
//! ```

use super::shell_action;
use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::LocalFileSystem;
use crate::tests::recycle_bin::{self, Recycled};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowTextW, GetWindowThreadProcessId, PostMessageW, WM_COMMAND,
};
use windows::core::PCWSTR;

/// Standard control ids of "Yes" / "No".
const IDYES: usize = 6;
const IDNO: usize = 7;

fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: `buf` is a fixed-length buffer handed over only for the duration of the call.
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

/// Collects the child windows of `parent` (to read the dialog's Static / Button controls).
fn children(parent: HWND) -> Vec<HWND> {
    let mut out = Vec::new();
    let mut prev: Option<HWND> = None;
    while out.len() <= 64 {
        // SAFETY: `parent` is valid. `prev` is the child obtained just before.
        match unsafe { FindWindowExW(Some(parent), prev, PCWSTR::null(), PCWSTR::null()) } {
            Ok(h) if !h.is_invalid() => {
                out.push(h);
                prev = Some(h);
            }
            _ => break,
        }
    }
    out
}

/// Finds the first `#32770` (dialog) owned by the given thread.
///
/// **Narrowing by thread** is the point. Searching by class alone could grab the dialog of some
/// other app that happens to be open. `InvokeCommand` runs a modal loop on the calling thread, so
/// the target is always there.
fn find_dialog_on_thread(thread_id: u32) -> Option<HWND> {
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let mut prev: Option<HWND> = None;
    loop {
        // SAFETY: The class name is null-terminated UTF-16. Parent None = scan the top level.
        match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
            Ok(h) if !h.is_invalid() => {
                // SAFETY: `h` is a valid window.
                if unsafe { GetWindowThreadProcessId(h, None) } == thread_id {
                    return Some(h);
                }
                prev = Some(h);
            }
            _ => return None,
        }
    }
}

/// Waits for the confirmation dialog, presses a button, and returns `(pressed button, text)`.
fn answer_confirm_dialog(
    thread_id: u32,
    expected_name: &str,
    answer_yes: bool,
    timeout: Duration,
) -> Option<(usize, String)> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(dlg) = find_dialog_on_thread(thread_id) {
            // Right after creation the Static can be empty, so wait a little for the text.
            std::thread::sleep(Duration::from_millis(300));
            let text = std::iter::once(window_text(dlg))
                .chain(children(dlg).into_iter().map(window_text))
                .collect::<Vec<_>>()
                .join(" | ");
            // **Always cancel unless the name matches** (confirming the target).
            let button = if text.contains(expected_name) && answer_yes {
                IDYES
            } else {
                IDNO
            };
            // SAFETY: `dlg` is a valid dialog. `WM_COMMAND` is posted (sending it would inject it
            //         from outside the modal loop).
            unsafe {
                let _ = PostMessageW(Some(dlg), WM_COMMAND, WPARAM(button), LPARAM(0));
            }
            return Some((button, text));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

/// Creates one probe file, sends it to the Recycle Bin, and returns
/// `(temp, guard, original path, path inside the Recycle Bin)`.
///
/// The guard reclaims it from the Recycle Bin on `Drop` (#1786). **When the permanent deletion
/// succeeded, `$R` is already gone and it does nothing**, so the side that presses "Yes" can
/// receive it in the same shape. Tuple bindings drop in reverse order, so placing the guard second
/// makes it drop before `temp` (i.e. the temporary directory to restore into still exists).
fn recycled_probe_file(tag: &str) -> (recycle_bin::SweptTempDir, Recycled, PathBuf, Vec<PathBuf>) {
    recycled_probe_file_named(std::ffi::OsString::from(format!(
        "nextfiler_delete_probe_{tag}_{}.txt",
        std::process::id()
    )))
}

/// Sends to the Recycle Bin with the given name. Split out so that a name that is not valid UTF-16
/// (#1785) can be passed.
fn recycled_probe_file_named(
    name: std::ffi::OsString,
) -> (recycle_bin::SweptTempDir, Recycled, PathBuf, Vec<PathBuf>) {
    let dir = recycle_bin::temp_dir();
    let file = dir.path().join(name);
    std::fs::write(&file, b"probe").expect("write");
    let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
    result.expect("can be sent to the Recycle Bin");
    let trash = guard.trash_paths();
    assert_eq!(
        trash.len(),
        1,
        "failed to capture the path inside the Recycle Bin (#563)"
    );
    assert!(trash[0].exists(), "$R is not in the Recycle Bin");
    (dir, guard, file, trash)
}

/// After pressing "Yes", the body is already gone by the time `InvokeCommand` returns
/// (synchronous).
///
/// If this breaks, the results of `delete_recycle_bin_items` always turn into "nothing was
/// removed", and the permanent deletion no longer lands in the history (the next `Z` would undo
/// the unrelated operation before it).
#[test]
#[ignore = "uses the real Recycle Bin and presses the shell's confirmation dialog automatically (not run in CI)"]
fn delete_probe_verb_is_synchronous() {
    let _com = ComScope::new();
    // SAFETY: only fetches the current thread id.
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    let (_dir, _trash_guard, file, trash) = recycled_probe_file("yes");
    let name = file.file_name().unwrap().to_string_lossy().to_string();

    let clicker = std::thread::spawn(move || {
        answer_confirm_dialog(tid, &name, true, Duration::from_secs(30))
    });

    let (outcome, result) = shell_action::delete_recycle_bin_items(&trash, None);
    let gone_immediately = !trash[0].exists();
    let clicked = clicker.join().expect("clicker");

    println!("clicked: {clicked:?}");
    println!("result: {result:?} / outcome: {outcome:?}");
    assert!(
        matches!(clicked, Some((IDYES, _))),
        "could not press \"Yes\" (the target name was not in the text = possibly stopped by the check)"
    );
    assert!(
        gone_immediately,
        "the body remains by the time InvokeCommand returns — revisit how the results are measured (synchronous premise)"
    );
    assert!(
        outcome.deleted_any && outcome.deleted == trash,
        "removed but not recorded in the results: {outcome:?}"
    );
}

/// After pressing "No", the body remains and the return value stays `Ok` (i.e. the return value
/// cannot tell them apart).
#[test]
#[ignore = "uses the real Recycle Bin and presses the shell's confirmation dialog automatically (not run in CI)"]
fn delete_probe_cancel_is_ok_but_deletes_nothing() {
    let _com = ComScope::new();
    // SAFETY: only fetches the current thread id.
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    let (_dir, _trash_guard, file, trash) = recycled_probe_file("no");
    let name = file.file_name().unwrap().to_string_lossy().to_string();

    let clicker = std::thread::spawn(move || {
        answer_confirm_dialog(tid, &name, false, Duration::from_secs(30))
    });

    let (outcome, result) = shell_action::delete_recycle_bin_items(&trash, None);
    let still_there = trash[0].exists();
    let clicked = clicker.join().expect("clicker");

    println!("clicked: {clicked:?}");
    println!("result: {result:?} / outcome: {outcome:?}");
    assert!(clicked.is_some(), "could not grab the confirmation dialog");
    assert!(still_there, "removed even though it was canceled");
    assert!(
        result.is_ok(),
        "a cancel is not a failure (the return value cannot tell it from success): {result:?}"
    );
    assert!(
        !outcome.deleted_any,
        "results are set although it was canceled — the history is pushed on this mark, so a no-op would block Z"
    );

    // It should still be there, so it must be restorable to its original location. The cleanup
    // itself is done by the guard's `Drop`, so this is a check that "restoring works" (#1786).
    shell_action::restore_items(&trash, None)
        .1
        .expect("can be restored to the original place");
    assert!(file.exists(), "was not restored");
}

/// Even for an item whose name is not valid UTF-16, the permanent deletion **reaches the
/// confirmation dialog** (#1785).
///
/// Before the fix, the lookup failed to find it here, and it became `RecycleBinDeleteFailed(1)`
/// without even showing a confirmation. **We press "No"** — what we want to confirm is "whether the
/// target could be grabbed", and actually deleting it would leave nothing to confirm against. The
/// cleanup restores it to the original location with `undelete`.
///
/// The name check of the confirmation uses an ASCII prefix. The dialog text carries the original
/// name (from `$I…`), so it contains a lone surrogate, and passing it through `window_text`'s
/// `from_utf16_lossy` turns it into `U+FFFD`.
#[test]
#[ignore = "uses the real Recycle Bin and presses the shell's confirmation dialog automatically (not run in CI)"]
fn delete_probe_lone_surrogate_name_reaches_the_confirmation() {
    use std::os::windows::ffi::OsStringExt;

    let _com = ComScope::new();
    // SAFETY: only fetches the current thread id.
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };

    // A name with a lone surrogate in the extension (the only part of the `$R` name inherited from
    // the original name).
    let prefix = format!("nextfiler_delete_probe_surrogate_{}", std::process::id());
    let mut wide: Vec<u16> = format!("{prefix}.").encode_utf16().collect();
    wide.push(0xD83D);
    wide.extend("txt".encode_utf16());
    let (_dir, _trash_guard, file, trash) =
        recycled_probe_file_named(std::ffi::OsString::from_wide(&wide));

    let clicker = std::thread::spawn(move || {
        answer_confirm_dialog(tid, &prefix, false, Duration::from_secs(30))
    });

    let (outcome, result) = shell_action::delete_recycle_bin_items(&trash, None);
    let clicked = clicker.join().expect("clicker");

    println!("clicked: {clicked:?}");
    println!("result: {result:?} / outcome: {outcome:?}");
    assert!(
        clicked.is_some(),
        "the confirmation dialog did not appear — possibly the lookup could not grab the target (#1785)"
    );
    assert!(
        result.is_ok(),
        "the item with a name that is not valid UTF-16 was not found (#1785): {result:?}"
    );
    assert!(
        !outcome.deleted_any,
        "results are set although it was canceled"
    );

    // Cleanup. It should still be there, so restore it to the original location.
    shell_action::restore_items(&trash, None)
        .1
        .expect("can be restored to the original place");
    assert!(file.exists(), "was not restored");
}

/// Measures "does the Recycle Bin have an item" by enumerating just one (for measuring #1765).
#[test]
#[ignore = "a measurement that depends on the contents of the real Recycle Bin (not run in CI)"]
fn delete_probe_measure_has_items_cost() {
    let _com = ComScope::new();
    for i in 0..3 {
        let t0 = Instant::now();
        let has = shell_action::sample_recycle_bin().expect("can enumerate");
        println!("try{i}: sample={has:?} elapsed={:?}", t0.elapsed());
    }
}
