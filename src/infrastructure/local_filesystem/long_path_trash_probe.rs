//! A live check of where a send to the Recycle Bin silently turns into a permanent deletion
//! because of path length (#3048, `#[ignore]`, not run in CI).
//!
//! The decisions in `win32_path::exceeds_recycle_bin_path_limit` (an item's own path) and
//! `crud::asks_before_permanent` (`FOF_WANTNUKEWARNING`, for a folder whose descendants are long)
//! rest on shell behaviour that is not documented. These checks run the real thing so the premises
//! can be re-measured on another Windows build.
//!
//! Measured on Windows 11 26300 / local NTFS / `LongPathsEnabled=1`, 2026-11-15:
//!
//! | Item | App flags (`FOF_ALLOWUNDO \| FOF_NOCONFIRMATION`) | + `FOF_WANTNUKEWARNING` |
//! | --- | --- | --- |
//! | File, full path 259 | Recycle Bin | Recycle Bin |
//! | File, full path ≥ 260 | **Permanent, silent** | **Permanent, silent** (no question) |
//! | Short folder, a descendant ≥ 260 | **Permanent, silent** | "Delete Folder" question; No keeps it |
//!
//! How declining ends depends on how it is answered: a click on No (alone) or Cancel returns a
//! cancellation, a click on Skip (with other items queued) or a posted `IDNO` returns `Ok` with an
//! aborted operation and no failure outcome, which the app reads from `GetAnyOperationsAborted`
//! and reports as `ItemsNotDeleted` (`long_path_trash_probe_declining_by_click`).
//!
//! These tests press the shell's dialog themselves, but only dialogs owned by **the test's own
//! thread**, and every item lives under a [`recycle_bin::temp_dir`], which reclaims whatever reached
//! the Recycle Bin.
//!
//! To run:
//!
//! ```text
//! cargo test --lib long_path_trash_probe -- --ignored --nocapture --test-threads=1
//! ```

use super::LocalFileSystem;
use crate::infrastructure::com_scope::ComScope;
use crate::tests::recycle_bin::{self, Recycled};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GetWindowTextW, IsWindowVisible, PostMessageW, WM_COMMAND,
};
use windows::core::BOOL;

/// Standard control ids of "Yes" / "No".
const IDYES: usize = 6;
const IDNO: usize = 7;

fn utf16_len(p: &Path) -> usize {
    p.as_os_str().encode_wide().count()
}

/// A file whose full path is exactly `len` UTF-16 units: `root\ddd…\<tag>.txt`.
fn file_of_len(root: &Path, len: usize, tag: &str) -> PathBuf {
    let fname = format!("{tag}.txt");
    let dir_len = len - utf16_len(root) - 2 - fname.len();
    let dir = root.join("d".repeat(dir_len));
    std::fs::create_dir_all(&dir).expect("create dir");
    let file = dir.join(fname);
    std::fs::write(&file, b"x").expect("create file");
    assert_eq!(utf16_len(&file), len);
    file
}

/// The app's own route (`delete_items_partial`): 259 reaches the Recycle Bin, 260 does not.
///
/// When this changes, `exceeds_recycle_bin_path_limit` has to move with it. The item is gone in
/// both cases — that is the defect the decision keeps away from (the app no longer offers such an
/// item to this route).
#[test]
#[ignore = "uses the real Recycle Bin (not run in CI)"]
fn long_path_trash_probe_item_length_boundary() {
    let _com = ComScope::new();
    let fs = LocalFileSystem::new();
    for (len, reaches_bin) in [(259usize, true), (260, false), (270, false)] {
        let tmp = recycle_bin::temp_dir();
        let file = file_of_len(tmp.path(), len, "f");
        let (guard, _outcome, result) = Recycled::send_partial(&fs, std::slice::from_ref(&file));
        println!(
            "len={len} result={:?} trash={:?} exists={}",
            result.as_ref().map(|_| ()),
            guard.trash_paths(),
            file.exists()
        );
        assert_eq!(
            !guard.trash_paths().is_empty(),
            reaches_bin,
            "len={len}: the Recycle Bin boundary moved"
        );
    }
}

fn windows_of_thread(tid: u32) -> Vec<HWND> {
    unsafe extern "system" fn collect(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: `l` is the `Vec` passed below, alive for the duration of the enumeration.
        let v = unsafe { &mut *(l.0 as *mut Vec<HWND>) };
        v.push(h);
        BOOL(1)
    }
    let mut v: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `v`, which outlives the call.
    unsafe {
        let _ = EnumThreadWindows(tid, Some(collect), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn window_text(h: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: `buf` is a fixed-length buffer handed over only for the duration of the call.
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Deletes `folder` through the app's route while answering every dialog of this thread with
/// `answer`. Returns `(dialog titles seen, result, folder still exists)`.
fn trash_answering(folder: &Path, answer: usize) -> (Vec<String>, bool, bool) {
    // SAFETY: only fetches the current thread id.
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (seen2, stop2) = (seen.clone(), stop.clone());
    let clicker = std::thread::spawn(move || {
        let mut answered: Vec<isize> = Vec::new();
        while !stop2.load(Ordering::Relaxed) {
            for h in windows_of_thread(tid) {
                // SAFETY: `h` was just enumerated; a stale handle only makes the call fail.
                if !unsafe { IsWindowVisible(h) }.as_bool() || answered.contains(&(h.0 as isize)) {
                    continue;
                }
                // Right after creation the text can be empty.
                std::thread::sleep(Duration::from_millis(300));
                seen2.lock().unwrap().push(window_text(h));
                answered.push(h.0 as isize);
                // SAFETY: posting (not sending) keeps the injection inside the dialog's loop.
                unsafe {
                    let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(answer), LPARAM(0));
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let fs = LocalFileSystem::new();
    let (guard, _outcome, result) = Recycled::send_partial(&fs, &[folder.to_path_buf()]);
    stop.store(true, Ordering::Relaxed);
    clicker.join().expect("clicker");
    drop(guard);
    let seen = seen.lock().unwrap().clone();
    println!("  result={:?}", result.as_ref().map(|_| ()));
    (seen, result.is_ok(), folder.exists())
}

fn child_windows(parent: HWND) -> Vec<HWND> {
    unsafe extern "system" fn collect(h: HWND, l: LPARAM) -> BOOL {
        // SAFETY: `l` is the `Vec` passed below, alive for the duration of the enumeration.
        let v = unsafe { &mut *(l.0 as *mut Vec<HWND>) };
        v.push(h);
        BOOL(1)
    }
    let mut v: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `v`, which outlives the call.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumChildWindows(
            Some(parent),
            Some(collect),
            LPARAM(&mut v as *mut _ as isize),
        );
    }
    v
}

/// Deletes `paths` through the app's route and answers the shell's question by **clicking the
/// button** whose caption starts with `button` (`BM_CLICK`, the same as a user's click — a posted
/// `WM_COMMAND` id ends the operation differently). The captions are those of a Japanese Windows.
/// Returns `(the button captions of each dialog seen, result, which paths still exist)`.
fn trash_clicking(
    paths: &[PathBuf],
    button: &'static str,
) -> (Vec<Vec<String>>, Result<(), String>, Vec<bool>) {
    use windows::Win32::UI::WindowsAndMessaging::BM_CLICK;
    // SAFETY: only fetches the current thread id.
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    let seen = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (seen2, stop2) = (seen.clone(), stop.clone());
    let clicker = std::thread::spawn(move || {
        let mut answered: Vec<isize> = Vec::new();
        while !stop2.load(Ordering::Relaxed) {
            for h in windows_of_thread(tid) {
                // SAFETY: `h` was just enumerated; a stale handle only makes the call fail.
                if !unsafe { IsWindowVisible(h) }.as_bool() || answered.contains(&(h.0 as isize)) {
                    continue;
                }
                std::thread::sleep(Duration::from_millis(300));
                let children = child_windows(h);
                let captions: Vec<String> = children.iter().map(|&c| window_text(c)).collect();
                seen2.lock().unwrap().push(captions.clone());
                answered.push(h.0 as isize);
                if let Some(&target) = children
                    .iter()
                    .zip(&captions)
                    .find(|(_, t)| t.starts_with(button))
                    .map(|(c, _)| c)
                {
                    // SAFETY: posting keeps the click inside the dialog's own loop.
                    unsafe {
                        let _ = PostMessageW(Some(target), BM_CLICK, WPARAM(0), LPARAM(0));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let fs = LocalFileSystem::new();
    let (guard, _outcome, result) = Recycled::send_partial(&fs, paths);
    stop.store(true, Ordering::Relaxed);
    clicker.join().expect("clicker");
    drop(guard);
    let seen = seen.lock().unwrap().clone();
    let exists = paths.iter().map(|p| p.exists()).collect();
    (seen, result.map_err(|e| format!("{e:?}")), exists)
}

/// How declining by a **click** ends, alone and in a selection with ordinary files (#3048).
///
/// Measured (2026-11-15): alone the question offers Yes / No, and No ends the whole operation as a
/// cancellation. With other items queued it offers Yes / Skip / Cancel: Skip keeps the folder,
/// deletes the rest, and returns `Ok` with an aborted operation — the miss
/// `GetAnyOperationsAborted` turns into `ItemsNotDeleted`; Cancel stops there. The captions are
/// matched as a Japanese Windows shows them (escaped below).
#[test]
#[ignore = "uses the real Recycle Bin and presses the shell's dialog (not run in CI)"]
fn long_path_trash_probe_declining_by_click() {
    let _com = ComScope::new();
    let make = |with_files: bool| {
        let tmp = recycle_bin::temp_dir();
        let top = tmp.path().join("top");
        std::fs::create_dir(&top).expect("create top");
        file_of_len(&top, 270, "c");
        let mut paths = vec![top];
        if with_files {
            for n in ["a.txt", "b.txt"] {
                let f = tmp.path().join(n);
                std::fs::write(&f, b"x").expect("create file");
                paths.push(f);
            }
        }
        (tmp, paths)
    };
    let cases: [(bool, &str, &str, &[bool]); 3] = [
        (
            false,
            "\u{3044}\u{3044}\u{3048}",
            "OperationCancelled",
            &[true],
        ),
        (
            true,
            "\u{30b9}\u{30ad}\u{30c3}\u{30d7}",
            "ItemsNotDeleted(\"top\")",
            &[true, false, false],
        ),
        (
            true,
            "\u{30ad}\u{30e3}\u{30f3}\u{30bb}\u{30eb}",
            "OperationCancelled",
            &[true, true, true],
        ),
    ];
    for (with_files, button, expected_err, expected_exists) in cases {
        let (_tmp, paths) = make(with_files);
        let (seen, result, exists) = trash_clicking(&paths, button);
        println!(
            "files={with_files} button={button}: dialogs={seen:?} result={result:?} exists={exists:?}"
        );
        assert_eq!(seen.len(), 1, "{button}: exactly one question");
        assert_eq!(result, Err(expected_err.to_string()), "{button}");
        assert_eq!(exists, expected_exists, "{button}: what remains");
    }
}

/// A short folder whose descendant is too long for the Recycle Bin: with `FOF_WANTNUKEWARNING`
/// the shell asks, and "No" (a posted `IDNO`) keeps the folder. The shell itself returns `Ok` with
/// no failure outcome, so the app reports the folder as not deleted (from `GetAnyOperationsAborted`) —
/// otherwise a cross-FS move would record its source as gone.
///
/// The descendant lengths cover the boundary: 259 is not asked about (it reaches the Recycle Bin),
/// 260 is. Without the flag (the app before #3048) no dialog appears and the folder is destroyed.
#[test]
#[ignore = "uses the real Recycle Bin and presses the shell's dialog (not run in CI)"]
fn long_path_trash_probe_folder_with_a_long_descendant_asks() {
    let _com = ComScope::new();
    for (child_len, asked) in [(259usize, false), (260, true), (270, true)] {
        let tmp = recycle_bin::temp_dir();
        let top = tmp.path().join("top");
        std::fs::create_dir(&top).expect("create top");
        file_of_len(&top, child_len, "c");

        let (seen, ok, exists) = trash_answering(&top, IDNO);
        println!("child_len={child_len} dialogs={seen:?} ok={ok} exists={exists}");
        if asked {
            assert_eq!(seen.len(), 1, "exactly one question from the shell");
            assert!(exists, "answering No keeps the folder");
            assert!(!ok, "the folder that stayed is reported as not deleted");
        } else {
            assert!(seen.is_empty(), "no question below the limit");
            assert!(ok && !exists, "it went to the Recycle Bin");
        }
    }
}

/// Answering "Yes" deletes the folder (the user agreed to a permanent deletion).
#[test]
#[ignore = "uses the real Recycle Bin and presses the shell's dialog (not run in CI)"]
fn long_path_trash_probe_folder_with_a_long_descendant_yes_deletes() {
    let _com = ComScope::new();
    let tmp = recycle_bin::temp_dir();
    let top = tmp.path().join("top");
    std::fs::create_dir(&top).expect("create top");
    file_of_len(&top, 270, "c");

    let (seen, ok, exists) = trash_answering(&top, IDYES);
    println!("dialogs={seen:?} ok={ok} exists={exists}");
    assert_eq!(seen.len(), 1, "exactly one question from the shell");
    assert!(ok && !exists, "answering Yes deletes the folder");
}

/// A short folder with only short descendants still goes to the Recycle Bin without any question
/// (the flag must not add a dialog to ordinary deletes).
#[test]
#[ignore = "uses the real Recycle Bin (not run in CI)"]
fn long_path_trash_probe_ordinary_folder_is_not_asked_about() {
    let _com = ComScope::new();
    let tmp = recycle_bin::temp_dir();
    let top = tmp.path().join("top");
    std::fs::create_dir(&top).expect("create top");
    file_of_len(&top, 200, "c");

    let (seen, ok, exists) = trash_answering(&top, IDNO);
    println!("dialogs={seen:?} ok={ok} exists={exists}");
    assert!(seen.is_empty(), "no question for an ordinary folder");
    assert!(ok && !exists, "it went to the Recycle Bin");
}
