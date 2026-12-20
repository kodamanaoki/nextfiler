//! A live verification that measures how far `IFileOperation` reports the **success or failure
//! of each item** (#1904. `#[ignore]`, not a CI target).
//!
//! # Why it is kept
//!
//! `classify_post_item` (`win32_error_codes`) decides the outcome of an item on 2 axes, "the
//! severity of the hr" and "whether `psinewlycreated` is present". **This is a convention
//! resting on the shell's unguaranteed runtime behavior**, so a place is provided where it can
//! be confirmed directly that it has not changed (the same stance as
//! `shell_action_delete_probe`). What the unit tests (`win32_error_codes::tests`) pin is how
//! the values taken here are then classified — **the source of the values themselves exists
//! only in this file**.
//!
//! # What it measures
//!
//! 1. A skip arrives with a **success HRESULT** and `psinewlycreated` does not come (= severity
//!    alone cannot tell it from something that was transferred)
//! 2. A failure arrives with an **error HRESULT** and the other items are transferred. Even if 1
//!    item fails, `PerformOperations()` may return success (only the abort flag is set)
//! 3. **An abort is not necessarily a "cancel"** — it is also set when the user chooses [Skip]
//! 4. When the overwrite confirmation is canceled, `PerformOperations()` returns `Err` (= it does
//!    not enter the `Ok` + abort arm that #578 targeted)
//! 5. Post events come **down to the leaves underneath**
//! 6. **Even when merging into an existing folder, the container is accompanied by an actual
//!    destination** (= it does not become a false skip)
//! 7. Without `FOF_NOERRORUI`, the shell shows a modal and stops
//!
//! `probe_error_ui_children` is a diagnostic without assertions, for finding the button ids.
//!
//! Run:
//!
//! ```text
//! cargo test --lib transfer_outcome_probe -- --ignored --nocapture --test-threads=1
//! ```

use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::win32_error_codes::{
    PostItemVerdict, classify_post_item,
};
use crate::infrastructure::process_launch::to_wide;
use std::cell::RefCell;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_KEEPNEWERFILE,
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::{HRESULT, PCWSTR, Ref, Result, implement};

/// The record of one Post event.
#[derive(Debug, Clone)]
struct Event {
    src: String,
    /// `psinewlycreated` (empty if it did not come).
    newly: String,
    hr: u32,
}

impl Event {
    /// Classifies this event with **the same mapping as the app** (`classify_post_item`).
    /// The classifier is not rewritten here so that the probe and the app do not hold separate
    /// conventions.
    fn verdict(&self) -> PostItemVerdict {
        classify_post_item(self.hr, !self.newly.is_empty())
    }

    fn name(&self) -> &str {
        Path::new(&self.src)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
    }
}

#[implement(IFileOperationProgressSink)]
struct RecordingSink {
    /// Shared with `run_copy`, which reads it after `PerformOperations`. `Arc<Mutex<…>>` keeps the
    /// sink `Send + Sync` (required by `#[implement]`) without relying on the calling thread.
    events: Arc<Mutex<Vec<Event>>>,
}

impl RecordingSink {
    fn path_of(item: windows::core::Result<&IShellItem>) -> String {
        let Ok(item) = item else {
            return String::new();
        };
        // SAFETY: `item` is a valid IShellItem. The returned PWSTR comes from CoTaskMemAlloc and
        //         is freed after the copy is done.
        let Ok(pw) = (unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }) else {
            return String::new();
        };
        if pw.is_null() {
            return String::new();
        }
        let s = unsafe { OsString::from_wide(pw.as_wide()) };
        unsafe { CoTaskMemFree(Some(pw.as_ptr() as *const _)) };
        s.to_string_lossy().into_owned()
    }

    fn record(
        &self,
        src: windows::core::Result<&IShellItem>,
        newly: windows::core::Result<&IShellItem>,
        hr: HRESULT,
    ) {
        // The display names are COM calls, so they are taken before the lock. A poisoned lock is
        // taken over: this runs inside a shell callback, and a panic must not unwind across it.
        let event = Event {
            src: Self::path_of(src),
            newly: Self::path_of(newly),
            hr: hr.0 as u32,
        };
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event);
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for RecordingSink_Impl {
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hr: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _f: u32, _i: Ref<'_, IShellItem>, _n: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _f: u32,
        _i: Ref<'_, IShellItem>,
        _n: &PCWSTR,
        _hr: HRESULT,
        _new: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _f: u32,
        _i: Ref<'_, IShellItem>,
        _d: Ref<'_, IShellItem>,
        _n: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _f: u32,
        i: Ref<'_, IShellItem>,
        _d: Ref<'_, IShellItem>,
        _n: &PCWSTR,
        hr: HRESULT,
        new: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.record(i.ok(), new.ok(), hr);
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _f: u32,
        _i: Ref<'_, IShellItem>,
        _d: Ref<'_, IShellItem>,
        _n: &PCWSTR,
    ) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _f: u32,
        i: Ref<'_, IShellItem>,
        _d: Ref<'_, IShellItem>,
        _n: &PCWSTR,
        hr: HRESULT,
        new: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.record(i.ok(), new.ok(), hr);
        Ok(())
    }
    fn PreDeleteItem(&self, _f: u32, _i: Ref<'_, IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _f: u32,
        _i: Ref<'_, IShellItem>,
        _hr: HRESULT,
        _new: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn PreNewItem(&self, _f: u32, _d: Ref<'_, IShellItem>, _n: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _f: u32,
        _d: Ref<'_, IShellItem>,
        _n: &PCWSTR,
        _t: &PCWSTR,
        _a: u32,
        _hr: HRESULT,
        _new: Ref<'_, IShellItem>,
    ) -> Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _t: u32, _s: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

fn shell_item(path: &Path) -> IShellItem {
    let wide = to_wide(path.as_os_str());
    // SAFETY: `wide` is null-terminated. Resolves a path that exists.
    unsafe {
        SHCreateItemFromParsingName::<
            PCWSTR,
            Option<&windows::Win32::System::Com::IBindCtx>,
            IShellItem,
        >(PCWSTR(wide.as_ptr()), None)
        .expect("the destination/source can be resolved")
    }
}

/// The result of one transfer.
struct Run {
    events: Vec<Event>,
    result: windows::core::Result<()>,
    aborted: bool,
}

impl Run {
    /// Looks up one by name. Returns **the last event** — several arrive for the same item
    /// (the real conclusion comes after `COPYENGINE_S_PENDING`), so taking the first would settle
    /// on the pending value.
    fn last(&self, name: &str) -> &Event {
        self.events
            .iter()
            .rev()
            .find(|e| e.name() == name)
            .unwrap_or_else(|| panic!("no event came for {name}: {:?}", self.events))
    }

    fn dump(&self, title: &str) {
        println!("\n=== {title} ===");
        for e in &self.events {
            println!(
                "  hr=0x{hr:08X} {verdict:?} src={src} newly={newly:?}",
                hr = e.hr,
                verdict = e.verdict(),
                src = e.src,
                newly = e.newly,
            );
        }
        println!(
            "  PerformOperations = {:?}  aborted = {}",
            self.result, self.aborted
        );
    }
}

/// Copies `srcs` to `dest` and returns the Post events and the result of `PerformOperations`.
fn run_copy(srcs: &[PathBuf], dest: &Path, flags: FILEOPERATION_FLAGS) -> Run {
    let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
    // SAFETY: COM is already initialized by the caller. Everything below completes within the
    // same thread.
    unsafe {
        let op: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL).expect("IFileOperation");
        op.SetOperationFlags(flags).expect("SetOperationFlags");
        let sink: IFileOperationProgressSink = RecordingSink {
            events: events.clone(),
        }
        .into();
        let cookie = op.Advise(&sink).unwrap_or(0);
        let dst = shell_item(dest);
        for src in srcs {
            op.CopyItem(&shell_item(src), &dst, None, None)
                .expect("CopyItem can be queued");
        }
        let result = op.PerformOperations();
        let aborted = op
            .GetAnyOperationsAborted()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if cookie != 0 {
            let _ = op.Unadvise(cookie);
        }
        let taken = events.lock().expect("events lock").clone();
        Run {
            events: taken,
            result,
            aborted,
        }
    }
}

/// Builds a temp with 2 sources and 1 destination (same name).
fn fixture(dst_name: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src.join("ok.txt"), b"ok").unwrap();
    std::fs::write(src.join(dst_name), b"src").unwrap();
    (tmp, src, dst)
}

/// **What does the shell return when the OS overwrite confirmation dialog is canceled?**
///
/// This is the very route that #578 (picking up an abort with `GetAnyOperationsAborted`)
/// targeted. #1904 dropped the reading "abort = cancel", so unless it is measured **whether the
/// user's cancel on this route arrives as the outcome of an item**, a risk remains that it is
/// returned as success (PR self-review high finding).
///
/// `FOF_NOCONFIRMATION` is not set, so the overwrite confirmation appears (`FOF_SILENT` only
/// hides the progress, and the confirmation UI is independent. #1021). **The class of the dialog
/// is not hard-coded either** — the error UI was `#32770`, but the overwrite confirmation may be
/// something else. First see what appears, then close it.
#[test]
#[ignore = "live verification that drives the real FS and the shell"]
fn probe_cancelling_the_overwrite_confirmation() {
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetClassNameW, GetDlgCtrlID, GetWindowTextW, GetWindowThreadProcessId,
        PostMessageW, WM_CLOSE,
    };

    let (_tmp, src, dst) = fixture("dup.txt");
    // Make ok.txt collide too (put both items into a state where the confirmation appears, and
    // see how the cancel takes effect).
    std::fs::write(dst.join("dup.txt"), b"dst").unwrap();
    std::fs::write(dst.join("ok.txt"), b"dst").unwrap();

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("dup.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: only takes the current thread ID.
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        // **`FOF_NOCONFIRMATION` is not set** = the default route (the overwrite confirmation
        // appears).
        run_copy(&srcs, &dst2, FOF_SILENT)
    });

    let tid = tid_rx.recv().expect("thread ID of the worker");
    let closed = std::cell::Cell::new(false);
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // Scan all top-level windows without hard-coding the class, and pick up this
                // worker's.
                // SAFETY: parent None = enumeration of top-level windows. `prev` is the window
                // obtained just before.
                match unsafe { FindWindowExW(None, prev, PCWSTR::null(), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` is a valid window.
                        if unsafe { GetWindowThreadProcessId(h, None) } == tid {
                            // Wait a little until the text is filled in (it may be empty right
                            // after creation).
                            std::thread::sleep(std::time::Duration::from_millis(500));
                            let mut cls = [0u16; 128];
                            let mut txt = [0u16; 512];
                            // SAFETY: fixed-length buffers are passed only for the duration of
                            // the call.
                            let (cls_len, txt_len) = unsafe {
                                (GetClassNameW(h, &mut cls), GetWindowTextW(h, &mut txt))
                            };
                            println!(
                                "\n=== overwrite confirmation dialog ===\n  class={:?} title={:?}",
                                String::from_utf16_lossy(&cls[..cls_len.max(0) as usize]),
                                String::from_utf16_lossy(&txt[..txt_len.max(0) as usize]),
                            );
                            // Dig out the children too (the material for deciding "which button
                            // to press" next).
                            let mut child: Option<HWND> = None;
                            let mut seen = 0;
                            while seen < 48 {
                                // SAFETY: `h` is valid. `child` is the child obtained just
                                // before.
                                let next = unsafe {
                                    FindWindowExW(Some(h), child, PCWSTR::null(), PCWSTR::null())
                                };
                                match next {
                                    Ok(c) if !c.is_invalid() => {
                                        let mut ccls = [0u16; 128];
                                        let mut ctxt = [0u16; 512];
                                        // SAFETY: fixed-length buffers are passed only for the
                                        // duration of the call.
                                        let (a, b, id) = unsafe {
                                            (
                                                GetClassNameW(c, &mut ccls),
                                                GetWindowTextW(c, &mut ctxt),
                                                GetDlgCtrlID(c),
                                            )
                                        };
                                        println!(
                                            "  id={id} class={:?} text={:?}",
                                            String::from_utf16_lossy(&ccls[..a.max(0) as usize]),
                                            String::from_utf16_lossy(&ctxt[..b.max(0) as usize]),
                                        );
                                        child = Some(c);
                                        seen += 1;
                                    }
                                    _ => break,
                                }
                            }
                            // **Closing = cancel.** The button to press is not hard-coded by its
                            // spelling.
                            // SAFETY: `h` is valid. It comes from outside the modal loop, so
                            // Post.
                            unsafe {
                                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                            }
                            closed.set(true);
                            break;
                        }
                        prev = Some(h);
                    }
                    _ => break,
                }
            }
            closed.get() || worker.is_finished()
        },
        "the overwrite confirmation dialog, or the completion of the transfer",
    );
    let run = worker.join().expect("worker");
    run.dump("cancelled overwrite confirmation");
    println!("  whether the dialog was closed: {}", closed.get());
    println!(
        "  contents of destination ok.txt: {:?}  contents of dup.txt: {:?}",
        std::fs::read_to_string(dst.join("ok.txt")).unwrap_or_default(),
        std::fs::read_to_string(dst.join("dup.txt")).unwrap_or_default(),
    );
    println!(
        "  whether the cancel can be told apart from the outcomes of the items: {}",
        run.events
            .iter()
            .any(|e| e.verdict() == PostItemVerdict::Failed
                && crate::infrastructure::local_filesystem::win32_error_codes::is_cancelled(e.hr))
    );
}

/// **A failed item is reported with an error HRESULT, and no actual destination comes. The other
/// items are transferred.**
///
/// The crux here is that `PerformOperations()` can return `Ok` — only the abort flag is set, so
/// reading that uniformly as "cancel" would make **a single exclusive lock turn into "canceled"**
/// (the hole in the then-current code that #1904 fixed).
#[test]
#[ignore = "live verification that drives the real FS and the shell"]
fn probe_a_failed_item_is_reported_while_others_are_transferred() {
    let _com = ComScope::new();
    let (_tmp, src, dst) = fixture("locked.txt");
    std::fs::write(dst.join("locked.txt"), b"dst").unwrap();

    // Keep the destination's locked.txt open without sharing = only this one item fails.
    use std::os::windows::fs::OpenOptionsExt;
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(dst.join("locked.txt"))
        .expect("the destination can be opened exclusively");

    let run = run_copy(
        &[src.join("ok.txt"), src.join("locked.txt")],
        &dst,
        FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI,
    );
    run.dump("per-item failure");

    assert_eq!(
        run.last("locked.txt").verdict(),
        PostItemVerdict::Failed,
        "a transfer to an exclusively locked destination must arrive as a failure"
    );
    assert!(
        run.last("locked.txt").newly.is_empty(),
        "a failed item gets no actual destination"
    );
    assert_eq!(
        run.last("ok.txt").verdict(),
        PostItemVerdict::Transferred,
        "the other items must be transferred"
    );
    assert!(
        dst.join("ok.txt").exists(),
        "a transferred item must be in the destination"
    );
    // **This is the basis for why it cannot be read as "abort = cancel".**
    assert!(
        run.result.is_ok(),
        "even if 1 item fails, PerformOperations may return success: {:?}",
        run.result
    );
    assert!(
        run.aborted,
        "the abort flag is set even for an item failure"
    );
}

/// **A skip arrives with a success HRESULT.** If decided by `hr.is_err()` alone it falls to the
/// "transferred" side — it can be told apart only by the actual destination not coming.
#[test]
#[ignore = "live verification that drives the real FS and the shell"]
fn probe_a_skipped_item_arrives_as_a_success_code_without_a_destination() {
    let _com = ComScope::new();
    let (_tmp, src, dst) = fixture("old.txt");
    // Write the destination after src to make it newer.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    std::fs::write(dst.join("old.txt"), b"dst-newer").unwrap();

    let run = run_copy(
        &[src.join("ok.txt"), src.join("old.txt")],
        &dst,
        FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOFX_KEEPNEWERFILE,
    );
    run.dump("skip by keep-newer");

    let skipped = run.last("old.txt");
    assert_eq!(
        skipped.verdict(),
        PostItemVerdict::Skipped,
        "an item excluded by \"Keep the newer one\" must arrive as a skip"
    );
    assert_eq!(
        skipped.hr & 0x8000_0000,
        0,
        "a skip arrives with a **success** HRESULT (0x{:08X})",
        skipped.hr
    );
    assert!(
        skipped.newly.is_empty(),
        "a skip gets no actual destination"
    );
    assert_eq!(
        std::fs::read_to_string(dst.join("old.txt")).unwrap(),
        "dst-newer",
        "the existing one must remain"
    );
    // **Even the abort flag is not set on a skip.** This is the basis for "nothing remains unless
    // a list is shown".
    assert!(run.result.is_ok());
    assert!(
        !run.aborted,
        "a skip is not an abort = it looks like a complete success from the caller"
    );
}

/// **Post events come down to the leaves underneath.** Because they come, a case where only 1
/// item inside a folder failed can be shown in the list by the name of that leaf.
#[test]
#[ignore = "live verification that drives the real FS and the shell"]
fn probe_events_arrive_for_descendants() {
    let _com = ComScope::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(src.join("box").join("inner")).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src.join("box").join("a.txt"), b"a").unwrap();
    std::fs::write(src.join("box").join("inner").join("b.txt"), b"b").unwrap();

    let run = run_copy(
        &[src.join("box")],
        &dst,
        FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI,
    );
    run.dump("descendant events");

    for name in ["box", "a.txt", "inner", "b.txt"] {
        assert_eq!(
            run.last(name).verdict(),
            PostItemVerdict::Transferred,
            "the event for {name} must arrive (not only the top level)"
        );
    }
}

/// A diagnostic for digging out the child windows (class, text, id) of the error UI. **Look at
/// what is there before pressing** — if the spelling or id of a button is hard-coded, you press
/// something else thinking you pressed it.
#[test]
#[ignore = "live verification that drives the real FS and the shell (diagnostic, no assertions)"]
fn probe_error_ui_children() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetClassNameW, GetDlgCtrlID, GetWindowTextW, GetWindowThreadProcessId,
        PostMessageW, WM_CLOSE,
    };

    let (_tmp, src, dst) = fixture("locked.txt");
    std::fs::write(dst.join("locked.txt"), b"dst").unwrap();
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(dst.join("locked.txt"))
        .expect("the destination can be opened exclusively");

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("locked.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: only takes the current thread ID.
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        run_copy(&srcs, &dst2, FOF_SILENT | FOF_NOCONFIRMATION)
    });

    let tid = tid_rx.recv().expect("thread ID of the worker");
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let found: RefCell<Option<HWND>> = RefCell::new(None);
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // SAFETY: the class name is null-terminated UTF-16. Parent None = scan top-level
                // windows.
                match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` is a valid window.
                        if unsafe { GetWindowThreadProcessId(h, None) } == tid {
                            *found.borrow_mut() = Some(h);
                            break;
                        }
                        prev = Some(h);
                    }
                    _ => break,
                }
            }
            found.borrow().is_some() || worker.is_finished()
        },
        "the shell's error UI, or the completion of the transfer",
    );

    if let Some(dlg) = *found.borrow() {
        // Wait a little until the text is filled in (it may be empty right after creation).
        std::thread::sleep(std::time::Duration::from_millis(500));
        println!("\n=== child windows of the error UI ===");
        let mut prev: Option<HWND> = None;
        let mut seen = 0;
        while seen < 64 {
            // SAFETY: `dlg` is a valid dialog. `prev` is the child obtained just before.
            let next = unsafe { FindWindowExW(Some(dlg), prev, PCWSTR::null(), PCWSTR::null()) };
            match next {
                Ok(h) if !h.is_invalid() => {
                    let mut cls = [0u16; 128];
                    let mut txt = [0u16; 512];
                    // SAFETY: fixed-length buffers are passed only for the duration of the call.
                    let (cls_len, txt_len, id) = unsafe {
                        (
                            GetClassNameW(h, &mut cls),
                            GetWindowTextW(h, &mut txt),
                            GetDlgCtrlID(h),
                        )
                    };
                    println!(
                        "  id={id} class={:?} text={:?}",
                        String::from_utf16_lossy(&cls[..cls_len.max(0) as usize]),
                        String::from_utf16_lossy(&txt[..txt_len.max(0) as usize]),
                    );
                    prev = Some(h);
                    seen += 1;
                }
                _ => break,
            }
        }
        // SAFETY: `dlg` is valid. It comes from outside the modal loop, so Post.
        unsafe {
            let _ = PostMessageW(Some(dlg), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let run = worker.join().expect("worker");
    run.dump("children probe");
}

/// **When the user chooses [Skip] on the default route, how does that item arrive?**
///
/// When not in unattended mode, the error UI appears (`probe_error_ui_appears_without_noerrorui`).
/// If an item for which [Skip] was pressed there **arrives as a failure**, the #1904 branch that
/// returns `ItemsNotTransferred` would change even the outcome of the default route — "could not
/// be transferred" would be shown although the user chose to skip themselves. **It cannot be
/// decided without measuring the result of pressing.**
///
/// The button id is the value that `probe_error_ui_children` dug out on a real machine
/// ("Skip(&S)" = 7). Skip is a choice that breaks nothing, so pressing it is itself on the safe
/// side.
#[test]
#[ignore = "live verification that drives the real FS and the shell"]
fn probe_choosing_skip_in_the_error_ui() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, PostMessageW, WM_COMMAND,
    };

    /// The id of "Skip(&S)" (measured; `probe_error_ui_children`).
    const IDSKIP: usize = 7;

    let (_tmp, src, dst) = fixture("locked.txt");
    std::fs::write(dst.join("locked.txt"), b"dst").unwrap();
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(dst.join("locked.txt"))
        .expect("the destination can be opened exclusively");

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("locked.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: only takes the current thread ID.
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        // **The same flags as the default route** (`FOF_NOERRORUI` is not set).
        run_copy(&srcs, &dst2, FOF_SILENT | FOF_NOCONFIRMATION)
    });

    let tid = tid_rx.recv().expect("thread ID of the worker");
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let pressed = std::cell::Cell::new(false);
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // SAFETY: the class name is null-terminated UTF-16. Parent None = scan top-level
                // windows.
                match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` is a valid window. Press **only this worker's dialog**.
                        if unsafe { GetWindowThreadProcessId(h, None) } == tid {
                            // SAFETY: `h` is valid. It comes from outside the modal loop, so
                            // Post.
                            unsafe {
                                let _ =
                                    PostMessageW(Some(h), WM_COMMAND, WPARAM(IDSKIP), LPARAM(0));
                            }
                            pressed.set(true);
                            break;
                        }
                        prev = Some(h);
                    }
                    _ => break,
                }
            }
            pressed.get() || worker.is_finished()
        },
        "the shell's error UI, or the completion of the transfer",
    );
    let run = worker.join().expect("worker");
    run.dump("skip in the error UI");
    println!("  whether [Skip] was pressed: {}", pressed.get());

    assert!(
        pressed.get(),
        "the error UI must appear and [Skip] must be pressable"
    );
    assert_eq!(
        run.last("locked.txt").verdict(),
        PostItemVerdict::Skipped,
        "a skip chosen by the user must arrive **as a skip** \
         (if it arrived as a failure, the default route would come to return `ItemsNotTransferred`)"
    );
    assert!(
        run.result.is_ok(),
        "a transfer where skip was chosen must return success: {:?}",
        run.result
    );
    assert!(
        dst.join("ok.txt").exists(),
        "the other items must have been transferred"
    );
}

/// **An item for which [Skip] was chosen in the error UI during a move must not be counted in
/// the app's results (`dests`)** (#2502).
///
/// A skip returns as success (`probe_choosing_skip_in_the_error_ui`). The assembly on success
/// estimates missed captures as "transferred" (`Uncaptured::AssumeTransferred`), so if an item
/// that claimed to be a skip is also dragged into the estimate, the Undo / Redo of the move
/// moves the whole record to the other side, and the record is discarded at the pre-submission
/// check of the next operation. It measures **the app's route (`transfer::move_items_partial`)
/// itself**.
///
/// The source is kept open without sharing, to stop a move within the same volume (= a rename)
/// with a sharing violation.
#[test]
#[ignore = "live verification that drives the real FS and the shell"]
fn probe_choosing_skip_in_the_error_ui_while_moving() {
    use crate::infrastructure::local_filesystem::transfer::{ConflictHandling, move_items_partial};
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, PostMessageW, WM_COMMAND,
    };

    /// The id of "Skip(&S)" (measured; `probe_error_ui_children`).
    const IDSKIP: usize = 7;

    let (_tmp, src, dst) = fixture("locked.txt");
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(src.join("locked.txt"))
        .expect("the source can be opened exclusively");

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("locked.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: only takes the current thread ID.
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        // **The same default handling as the return transfer of Undo** (both the confirmation
        // and the error UI appear).
        move_items_partial(&srcs, None, &dst2, None, None, None, ConflictHandling::ASK)
    });

    let tid = tid_rx.recv().expect("thread ID of the worker");
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let pressed = std::cell::Cell::new(false);
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // SAFETY: the class name is null-terminated UTF-16. Parent None = scan top-level
                // windows.
                match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` is a valid window. Press **only this worker's dialog**.
                        if unsafe { GetWindowThreadProcessId(h, None) } == tid {
                            // SAFETY: `h` is valid. It comes from outside the modal loop, so
                            // Post.
                            unsafe {
                                let _ =
                                    PostMessageW(Some(h), WM_COMMAND, WPARAM(IDSKIP), LPARAM(0));
                            }
                            pressed.set(true);
                            break;
                        }
                        prev = Some(h);
                    }
                    _ => break,
                }
            }
            pressed.get() || worker.is_finished()
        },
        "the shell's error UI, or the completion of the transfer",
    );
    let (outcome, result) = worker.join().expect("worker");
    drop(hold);
    println!("\n=== skip in the error UI while moving ===");
    println!("  whether [Skip] was pressed: {}", pressed.get());
    println!("  result = {result:?}");
    for d in &outcome.dests {
        println!(
            "  dest: {:?} -> {:?} overwrote={}",
            d.src, d.dest, d.overwrote
        );
    }
    for u in &outcome.unfinished {
        println!("  unfinished: {:?} {:?}", u.src, u.kind);
    }

    assert!(
        pressed.get(),
        "the error UI must appear and [Skip] must be pressable"
    );
    assert!(
        result.is_ok(),
        "a move where skip was chosen must return success: {result:?}"
    );
    assert!(
        dst.join("ok.txt").exists(),
        "the other items must have been transferred"
    );
    assert!(
        src.join("locked.txt").exists(),
        "the skipped item must remain at the source"
    );
    assert!(
        outcome
            .dests
            .iter()
            .all(|d| d.src.file_name() != Some(std::ffi::OsStr::new("locked.txt"))),
        "the skipped item is counted in the results as \"transferred\": {:?}",
        outcome.dests
    );
    assert!(
        outcome
            .dests
            .iter()
            .any(|d| d.src.file_name() == Some(std::ffi::OsStr::new("ok.txt"))),
        "a transferred item must be counted in the results: {:?}",
        outcome.dests
    );
}

/// **When merged into an existing folder, does that container claim to be "transferred"?**
///
/// A check on whether the decision "success hr + no actual destination ⇒ skip"
/// (`classify_post_item`) is too broad (PR self-review medium finding). If `psinewlycreated`
/// does not come in a merge that does not newly create the container, **the folder appears in
/// the list as one "skipped" row although everything underneath was transferred** — and since
/// the same item is "transferred" on the `dests` side, it is counted in both.
#[test]
#[ignore = "live verification that drives the real FS and the shell"]
fn probe_merging_into_an_existing_folder() {
    let _com = ComScope::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(src.join("box")).unwrap();
    // **A folder of the same name already exists in the destination** = it becomes a merge. The
    // contents are not made to collide (colliding would mix in confirmation and overwrite, and
    // only the handling of the container could not be observed).
    std::fs::create_dir_all(dst.join("box")).unwrap();
    std::fs::write(src.join("box").join("a.txt"), b"a").unwrap();
    std::fs::write(dst.join("box").join("existing.txt"), b"e").unwrap();

    let run = run_copy(
        &[src.join("box")],
        &dst,
        FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI,
    );
    run.dump("merge into an existing folder");

    assert_eq!(
        run.last("a.txt").verdict(),
        PostItemVerdict::Transferred,
        "the items underneath must be transferred"
    );
    assert!(
        dst.join("box").join("a.txt").exists(),
        "the items underneath must actually be in the destination"
    );
    assert!(
        dst.join("box").join("existing.txt").exists(),
        "it is a merge, so the existing child must remain"
    );
    // **The outcome of the container is the point here.** If `Skipped`, a folder that was
    // transferred appears in the list.
    assert_eq!(
        run.last("box").verdict(),
        PostItemVerdict::Transferred,
        "in a merge into an existing folder, the container falls to the \"not transferred\" side \
         (one false skip row appears in the list)"
    );
}

/// **Even when merged into an existing folder during a move, the container is counted in the
/// app's results (`dests`)** (#2502).
///
/// The estimate on success excludes "items that claimed not to have arrived"
/// (`not_arrived_keys`). If the merge's container arrives with a success code without an actual
/// destination (= a skip), a folder that was transferred drops out of the results, and even if
/// the return of the move's Undo succeeds, the record lingers in Undo and is discarded at the
/// next `Z`. The container of a copy is measured by `probe_merging_into_an_existing_folder`.
/// This one measures a move through the app's route.
#[test]
#[ignore = "live verification that drives the real FS and the shell"]
fn probe_merging_into_an_existing_folder_while_moving() {
    use crate::infrastructure::local_filesystem::transfer::{ConflictHandling, move_items_partial};
    let _com = ComScope::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(src.join("box")).unwrap();
    std::fs::create_dir_all(dst.join("box")).unwrap();
    std::fs::write(src.join("box").join("a.txt"), b"a").unwrap();
    std::fs::write(dst.join("box").join("existing.txt"), b"e").unwrap();

    // Only the folder collides (the contents do not), so no confirmation appears.
    let (outcome, result) = move_items_partial(
        &[src.join("box")],
        None,
        &dst,
        None,
        None,
        None,
        ConflictHandling::ASK,
    );
    println!("\n=== merge into an existing folder while moving ===");
    println!("  result = {result:?}");
    for d in &outcome.dests {
        println!(
            "  dest: {:?} -> {:?} overwrote={}",
            d.src, d.dest, d.overwrote
        );
    }
    for u in &outcome.unfinished {
        println!("  unfinished: {:?} {:?}", u.src, u.kind);
    }

    assert!(
        result.is_ok(),
        "a merge move must return success: {result:?}"
    );
    assert!(
        dst.join("box").join("a.txt").exists(),
        "the items underneath must be transferred"
    );
    assert!(
        outcome
            .dests
            .iter()
            .any(|d| d.src.file_name() == Some(std::ffi::OsStr::new("box"))),
        "the merged container dropped out of the results (it lingers even if the Undo of the move succeeds): {:?}",
        outcome.dests
    );
}

/// **Without `FOF_NOERRORUI`, an item failure makes the shell show a modal and stop.**
///
/// The unattended mode's (#1448) "does not stop at a confirmation" holds on failure too only
/// once this is set. It transfers on another thread and in the meantime looks for a top-level
/// `#32770`. When found, it notes the text and closes it (left alone, it would remain in the
/// test process).
#[test]
#[ignore = "live verification that drives the real FS and the shell"]
fn probe_error_ui_appears_without_noerrorui() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowTextW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
    };

    let (_tmp, src, dst) = fixture("locked.txt");
    std::fs::write(dst.join("locked.txt"), b"dst").unwrap();
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(dst.join("locked.txt"))
        .expect("the destination can be opened exclusively");

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("locked.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: only takes the current thread ID.
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        // **`FOF_NOERRORUI` is not set** (the same flags as the app before #1904).
        run_copy(&srcs, &dst2, FOF_SILENT | FOF_NOCONFIRMATION)
    });

    let tid = tid_rx.recv().expect("thread ID of the worker");
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let seen: RefCell<Option<String>> = RefCell::new(None);
    // The deadline is measured with the shared upper bound (#1689). **Do not hard-code seconds
    // here** — it would fail in the same way when the machine is merely busy, and would even turn
    // into the check's conclusion "the dialog did not appear". Once the transfer has finished the
    // dialog will no longer appear, so the wait is cut off there too (that it did not appear is
    // said by the `assert!` below).
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // SAFETY: the class name is null-terminated UTF-16. Parent None = scan top-level
                // windows.
                match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` is a valid window.
                        if unsafe { GetWindowThreadProcessId(h, None) } == tid {
                            let mut buf = [0u16; 512];
                            // SAFETY: `buf` is a fixed-length buffer passed only for the
                            // duration of the call.
                            let len = unsafe { GetWindowTextW(h, &mut buf) };
                            *seen.borrow_mut() =
                                Some(String::from_utf16_lossy(&buf[..len.max(0) as usize]));
                            // SAFETY: `h` is valid. It comes from outside the modal loop, so
                            // Post.
                            unsafe {
                                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                            }
                            break;
                        }
                        prev = Some(h);
                    }
                    _ => break,
                }
            }
            seen.borrow().is_some() || worker.is_finished()
        },
        "the shell's error UI, or the completion of the transfer",
    );
    let seen = seen.into_inner();
    let run = worker.join().expect("worker");
    run.dump("no FOF_NOERRORUI");
    println!("  error UI (#32770): {seen:?}");

    assert!(
        seen.is_some(),
        "without FOF_NOERRORUI the shell must show the error UI and stop \
         (the basis for the unattended mode setting it)"
    );
    assert!(
        dst.join("ok.txt").exists(),
        "the other items have been transferred by the time the error UI is closed"
    );
}

/// What a **move** that merges into an existing folder reports (#3446): a folder that the destination
/// does not have arrives in one event (`COPYENGINE_S_DONT_PROCESS_CHILDREN`), a merged one does not,
/// and to another volume every item has an event. A diagnostic without assertions; the jobs are tested in
/// `merge_tag_tests`.
#[test]
#[ignore]
fn probe_move_merge_events() {
    let _com = ComScope::new();
    for (volume, keep_newer, lock) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (false, false, true),
        (true, false, true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let put = |rel: &str, text: &str, age: u64| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(
                    std::time::SystemTime::now() - std::time::Duration::from_secs(age * 86400),
                )
                .unwrap();
        };
        for rel in [
            r"s\F\a.txt",
            r"s\F\new.txt",
            r"s\F\sub\deep\m.txt",
            r"s\F\sub\locked.txt",
            r"s\F\box\n.txt",
            r"s\F\box\in\x.txt",
            r"s\F\mt\a.txt",
            r"s\G\g\g.txt",
        ] {
            put(rel, "sent", 5);
        }
        std::fs::create_dir_all(root.join(r"s\F\void")).unwrap();
        put(r"d\F\a.txt", "kept", 1);
        put(r"d\F\mt\a.txt", "kept", 1);
        put(r"d\F\BOX\other.txt", "kept", 1);
        let mut dest = root.join("d");
        if volume {
            let t = dest.to_str().unwrap().to_string();
            let (drive, rest) = t.split_once(":\\").unwrap();
            dest = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
        }
        let held = lock.then(|| {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(root.join(r"s\F\sub\locked.txt"))
                .unwrap()
        });
        let mut flags = FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI;
        if keep_newer {
            flags |= FOFX_KEEPNEWERFILE;
        }
        let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        let result = unsafe {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).unwrap();
            op.SetOperationFlags(flags).unwrap();
            let sink: IFileOperationProgressSink = RecordingSink {
                events: events.clone(),
            }
            .into();
            let cookie = op.Advise(&sink).unwrap();
            let dst = shell_item(&dest);
            for src in [r"s\F", r"s\G"] {
                op.MoveItem(&shell_item(&root.join(src)), &dst, None, None)
                    .unwrap();
            }
            let r = op.PerformOperations();
            let _ = op.Unadvise(cookie);
            r
        };
        drop(held);
        println!("\n=== volume={volume} keep_newer={keep_newer} lock={lock} {result:?}");
        let strip = |t: &str| {
            t.rsplit_once(root.file_name().unwrap().to_str().unwrap())
                .map_or(t.to_string(), |(_, r)| r.to_string())
        };
        for e in events.lock().unwrap().iter() {
            println!("  {:08X} {} -> {}", e.hr, strip(&e.src), strip(&e.newly));
        }
        println!("  left: F={} ", root.join(r"s\F").exists());
    }
}
