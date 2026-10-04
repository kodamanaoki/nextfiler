//! 非昇格プロセスが「管理者だけが書ける場所」へ書き込むとき、各経路が**何を返し、シェルが
//! どんな UI を出すか**を実際に測るライブ検証（#1450。`#[ignore]`・CI 非対象）。
//!
//! # 砂場
//!
//! `C:\Program Files` を直接使わない。昇格が黙って通る構成だった場合に実物を壊すため。
//! 代わりに一時フォルダーの DACL を `Administrators:F / SYSTEM:F / Users:RX` に絞る——
//! 分割トークンの管理者は `Administrators` が deny-only なので書けず、昇格すれば書ける、という
//! `Program Files` と同じ関係になる。所有者は自分のままなので WRITE_DAC で元に戻せる。
//!
//! # 観測
//!
//! 監視スレッドがこのプロセスの可視トップレベル窓を拾い、題名と子の文言を記録してから
//! `WM_CLOSE`（＝キャンセル）を投げる。**押し進めないので UAC は出ないはず**——出たら
//! それ自体が記録すべき事実（「いいえ」で閉じる）。
//!
//! 実行:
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

/// 管理者だけが書ける砂場。Drop で DACL を戻して消す。
struct Sandbox {
    /// フィールドは宣言順に Drop されるので、`_tmp` より前に置いて DACL を先に戻す。
    _acl_reset: AclReset,
    _tmp: tempfile::TempDir,
    /// 書ける側（移動元・コピー元に使う）。
    open: PathBuf,
    /// 管理者だけが書ける側。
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
        // 下の表明で panic しても DACL が戻るよう、表明より前に作る。
        let acl_reset = AclReset(locked.clone());
        assert!(out.status.success(), "icacls: {:?}", out);
        // 本当に書けないことを先に確かめる（書けたら以降の測定は無意味）。
        let probe = std::fs::write(locked.join("probe.txt"), b"x");
        assert!(
            probe.is_err(),
            "砂場に書けてしまう（昇格済みで実行している？）"
        );
        Self {
            _acl_reset: acl_reset,
            _tmp: tmp,
            open,
            locked,
        }
    }
}

/// 絞った DACL を Drop で戻す（panic しても `TempDir` が消せるように）。
struct AclReset(PathBuf);

impl Drop for AclReset {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .arg(&self.0)
            .args(["/reset", "/T", "/C", "/Q"])
            .output();
    }
}

/// フォルダー配下の読み取り専用属性を Drop で外す（panic しても `TempDir` が消せるように）。
/// 改名された後の項目も拾うよう、ファイルでなくフォルダーを持つ。
struct ReadonlyReset(PathBuf);

impl Drop for ReadonlyReset {
    fn drop(&mut self) {
        let _ = Command::new("attrib")
            .args(["-r", "/s"])
            .arg(self.0.join("*"))
            .output();
    }
}

/// 観測した 1 枚の窓。
#[derive(Debug, Clone)]
struct SeenWindow {
    class: String,
    title: String,
    children: Vec<String>,
    /// `GW_OWNER`（#2346。確認ダイアログが呼び出し側の窓に付くか）。
    owner: isize,
}

/// 観測・操作の対象から外す窓の題名（#2346 の owner 用の窓）。
const OWNER_WINDOW_TITLE: &str = "nf-probe-owner";

fn text_of(h: HWND) -> (String, String) {
    let mut cls = [0u16; 128];
    let mut txt = [0u16; 1024];
    // SAFETY: 固定長バッファを呼び出しの間だけ渡す。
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
        // SAFETY: `h` は有効な窓、`prev` は直前の子。
        match unsafe { FindWindowExW(Some(h), prev, PCWSTR::null(), PCWSTR::null()) } {
            Ok(c) if !c.is_invalid() => {
                let (cls, txt) = text_of(c);
                // SAFETY: `c` は有効な子窓。
                let id = unsafe { GetDlgCtrlID(c) };
                if !txt.is_empty() {
                    out.push(format!("[{id} {cls}] {txt}"));
                }
                // 子の子（DirectUI 等）も一段だけ見る。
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
        // SAFETY: 同上。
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
    // SAFETY: `lp` は `watch` が渡した `EnumCtx` への排他参照。
    let ctx = unsafe { &mut *(lp.0 as *mut EnumCtx) };
    let mut pid = 0u32;
    // SAFETY: `h` は列挙中の有効な窓。
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    // SAFETY: 同上。
    if pid == ctx.pid && unsafe { IsWindowVisible(h) }.as_bool() {
        ctx.found.push(h);
    }
    BOOL(1)
}

/// `op` を別スレッドで走らせ、その間に出たこのプロセスの窓を記録して閉じる。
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
                // SAFETY: コールバックは同期に呼ばれ、`ctx` はその間生きている。
                unsafe {
                    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
                }
                for h in ctx.found {
                    if closed.contains(&(h.0 as isize)) {
                        continue;
                    }
                    // 文言が載るまで少し待つ。
                    std::thread::sleep(Duration::from_millis(700));
                    let (class, title) = text_of(h);
                    if title == OWNER_WINDOW_TITLE {
                        closed.push(h.0 as isize);
                        continue;
                    }
                    let children = children_of(h);
                    // SAFETY: `h` は列挙で得た窓。無効なら null が返る。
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
                    // SAFETY: モーダルループの外からなので Post。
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
            "{label}: 120 秒で終わらない"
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
    println!("  結果: {r:?}");
    if windows.is_empty() {
        println!("  窓: なし");
    }
    for w in windows {
        println!(
            "  窓: class={:?} title={:?} owner=0x{:X}",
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
    println!("  locked の中身: {names:?}");
}

fn owner() -> Option<isize> {
    None
}

#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（#1450）"]
fn probe_elevation_routes() {
    let _com = ComScope::new();
    let sb = Sandbox::new();

    // --- シェル経路 ---
    let (src, dst) = (vec![sb.open.join("a.txt")], sb.locked.clone());
    let (r, w) = observe("copy 1 件（既定）", move || {
        transfer::copy_items(
            &src,
            &dst,
            owner(),
            None,
            None,
            transfer::ConflictHandling::ASK,
        )
    });
    report("copy 1 件（既定 FOF_ALLOWUNDO|FOF_SILENT）", &r, &w, &sb);

    let (src, dst) = (
        vec![
            sb.open.join("a.txt"),
            sb.open.join("b.txt"),
            sb.open.join("c.txt"),
        ],
        sb.locked.join("folder"),
    );
    let (r, w) = observe("copy 3 件（既定）", move || {
        transfer::copy_items(
            &src,
            &dst,
            owner(),
            None,
            None,
            transfer::ConflictHandling::ASK,
        )
    });
    report("copy 3 件（既定）", &r, &w, &sb);

    let (src, dst) = (vec![sb.open.join("a.txt")], sb.locked.join("folder"));
    let (r, w) = observe("copy 1 件（無人）", move || {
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
    report("copy 1 件（無人 FOF_NOERRORUI）", &r, &w, &sb);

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
    report("move locked→open（元の削除が拒否される）", &r, &w, &sb);

    let src = sb.locked.join("c.txt");
    let (r, w) = observe("duplicate", move || {
        transfer::duplicate_item(&src, "c - dup.txt", owner(), None)
    });
    report("duplicate（同じ親へ別名コピー）", &r, &w, &sb);

    let target = sb.locked.join("a.txt");
    let (r, w) = observe("rename", move || {
        crud::rename(&target, "renamed.txt", owner())
    });
    report(
        "rename（FOF_ALLOWUNDO|FOF_RENAMEONCOLLISION|FOF_SILENT）",
        &r,
        &w,
        &sb,
    );

    let paths = vec![sb.locked.join("a.txt")];
    let (r, w) = observe("delete trash", move || {
        crud::delete_items(&paths, owner(), None, None).map(|v| v.len())
    });
    report("delete ごみ箱（FOF_NOERRORUI 付き）", &r, &w, &sb);

    let paths = vec![sb.locked.join("a.txt"), sb.locked.join("folder")];
    let (r, w) = observe("delete permanent", move || {
        crud::delete_items_permanently(&paths, owner(), None, None)
    });
    report("delete 恒久 2 件", &r, &w, &sb);

    // --- シェルを通らない経路 ---
    let p = sb.locked.join("newdir");
    let (r, w) = observe("create_dir", move || crud::create_dir(&p, owner()));
    report("create_dir（std::fs）", &r, &w, &sb);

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

    // --- 同じ経路を `LocalFileSystem` 越しに（利用者に届く形。#2343） ---
    // 上の `crud` / `link` は写す前の生の `Io`。ジョブが呼ぶのはこちらで、書き込み箇所で
    // `WriteAccessDenied` へ写る。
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
        println!("=== LocalFileSystem::{label} ===\n  結果: {r:?}");
        assert!(
            matches!(r, Err(crate::domain::error::AppError::WriteAccessDenied(_))),
            "{label} は WriteAccessDenied で返ること: {r:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// フェーズ B: 「続行」を押して UAC まで進める（利用者が【はい】を押す）
// ---------------------------------------------------------------------------

/// 「続行」（id 100）を持つ窓なら「すべての項目に適用」（id 16663）を入れてから押し、
/// 題名を返す。「続行」が無い窓（進捗など）は触らない。
fn press_continue(h: HWND) -> Option<String> {
    use windows::Win32::UI::WindowsAndMessaging::{GetDlgItem, SendMessageW, WM_COMMAND};
    const IDCONTINUE: i32 = 100;
    const IDAPPLYALL: i32 = 16663;
    const BM_SETCHECK: u32 = 0x00F1;
    // SAFETY: `h` は列挙で得た有効な窓。無ければ Err。
    let cont = unsafe { GetDlgItem(Some(h), IDCONTINUE) }.ok()?;
    if cont.is_invalid() {
        return None;
    }
    // SAFETY: 同上。
    if let Ok(apply) = unsafe { GetDlgItem(Some(h), IDAPPLYALL) }
        && !apply.is_invalid()
    {
        // SAFETY: 別スレッドのチェックボックスへの同期送信。ダイアログはメッセージを回している。
        unsafe {
            SendMessageW(apply, BM_SETCHECK, Some(WPARAM(1)), Some(LPARAM(0)));
        }
    }
    let (_, title) = text_of(h);
    // SAFETY: モーダルループの外からなので Post。
    unsafe {
        let _ = PostMessageW(Some(h), WM_COMMAND, WPARAM(IDCONTINUE as usize), LPARAM(0));
    }
    Some(title)
}

/// 起動中の consent.exe の PID 一覧。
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

/// `op` を走らせ、「続行」を押しながら UAC（consent.exe）の出現回数を数える。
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
                // SAFETY: コールバックは同期に呼ばれ、`ctx` はその間生きている。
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
                        // 押さなかった窓（進捗・想定外の確認）も 1 度だけ記録する——止まったときに
                        // 何が出ていたかを後から読めるように。
                        let (class, title) = text_of(h);
                        let line = format!(
                            "(押さず) class={class:?} title={title:?} {:?}",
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
            "{label}: 180 秒で終わらない。観測した窓: {:#?}",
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
    println!("  結果: {r:?}");
    println!("  「続行」を押した窓: {pressed:?}");
    println!("  UAC（consent.exe）の出現: {uac} 回");
    println!("  locked の中身: {:?}", walk(&sb.locked));
    println!("  open の中身: {:?}", walk(&sb.open));
}

/// 生の `IFileOperation` を 1 回走らせる（アプリの関数に無いフラグを試すため）。
fn raw_op(
    flags: windows::Win32::UI::Shell::FILEOPERATION_FLAGS,
    queue: impl FnOnce(&windows::Win32::UI::Shell::IFileOperation),
) -> (windows::core::Result<()>, bool) {
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{FileOperation, IFileOperation};
    // SAFETY: COM は呼び出し側で初期化済み。同スレッドで完結する。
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
    // SAFETY: `wide` は null 終端。
    unsafe {
        SHCreateItemFromParsingName::<
            PCWSTR,
            Option<&windows::Win32::System::Com::IBindCtx>,
            IShellItem,
        >(PCWSTR(wide.as_ptr()), None)
        .expect("item")
    }
}

/// **UAC が出るたびに利用者が【はい】を押す前提**のライブ検証。
#[test]
#[ignore = "UAC に利用者が【はい】を押すライブ検証（#1450）"]
fn probe_elevation_continue() {
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_REQUIREELEVATION,
    };
    let _com = ComScope::new();
    let sb = Sandbox::new();

    // B1: 3 件のコピー。「すべてに適用」を入れて「続行」→ UAC は何回か。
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
    report_b("B1 copy 3 件（既定フラグ）", &r, &p, n, &sb);

    // B2: 直後の別ジョブ（別の PerformOperations）はもう一度 UAC を求めるか。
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
        "B2 直後の別ジョブ copy 1 件（上書き承認済み）",
        &r,
        &p,
        n,
        &sb,
    );

    // B3: リネーム。
    let target = sb.locked.join("b.txt");
    let (r, p, n) = drive("B3", move || {
        crud::rename(&target, "b-renamed.txt", owner())
    });
    report_b("B3 rename", &r, &p, n, &sb);

    // B4: 複製（シェルで一時名へコピー → MoveFileExW で改名）。
    let src = sb.locked.join("c.txt");
    let (r, p, n) = drive("B4", move || {
        transfer::duplicate_item(&src, "c - dup.txt", owner(), None)
    });
    report_b("B4 duplicate", &r, &p, n, &sb);

    // B5: FOFX_REQUIREELEVATION は事前ダイアログを省くか。
    let (s, d) = (sb.open.join("b.txt"), sb.locked.clone());
    let (r, p, n) = drive("B5", move || {
        raw_op(FOF_ALLOWUNDO | FOF_SILENT | FOFX_REQUIREELEVATION, |op| {
            // SAFETY: 生きている IShellItem を渡す。
            unsafe { op.CopyItem(&item(&s), &item(&d), None, None) }.unwrap();
        })
    });
    report_b("B5 raw copy + FOFX_REQUIREELEVATION", &r, &p, n, &sb);

    // B6: 削除（アプリと同じ FOF_NOERRORUI）に FOFX_REQUIREELEVATION を足すと昇格するか。
    let t = sb.locked.join("folder").join("child.txt");
    let (r, p, n) = drive("B6", move || {
        raw_op(
            FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOFX_REQUIREELEVATION,
            |op| {
                // SAFETY: 同上。
                unsafe { op.DeleteItem(&item(&t), None) }.unwrap();
            },
        )
    });
    report_b(
        "B6 raw 恒久削除 + FOF_NOERRORUI + FOFX_REQUIREELEVATION",
        &r,
        &p,
        n,
        &sb,
    );
}

/// **アプリの削除（2 パス）**が「続行」＋ UAC 1 回で消えるか（#1450 self-review M5）。
/// `probe_elevation_continue` の B6 は生の操作で、アプリの経路を通っていない。
/// UAC が出るたびに利用者が【はい】を押す前提。
#[test]
#[ignore = "UAC に利用者が【はい】を押すライブ検証（#1450）"]
fn probe_elevation_app_delete() {
    let _com = ComScope::new();
    let sb = Sandbox::new();

    // C1: 恒久削除 2 件（ファイルと、配下を持つフォルダー）。
    let paths = vec![sb.locked.join("a.txt"), sb.locked.join("folder")];
    let (r, p, n) = drive("C1", move || {
        crud::delete_items_permanently(&paths, owner(), None, None)
    });
    report_b("C1 アプリの恒久削除 2 件", &r, &p, n, &sb);

    // C2: ごみ箱送り 2 件。捕捉（Undo の材料）が返るか。
    let paths = vec![sb.locked.join("b.txt"), sb.locked.join("c.txt")];
    let (r, p, n) = drive("C2", move || {
        crud::delete_items(&paths, owner(), None, None)
            .map(|v| v.iter().map(|t| format!("{:?}", t)).collect::<Vec<_>>())
    });
    report_b("C2 アプリのごみ箱送り 2 件（捕捉を表示）", &r, &p, n, &sb);
}

/// 削除の Post イベントの `hr` だけを記録する sink。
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

/// アプリの削除フラグ（`FOF_NOERRORUI` 付き）で、アクセス拒否の項目が**どの hr で届くか**。
/// 使用中（共有違反）と見分けられるかを決める材料。UAC は出ない。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（#1450）"]
fn probe_delete_access_denied_hr() {
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, IFileOperationProgressSink,
    };
    let _com = ComScope::new();
    let sb = Sandbox::new();
    for (label, extra) in [("ごみ箱", FOF_ALLOWUNDO), ("恒久", Default::default())] {
        let hrs: Arc<Mutex<Vec<(String, u32)>>> = Arc::default();
        let sink: IFileOperationProgressSink = DeleteHrSink { hrs: hrs.clone() }.into();
        let (a, f) = (sb.locked.join("a.txt"), sb.locked.join("folder"));
        let (r, aborted) = raw_op(
            FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | extra,
            |op| {
                // SAFETY: 生きている IShellItem と sink を渡す。
                unsafe {
                    let _ = op.Advise(&sink);
                    op.DeleteItem(&item(&a), None).unwrap();
                    op.DeleteItem(&item(&f), None).unwrap();
                }
            },
        );
        println!("\n=== 削除 {label} ===");
        println!("  PerformOperations = {r:?} aborted = {aborted}");
        for (n, hr) in hrs.lock().unwrap().iter() {
            println!("  {n}: hr=0x{hr:08X}");
        }
    }
}

/// 昇格の確認で［スキップ］を選んだ項目が**削除実績に載らない**こと（PR#2349 レビュー P2）。
/// スキップは昇格しないので UAC は出ない。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（#1450）"]
fn probe_delete_skip_is_not_counted() {
    use windows::Win32::UI::WindowsAndMessaging::WM_COMMAND;
    const IDSKIP: usize = 7;
    let _com = ComScope::new();
    let sb = Sandbox::new();
    for (label, permanent) in [("ごみ箱", false), ("恒久", true)] {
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
                    // SAFETY: コールバックは同期に呼ばれ、`ctx` はその間生きている。
                    unsafe {
                        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
                    }
                    for h in ctx.found {
                        if handled.contains(&(h.0 as isize)) {
                            continue;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                        if children_of(h).iter().any(|c| c.starts_with("[7 ")) {
                            // SAFETY: モーダルループの外からなので Post。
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
        println!("\n=== スキップ {label} ===");
        println!("  結果: {result:?}");
        println!("  ［スキップ］を押した回数: {n}");
        println!(
            "  deleted={:?} deleted_any={} trashed={}",
            outcome.deleted,
            outcome.deleted_any,
            outcome.trashed.len()
        );
        println!("  locked の中身: {:?}", walk(&sb.locked));
        assert!(n >= 1, "{label}: 昇格の確認が出ていない");
        assert!(
            outcome.deleted.is_empty(),
            "{label}: スキップした項目が実績に載った"
        );
        assert!(
            !outcome.deleted_any,
            "{label}: 何も消していないのに deleted_any"
        );
        assert!(sb.locked.join("a.txt").exists() && sb.locked.join("folder").exists());
    }
}

// ---------------------------------------------------------------------------
// #2346: 一括リネームの確認と UAC の回数
// ---------------------------------------------------------------------------

/// owner に渡す可視のトップレベル窓（呼び出したスレッドが所有する）。観測・操作の対象からは
/// 題名 [`OWNER_WINDOW_TITLE`] で外す。
fn owner_window() -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::{
        CW_USEDEFAULT, CreateWindowExW, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    let class = crate::infrastructure::process_launch::to_wide(std::ffi::OsStr::new("STATIC"));
    let title =
        crate::infrastructure::process_launch::to_wide(std::ffi::OsStr::new(OWNER_WINDOW_TITLE));
    // SAFETY: 既定クラス STATIC の窓を作るだけ。文字列は null 終端で呼び出しの間生きている。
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

/// 生の `IFileOperation` に `renames` を**まとめて**積んで 1 回で走らせる（アプリの rename と同じフラグ）。
fn raw_rename_batch(
    renames: &[(PathBuf, &'static str)],
    owner: Option<HWND>,
) -> (windows::core::Result<()>, bool) {
    use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
    use windows::Win32::UI::Shell::{
        FOF_ALLOWUNDO, FOF_RENAMEONCOLLISION, FOF_SILENT, FileOperation, IFileOperation,
    };
    // SAFETY: COM は呼び出し側で初期化済み。同スレッドで完結する。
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

/// 確認だけを観測して閉じる（UAC は出ない）。
/// - P1: 現行の一括リネームと同じく**項目ごとに**シェルの改名を呼ぶと、確認は何枚か。
///   （アプリは最初のキャンセルで止まるので、ここでは件数を数えるため失敗しても続ける。）
/// - P2: 3 件を**1 回の操作**に積むと、確認は何枚か・owner は付くか・「すべてに適用」はあるか。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（#2346）"]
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
    report("P1 項目ごとの rename × 3（owner なし）", &r, &w, &sb);

    let (r, w) = observe("P2", move || {
        let h = owner_window();
        let r = raw_rename_batch(&targets, Some(h));
        (r, format!("owner=0x{:X}", h.0 as isize))
    });
    report("P2 1 回の操作に RenameItem × 3（owner あり）", &r, &w, &sb);
}

/// **UAC に利用者が【はい】を 1 回押す前提**のライブ検証。
/// P3: 3 件を 1 回の操作に積み、「すべてに適用」＋「続行」で UAC が何回出て、何件改名されるか。
#[test]
#[ignore = "UAC に利用者が【はい】を押すライブ検証（#2346）"]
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
    report_b("P3 1 回の操作に RenameItem × 3 → 続行", &r, &p, n, &sb);
}

fn items_of(targets: &[(PathBuf, &str)]) -> Vec<(PathBuf, String)> {
    targets
        .iter()
        .map(|(p, n)| (p.clone(), n.to_string()))
        .collect()
}

/// 題名が `prefix` で始まる子ボタンを押す（見つからなければ何もしない）。押した窓の文言を返す。
fn press_button(h: HWND, prefix: &str) -> Option<Vec<String>> {
    use windows::Win32::UI::WindowsAndMessaging::WM_COMMAND;
    let mut prev: Option<HWND> = None;
    for _ in 0..128 {
        // SAFETY: `h` は列挙で得た窓、`prev` は直前の子。
        let c = match unsafe { FindWindowExW(Some(h), prev, PCWSTR::null(), PCWSTR::null()) } {
            Ok(c) if !c.is_invalid() => c,
            _ => return None,
        };
        let (_, txt) = text_of(c);
        if txt.starts_with(prefix) {
            let texts = children_of(h);
            // SAFETY: `c` は有効な子窓。モーダルループの外からなので Post。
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

/// `op` を走らせ、出た確認の「`button`…」を押し続ける（UAC は出ない前提の場所で使う）。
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
                // SAFETY: コールバックは同期に呼ばれ、`ctx` はその間生きている。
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
            "{label}: 120 秒で終わらない"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let r = worker.join().expect("worker");
    done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    let p = pressed.lock().unwrap().clone();
    (r, p)
}

/// アプリの経路（`crud::rename_batch`）。UAC は出ない。
/// - A: 保護された場所の 3 件。確認は何枚か・owner は付くか（閉じる＝キャンセル）。
/// - B: 普通のフォルダーで 2 件目を排他で開いたまま 3 件。シェルの確認で「スキップ」を押すと
///   残りは続くか・`renamed` にスキップ分が入らないか・error は何か。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（#2346）"]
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
        "A アプリの rename_batch × 3（保護・owner あり・キャンセル）",
        &r,
        &w,
        &sb,
    );

    let open = sb.open.clone();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(open.join("b.txt"))
        .expect("排他で開く");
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
    println!("\n=== B 使用中の 1 件をスキップ ===");
    println!("  結果: {r:?}");
    for p in &pressed {
        println!("  押した窓: {p:?}");
    }
    println!("  open の中身: {:?}", walk(&sb.open));

    // D: 単独の rename（`crud::rename`）で使用中の項目をスキップすると何が返るか。
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(open.join("b.txt"))
        .expect("排他で開く");
    let target = open.join("b.txt");
    let (r, w) = observe("D", move || {
        crud::rename(&target, "b3.txt", None).map_err(|e| format!("{e:?}"))
    });
    drop(held);
    report(
        "D 単独 rename で使用中の項目（出た窓を記録して閉じる）",
        &r,
        &w,
        &sb,
    );
    println!("  open の中身: {:?}", walk(&sb.open));

    // E: 単独の rename で、保護された場所の確認に「スキップ」を押すと何が返るか（UAC は出ない）。
    let target = sb.locked.join("a.txt");
    let (r, pressed) = drive_button("E", "スキップ", move || {
        crud::rename(&target, "a3.txt", None).map_err(|e| format!("{e:?}"))
    });
    println!("\n=== E 単独 rename（保護）で確認をスキップ ===");
    println!("  結果: {r:?}（押した窓 {} 枚）", pressed.len());
    println!("  locked の中身: {:?}", walk(&sb.locked));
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
    println!("\n=== E2 rename_batch 1 件（保護）で確認をスキップ ===");
    println!("  結果: {r:?}（押した窓 {} 枚）", pressed.len());
}

/// **UAC に利用者が【はい】を 1 回押す前提**。C: アプリの `rename_batch` × 3（保護）→ 続行。
#[test]
#[ignore = "UAC に利用者が【はい】を押すライブ検証（#2346）"]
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
    report_b("C アプリの rename_batch × 3 → 続行", &r, &p, n, &sb);
}

/// リンクで置き換えるときの退避（#2347）。`job_manager::jobs::replace_existing_with_link` は
/// 既存を `{名前}.replaced` へ退避してからリンクを作る。
///
/// - 以前の退避（シェル経由の `crud::rename`）は確認を出す——押し進めれば UAC になり、続く
///   リンクの作成（直接 API）は昇格できずに拒まれる（`probe_elevation_routes` の junction）。
/// - 今の退避（`rename_without_elevation`）は窓を 1 枚も出さずにアクセス拒否で返り、既存は
///   元の名前のまま残る。
///
/// 確認は `observe` が閉じる（＝キャンセル）ので UAC は出ない。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（#2347）"]
fn probe_link_replace_backup_does_not_prompt() {
    use crate::domain::file_system::WritableFileSystem;
    use crate::infrastructure::local_filesystem::LocalFileSystem;

    let _com = ComScope::new();
    let sb = Sandbox::new();

    let target = sb.locked.join("a.txt");
    let (r, w) = observe("退避（以前: シェル経由）", move || {
        crud::rename(&target, "a.txt.replaced", owner())
    });
    report("退避（以前: crud::rename）", &r, &w, &sb);
    assert!(!w.is_empty(), "シェル経由の退避は確認を出すはず: {r:?}");

    let target = sb.locked.join("a.txt");
    let (r, w) = observe("退避（今: 昇格しない）", move || {
        LocalFileSystem::new().rename_without_elevation(&target, "a.txt.replaced")
    });
    report("退避（今: rename_without_elevation）", &r, &w, &sb);
    assert!(w.is_empty(), "窓を出さないこと: {w:?}");
    let err = r.expect_err("保護された場所では改名できないこと");
    // `windows::core::Error` から作った io::Error は Win32 の 5 でなく HRESULT（0x80070005）を
    // 運ぶ（実測）。それも専用の文言へ写り、名指すのは退避の一時名でなく既存の項目（#2343）。
    assert!(
        matches!(&err, crate::domain::error::AppError::WriteAccessDenied(p)
            if p.ends_with("a.txt")),
        "アクセス拒否が既存の項目を名指す WriteAccessDenied で返ること: {err:?}"
    );
    assert!(sb.locked.join("a.txt").exists(), "既存は元の名前のまま");
    assert!(!sb.locked.join("a.txt.replaced").exists());
}

/// リンクで置き換える手順 3（退避の削除）とその巻き戻し（作ったリンクの恒久削除）が
/// **両方とも**失敗する条件があるかを測る（#2362）。
///
/// - A: 既存が読み取り専用
/// - B: 親が「作成はできるが削除はできない」ACL（ドロップボックス）で、既存だけに明示の F
/// - C: A + B
/// - D: 既存を FILE_SHARE_DELETE 付きで開いたまま
///
/// 手順は `replace_existing_with_link` と同じ API（`rename_without_elevation` → `create_link`
/// → `delete_items_permanently`）を直接呼ぶ。窓が出たら `observe` が閉じる（＝キャンセル）。
///
/// #2368 で置き換えの削除は昇格しない恒久削除へ移ったので、3・4 の `delete_items_permanently` は
/// **旧経路の対照**として残してある（B / C / E の 4 で昇格確認が出る）。今の経路は
/// [`probe_link_replace_deletes_do_not_prompt`] が測る。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（#2362）"]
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
        ("A 読み取り専用", true, false, false),
        ("B ドロップボックス ACL", false, true, false),
        ("C 読み取り専用 + ドロップボックス", true, true, false),
        ("D 共有削除つきで開いたまま", false, false, true),
        (
            "E ドロップボックス + 退避後に共有削除なしで開かれる",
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
        // 戻しは Drop の逆順で走る: 開いたハンドル → DACL → 読み取り専用属性 → `TempDir`。
        // ドロップボックス ACL の下では属性を書き換えられないので、属性のガードを先に宣言する。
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
        println!("  1 退避: {r1:?}");
        // 退避の後に他のプロセス（AV・プレビュー等）が共有削除なしで開いた競争を模す。
        let _locked = (lock_after_rename && r1.is_ok()).then(|| {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3) // READ | WRITE（DELETE なし）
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
            println!("  2 作成: {r2:?}");
            if let Ok(link) = r2 {
                let backup = dir.join("x.txt.replaced");
                let (r3, w3) = observe("3 退避の削除", move || {
                    LocalFileSystem::new().delete_items_permanently(
                        std::slice::from_ref(&backup),
                        None,
                        None,
                        None,
                        None,
                    )
                });
                println!("  3 退避の削除: {r3:?} 窓={}", w3.len());
                for w in &w3 {
                    println!("    窓: {:?} {:?} {:?}", w.class, w.title, w.children);
                }
                let (r4, w4) = observe("4 リンクの削除", move || {
                    LocalFileSystem::new().delete_items_permanently(
                        std::slice::from_ref(&link),
                        None,
                        None,
                        None,
                        None,
                    )
                });
                println!("  4 リンクの削除（巻き戻し相当）: {r4:?} 窓={}", w4.len());
                for w in &w4 {
                    println!("    窓: {:?} {:?} {:?}", w.class, w.title, w.children);
                }
                // E が #2362 の到達の根拠。4 の窓は昇格確認で、`observe` が閉じる（＝拒む）。
                if lock_after_rename {
                    use crate::domain::error::AppError;
                    assert!(
                        matches!(r3, Err(AppError::ItemsNotDeletedInUse { .. })),
                        "退避は使用中で消せないこと: {r3:?}"
                    );
                    assert!(
                        matches!(r4, Err(AppError::ItemsNotDeletedAccessDenied(_))),
                        "作ったリンクは昇格を拒むと消せないこと: {r4:?}"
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
        println!("  dir の中身: {names:?}");
    }
}

/// リンクで置き換える手順 3（退避の削除）とその巻き戻し（作ったリンクの撤去）が、昇格しない
/// 恒久削除（`delete_permanently_without_elevation`）で**窓を出さずに**失敗することを測る（#2368）。
///
/// - E: [`probe_link_replace_both_deletes_fail`] の E と同じ条件。旧経路（`delete_items_permanently`）
///   では 4 のリンクの撤去で昇格確認が出た。ここでは窓を出さずアクセス拒否で失敗すること。
/// - F / H: 既存が読み取り専用で、既存の DACL が属性の書き込みを許さない（改名に要る DELETE は
///   ある）。退避はできるが退避の削除は失敗する——手順 3 が単独で失敗する条件。旧経路でも
///   1 パス目の失敗コードがアクセス拒否（`COPYENGINE_E_ACCESS_DENIED_SRC`）でなく 2 パス目へ
///   回らないので窓は出なかった（実測 2026-10-04）。退避の改名と削除が要る権利は同じ DELETE で、
///   手順 3 が昇格確認へ届くのは退避の後に ACL が変わる競争くらいしかない。
/// - G: 既存の DACL が (RX,D) だけで読み取り専用でない——退避の削除は成功する（対照）。
///
/// 窓が出たら `observe` が閉じる（＝拒む）ので UAC は要らない。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（#2368）"]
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

    /// 既存の権限の作り方。
    #[derive(Clone, Copy, PartialEq)]
    enum Setup {
        /// 親が「作成はできるが削除はできない」ACL で既存だけに明示の F。退避の後に退避を
        /// 共有削除なしで開く。
        DropboxLockedBackup,
        /// 既存の継承を切り、DACL を `perm` だけにする。
        ExistingOnly(&'static str),
    }
    for (label, setup, readonly) in [
        (
            "E ドロップボックス + 退避後に共有削除なしで開かれる",
            Setup::DropboxLockedBackup,
            false,
        ),
        (
            "F 読み取り専用 + 既存は (RX,D) のみ",
            Setup::ExistingOnly("(RX,D)"),
            true,
        ),
        ("G 既存は (RX,D) のみ", Setup::ExistingOnly("(RX,D)"), false),
        (
            "H 読み取り専用 + 既存は (R,D) のみ",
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
        // 戻しは Drop の逆順で走る: 開いたハンドル → DACL → 読み取り専用属性 → `TempDir`。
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
            .expect("1 退避は成功すること");
        let backup = dir.join("x.txt.replaced");
        let _locked = (setup == Setup::DropboxLockedBackup).then(|| {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3) // READ | WRITE（DELETE なし）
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
            .expect("2 作成は成功すること");

        let (r3, w3) = observe("3 退避の削除", move || {
            LocalFileSystem::new()
                .delete_permanently_without_elevation(std::slice::from_ref(&backup))
        });
        println!("  3 退避の削除: {r3:?} 窓={}", w3.len());
        assert!(w3.is_empty(), "3 で窓を出さないこと（{label}）: {w3:?}");
        match label.as_bytes()[0] {
            b'E' => assert!(
                matches!(r3, Err(AppError::ItemsNotDeletedInUse { .. })),
                "E の退避は使用中で消せないこと: {r3:?}"
            ),
            b'G' => {
                assert!(r3.is_ok(), "G の退避は消せること: {r3:?}");
                continue;
            }
            _ => assert!(r3.is_err(), "{label} の退避は消せないこと: {r3:?}"),
        }

        let (r4, w4) = observe("4 リンクの撤去", move || {
            LocalFileSystem::new().delete_permanently_without_elevation(std::slice::from_ref(&link))
        });
        println!("  4 リンクの撤去（巻き戻し）: {r4:?} 窓={}", w4.len());
        assert!(w4.is_empty(), "4 で窓を出さないこと（{label}）: {w4:?}");
        if setup == Setup::DropboxLockedBackup {
            // 2 パス目を省いてもアクセス拒否の分類は保つ（`LinkReplaceKeptAside` の文言の材料）。
            assert!(
                matches!(r4, Err(AppError::ItemsNotDeletedAccessDenied(_))),
                "E の作ったリンクはアクセス拒否で消せないこと: {r4:?}"
            );
        } else {
            assert!(r4.is_ok(), "{label} の作ったリンクは消せること: {r4:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// #2344: 新規フォルダー / 新規ファイルを `IFileOperation::NewItem` で昇格させられるか
// ---------------------------------------------------------------------------

type NewItemPosts = Vec<(String, u32, Option<String>)>;

/// `PostNewItem` の `(名前, hr, 作られた項目の FS パス)` を記録する sink。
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
        // SAFETY: シェルが渡した null 終端文字列。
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

/// 生の `NewItem` を 1 件積んで走らせる。`attrs` は `FILE_ATTRIBUTE_DIRECTORY`（0x10）か
/// `FILE_ATTRIBUTE_NORMAL`（0x80）。戻りは `(PerformOperations, aborted, PostNewItem の記録)`。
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
        // SAFETY: 生きている IShellItem・null 終端の名前・sink を渡す。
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

/// `id` のボタンを持つ窓が出たらそのボタンを押す（スキップ 7 / キャンセル 2）。押した回数を返す。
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
                // SAFETY: コールバックは同期に呼ばれ、`ctx` はその間生きている。
                unsafe {
                    let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
                }
                for h in ctx.found {
                    if handled.contains(&(h.0 as isize)) {
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                    if children_of(h).iter().any(|c| c.starts_with(&tag)) {
                        // SAFETY: モーダルループの外からなので Post。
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
            "120 秒で終わらない"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let r = worker.join().expect("worker");
    done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    let n = *pressed.lock().unwrap();
    (r, n)
}

/// UAC を出さずに測れる側（#2344）。
/// - N0: `std::fs` で既存名を作ると、保護された場所では AlreadyExists とアクセス拒否のどちらか。
/// - N1〜N4: `FOF_NOERRORUI` 無しの `NewItem` は昇格の確認を出すか（閉じる＝キャンセル）。
///   既存名の衝突ではどうなるか（`FOF_RENAMEONCOLLISION` を付けない）。
/// - N5: 確認で［スキップ］を押したときの戻りと `PostNewItem` の hr。
/// - N6: 保護されていない場所で既存名に `NewItem` すると（RENAMEONCOLLISION なし）。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（#2344）"]
fn probe_new_item_confirms() {
    use windows::Win32::UI::Shell::{FOF_ALLOWUNDO, FOF_SILENT};
    let _com = ComScope::new();
    let sb = Sandbox::new();
    let flags = FOF_ALLOWUNDO | FOF_SILENT;

    println!("\n=== N0 std::fs で既存名 ===");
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
        ("N3 NewItem dir 既存 folder", "folder", 0x10),
        ("N4 NewItem file 既存 a.txt", "a.txt", 0x80),
    ] {
        let p = sb.locked.clone();
        let (r, w) = observe(label, move || raw_new_item(&p, name, attrs, flags));
        report(label, &r, &w, &sb);
    }

    for (label, name, attrs) in [
        ("N5 dir ［スキップ］", "newdir", 0x10u32),
        ("N5 file ［スキップ］", "new.txt", 0x80),
    ] {
        let p = sb.locked.clone();
        let (r, n) = respond(7, move || raw_new_item(&p, name, attrs, flags));
        println!("\n=== {label} ===\n  結果: {r:?}\n  押した回数: {n}");
        println!("  locked の中身: {:?}", walk(&sb.locked));
    }

    std::fs::create_dir(sb.open.join("dup")).unwrap();
    for (label, name, attrs) in [
        ("N6 open に既存 dup（dir）", "dup", 0x10u32),
        ("N6 open に既存 a.txt（file）", "a.txt", 0x80),
    ] {
        let p = sb.open.clone();
        let (r, w) = observe(label, move || raw_new_item(&p, name, attrs, flags));
        println!("\n=== {label} ===\n  結果: {r:?}\n  窓: {}", w.len());
        for x in &w {
            println!("    {:?} {:?}", x.title, x.children);
        }
        println!("  open の中身: {:?}", walk(&sb.open));
    }
}

/// **UAC が出るたびに利用者が【はい】を押す前提**（#2344）。
/// - E1/E2: 「続行」→ UAC で、フォルダー / ファイルが作られ `PostNewItem` が実パスを返すか。UAC の回数。
/// - E3: 既存名へ「続行」したとき、何が作られどう返るか。
#[test]
#[ignore = "UAC に利用者が【はい】を押すライブ検証（#2344）"]
fn probe_new_item_elevated() {
    use windows::Win32::UI::Shell::{FOF_ALLOWUNDO, FOF_SILENT};
    let _com = ComScope::new();
    let sb = Sandbox::new();
    let flags = FOF_ALLOWUNDO | FOF_SILENT;
    for (label, name, attrs) in [
        ("E1 dir newdir", "newdir", 0x10u32),
        ("E2 file new.txt", "new.txt", 0x80),
        ("E3 dir 既存 folder", "folder", 0x10),
        ("E3 file 既存 a.txt", "a.txt", 0x80),
    ] {
        let p = sb.locked.clone();
        let (r, pr, n) = drive(label, move || raw_new_item(&p, name, attrs, flags));
        report_b(label, &r, &pr, n, &sb);
    }
}

/// **UAC が出るたびに利用者が【はい】を押す前提**（#2344）。アプリの関数（`LocalFileSystem`）を
/// 通した経路で、確認と UAC が 1 回ずつ出て作られ、実際のパスが返るか。owner は可視の窓。
#[test]
#[ignore = "UAC に利用者が【はい】を押すライブ検証（#2344）"]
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
    report_b("F1 アプリの create_dir", &r, &pr, n, &sb);
    let p = sb.locked.clone();
    let (r, pr, n) = drive("F2", move || {
        let h = owner_window();
        LocalFileSystem::new().create_file(&p, "new.txt", Some(h.0 as isize))
    });
    report_b("F2 アプリの create_file", &r, &pr, n, &sb);
}

/// **UAC で利用者が【いいえ】を押す前提**（#2344）。
/// E4: 「続行」の後の UAC を拒んだとき、`PerformOperations` と `PostNewItem` の hr は何か
/// （キャンセルとして畳めるか）。
#[test]
#[ignore = "UAC に利用者が【いいえ】を押すライブ検証（#2344）"]
fn probe_new_item_uac_denied() {
    use windows::Win32::UI::Shell::{FOF_ALLOWUNDO, FOF_SILENT};
    let _com = ComScope::new();
    let sb = Sandbox::new();
    let p = sb.locked.clone();
    let (r, pr, n) = drive("E4", move || {
        raw_new_item(&p, "newdir", 0x10, FOF_ALLOWUNDO | FOF_SILENT)
    });
    report_b("E4 dir newdir（UAC を拒否）", &r, &pr, n, &sb);
}

/// 異常名を直した改名の Undo（`RenameIntent::RestoreName`）は、改名の後で場所が管理者の権限を
/// 要するようになると、昇格せずアクセス拒否で失敗する（#2377）。
///
/// 前向きも戻しも同じ親での `rename_without_shell`（`MoveFileExW`）なので、権限の条件は対称——
/// 保護された場所では前向きの改名が先に拒まれて記録が積まれない。届くのは前向きの後で権限が
/// 変わったときだけ。測るのはインフラ層の顛末（何度やっても `WriteAccessDenied` で、対象は直した
/// 名前のまま残り、確認窓も出ない）まで。履歴の記録が元のスタックへ残ることは
/// `undo_controller` の `non_batch_rename_failure_keeps_record_even_with_actual` が固定する。
///
/// 戻しは [`observe`] で包む。経路の判定が退行して戻しがシェルへ積まれると、昇格の確認窓が出て
/// 実行が止まったままになるので、窓は閉じたうえで「出た」こと自体を失敗にする。
/// 砂場は [`Sandbox`] と同じ DACL だが、**改名の後で**絞るので自前で作る。
#[test]
#[ignore = "実 FS の DACL を変えるライブ検証（#2377）"]
fn probe_restore_abnormal_name_after_acl_change() {
    use crate::domain::error::AppError;
    use crate::domain::file_system::RenameIntent;

    let _com = ComScope::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("d");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(format!(r"\\?\{}\dot.", dir.display()), b"x").unwrap();

    // 書ける間に異常名を直す（前向きの改名）。
    let forward = crud::rename_batch(
        &[(dir.join("dot."), "dot_x".into())],
        RenameIntent::NewName,
        owner(),
        None,
        None,
    );
    assert_eq!(forward.renamed, vec![0], "forward: {:?}", forward.error);

    // その後で場所を管理者だけが書けるようにする。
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
        "砂場に書けてしまう（昇格済みで実行している？）"
    );

    // Undo の戻しを 2 回（再試行でも進まないことを見る）。
    let target = dir.join("dot_x");
    let (results, windows) = observe("restore dot_x -> dot.（2 回）", move || {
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

    assert!(windows.is_empty(), "確認窓が出た（シェル経路へ積まれた？）");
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
