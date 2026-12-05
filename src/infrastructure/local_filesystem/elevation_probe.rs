//! A live verification that measures, when a non-elevated process writes to "a place only an
//! administrator can write", **what each route returns and what UI the shell shows** (#1450.
//! `#[ignore]`, not a CI target).
//!
//! # Sandbox
//!
//! It does not use `C:\Program Files` directly, because it would break the real thing if the
//! setup turned out to let elevation pass silently. Instead it narrows the DACL of a temporary
//! folder to `Administrators:F / SYSTEM:F / Users:RX` — an administrator with a split token has
//! `Administrators` as deny-only and cannot write, but can write once elevated, the same
//! relationship as `Program Files`. The owner stays the process itself, so the DACL can be
//! restored with WRITE_DAC.
//!
//! # Observation
//!
//! A watcher thread picks up the visible top-level windows of this process, records the title
//! and the text of the children, and then posts `WM_CLOSE` (= cancel). **It does not push
//! forward, so UAC should not appear** — if it appears, that itself is a fact to record
//! (closed with "No").
//!
//! Run:
//!
//! ```text
//! cargo test --lib elevation_probe -- --ignored --nocapture --test-threads=1
//! ```

use crate::infrastructure::com_scope::ComScope;
use crate::infrastructure::local_filesystem::{crud, link, transfer};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetClassNameW, GetDlgCtrlID, GetWindowTextW,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
use windows::core::{BOOL, PCWSTR};

/// A sandbox only an administrator can write. Drop restores the DACL and removes it.
struct Sandbox {
    /// Fields are dropped in declaration order, so it is placed before `_tmp` to restore the
    /// DACL first.
    _acl_reset: AclReset,
    _tmp: tempfile::TempDir,
    /// The writable side (used as the move source / copy source).
    open: PathBuf,
    /// The side only an administrator can write.
    locked: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();
        let open = root.join("open");
        let locked = root.join("locked");
        std::fs::create_dir(&open).unwrap();
        std::fs::create_dir(&locked).unwrap();
        for n in ["a.txt", "b.txt", "c.txt"] {
            std::fs::write(open.join(n), b"src").unwrap();
            std::fs::write(locked.join(n), b"locked").unwrap();
        }
        std::fs::create_dir(locked.join("folder")).unwrap();
        std::fs::write(locked.join("folder").join("child.txt"), b"child").unwrap();

        let out = Command::new("icacls")
            .arg(&locked)
            .args([
                "/inheritance:r",
                "/grant:r",
                "*S-1-5-32-544:(OI)(CI)F",
                "*S-1-5-18:(OI)(CI)F",
                "*S-1-5-32-545:(OI)(CI)RX",
            ])
            .output()
            .expect("icacls");
        // Create it before the assertion below, so the DACL is restored even if that panics.
        let acl_reset = AclReset(locked.clone());
        assert!(out.status.success(), "icacls: {:?}", out);
        // First confirm that it really cannot be written (if it could, the measurements that
        // follow are meaningless).
        let probe = std::fs::write(locked.join("probe.txt"), b"x");
        assert!(
            probe.is_err(),
            "the sandbox is writable (running elevated?)"
        );
        Self {
            _acl_reset: acl_reset,
            _tmp: tmp,
            open,
            locked,
        }
    }
}

/// Restores the narrowed DACL on Drop (so the `TempDir` can be removed even after a panic).
struct AclReset(PathBuf);

impl Drop for AclReset {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .arg(&self.0)
            .args(["/reset", "/T", "/C", "/Q"])
            .output();
    }
}

/// Removes the read-only attribute under a folder on Drop (so the `TempDir` can be removed even
/// after a panic). It holds the folder rather than a file, so that items renamed afterwards are
/// picked up too.
struct ReadonlyReset(PathBuf);

impl Drop for ReadonlyReset {
    fn drop(&mut self) {
        let _ = Command::new("attrib")
            .args(["-r", "/s"])
            .arg(self.0.join("*"))
            .output();
    }
}

/// One observed window.
#[derive(Debug, Clone)]
struct SeenWindow {
    class: String,
    title: String,
    children: Vec<String>,
    /// `GW_OWNER` (#2346. Whether the confirmation dialog is attached to the caller's window).
    owner: isize,
}

/// The title of the window excluded from observation and operation (the owner window of
/// #2346).
const OWNER_WINDOW_TITLE: &str = "nf-probe-owner";

fn text_of(h: HWND) -> (String, String) {
    let mut cls = [0u16; 128];
    let mut txt = [0u16; 1024];
    // SAFETY: fixed-length buffers are passed only for the duration of the call.
    let (cl, tl) = unsafe { (GetClassNameW(h, &mut cls), GetWindowTextW(h, &mut txt)) };
    (
        String::from_utf16_lossy(&cls[..cl.max(0) as usize]),
        String::from_utf16_lossy(&txt[..tl.max(0) as usize]),
    )
}

fn children_of(h: HWND) -> Vec<String> {
    let mut out = Vec::new();
    let mut prev: Option<HWND> = None;
    for _ in 0..128 {
        // SAFETY: `h` is a valid window and `prev` is the previous child.
        match unsafe { FindWindowExW(Some(h), prev, PCWSTR::null(), PCWSTR::null()) } {
            Ok(c) if !c.is_invalid() => {
                let (cls, txt) = text_of(c);
                // SAFETY: `c` is a valid child window.
                let id = unsafe { GetDlgCtrlID(c) };
                if !txt.is_empty() {
                    out.push(format!("[{id} {cls}] {txt}"));
                }
                // Look at the children of the children (DirectUI and the like) one level only.
                for g in children_of_shallow(c) {
                    out.push(format!("  {g}"));
                }
                prev = Some(c);
            }
            _ => break,
        }
    }
    out
}

fn children_of_shallow(h: HWND) -> Vec<String> {
    let mut out = Vec::new();
    let mut prev: Option<HWND> = None;
    for _ in 0..64 {
        // SAFETY: same as above.
        match unsafe { FindWindowExW(Some(h), prev, PCWSTR::null(), PCWSTR::null()) } {
            Ok(c) if !c.is_invalid() => {
                let (cls, txt) = text_of(c);
                if !txt.is_empty() {
                    out.push(format!("[{cls}] {txt}"));
                }
                prev = Some(c);
            }
            _ => break,
        }
    }
    out
}

struct EnumCtx {
    pid: u32,
    found: Vec<HWND>,
}

unsafe extern "system" fn enum_proc(h: HWND, lp: LPARAM) -> BOOL {
    // SAFETY: `lp` is the exclusive reference to the `EnumCtx` that `watch` passed.
    let ctx = unsafe { &mut *(lp.0 as *mut EnumCtx) };
    let mut pid = 0u32;
    // SAFETY: `h` is a valid window being enumerated.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    // SAFETY: same as above.
    if pid == ctx.pid && unsafe { IsWindowVisible(h) }.as_bool() {
        ctx.found.push(h);
    }
    BOOL(1)
}

/// Runs `op` on another thread, and records and closes the windows of this process that appear
/// in the meantime.
fn observe<T: Send + 'static>(
    label: &str,
    op: impl FnOnce() -> T + Send + 'static,
) -> (T, Vec<SeenWindow>) {
    let done = Arc::new(AtomicBool::new(false));
    let seen: Arc<Mutex<Vec<SeenWindow>>> = Arc::default();
    let watcher = {
        let done = done.clone();
        let seen = seen.clone();
        std::thread::spawn(move || {
            let pid = std::process::id();
            let mut closed: Vec<isize> = Vec::new();
            while !done.load(Ordering::SeqCst) {
                let mut ctx = EnumCtx {
                    pid,
                    found: Vec::new(),
                };
                // SAFETY: the callback is called synchronously, and `ctx` is alive during it.
                unsafe {
                    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
                }
                for h in ctx.found {
                    if closed.contains(&(h.0 as isize)) {
                        continue;
                    }
                    // Wait a little until the text is filled in.
                    std::thread::sleep(Duration::from_millis(700));
                    let (class, title) = text_of(h);
                    if title == OWNER_WINDOW_TITLE {
                        closed.push(h.0 as isize);
                        continue;
                    }
                    let children = children_of(h);
                    // SAFETY: `h` is a window obtained by the enumeration. If invalid, null is
                    // returned.
                    let owner = unsafe {
                        windows::Win32::UI::WindowsAndMessaging::GetWindow(
                            h,
                            windows::Win32::UI::WindowsAndMessaging::GW_OWNER,
                        )
                    }
                    .map(|o| o.0 as isize)
                    .unwrap_or(0);
                    seen.lock().unwrap().push(SeenWindow {
                        class,
                        title,
                        children,
                        owner,
                    });
                    closed.push(h.0 as isize);
                    // SAFETY: it comes from outside the modal loop, so Post.
                    unsafe {
                        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        op()
    });
    let started = std::time::Instant::now();
    while !worker.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "{label}: does not finish within 120 seconds"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let r = worker.join().expect("worker");
    done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    let windows = seen.lock().unwrap().clone();
    (r, windows)
}

fn report<T: std::fmt::Debug>(label: &str, r: &T, windows: &[SeenWindow], sb: &Sandbox) {
    println!("\n=== {label} ===");
    println!("  result: {r:?}");
    if windows.is_empty() {
        println!("  windows: none");
    }
    for w in windows {
        println!(
            "  window: class={:?} title={:?} owner=0x{:X}",
            w.class, w.title, w.owner
        );
        for c in &w.children {
            println!("    {c}");
        }
    }
    let mut names: Vec<String> = std::fs::read_dir(&sb.locked)
        .map(|it| {
            it.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    println!("  contents of locked: {names:?}");
}

fn owner() -> Option<isize> {
    None
}

#[test]
#[ignore = "live verification that drives the real FS and the shell (#1450)"]
fn probe_elevation_routes() {
    let _com = ComScope::new();
    let sb = Sandbox::new();

    // --- shell route ---
    let (src, dst) = (vec![sb.open.join("a.txt")], sb.locked.clone());
    let (r, w) = observe("copy 1 item (default)", move || {
        transfer::copy_items(
            &src,
            &dst,
            owner(),
            None,
            None,
            transfer::ConflictHandling::ASK,
        )
    });
    report("copy 1 (default FOF_ALLOWUNDO|FOF_SILENT)", &r, &w, &sb);

    let (src, dst) = (
        vec![
            sb.open.join("a.txt"),
            sb.open.join("b.txt"),
            sb.open.join("c.txt"),
        ],
        sb.locked.join("folder"),
    );
    let (r, w) = observe("copy 3 items (default)", move || {
        transfer::copy_items(
            &src,
            &dst,
            owner(),
            None,
            None,
            transfer::ConflictHandling::ASK,
        )
    });
    report("copy 3 items (default)", &r, &w, &sb);

    let (src, dst) = (vec![sb.open.join("a.txt")], sb.locked.join("folder"));
    let (r, w) = observe("copy 1 item (unattended)", move || {
        transfer::copy_items(
            &src,
            &dst,
            owner(),
            None,
            None,
            transfer::ConflictHandling::unattended(
                crate::domain::job_ui::UnattendedPolicy::Overwrite,
            ),
        )
    });
    report("copy 1 item (unattended FOF_NOERRORUI)", &r, &w, &sb);

    let (src, dst) = (vec![sb.locked.join("b.txt")], sb.open.clone());
    let (r, w) = observe("move locked→open", move || {
        transfer::move_items(
            &src,
            &dst,
            owner(),
            None,
            None,
            transfer::ConflictHandling::ASK,
        )
    });
    report("move locked→open (source deletion refused)", &r, &w, &sb);

    let src = sb.locked.join("c.txt");
    let (r, w) = observe("duplicate", move || {
        transfer::duplicate_item(&src, "c - dup.txt", owner(), None)
    });
    report("duplicate (same-parent copy, new name)", &r, &w, &sb);

    let target = sb.locked.join("a.txt");
    let (r, w) = observe("rename", move || {
        crud::rename(&target, "renamed.txt", owner())
    });
    report(
        "rename (FOF_ALLOWUNDO|FOF_RENAMEONCOLLISION|FOF_SILENT)",
        &r,
        &w,
        &sb,
    );

    let paths = vec![sb.locked.join("a.txt")];
    let (r, w) = observe("delete trash", move || {
        crud::delete_items(&paths, owner(), None, None).map(|v| v.len())
    });
    report("delete Recycle Bin (with FOF_NOERRORUI)", &r, &w, &sb);

    let paths = vec![sb.locked.join("a.txt"), sb.locked.join("folder")];
    let (r, w) = observe("delete permanent", move || {
        crud::delete_items_permanently(&paths, owner(), None, None)
    });
    report("delete permanent 2 items", &r, &w, &sb);

    // --- routes that do not go through the shell ---
    let p = sb.locked.join("newdir");
    let (r, w) = observe("create_dir", move || crud::create_dir(&p, owner()));
    report("create_dir (std::fs)", &r, &w, &sb);

    let p = sb.locked.clone();
    let (r, w) = observe("create_file", move || {
        crud::create_file(&p, "new.txt", owner())
    });
    report("create_file", &r, &w, &sb);

    let p = sb.locked.join("a.txt");
    let (r, w) = observe("set_attributes", move || {
        crud::set_attributes(&p, 0x1 /* READONLY */)
    });
    report("set_attributes", &r, &w, &sb);

    let (d, t) = (sb.locked.clone(), sb.open.clone());
    let (r, w) = observe("junction", move || {
        link::create_link(&d, "jn", &t, crate::domain::link::LinkKind::Junction)
    });
    report("create_link junction", &r, &w, &sb);

    // --- the same routes through `LocalFileSystem` (the form that reaches the user. #2343) ---
    // The `crud` / `link` above give the raw `Io` before mapping. Jobs call this one, and it is
    // mapped to `WriteAccessDenied` at the write site.
    use crate::domain::file_system::WritableFileSystem;
    let fs = crate::infrastructure::local_filesystem::LocalFileSystem::new();
    let results = [
        (
            "create_dir",
            fs.create_dir(&sb.locked, "newdir2", None).map(|_| ()),
        ),
        (
            "create_file",
            fs.create_file(&sb.locked, "new2.txt", None).map(|_| ()),
        ),
        (
            "set_attributes",
            fs.set_attributes(&sb.locked.join("a.txt"), 0x1),
        ),
        (
            "create_link junction",
            fs.create_link(
                &sb.locked,
                "jn2",
                &sb.open,
                crate::domain::link::LinkKind::Junction,
            )
            .map(|_| ()),
        ),
        (
            "open_write",
            fs.open_write(&sb.locked.join("new3.txt"), None, None, None)
                .map(|_| ()),
        ),
    ];
    for (label, r) in results {
        println!("=== LocalFileSystem::{label} ===\n  result: {r:?}");
        assert!(
            matches!(r, Err(crate::domain::error::AppError::WriteAccessDenied(_))),
            "{label} must return WriteAccessDenied: {r:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Phase B: press "Continue" to advance to UAC (the user presses [Yes])
// ---------------------------------------------------------------------------

/// For a window that has "Continue" (id 100), checks "Do this for all items" (id 16663), then
/// presses it and returns the title. A window without "Continue" (progress and the like) is
/// left alone.
fn press_continue(h: HWND) -> Option<String> {
    use windows::Win32::UI::WindowsAndMessaging::{GetDlgItem, SendMessageW, WM_COMMAND};
    const IDCONTINUE: i32 = 100;
    const IDAPPLYALL: i32 = 16663;
    const BM_SETCHECK: u32 = 0x00F1;
    // SAFETY: `h` is a valid window obtained by the enumeration. If missing, Err.
    let cont = unsafe { GetDlgItem(Some(h), IDCONTINUE) }.ok()?;
    if cont.is_invalid() {
        return None;
    }
    // SAFETY: same as above.
    if let Ok(apply) = unsafe { GetDlgItem(Some(h), IDAPPLYALL) }
        && !apply.is_invalid()
    {
        // SAFETY: a synchronous send to a checkbox on another thread. The dialog is pumping
        // messages.
        unsafe {
            SendMessageW(apply, BM_SETCHECK, Some(WPARAM(1)), Some(LPARAM(0)));
        }
    }
    let (_, title) = text_of(h);
    // SAFETY: it comes from outside the modal loop, so Post.
    unsafe {
        let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(IDCONTINUE as usize), LPARAM(0));
    }
    Some(title)
}

/// The list of PIDs of the running consent.exe.
fn consent_pids() -> Vec<u32> {
    let Ok(out) = Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq consent.exe", "/FO", "CSV", "/NH"])
        .output()
    else {
        return vec![];
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split(',').nth(1))
        .filter_map(|p| p.trim_matches('"').parse().ok())
        .collect()
}

/// Runs `op` and counts how many times UAC (consent.exe) appears while pressing "Continue".
fn drive<T: Send + 'static>(
    label: &str,
    op: impl FnOnce() -> T + Send + 'static,
) -> (T, Vec<String>, usize) {
    let done = Arc::new(AtomicBool::new(false));
    let pressed: Arc<Mutex<Vec<String>>> = Arc::default();
    let consents: Arc<Mutex<Vec<u32>>> = Arc::default();
    let watcher = {
        let (done, pressed) = (done.clone(), pressed.clone());
        std::thread::spawn(move || {
            let pid = std::process::id();
            let mut handled: Vec<isize> = Vec::new();
            while !done.load(Ordering::SeqCst) {
                let mut ctx = EnumCtx {
                    pid,
                    found: Vec::new(),
                };
                // SAFETY: the callback is called synchronously, and `ctx` is alive during it.
                unsafe {
                    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
                }
                for h in ctx.found {
                    if handled.contains(&(h.0 as isize)) {
                        continue;
                    }
                    if text_of(h).1 == OWNER_WINDOW_TITLE {
                        handled.push(h.0 as isize);
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                    if let Some(t) = press_continue(h) {
                        pressed.lock().unwrap().push(t);
                        handled.push(h.0 as isize);
                    } else {
                        // Record a window that was not pressed (progress, an unexpected
                        // confirmation) once too — so that what had appeared when it stopped
                        // can be read afterwards.
                        let (class, title) = text_of(h);
                        let line = format!(
                            "(not pressed) class={class:?} title={title:?} {:?}",
                            children_of(h)
                        );
                        let mut p = pressed.lock().unwrap();
                        if !p.contains(&line) {
                            p.push(line);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };
    let uac_watch = {
        let (done, consents) = (done.clone(), consents.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                for p in consent_pids() {
                    let mut c = consents.lock().unwrap();
                    if !c.contains(&p) {
                        c.push(p);
                    }
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        })
    };
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        op()
    });
    let started = std::time::Instant::now();
    while !worker.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(180),
            "{label}: does not finish within 180 seconds. Observed windows: {:#?}",
            pressed.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let r = worker.join().expect("worker");
    done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    uac_watch.join().unwrap();
    let p = pressed.lock().unwrap().clone();
    let n = consents.lock().unwrap().len();
    (r, p, n)
}

fn walk(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(it) = std::fs::read_dir(dir) {
        for e in it.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir() {
                out.push(format!("{n}/"));
                for c in walk(&e.path()) {
                    out.push(format!("{n}/{c}"));
                }
            } else {
                out.push(n);
            }
        }
    }
    out.sort();
    out
}

fn report_b<T: std::fmt::Debug>(label: &str, r: &T, pressed: &[String], uac: usize, sb: &Sandbox) {
    println!("\n=== {label} ===");
    println!("  result: {r:?}");
    println!("  windows where \"Continue\" was pressed: {pressed:?}");
    println!("  appearances of UAC (consent.exe): {uac}");
    println!("  contents of locked: {:?}", walk(&sb.locked));
    println!("  contents of open: {:?}", walk(&sb.open));
}

/// Runs a raw `IFileOperation` once (to try flags that the app's functions do not have).
fn raw_op(
    flags: windows::Win32::UI::Shell::FILEOPERATION_FLAGS,
    queue: impl FnOnce(&windows::Win32::UI::Shell::IFileOperation),
) -> (windows::core::Result<()>, bool) {
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{FileOperation, IFileOperation};
    // SAFETY: COM is already initialized by the caller. It completes within the same thread.
    unsafe {
        let op: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL).expect("IFileOperation");
        op.SetOperationFlags(flags).expect("SetOperationFlags");
        queue(&op);
        let r = op.PerformOperations();
        let aborted = op
            .GetAnyOperationsAborted()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        (r, aborted)
    }
}

fn item(path: &std::path::Path) -> windows::Win32::UI::Shell::IShellItem {
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName};
    let wide = crate::infrastructure::process_launch::to_wide(path.as_os_str());
    // SAFETY: `wide` is null-terminated.
    unsafe {
        SHCreateItemFromParsingName::<
            PCWSTR,
            Option<&windows::Win32::System::Com::IBindCtx>,
            IShellItem,
        >(PCWSTR(wide.as_ptr()), None)
        .expect("item")
    }
}

/// A live verification that **assumes the user presses [Yes] every time UAC appears**.
#[test]
#[ignore = "live verification where the user presses [Yes] on UAC (#1450)"]
fn probe_elevation_continue() {
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_REQUIREELEVATION,
    };
    let _com = ComScope::new();
    let sb = Sandbox::new();

    // B1: copy of 3 items. Check "Do this for all items" and press "Continue" → how many times
    // does UAC appear?
    let (src, dst) = (
        vec![
            sb.open.join("a.txt"),
            sb.open.join("b.txt"),
            sb.open.join("c.txt"),
        ],
        sb.locked.join("folder"),
    );
    let (r, p, n) = drive("B1", move || {
        transfer::copy_items(
            &src,
            &dst,
            owner(),
            None,
            None,
            transfer::ConflictHandling::ASK,
        )
    });
    report_b("B1 copy 3 items (default flags)", &r, &p, n, &sb);

    // B2: does a separate job right after (a separate PerformOperations) ask for UAC again?
    let (src, dst) = (vec![sb.open.join("a.txt")], sb.locked.clone());
    let (r, p, n) = drive("B2", move || {
        transfer::copy_items(
            &src,
            &dst,
            owner(),
            None,
            None,
            transfer::ConflictHandling::PREAPPROVED,
        )
    });
    report_b(
        "B2 separate job right after, copy 1 item (overwrite pre-approved)",
        &r,
        &p,
        n,
        &sb,
    );

    // B3: rename.
    let target = sb.locked.join("b.txt");
    let (r, p, n) = drive("B3", move || {
        crud::rename(&target, "b-renamed.txt", owner())
    });
    report_b("B3 rename", &r, &p, n, &sb);

    // B4: duplicate (copy to a temporary name with the shell → rename with MoveFileExW).
    let src = sb.locked.join("c.txt");
    let (r, p, n) = drive("B4", move || {
        transfer::duplicate_item(&src, "c - dup.txt", owner(), None)
    });
    report_b("B4 duplicate", &r, &p, n, &sb);

    // B5: does FOFX_REQUIREELEVATION skip the preliminary dialog?
    let (s, d) = (sb.open.join("b.txt"), sb.locked.clone());
    let (r, p, n) = drive("B5", move || {
        raw_op(FOF_ALLOWUNDO | FOF_SILENT | FOFX_REQUIREELEVATION, |op| {
            // SAFETY: passes live IShellItems.
            unsafe { op.CopyItem(&item(&s), &item(&d), None, None) }.unwrap();
        })
    });
    report_b("B5 raw copy + FOFX_REQUIREELEVATION", &r, &p, n, &sb);

    // B6: does adding FOFX_REQUIREELEVATION to a delete (with the same FOF_NOERRORUI as the
    // app) elevate?
    let t = sb.locked.join("folder").join("child.txt");
    let (r, p, n) = drive("B6", move || {
        raw_op(
            FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOFX_REQUIREELEVATION,
            |op| {
                // SAFETY: same as above.
                unsafe { op.DeleteItem(&item(&t), None) }.unwrap();
            },
        )
    });
    report_b(
        "B6 raw permanent deletion + FOF_NOERRORUI + FOFX_REQUIREELEVATION",
        &r,
        &p,
        n,
        &sb,
    );
}

/// Whether **the app's delete (2 passes)** completes with "Continue" + one UAC (#1450
/// self-review M5). B6 of `probe_elevation_continue` is a raw operation and does not go through
/// the app's route. Assumes the user presses [Yes] every time UAC appears.
#[test]
#[ignore = "live verification where the user presses [Yes] on UAC (#1450)"]
fn probe_elevation_app_delete() {
    let _com = ComScope::new();
    let sb = Sandbox::new();

    // C1: permanent deletion of 2 items (a file, and a folder with contents under it).
    let paths = vec![sb.locked.join("a.txt"), sb.locked.join("folder")];
    let (r, p, n) = drive("C1", move || {
        crud::delete_items_permanently(&paths, owner(), None, None)
    });
    report_b("C1 the app's permanent deletion of 2 items", &r, &p, n, &sb);

    // C2: sending 2 items to the Recycle Bin. Is the capture (the material for Undo) returned?
    let paths = vec![sb.locked.join("b.txt"), sb.locked.join("c.txt")];
    let (r, p, n) = drive("C2", move || {
        crud::delete_items(&paths, owner(), None, None)
            .map(|v| v.iter().map(|t| format!("{:?}", t)).collect::<Vec<_>>())
    });
    report_b("C2 app Recycle Bin send ×2 (shows capture)", &r, &p, n, &sb);
}

/// A sink that records only the `hr` of the delete Post events.
#[windows::core::implement(windows::Win32::UI::Shell::IFileOperationProgressSink)]
struct DeleteHrSink {
    hrs: Arc<Mutex<Vec<(String, u32)>>>,
}

#[allow(non_snake_case)]
impl windows::Win32::UI::Shell::IFileOperationProgressSink_Impl for DeleteHrSink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hr: windows::core::HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
        _hr: windows::core::HRESULT,
        _new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
        _hr: windows::core::HRESULT,
        _new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
        _hr: windows::core::HRESULT,
        _new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _f: u32,
        i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        hr: windows::core::HRESULT,
        _new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        use windows::Win32::UI::Shell::SIGDN_NORMALDISPLAY;
        let name = i
            .ok()
            .ok()
            .and_then(|it| unsafe { it.GetDisplayName(SIGDN_NORMALDISPLAY) }.ok())
            .map(|p| unsafe { p.to_string() }.unwrap_or_default())
            .unwrap_or_default();
        self.hrs.lock().unwrap().push((name, hr.0 as u32));
        Ok(())
    }
    fn PreNewItem(
        &self,
        _f: u32,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _f: u32,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
        _t: &PCWSTR,
        _a: u32,
        _hr: windows::core::HRESULT,
        _new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _t: u32, _s: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// With the app's delete flags (with `FOF_NOERRORUI`), **which hr** an access-denied item
/// arrives with. Material for deciding whether it can be told apart from in use (sharing
/// violation). UAC does not appear.
#[test]
#[ignore = "live verification that drives the real FS and the shell (#1450)"]
fn probe_delete_access_denied_hr() {
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, IFileOperationProgressSink,
    };
    let _com = ComScope::new();
    let sb = Sandbox::new();
    for (label, extra) in [("bin", FOF_ALLOWUNDO), ("permanent", Default::default())] {
        let hrs: Arc<Mutex<Vec<(String, u32)>>> = Arc::default();
        let sink: IFileOperationProgressSink = DeleteHrSink { hrs: hrs.clone() }.into();
        let (a, f) = (sb.locked.join("a.txt"), sb.locked.join("folder"));
        let (r, aborted) = raw_op(
            FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | extra,
            |op| {
                // SAFETY: passes live IShellItems and the sink.
                unsafe {
                    let _ = op.Advise(&sink);
                    op.DeleteItem(&item(&a), None).unwrap();
                    op.DeleteItem(&item(&f), None).unwrap();
                }
            },
        );
        println!("\n=== delete {label} ===");
        println!("  PerformOperations = {r:?} aborted = {aborted}");
        for (n, hr) in hrs.lock().unwrap().iter() {
            println!("  {n}: hr=0x{hr:08X}");
        }
    }
}

/// That an item for which [Skip] was chosen at the elevation confirmation is **not counted in
/// the delete results** (PR#2349 review P2). Skipping does not elevate, so UAC does not appear.
#[test]
#[ignore = "live verification that drives the real FS and the shell (#1450)"]
fn probe_delete_skip_is_not_counted() {
    use windows::Win32::UI::WindowsAndMessaging::WM_COMMAND;
    const IDSKIP: usize = 7;
    let _com = ComScope::new();
    let sb = Sandbox::new();
    for (label, permanent) in [("Recycle Bin", false), ("permanent", true)] {
        let paths = vec![sb.locked.join("a.txt"), sb.locked.join("folder")];
        let done = Arc::new(AtomicBool::new(false));
        let skipped = Arc::new(Mutex::new(0usize));
        let watcher = {
            let (done, skipped) = (done.clone(), skipped.clone());
            std::thread::spawn(move || {
                let mut handled: Vec<isize> = Vec::new();
                while !done.load(Ordering::SeqCst) {
                    let mut ctx = EnumCtx {
                        pid: std::process::id(),
                        found: Vec::new(),
                    };
                    // SAFETY: the callback is called synchronously, and `ctx` is alive during it.
                    unsafe {
                        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
                    }
                    for h in ctx.found {
                        if handled.contains(&(h.0 as isize)) {
                            continue;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                        if children_of(h).iter().any(|c| c.starts_with("[7 ")) {
                            // SAFETY: it comes from outside the modal loop, so Post.
                            unsafe {
                                let _ =
                                    PostMessageW(Some(h), WM_COMMAND, WPARAM(IDSKIP), LPARAM(0));
                            }
                            *skipped.lock().unwrap() += 1;
                            handled.push(h.0 as isize);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            })
        };
        let (outcome, result) = if permanent {
            crud::delete_items_permanently_partial(&paths, None, None, None)
        } else {
            crud::delete_items_partial(&paths, None, None, None)
        };
        done.store(true, Ordering::SeqCst);
        watcher.join().unwrap();
        let n = *skipped.lock().unwrap();
        println!("\n=== skip {label} ===");
        println!("  result: {result:?}");
        println!("  times [Skip] was pressed: {n}");
        println!(
            "  deleted={:?} deleted_any={} trashed={}",
            outcome.deleted,
            outcome.deleted_any,
            outcome.trashed.len()
        );
        println!("  contents of locked: {:?}", walk(&sb.locked));
        assert!(n >= 1, "{label}: the elevation confirmation did not appear");
        assert!(
            outcome.deleted.is_empty(),
            "{label}: a skipped item was counted in the results"
        );
        assert!(
            !outcome.deleted_any,
            "{label}: deleted_any although nothing was deleted"
        );
        assert!(sb.locked.join("a.txt").exists() && sb.locked.join("folder").exists());
    }
}

// ---------------------------------------------------------------------------
// #2346: the confirmation of a batch rename and the number of UAC prompts
// ---------------------------------------------------------------------------

/// A visible top-level window to pass as the owner (owned by the calling thread). It is
/// excluded from observation and operation by the title [`OWNER_WINDOW_TITLE`].
fn owner_window() -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::{
        CW_USEDEFAULT, CreateWindowExW, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    let class = crate::infrastructure::process_launch::to_wide(std::ffi::OsStr::new("STATIC"));
    let title =
        crate::infrastructure::process_launch::to_wide(std::ffi::OsStr::new(OWNER_WINDOW_TITLE));
    // SAFETY: it only creates a window of the default class STATIC. The strings are
    // null-terminated and alive during the call.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            400,
            200,
            None,
            None,
            None,
            None,
        )
        .expect("owner window")
    }
}

/// Queues `renames` **together** on a raw `IFileOperation` and runs them in one go (the same
/// flags as the app's rename).
fn raw_rename_batch(
    renames: &[(PathBuf, &'static str)],
    owner: Option<HWND>,
) -> (windows::core::Result<()>, bool) {
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_RENAMEONCOLLISION, FOF_SILENT, FileOperation, IFileOperation,
    };
    // SAFETY: COM is already initialized by the caller. It completes within the same thread.
    unsafe {
        let op: IFileOperation =
            CoCreateInstance(&FileOperation, None, CLSCTX_ALL).expect("IFileOperation");
        if let Some(h) = owner {
            op.SetOwnerWindow(h).expect("SetOwnerWindow");
        }
        op.SetOperationFlags(FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION | FOF_SILENT)
            .expect("SetOperationFlags");
        for (p, n) in renames {
            let name = crate::infrastructure::process_launch::to_wide(std::ffi::OsStr::new(n));
            op.RenameItem(&item(p), PCWSTR(name.as_ptr()), None)
                .expect("RenameItem");
        }
        let r = op.PerformOperations();
        let aborted = op
            .GetAnyOperationsAborted()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        (r, aborted)
    }
}

/// Observes only the confirmations and closes them (UAC does not appear).
/// - P1: if the shell rename is called **per item**, as in the current batch rename, how many
///   confirmations appear? (The app stops at the first cancel, so here it continues even on
///   failure in order to count them.)
/// - P2: if 3 items are queued in **one operation**, how many confirmations appear, is the
///   owner attached, and is there "Do this for all items"?
#[test]
#[ignore = "live verification that drives the real FS and the shell (#2346)"]
fn probe_batch_rename_confirms() {
    let _com = ComScope::new();
    let sb = Sandbox::new();

    let targets = vec![
        (sb.locked.join("a.txt"), "a2.txt"),
        (sb.locked.join("b.txt"), "b2.txt"),
        (sb.locked.join("c.txt"), "c2.txt"),
    ];

    let t = targets.clone();
    let (r, w) = observe("P1", move || {
        t.iter()
            .map(|(p, n)| crud::rename(p, n, owner()).map_err(|e| format!("{e:?}")))
            .collect::<Vec<_>>()
    });
    report("P1 per-item rename × 3 (no owner)", &r, &w, &sb);

    let (r, w) = observe("P2", move || {
        let h = owner_window();
        let r = raw_rename_batch(&targets, Some(h));
        (r, format!("owner=0x{:X}", h.0 as isize))
    });
    report("P2 RenameItem × 3 in 1 operation (owner)", &r, &w, &sb);
}

/// A live verification that **assumes the user presses [Yes] once on UAC**.
/// P3: queue 3 items in one operation; with "Do this for all items" + "Continue", how many
/// times does UAC appear, and how many items are renamed?
#[test]
#[ignore = "live verification where the user presses [Yes] on UAC (#2346)"]
fn probe_batch_rename_continue() {
    let _com = ComScope::new();
    let sb = Sandbox::new();
    let targets = vec![
        (sb.locked.join("a.txt"), "a2.txt"),
        (sb.locked.join("b.txt"), "b2.txt"),
        (sb.locked.join("c.txt"), "c2.txt"),
    ];
    let (r, p, n) = drive("P3", move || {
        let h = owner_window();
        raw_rename_batch(&targets, Some(h))
    });
    report_b("P3 RenameItem × 3 in 1 op → Continue", &r, &p, n, &sb);
}

fn items_of(targets: &[(PathBuf, &str)]) -> Vec<(PathBuf, String)> {
    targets
        .iter()
        .map(|(p, n)| (p.clone(), n.to_string()))
        .collect()
}

/// Presses the child button whose title starts with `prefix` (does nothing if not found).
/// Returns the text of the window it pressed.
fn press_button(h: HWND, prefix: &str) -> Option<Vec<String>> {
    use windows::Win32::UI::WindowsAndMessaging::WM_COMMAND;
    let mut prev: Option<HWND> = None;
    for _ in 0..128 {
        // SAFETY: `h` is a window obtained by the enumeration and `prev` is the previous child.
        let c = match unsafe { FindWindowExW(Some(h), prev, PCWSTR::null(), PCWSTR::null()) } {
            Ok(c) if !c.is_invalid() => c,
            _ => return None,
        };
        let (_, txt) = text_of(c);
        if txt.starts_with(prefix) {
            let texts = children_of(h);
            // SAFETY: `c` is a valid child window. It comes from outside the modal loop, so Post.
            unsafe {
                let id = GetDlgCtrlID(c);
                let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(id as usize), LPARAM(0));
            }
            return Some(texts);
        }
        prev = Some(c);
    }
    None
}

/// Runs `op` and keeps pressing "`button`…" on the confirmations that appear (used where UAC is
/// assumed not to appear).
fn drive_button<T: Send + 'static>(
    label: &str,
    button: &'static str,
    op: impl FnOnce() -> T + Send + 'static,
) -> (T, Vec<Vec<String>>) {
    let done = Arc::new(AtomicBool::new(false));
    let pressed: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let watcher = {
        let (done, pressed) = (done.clone(), pressed.clone());
        std::thread::spawn(move || {
            let pid = std::process::id();
            let mut handled: Vec<isize> = Vec::new();
            while !done.load(Ordering::SeqCst) {
                let mut ctx = EnumCtx {
                    pid,
                    found: Vec::new(),
                };
                // SAFETY: the callback is called synchronously, and `ctx` is alive during it.
                unsafe {
                    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
                }
                for h in ctx.found {
                    if handled.contains(&(h.0 as isize)) || text_of(h).1 == OWNER_WINDOW_TITLE {
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(700));
                    if let Some(t) = press_button(h, button) {
                        pressed.lock().unwrap().push(t);
                        handled.push(h.0 as isize);
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        op()
    });
    let started = std::time::Instant::now();
    while !worker.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "{label}: does not finish within 120 seconds"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let r = worker.join().expect("worker");
    done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    let p = pressed.lock().unwrap().clone();
    (r, p)
}

/// The app's route (`crud::rename_batch`). UAC does not appear.
/// - A: 3 items in a protected location. How many confirmations appear, and is the owner
///   attached (closing = cancel)?
/// - B: 3 items in an ordinary folder with the 2nd held open exclusively. When [Skip] is pressed
///   on the shell's confirmation, does the rest continue, are the skipped ones kept out of
///   `renamed`, and what is the error?
#[test]
#[ignore = "live verification that drives the real FS and the shell (#2346)"]
fn probe_app_batch_rename() {
    use std::os::windows::fs::OpenOptionsExt;
    let _com = ComScope::new();
    let sb = Sandbox::new();

    let items = items_of(&[
        (sb.locked.join("a.txt"), "a2.txt"),
        (sb.locked.join("b.txt"), "b2.txt"),
        (sb.locked.join("c.txt"), "c2.txt"),
    ]);
    let (r, w) = observe("A", move || {
        let h = owner_window();
        let out = crud::rename_batch(
            &items,
            crate::domain::file_system::RenameIntent::NewName,
            Some(h.0 as isize),
            None,
            None,
        );
        (out, format!("owner=0x{:X}", h.0 as isize))
    });
    report(
        "A the app's rename_batch × 3 (protected, with owner, canceled)",
        &r,
        &w,
        &sb,
    );

    let open = sb.open.clone();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(open.join("b.txt"))
        .expect("open exclusively");
    let items = items_of(&[
        (open.join("a.txt"), "a2.txt"),
        (open.join("b.txt"), "b2.txt"),
        (open.join("c.txt"), "c2.txt"),
    ]);
    let (r, pressed) = drive_button("B", "スキップ", move || {
        let h = owner_window();
        crud::rename_batch(
            &items,
            crate::domain::file_system::RenameIntent::NewName,
            Some(h.0 as isize),
            None,
            None,
        )
    });
    drop(held);
    println!("\n=== B skip 1 item in use ===");
    println!("  result: {r:?}");
    for p in &pressed {
        println!("  pressed window: {p:?}");
    }
    println!("  contents of open: {:?}", walk(&sb.open));

    // D: what is returned when an item in use is skipped in a standalone rename
    // (`crud::rename`)?
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(open.join("b.txt"))
        .expect("open exclusively");
    let target = open.join("b.txt");
    let (r, w) = observe("D", move || {
        crud::rename(&target, "b3.txt", None).map_err(|e| format!("{e:?}"))
    });
    drop(held);
    report(
        "D an item in use in a standalone rename (records and closes the windows that appeared)",
        &r,
        &w,
        &sb,
    );
    println!("  contents of open: {:?}", walk(&sb.open));

    // E: what is returned when [Skip] is pressed on the confirmation for a protected location in
    // a standalone rename (UAC does not appear).
    let target = sb.locked.join("a.txt");
    let (r, pressed) = drive_button("E", "スキップ", move || {
        crud::rename(&target, "a3.txt", None).map_err(|e| format!("{e:?}"))
    });
    println!("\n=== E skip the confirmation in a standalone rename (protected) ===");
    println!("  result: {r:?} (pressed windows: {})", pressed.len());
    println!("  contents of locked: {:?}", walk(&sb.locked));
    let items = items_of(&[(sb.locked.join("a.txt"), "a3.txt")]);
    let (r, pressed) = drive_button("E2", "スキップ", move || {
        crud::rename_batch(
            &items,
            crate::domain::file_system::RenameIntent::NewName,
            None,
            None,
            None,
        )
    });
    println!("\n=== E2 skip the confirmation in rename_batch of 1 item (protected) ===");
    println!("  result: {r:?} (pressed windows: {})", pressed.len());
}

/// **Assumes the user presses [Yes] once on UAC.** C: the app's `rename_batch` × 3 (protected)
/// → Continue.
#[test]
#[ignore = "live verification where the user presses [Yes] on UAC (#2346)"]
fn probe_app_batch_rename_continue() {
    let _com = ComScope::new();
    let sb = Sandbox::new();
    let items = items_of(&[
        (sb.locked.join("a.txt"), "a2.txt"),
        (sb.locked.join("b.txt"), "b2.txt"),
        (sb.locked.join("c.txt"), "c2.txt"),
    ]);
    let (r, p, n) = drive("C", move || {
        let h = owner_window();
        crud::rename_batch(
            &items,
            crate::domain::file_system::RenameIntent::NewName,
            Some(h.0 as isize),
            None,
            None,
        )
    });
    report_b("C the app's rename_batch × 3 → Continue", &r, &p, n, &sb);
}

/// The set-aside when replacing with a link (#2347).
/// `job_manager::jobs::replace_existing_with_link` sets the existing item aside to
/// `{name}.replaced` before creating the link.
///
/// - The previous set-aside (the shell-routed `crud::rename`) shows a confirmation — pushing
///   forward leads to UAC, and the link creation that follows (a direct API) cannot elevate and
///   is refused (the junction in `probe_elevation_routes`).
/// - The current set-aside (`rename_without_elevation`) returns access denied without showing a
///   single window, and the existing item stays under its original name.
///
/// The confirmation is closed by `observe` (= cancel), so UAC does not appear.
#[test]
#[ignore = "live verification that drives the real FS and the shell (#2347)"]
fn probe_link_replace_backup_does_not_prompt() {
    use crate::domain::file_system::WritableFileSystem;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let _com = ComScope::new();
    let sb = Sandbox::new();

    let target = sb.locked.join("a.txt");
    let (r, w) = observe("set-aside (before: via the shell)", move || {
        crud::rename(&target, "a.txt.replaced", owner())
    });
    report("set-aside (before: crud::rename)", &r, &w, &sb);
    assert!(
        !w.is_empty(),
        "the shell-routed set-aside should show a confirmation: {r:?}"
    );

    let target = sb.locked.join("a.txt");
    let (r, w) = observe("set-aside (now: does not elevate)", move || {
        LocalFileSystem::new().rename_without_elevation(&target, "a.txt.replaced")
    });
    report("set-aside (now: rename_without_elevation)", &r, &w, &sb);
    assert!(w.is_empty(), "must not show a window: {w:?}");
    let err = r.expect_err("cannot rename in a protected location");
    // Up to windows-rs 0.62 an io::Error made from a `windows::core::Error` carried the HRESULT
    // (0x80070005) rather than Win32's 5 (measured); since 0.101 it carries 5. Either form maps
    // to the dedicated message, and what it names is the existing item, not the temporary name
    // of the set-aside (#2343).
    assert!(
        matches!(&err, crate::domain::error::AppError::WriteAccessDenied(p)
            if p.ends_with("a.txt")),
        "access denied must be returned as a WriteAccessDenied naming the existing item: {err:?}"
    );
    assert!(
        sb.locked.join("a.txt").exists(),
        "the existing item stays under its original name"
    );
    assert!(!sb.locked.join("a.txt.replaced").exists());
}

/// Measures whether there is a condition under which step 3 of replacing with a link (deleting
/// the set-aside) and its rollback (permanent deletion of the created link) **both** fail
/// (#2362).
///
/// - A: the existing item is read-only
/// - B: the parent has an ACL that "allows create but not delete" (a dropbox), with an explicit F
///   on the existing item only
/// - C: A + B
/// - D: the existing item stays open with FILE_SHARE_DELETE
///
/// The steps call directly the same APIs as `replace_existing_with_link`
/// (`rename_without_elevation` → `create_link` → `delete_items_permanently`). If a window
/// appears, `observe` closes it (= cancel).
///
/// In #2368 the delete for replacement moved to a permanent deletion that does not elevate, so
/// the `delete_items_permanently` of 3 and 4 is kept as a **control for the old route** (an
/// elevation confirmation appears at 4 of B / C / E). The current route is measured by
/// [`probe_link_replace_deletes_do_not_prompt`].
#[test]
#[ignore = "live verification that drives the real FS and the shell (#2362)"]
fn probe_link_replace_both_deletes_fail() {
    use crate::domain::file_system::WritableFileSystem;
    use crate::domain::link::LinkKind;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let _com = ComScope::new();
    let sid = {
        let out = Command::new("whoami")
            .args(["/user", "/fo", "csv", "/nh"])
            .output()
            .expect("whoami");
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        s.trim()
            .rsplit(',')
            .next()
            .unwrap()
            .trim_matches('"')
            .to_string()
    };
    println!("SID={sid}");

    for (label, readonly, dropbox, hold) in [
        ("A read-only", true, false, false),
        ("B dropbox ACL", false, true, false),
        ("C read-only + dropbox", true, true, false),
        ("D stays open with shared delete", false, false, true),
        (
            "E dropbox + opened without shared delete after the set-aside",
            false,
            true,
            false,
        ),
    ] {
        let lock_after_rename = label.starts_with('E');
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("target.txt");
        std::fs::write(&target, b"t").unwrap();
        let dir = tmp.path().join("dir");
        std::fs::create_dir(&dir).unwrap();
        let existing = dir.join("x.txt");
        std::fs::write(&existing, b"old").unwrap();
        // The restores run in reverse Drop order: open handle → DACL → read-only attribute →
        // `TempDir`. Under a dropbox ACL the attribute cannot be rewritten, so the attribute
        // guard is declared first.
        let _readonly_reset = readonly.then(|| ReadonlyReset(dir.clone()));
        let _acl_reset = dropbox.then(|| {
            let out = Command::new("icacls")
                .arg(&dir)
                .args([
                    "/inheritance:r",
                    "/grant:r",
                    &format!("*{sid}:(OI)(CI)(RX,WD,AD)"),
                    "*S-1-5-18:(OI)(CI)F",
                ])
                .output()
                .unwrap();
            let reset = AclReset(dir.clone());
            assert!(out.status.success(), "{out:?}");
            let out = Command::new("icacls")
                .arg(&existing)
                .args(["/grant", &format!("*{sid}:F")])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            reset
        });
        if readonly {
            let mut p = std::fs::metadata(&existing).unwrap().permissions();
            p.set_readonly(true);
            std::fs::set_permissions(&existing, p).unwrap();
        }
        let held = hold.then(|| {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(7) // READ | WRITE | DELETE
                .open(&existing)
                .unwrap()
        });

        println!("\n##### {label} #####");
        let fs = LocalFileSystem::new();
        let r1 = fs.rename_without_elevation(&existing, "x.txt.replaced");
        println!("  1 set-aside: {r1:?}");
        // Imitate the race where, after the set-aside, another process (AV, preview, etc.) opens
        // it without shared delete.
        let _locked = (lock_after_rename && r1.is_ok()).then(|| {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3) // READ | WRITE (no DELETE)
                .open(dir.join("x.txt.replaced"))
                .unwrap()
        });
        if r1.is_ok() {
            let r2 = fs.create_link(
                &dir,
                "x.txt",
                &target,
                LinkKind::Symbolic { relative: false },
            );
            println!("  2 create: {r2:?}");
            if let Ok(link) = r2 {
                let backup = dir.join("x.txt.replaced");
                let (r3, w3) = observe("3 delete the set-aside", move || {
                    LocalFileSystem::new().delete_items_permanently(
                        std::slice::from_ref(&backup),
                        None,
                        None,
                        None,
                        None,
                    )
                });
                println!("  3 delete the set-aside: {r3:?} windows={}", w3.len());
                for w in &w3 {
                    println!("    window: {:?} {:?} {:?}", w.class, w.title, w.children);
                }
                let (r4, w4) = observe("4 delete the link", move || {
                    LocalFileSystem::new().delete_items_permanently(
                        std::slice::from_ref(&link),
                        None,
                        None,
                        None,
                        None,
                    )
                });
                println!(
                    "  4 delete the link (equivalent to rollback): {r4:?} windows={}",
                    w4.len()
                );
                for w in &w4 {
                    println!("    window: {:?} {:?} {:?}", w.class, w.title, w.children);
                }
                // E is the basis for the reachability of #2362. The window at 4 is the elevation
                // confirmation, and `observe` closes it (= refuses).
                if lock_after_rename {
                    use crate::domain::error::AppError;
                    assert!(
                        matches!(r3, Err(AppError::ItemsNotDeletedInUse { .. })),
                        "the set-aside cannot be deleted because it is in use: {r3:?}"
                    );
                    assert!(
                        matches!(r4, Err(AppError::ItemsNotDeletedAccessDenied(_))),
                        "the created link cannot be deleted if elevation is refused: {r4:?}"
                    );
                }
            }
        }
        drop(held);
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        println!("  contents of dir: {names:?}");
    }
}

/// Measures that step 3 of replacing with a link (deleting the set-aside) and its rollback
/// (removing the created link) fail **without showing a window** under the permanent deletion
/// that does not elevate (`delete_permanently_without_elevation`) (#2368).
///
/// - E: the same condition as E of [`probe_link_replace_both_deletes_fail`]. On the old route
///   (`delete_items_permanently`), the removal of the link at 4 showed an elevation
///   confirmation. Here it must fail with access denied without showing a window.
/// - F / H: the existing item is read-only, and its DACL does not allow writing the attributes
///   (it does have the DELETE that renaming needs). The set-aside can be done but its deletion
///   fails — the condition under which step 3 fails on its own. Even on the old route, the
///   failure code of the 1st pass was not access denied (`COPYENGINE_E_ACCESS_DENIED_SRC`) and
///   did not go around to the 2nd pass, so no window appeared (measured 2026-10-04). The right
///   that renaming the set-aside and deleting it need is the same DELETE, and the only way step
///   3 can reach an elevation confirmation is a race where the ACL changes after the set-aside.
/// - G: the existing item's DACL is only (RX,D) and it is not read-only — the deletion of the
///   set-aside succeeds (control).
///
/// If a window appears, `observe` closes it (= refuses), so UAC is not needed.
#[test]
#[ignore = "live verification that drives the real FS and the shell (#2368)"]
fn probe_link_replace_deletes_do_not_prompt() {
    use crate::domain::error::AppError;
    use crate::domain::file_system::WritableFileSystem;
    use crate::domain::link::LinkKind;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let _com = ComScope::new();
    let sid = {
        let out = Command::new("whoami")
            .args(["/user", "/fo", "csv", "/nh"])
            .output()
            .expect("whoami");
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        s.trim()
            .rsplit(',')
            .next()
            .unwrap()
            .trim_matches('"')
            .to_string()
    };

    /// How the permissions of the existing item are made.
    #[derive(Clone, Copy, PartialEq)]
    enum Setup {
        /// The parent has an ACL that "allows create but not delete", with an explicit F on the
        /// existing item only. After the set-aside, the set-aside is opened without shared
        /// delete.
        DropboxLockedBackup,
        /// Cuts the inheritance of the existing item and makes the DACL only `perm`.
        ExistingOnly(&'static str),
    }
    for (label, setup, readonly) in [
        (
            "E dropbox + opened without shared delete after the set-aside",
            Setup::DropboxLockedBackup,
            false,
        ),
        (
            "F read-only + existing item is (RX,D) only",
            Setup::ExistingOnly("(RX,D)"),
            true,
        ),
        ("G existing (RX,D)", Setup::ExistingOnly("(RX,D)"), false),
        (
            "H read-only + existing item is (R,D) only",
            Setup::ExistingOnly("(R,D)"),
            true,
        ),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target = tmp.path().join("target.txt");
        std::fs::write(&target, b"t").unwrap();
        let dir = tmp.path().join("dir");
        std::fs::create_dir(&dir).unwrap();
        let existing = dir.join("x.txt");
        std::fs::write(&existing, b"old").unwrap();
        // The restores run in reverse Drop order: open handle → DACL → read-only attribute →
        // `TempDir`.
        let _readonly_reset = ReadonlyReset(dir.clone());
        if readonly {
            let mut p = std::fs::metadata(&existing).unwrap().permissions();
            p.set_readonly(true);
            std::fs::set_permissions(&existing, p).unwrap();
        }
        let icacls = |path: &std::path::Path, args: &[&str]| {
            let out = Command::new("icacls")
                .arg(path)
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        let _acl_reset = AclReset(dir.clone());
        match setup {
            Setup::DropboxLockedBackup => {
                icacls(
                    &dir,
                    &[
                        "/inheritance:r",
                        "/grant:r",
                        &format!("*{sid}:(OI)(CI)(RX,WD,AD)"),
                        "*S-1-5-18:(OI)(CI)F",
                    ],
                );
                icacls(&existing, &["/grant", &format!("*{sid}:F")]);
            }
            Setup::ExistingOnly(perm) => icacls(
                &existing,
                &[
                    "/inheritance:r",
                    "/grant:r",
                    &format!("*{sid}:{perm}"),
                    "*S-1-5-18:F",
                ],
            ),
        }

        println!("\n##### {label} #####");
        let fs = LocalFileSystem::new();
        fs.rename_without_elevation(&existing, "x.txt.replaced")
            .expect("1 the set-aside must succeed");
        let backup = dir.join("x.txt.replaced");
        let _locked = (setup == Setup::DropboxLockedBackup).then(|| {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3) // READ | WRITE (no DELETE)
                .open(&backup)
                .unwrap()
        });
        let link = fs
            .create_link(
                &dir,
                "x.txt",
                &target,
                LinkKind::Symbolic { relative: false },
            )
            .expect("2 the create must succeed");

        let (r3, w3) = observe("3 delete the set-aside", move || {
            LocalFileSystem::new()
                .delete_permanently_without_elevation(std::slice::from_ref(&backup))
        });
        println!("  3 delete the set-aside: {r3:?} windows={}", w3.len());
        assert!(w3.is_empty(), "3 must not show a window ({label}): {w3:?}");
        match label.as_bytes()[0] {
            b'E' => assert!(
                matches!(r3, Err(AppError::ItemsNotDeletedInUse { .. })),
                "the set-aside of E cannot be deleted because it is in use: {r3:?}"
            ),
            b'G' => {
                assert!(r3.is_ok(), "the set-aside of G can be deleted: {r3:?}");
                continue;
            }
            _ => assert!(
                r3.is_err(),
                "the set-aside of {label} cannot be deleted: {r3:?}"
            ),
        }

        let (r4, w4) = observe("4 remove the link", move || {
            LocalFileSystem::new().delete_permanently_without_elevation(std::slice::from_ref(&link))
        });
        println!(
            "  4 remove the link (rollback): {r4:?} windows={}",
            w4.len()
        );
        assert!(w4.is_empty(), "4 must not show a window ({label}): {w4:?}");
        if setup == Setup::DropboxLockedBackup {
            // Even with the 2nd pass skipped, the access-denied classification is kept (the
            // material for the `LinkReplaceKeptAside` message).
            assert!(
                matches!(r4, Err(AppError::ItemsNotDeletedAccessDenied(_))),
                "the link created by E cannot be deleted because of access denied: {r4:?}"
            );
        } else {
            assert!(
                r4.is_ok(),
                "the link created by {label} can be deleted: {r4:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// #2344: can a new folder / new file be elevated with `IFileOperation::NewItem`?
// ---------------------------------------------------------------------------

type NewItemPosts = Vec<(String, u32, Option<String>)>;

/// A sink that records the `(name, hr, FS path of the created item)` of `PostNewItem`.
#[windows::core::implement(windows::Win32::UI::Shell::IFileOperationProgressSink)]
struct NewItemSink {
    posts: Arc<Mutex<NewItemPosts>>,
}

#[allow(non_snake_case)]
impl windows::Win32::UI::Shell::IFileOperationProgressSink_Impl for NewItemSink_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hr: windows::core::HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
        _hr: windows::core::HRESULT,
        _new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
        _hr: windows::core::HRESULT,
        _new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
        _hr: windows::core::HRESULT,
        _new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _f: u32,
        _i: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _hr: windows::core::HRESULT,
        _new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(
        &self,
        _f: u32,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        _n: &PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _f: u32,
        _d: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
        n: &PCWSTR,
        _t: &PCWSTR,
        _a: u32,
        hr: windows::core::HRESULT,
        new: windows::core::Ref<'_, windows::Win32::UI::Shell::IShellItem>,
    ) -> windows::core::Result<()> {
        use windows::Win32::UI::Shell::SIGDN_FILESYSPATH;
        // SAFETY: a null-terminated string passed by the shell.
        let name = unsafe { n.to_string() }.unwrap_or_default();
        let path = new
            .ok()
            .ok()
            .and_then(|it| unsafe { it.GetDisplayName(SIGDN_FILESYSPATH) }.ok())
            .map(|p| unsafe { p.to_string() }.unwrap_or_default());
        self.posts.lock().unwrap().push((name, hr.0 as u32, path));
        Ok(())
    }
    fn UpdateProgress(&self, _t: u32, _s: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Queues one raw `NewItem` and runs it. `attrs` is `FILE_ATTRIBUTE_DIRECTORY` (0x10) or
/// `FILE_ATTRIBUTE_NORMAL` (0x80). The return is `(PerformOperations, aborted, the record of
/// PostNewItem)`.
fn raw_new_item(
    parent: &std::path::Path,
    name: &'static str,
    attrs: u32,
    flags: windows::Win32::UI::Shell::FILEOPERATION_FLAGS,
) -> (String, bool, NewItemPosts) {
    use windows::Win32::UI::Shell::IFileOperationProgressSink;
    let posts: Arc<Mutex<NewItemPosts>> = Arc::default();
    let sink: IFileOperationProgressSink = NewItemSink {
        posts: posts.clone(),
    }
    .into();
    let parent = parent.to_path_buf();
    let (r, aborted) = raw_op(flags, |op| {
        let w = crate::infrastructure::process_launch::to_wide(std::ffi::OsStr::new(name));
        // SAFETY: passes a live IShellItem, a null-terminated name, and the sink.
        unsafe {
            op.NewItem(
                &item(&parent),
                attrs,
                PCWSTR(w.as_ptr()),
                PCWSTR::null(),
                &sink,
            )
            .expect("NewItem");
        }
    });
    let posts = posts.lock().unwrap().clone();
    (format!("{r:?}"), aborted, posts)
}

/// When a window that has the button `id` appears, presses that button (Skip 7 / Cancel 2).
/// Returns the number of presses.
fn respond<T: Send + 'static>(id: i32, op: impl FnOnce() -> T + Send + 'static) -> (T, usize) {
    use windows::Win32::UI::WindowsAndMessaging::WM_COMMAND;
    let done = Arc::new(AtomicBool::new(false));
    let pressed = Arc::new(Mutex::new(0usize));
    let watcher = {
        let (done, pressed) = (done.clone(), pressed.clone());
        std::thread::spawn(move || {
            let mut handled: Vec<isize> = Vec::new();
            let tag = format!("[{id} ");
            while !done.load(Ordering::SeqCst) {
                let mut ctx = EnumCtx {
                    pid: std::process::id(),
                    found: Vec::new(),
                };
                // SAFETY: the callback is called synchronously, and `ctx` is alive during it.
                unsafe {
                    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
                }
                for h in ctx.found {
                    if handled.contains(&(h.0 as isize)) {
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                    if children_of(h).iter().any(|c| c.starts_with(&tag)) {
                        // SAFETY: it comes from outside the modal loop, so Post.
                        unsafe {
                            let _ =
                                PostMessageW(Some(h), WM_COMMAND, WPARAM(id as usize), LPARAM(0));
                        }
                        *pressed.lock().unwrap() += 1;
                        handled.push(h.0 as isize);
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        })
    };
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        op()
    });
    let started = std::time::Instant::now();
    while !worker.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "does not finish within 120 seconds"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let r = worker.join().expect("worker");
    done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    let n = *pressed.lock().unwrap();
    (r, n)
}

/// The side that can be measured without UAC appearing (#2344).
/// - N0: when `std::fs` creates an existing name in a protected location, which of
///   AlreadyExists and access denied results?
/// - N1 to N4: does a `NewItem` without `FOF_NOERRORUI` show an elevation confirmation (closing =
///   cancel)? What happens on a collision with an existing name (without
///   `FOF_RENAMEONCOLLISION`)?
/// - N5: the return and the hr of `PostNewItem` when [Skip] is pressed on the confirmation.
/// - N6: when `NewItem` targets an existing name in an unprotected location (without
///   RENAMEONCOLLISION).
#[test]
#[ignore = "live verification that drives the real FS and the shell (#2344)"]
fn probe_new_item_confirms() {
    use windows::Win32::UI::Shell::{FOF_ALLOWUNDO, FOF_SILENT};
    let _com = ComScope::new();
    let sb = Sandbox::new();
    let flags = FOF_ALLOWUNDO | FOF_SILENT;

    println!("\n=== N0 existing name with std::fs ===");
    let e = std::fs::create_dir(sb.locked.join("folder")).unwrap_err();
    println!(
        "  create_dir(folder): kind={:?} os={:?}",
        e.kind(),
        e.raw_os_error()
    );
    let e = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(sb.locked.join("a.txt"))
        .unwrap_err();
    println!(
        "  create_new(a.txt): kind={:?} os={:?}",
        e.kind(),
        e.raw_os_error()
    );
    let e = std::fs::File::create(sb.locked.join("a.txt")).unwrap_err();
    println!(
        "  File::create(a.txt): kind={:?} os={:?}",
        e.kind(),
        e.raw_os_error()
    );

    for (label, name, attrs) in [
        ("N1 NewItem dir newdir", "newdir", 0x10u32),
        ("N2 NewItem file new.txt", "new.txt", 0x80),
        ("N3 NewItem dir existing folder", "folder", 0x10),
        ("N4 NewItem file existing a.txt", "a.txt", 0x80),
    ] {
        let p = sb.locked.clone();
        let (r, w) = observe(label, move || raw_new_item(&p, name, attrs, flags));
        report(label, &r, &w, &sb);
    }

    for (label, name, attrs) in [
        ("N5 dir [Skip]", "newdir", 0x10u32),
        ("N5 file [Skip]", "new.txt", 0x80),
    ] {
        let p = sb.locked.clone();
        let (r, n) = respond(7, move || raw_new_item(&p, name, attrs, flags));
        println!("\n=== {label} ===\n  result: {r:?}\n  times pressed: {n}");
        println!("  contents of locked: {:?}", walk(&sb.locked));
    }

    std::fs::create_dir(sb.open.join("dup")).unwrap();
    for (label, name, attrs) in [
        ("N6 existing dup in open (dir)", "dup", 0x10u32),
        ("N6 existing a.txt in open (file)", "a.txt", 0x80),
    ] {
        let p = sb.open.clone();
        let (r, w) = observe(label, move || raw_new_item(&p, name, attrs, flags));
        println!("\n=== {label} ===\n  result: {r:?}\n  windows: {}", w.len());
        for x in &w {
            println!("    {:?} {:?}", x.title, x.children);
        }
        println!("  contents of open: {:?}", walk(&sb.open));
    }
}

/// **Assumes the user presses [Yes] every time UAC appears** (#2344).
/// - E1/E2: with "Continue" → UAC, is the folder / file created and does `PostNewItem` return
///   the real path? The number of UAC prompts.
/// - E3: when "Continue" is pressed on an existing name, what is created and how is it
///   returned?
#[test]
#[ignore = "live verification where the user presses [Yes] on UAC (#2344)"]
fn probe_new_item_elevated() {
    use windows::Win32::UI::Shell::{FOF_ALLOWUNDO, FOF_SILENT};
    let _com = ComScope::new();
    let sb = Sandbox::new();
    let flags = FOF_ALLOWUNDO | FOF_SILENT;
    for (label, name, attrs) in [
        ("E1 dir newdir", "newdir", 0x10u32),
        ("E2 file new.txt", "new.txt", 0x80),
        ("E3 dir existing folder", "folder", 0x10),
        ("E3 file existing a.txt", "a.txt", 0x80),
    ] {
        let p = sb.locked.clone();
        let (r, pr, n) = drive(label, move || raw_new_item(&p, name, attrs, flags));
        report_b(label, &r, &pr, n, &sb);
    }
}

/// **Assumes the user presses [Yes] every time UAC appears** (#2344). On the route through the
/// app's functions (`LocalFileSystem`), do the confirmation and UAC each appear once, is the item
/// created, and is the actual path returned? The owner is a visible window.
#[test]
#[ignore = "live verification where the user presses [Yes] on UAC (#2344)"]
fn probe_app_create_elevated() {
    use crate::domain::file_system::WritableFileSystem;
    use crate::infrastructure::local_filesystem::LocalFileSystem;
    let _com = ComScope::new();
    let sb = Sandbox::new();
    let p = sb.locked.clone();
    let (r, pr, n) = drive("F1", move || {
        let h = owner_window();
        LocalFileSystem::new().create_dir(&p, "newdir", Some(h.0 as isize))
    });
    report_b("F1 the app's create_dir", &r, &pr, n, &sb);
    let p = sb.locked.clone();
    let (r, pr, n) = drive("F2", move || {
        let h = owner_window();
        LocalFileSystem::new().create_file(&p, "new.txt", Some(h.0 as isize))
    });
    report_b("F2 the app's create_file", &r, &pr, n, &sb);
}

/// **Assumes the user presses [No] on UAC** (#2344).
/// E4: when the UAC after "Continue" is refused, what are the hr of `PerformOperations` and
/// `PostNewItem` (can it be folded into a cancel)?
#[test]
#[ignore = "live verification where the user presses [No] on UAC (#2344)"]
fn probe_new_item_uac_denied() {
    use windows::Win32::UI::Shell::{FOF_ALLOWUNDO, FOF_SILENT};
    let _com = ComScope::new();
    let sb = Sandbox::new();
    let p = sb.locked.clone();
    let (r, pr, n) = drive("E4", move || {
        raw_new_item(&p, "newdir", 0x10, FOF_ALLOWUNDO | FOF_SILENT)
    });
    report_b("E4 dir newdir (UAC refused)", &r, &pr, n, &sb);
}

/// The Undo of a rename that fixed an abnormal name (`RenameIntent::RestoreName`) fails with
/// access denied, without elevating, if the location comes to require administrator rights
/// after the rename (#2377).
///
/// Both the forward rename and the restore are `rename_without_shell` (`MoveFileExW`) in the
/// same parent, so the permission condition is symmetric — in a protected location the forward
/// rename is refused first and no record is pushed. It is reached only when the permissions
/// change after the forward rename. What it measures goes as far as the outcome in the
/// infrastructure layer (it is `WriteAccessDenied` however many times it is tried, the target
/// stays under the fixed name, and no confirmation window appears). That the history record
/// stays on the original stack is pinned by `undo_controller`'s
/// `non_batch_rename_failure_keeps_record_even_with_actual`.
///
/// The restore is wrapped in [`observe`]. If the route decision regressed and the restore were
/// queued to the shell, an elevation confirmation window would appear and the run would stay
/// stopped, so the window is closed and its having "appeared" is itself made a failure.
/// The sandbox has the same DACL as [`Sandbox`], but it is narrowed **after the rename**, so it
/// is built here.
#[test]
#[ignore = "live verification that changes the DACL of the real FS (#2377)"]
fn probe_restore_abnormal_name_after_acl_change() {
    use crate::domain::error::AppError;
    use crate::domain::file_system::RenameIntent;

    let _com = ComScope::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("d");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(format!(r"\\?\{}\dot.", dir.display()), b"x").unwrap();

    // While it is writable, fix the abnormal name (the forward rename).
    let forward = crud::rename_batch(
        &[(dir.join("dot."), "dot_x".into())],
        RenameIntent::NewName,
        owner(),
        None,
        None,
    );
    assert_eq!(forward.renamed, vec![0], "forward: {:?}", forward.error);

    // After that, make the location writable only by an administrator.
    let out = Command::new("icacls")
        .arg(&dir)
        .args([
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-32-544:(OI)(CI)F",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-545:(OI)(CI)RX",
        ])
        .output()
        .expect("icacls");
    let _reset = AclReset(dir.clone());
    assert!(out.status.success(), "icacls: {:?}", out);
    assert!(
        std::fs::write(dir.join("probe.txt"), b"x").is_err(),
        "the sandbox is writable (running elevated?)"
    );

    // Restore of the Undo twice (to see that it does not progress on a retry either).
    let target = dir.join("dot_x");
    let (results, windows) = observe("restore dot_x -> dot. (twice)", move || {
        (0..2)
            .map(|_| {
                crud::rename_batch(
                    &[(target.clone(), "dot.".into())],
                    RenameIntent::RestoreName,
                    owner(),
                    None,
                    None,
                )
            })
            .collect::<Vec<_>>()
    });
    let left: Vec<_> = std::fs::read_dir(format!(r"\\?\{}", dir.display()))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    println!(
        "restore: {:?}",
        results
            .iter()
            .map(|r| (&r.renamed, &r.error))
            .collect::<Vec<_>>()
    );
    println!("windows: {:?}", windows);
    println!("left: {:?}", left);

    assert!(
        windows.is_empty(),
        "a confirmation window appeared (queued to the shell route?)"
    );
    for r in &results {
        assert!(r.renamed.is_empty());
        assert!(
            matches!(r.error, Some(AppError::WriteAccessDenied(_))),
            "{:?}",
            r.error
        );
    }
    assert_eq!(left, vec![std::ffi::OsString::from("dot_x")]);
}
