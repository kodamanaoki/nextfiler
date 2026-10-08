//! `IFileOperation` が**項目ごとの成否**をどこまで名乗るかを実際に測るライブ検証
//! （#1904。`#[ignore]`・CI 非対象）。
//!
//! # なぜ残すのか
//!
//! `classify_post_item`（`win32_error_codes`）は「hr の重大度」と「`psinewlycreated` の有無」の
//! 2 軸で項目の顛末を決めている。**これはシェルの非保証な実行時挙動に乗った規約**なので、
//! 変わっていないことを直に確かめられる場所を用意しておく（`shell_action_delete_probe` と
//! 同じ構え）。ユニットテスト側（`win32_error_codes::tests`）が固定しているのは、ここで
//! 採った値がその後どう分類されるか——**値そのものの出どころはこのファイルにしか無い**。
//!
//! # 測っていること
//!
//! 1. スキップは**成功 HRESULT** で届き、`psinewlycreated` が来ない（＝重大度だけでは
//!    運べたものと見分けられない）
//! 2. 失敗は**エラー HRESULT** で届き、他の項目は運ばれる。1 件失敗しても
//!    `PerformOperations()` は成功で返りうる（中断フラグだけが立つ）
//! 3. **中断は「キャンセル」とは限らない**——利用者が「スキップ」を選んだときも立つ
//! 4. 上書き確認でキャンセルすると `PerformOperations()` は `Err` を返す（＝#578 が
//!    対象にしていた `Ok` ＋ 中断の腕には入らない）
//! 5. Post イベントは**配下の葉まで**来る
//! 6. **既存フォルダーへのマージでも器は実宛先を伴う**（＝偽のスキップにならない）
//! 7. `FOF_NOERRORUI` を付けないとシェルがモーダルを出して止まる
//!
//! `probe_error_ui_children` はアサートしない診断で、ボタンの id を洗い出すためのもの。
//!
//! 実行:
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
use std::rc::Rc;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_KEEPNEWERFILE,
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl,
    IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::{HRESULT, PCWSTR, Ref, Result, implement};

/// 1 件ぶんの Post イベントの記録。
#[derive(Debug, Clone)]
struct Event {
    src: String,
    /// `psinewlycreated`（空なら来なかった）。
    newly: String,
    hr: u32,
}

impl Event {
    /// このイベントを、**アプリと同じ写像**（`classify_post_item`）で分類する。
    /// 分類器をここで書き直さないのは、プローブとアプリが別々の規約を持たないため。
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
    events: Rc<RefCell<Vec<Event>>>,
}

impl RecordingSink {
    fn path_of(item: windows::core::Result<&IShellItem>) -> String {
        let Ok(item) = item else {
            return String::new();
        };
        // SAFETY: `item` は有効な IShellItem。返る PWSTR は CoTaskMemAlloc 由来で、
        //         コピーが済んでから解放する。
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
        self.events.borrow_mut().push(Event {
            src: Self::path_of(src),
            newly: Self::path_of(newly),
            hr: hr.0 as u32,
        });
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
    // SAFETY: `wide` は null 終端。実在するパスを解決する。
    unsafe {
        SHCreateItemFromParsingName::<
            PCWSTR,
            Option<&windows::Win32::System::Com::IBindCtx>,
            IShellItem,
        >(PCWSTR(wide.as_ptr()), None)
        .expect("宛先/出所を解決できること")
    }
}

/// 1 回の転送の結果。
struct Run {
    events: Vec<Event>,
    result: windows::core::Result<()>,
    aborted: bool,
}

impl Run {
    /// 名前で 1 件引く。**最後のイベント**を返す——同じ項目に複数届く（`COPYENGINE_S_PENDING`
    /// の後に本当の結末が来る）ので、最初を採ると保留の値で確定してしまう。
    fn last(&self, name: &str) -> &Event {
        self.events
            .iter()
            .rev()
            .find(|e| e.name() == name)
            .unwrap_or_else(|| panic!("{name} のイベントが 1 件も来ていない: {:?}", self.events))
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

/// `srcs` を `dest` へコピーし、Post イベントと `PerformOperations` の結果を返す。
fn run_copy(srcs: &[PathBuf], dest: &Path, flags: FILEOPERATION_FLAGS) -> Run {
    let events: Rc<RefCell<Vec<Event>>> = Rc::new(RefCell::new(Vec::new()));
    // SAFETY: COM は呼び出し側が初期化済み。以下はすべて同スレッドで完結する。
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
                .expect("CopyItem を queue できること");
        }
        let result = op.PerformOperations();
        let aborted = op
            .GetAnyOperationsAborted()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        if cookie != 0 {
            let _ = op.Unadvise(cookie);
        }
        let taken = events.borrow().clone();
        Run {
            events: taken,
            result,
            aborted,
        }
    }
}

/// 出所 2 件・宛先 1 件（同名）の temp を組む。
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

/// **OS の上書き確認ダイアログでキャンセルしたとき、シェルは何を返すのか。**
///
/// ここが #578（`GetAnyOperationsAborted` で中断を拾う）が対象にしていた経路そのもの。
/// #1904 は「中断＝キャンセル」の読み替えをやめたので、**この経路で利用者のキャンセルが
/// 項目の顛末として届くのかどうか**を実測しないと、成功として返してしまう危険が残る
/// （PR のセルフレビュー high 指摘）。
///
/// `FOF_NOCONFIRMATION` を付けないので上書き確認が出る（`FOF_SILENT` は進捗を消すだけで、
/// 確認 UI は独立。#1021）。**ダイアログのクラスも決め打たない**——エラー UI は `#32770`
/// だったが、上書き確認は別物でありうる。まず何が出るかを見てから閉じる。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証"]
fn probe_cancelling_the_overwrite_confirmation() {
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetClassNameW, GetDlgCtrlID, GetWindowTextW, GetWindowThreadProcessId,
        PostMessageW, WM_CLOSE,
    };

    let (_tmp, src, dst) = fixture("dup.txt");
    // ok.txt も衝突させる（2 件とも確認が出る状態にして、キャンセルの効き方を見る）。
    std::fs::write(dst.join("dup.txt"), b"dst").unwrap();
    std::fs::write(dst.join("ok.txt"), b"dst").unwrap();

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("dup.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: 現在のスレッド ID を取るだけ。
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        // **`FOF_NOCONFIRMATION` を付けない**＝既定の経路（上書き確認が出る）。
        run_copy(&srcs, &dst2, FOF_SILENT)
    });

    let tid = tid_rx.recv().expect("worker のスレッド ID");
    let closed = std::cell::Cell::new(false);
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // クラスを決め打たずに全トップレベルを走査し、このワーカーのものを拾う。
                // SAFETY: 親 None ＝ トップレベルの列挙。`prev` は直前に得たウィンドウ。
                match unsafe { FindWindowExW(None, prev, PCWSTR::null(), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` は有効なウィンドウ。
                        if unsafe { GetWindowThreadProcessId(h, None) } == tid {
                            // 文言が載るまで少し待つ（生成直後は空のことがある）。
                            std::thread::sleep(std::time::Duration::from_millis(500));
                            let mut cls = [0u16; 128];
                            let mut txt = [0u16; 512];
                            // SAFETY: 固定長バッファを呼び出しの間だけ渡す。
                            let (cls_len, txt_len) = unsafe {
                                (GetClassNameW(h, &mut cls), GetWindowTextW(h, &mut txt))
                            };
                            println!(
                                "\n=== 上書き確認ダイアログ ===\n  class={:?} title={:?}",
                                String::from_utf16_lossy(&cls[..cls_len.max(0) as usize]),
                                String::from_utf16_lossy(&txt[..txt_len.max(0) as usize]),
                            );
                            // 子も洗い出す（次に「どのボタンを押すか」を決めるための材料）。
                            let mut child: Option<HWND> = None;
                            let mut seen = 0;
                            while seen < 48 {
                                // SAFETY: `h` は有効。`child` は直前に得た子。
                                let next = unsafe {
                                    FindWindowExW(Some(h), child, PCWSTR::null(), PCWSTR::null())
                                };
                                match next {
                                    Ok(c) if !c.is_invalid() => {
                                        let mut ccls = [0u16; 128];
                                        let mut ctxt = [0u16; 512];
                                        // SAFETY: 固定長バッファを呼び出しの間だけ渡す。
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
                            // **閉じる＝キャンセル**。押すボタンを綴りで決め打たない。
                            // SAFETY: `h` は有効。モーダルループの外からなので Post。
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
        "上書き確認ダイアログ、または転送の完了",
    );
    let run = worker.join().expect("worker");
    run.dump("cancelled overwrite confirmation");
    println!("  ダイアログを閉じたか: {}", closed.get());
    println!(
        "  宛先 ok.txt の中身: {:?}  dup.txt の中身: {:?}",
        std::fs::read_to_string(dst.join("ok.txt")).unwrap_or_default(),
        std::fs::read_to_string(dst.join("dup.txt")).unwrap_or_default(),
    );
    println!(
        "  キャンセルを項目の顛末から見分けられるか: {}",
        run.events
            .iter()
            .any(|e| e.verdict() == PostItemVerdict::Failed
                && crate::infrastructure::local_filesystem::win32_error_codes::is_cancelled(e.hr))
    );
}

/// **失敗した項目はエラー HRESULT で名乗り、実宛先は来ない。他の項目は運ばれる。**
///
/// `PerformOperations()` が `Ok` を返しうるのがここの肝——中断フラグだけが立つので、
/// それを一律「キャンセル」と読むと**排他ロック 1 件が「キャンセルされました」に化ける**
/// （#1904 で直した現行の穴）。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証"]
fn probe_a_failed_item_is_reported_while_others_are_transferred() {
    let _com = ComScope::new();
    let (_tmp, src, dst) = fixture("locked.txt");
    std::fs::write(dst.join("locked.txt"), b"dst").unwrap();

    // 宛先の locked.txt を共有無しで開いたままにする＝この 1 件だけが失敗する。
    use std::os::windows::fs::OpenOptionsExt;
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(dst.join("locked.txt"))
        .expect("宛先を排他で開けること");

    let run = run_copy(
        &[src.join("ok.txt"), src.join("locked.txt")],
        &dst,
        FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI,
    );
    run.dump("per-item failure");

    assert_eq!(
        run.last("locked.txt").verdict(),
        PostItemVerdict::Failed,
        "排他ロックされた宛先への転送は失敗として届くこと"
    );
    assert!(
        run.last("locked.txt").newly.is_empty(),
        "失敗した項目に実宛先は付かない"
    );
    assert_eq!(
        run.last("ok.txt").verdict(),
        PostItemVerdict::Transferred,
        "他の項目は運ばれること"
    );
    assert!(dst.join("ok.txt").exists(), "運ばれた項目は宛先にあること");
    // **ここが「中断＝キャンセル」と読めない根拠**。
    assert!(
        run.result.is_ok(),
        "1 件失敗しても PerformOperations は成功で返りうる: {:?}",
        run.result
    );
    assert!(run.aborted, "項目の失敗でも中断フラグは立つ");
}

/// **スキップは成功 HRESULT で届く。** `hr.is_err()` だけで判定すると「運べた」側へ落ちる
/// ——実宛先が来ないことでしか見分けられない。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証"]
fn probe_a_skipped_item_arrives_as_a_success_code_without_a_destination() {
    let _com = ComScope::new();
    let (_tmp, src, dst) = fixture("old.txt");
    // 宛先を src より後に書いて新しくする。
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
        "「新しい方を残す」で外れた項目はスキップとして届くこと"
    );
    assert_eq!(
        skipped.hr & 0x8000_0000,
        0,
        "スキップは**成功** HRESULT で届く（0x{:08X}）",
        skipped.hr
    );
    assert!(skipped.newly.is_empty(), "スキップに実宛先は付かない");
    assert_eq!(
        std::fs::read_to_string(dst.join("old.txt")).unwrap(),
        "dst-newer",
        "既存が残っていること"
    );
    // **スキップでは中断フラグすら立たない。** ここが「一覧を出さないと何も残らない」の根拠。
    assert!(run.result.is_ok());
    assert!(
        !run.aborted,
        "スキップは中断ではない＝呼び出し側からは完全な成功に見える"
    );
}

/// **Post イベントは配下の葉まで来る。** 来るからこそ、フォルダーの中で 1 件だけ失敗した
/// ケースをその葉の名前で一覧に出せる。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証"]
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
            "{name} のイベントが届くこと（トップレベルだけではない）"
        );
    }
}

/// エラー UI の子ウィンドウ（クラス・文言・id）を洗い出すための診断。**押す前に何があるかを
/// 見る**——ボタンの綴りや id を決め打つと、押したつもりで別のものを押す。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証（診断用・アサートしない）"]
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
        .expect("宛先を排他で開けること");

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("locked.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: 現在のスレッド ID を取るだけ。
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        run_copy(&srcs, &dst2, FOF_SILENT | FOF_NOCONFIRMATION)
    });

    let tid = tid_rx.recv().expect("worker のスレッド ID");
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let found: RefCell<Option<HWND>> = RefCell::new(None);
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // SAFETY: クラス名は null 終端 UTF-16。親 None ＝ トップレベルを走査。
                match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` は有効なウィンドウ。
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
        "シェルのエラー UI、または転送の完了",
    );

    if let Some(dlg) = *found.borrow() {
        // 文言が載るまで少し待つ（生成直後は空のことがある）。
        std::thread::sleep(std::time::Duration::from_millis(500));
        println!("\n=== エラー UI の子ウィンドウ ===");
        let mut prev: Option<HWND> = None;
        let mut seen = 0;
        while seen < 64 {
            // SAFETY: `dlg` は有効なダイアログ。`prev` は直前に得た子。
            let next = unsafe { FindWindowExW(Some(dlg), prev, PCWSTR::null(), PCWSTR::null()) };
            match next {
                Ok(h) if !h.is_invalid() => {
                    let mut cls = [0u16; 128];
                    let mut txt = [0u16; 512];
                    // SAFETY: 固定長バッファを呼び出しの間だけ渡す。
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
        // SAFETY: `dlg` は有効。モーダルループの外からなので Post。
        unsafe {
            let _ = PostMessageW(Some(dlg), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let run = worker.join().expect("worker");
    run.dump("children probe");
}

/// **既定の経路で利用者が「スキップ」を選んだとき、その項目はどう届くのか。**
///
/// 無人モードでないときはエラー UI が出る（`probe_error_ui_appears_without_noerrorui`）。
/// そこで「スキップ」を押した項目が**失敗として届く**なら、`ItemsNotTransferred` を返す
/// #1904 の分岐が既定の経路の結末まで変えてしまう——利用者が自分でスキップを選んだのに
/// 「転送できませんでした」と出ることになる。**押した結果を実測しないと決められない。**
///
/// ボタン id は `probe_error_ui_children` が実機で洗い出した値（「スキップ(&S)」＝ 7）。
/// スキップは何も壊さない選択なので、押すこと自体は安全側。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証"]
fn probe_choosing_skip_in_the_error_ui() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, PostMessageW, WM_COMMAND,
    };

    /// 「スキップ(&S)」の id（実測。`probe_error_ui_children`）。
    const IDSKIP: usize = 7;

    let (_tmp, src, dst) = fixture("locked.txt");
    std::fs::write(dst.join("locked.txt"), b"dst").unwrap();
    let _hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(dst.join("locked.txt"))
        .expect("宛先を排他で開けること");

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("locked.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: 現在のスレッド ID を取るだけ。
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        // **既定の経路と同じフラグ**（`FOF_NOERRORUI` を付けない）。
        run_copy(&srcs, &dst2, FOF_SILENT | FOF_NOCONFIRMATION)
    });

    let tid = tid_rx.recv().expect("worker のスレッド ID");
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let pressed = std::cell::Cell::new(false);
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // SAFETY: クラス名は null 終端 UTF-16。親 None ＝ トップレベルを走査。
                match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` は有効なウィンドウ。**このワーカーのダイアログだけ**を押す。
                        if unsafe { GetWindowThreadProcessId(h, None) } == tid {
                            // SAFETY: `h` は有効。モーダルループの外からなので Post。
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
        "シェルのエラー UI、または転送の完了",
    );
    let run = worker.join().expect("worker");
    run.dump("skip in the error UI");
    println!("  「スキップ」を押したか: {}", pressed.get());

    assert!(pressed.get(), "エラー UI が出て「スキップ」を押せること");
    assert_eq!(
        run.last("locked.txt").verdict(),
        PostItemVerdict::Skipped,
        "利用者が選んだスキップは**スキップとして**届くこと\
         （失敗として届くなら、既定の経路が `ItemsNotTransferred` を返すようになってしまう）"
    );
    assert!(
        run.result.is_ok(),
        "スキップを選んだ転送は成功で返ること: {:?}",
        run.result
    );
    assert!(dst.join("ok.txt").exists(), "他の項目は運ばれていること");
}

/// **移動でエラー UI の「スキップ」を選んだ項目は、アプリの実績（`dests`）に載ってはいけない**
/// （#2502）。
///
/// スキップは成功で返る（`probe_choosing_skip_in_the_error_ui`）。成功時の組み立ては捕捉漏れを
/// 「運べた」と推定する（`Uncaptured::AssumeTransferred`）ので、スキップと名乗った項目まで
/// 推定に巻き込むと、移動の Undo / Redo が記録ごと向こう側へ移り、次の操作の投入前チェックで
/// 記録が破棄される。**アプリの経路（`transfer::move_items_partial`）そのもの**を測る。
///
/// 出所を共有無しで開いたままにして、同じボリューム内の移動（＝改名）を共有違反で止める。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証"]
fn probe_choosing_skip_in_the_error_ui_while_moving() {
    use crate::infrastructure::local_filesystem::transfer::{ConflictHandling, move_items_partial};
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::mpsc;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, PostMessageW, WM_COMMAND,
    };

    /// 「スキップ(&S)」の id（実測。`probe_error_ui_children`）。
    const IDSKIP: usize = 7;

    let (_tmp, src, dst) = fixture("locked.txt");
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(src.join("locked.txt"))
        .expect("出所を排他で開けること");

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("locked.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: 現在のスレッド ID を取るだけ。
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        // **Undo の戻し転送と同じ既定の扱い**（確認もエラー UI も出る）。
        move_items_partial(&srcs, None, &dst2, None, None, None, ConflictHandling::ASK)
    });

    let tid = tid_rx.recv().expect("worker のスレッド ID");
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let pressed = std::cell::Cell::new(false);
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // SAFETY: クラス名は null 終端 UTF-16。親 None ＝ トップレベルを走査。
                match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` は有効なウィンドウ。**このワーカーのダイアログだけ**を押す。
                        if unsafe { GetWindowThreadProcessId(h, None) } == tid {
                            // SAFETY: `h` は有効。モーダルループの外からなので Post。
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
        "シェルのエラー UI、または転送の完了",
    );
    let (outcome, result) = worker.join().expect("worker");
    drop(hold);
    println!("\n=== skip in the error UI while moving ===");
    println!("  「スキップ」を押したか: {}", pressed.get());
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

    assert!(pressed.get(), "エラー UI が出て「スキップ」を押せること");
    assert!(
        result.is_ok(),
        "スキップを選んだ移動は成功で返ること: {result:?}"
    );
    assert!(dst.join("ok.txt").exists(), "他の項目は運ばれていること");
    assert!(
        src.join("locked.txt").exists(),
        "スキップした項目は出所に残ること"
    );
    assert!(
        outcome
            .dests
            .iter()
            .all(|d| d.src.file_name() != Some(std::ffi::OsStr::new("locked.txt"))),
        "スキップした項目が「運べた」として実績に載っている: {:?}",
        outcome.dests
    );
    assert!(
        outcome
            .dests
            .iter()
            .any(|d| d.src.file_name() == Some(std::ffi::OsStr::new("ok.txt"))),
        "運べた項目は実績に載ること: {:?}",
        outcome.dests
    );
}

/// **既存フォルダーへマージしたとき、その器は「運べた」と名乗るのか。**
///
/// 「成功 hr ＋ 実宛先なし ⇒ スキップ」という判定（`classify_post_item`）が広すぎないかの
/// 検査（PR のセルフレビュー medium 指摘）。器を新規作成しないマージで `psinewlycreated` が
/// 来ないなら、**配下は全部運ばれているのにフォルダーが 1 行「スキップ」として一覧に出る**
/// ——しかも同じ項目が `dests` 側では「転送済み」になるので、両方に載る。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証"]
fn probe_merging_into_an_existing_folder() {
    let _com = ComScope::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(src.join("box")).unwrap();
    // **宛先に同名フォルダーが既にある**＝マージになる。中身は衝突させない
    // （衝突させると確認や上書きの話が混ざり、器の扱いだけを見られない）。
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
        "配下は運ばれること"
    );
    assert!(
        dst.join("box").join("a.txt").exists(),
        "配下が実際に宛先へ在ること"
    );
    assert!(
        dst.join("box").join("existing.txt").exists(),
        "マージなので既存の子は残ること"
    );
    // **器の顛末がここの眼目。** `Skipped` なら、運べているフォルダーが一覧に出てしまう。
    assert_eq!(
        run.last("box").verdict(),
        PostItemVerdict::Transferred,
        "既存フォルダーへのマージで、器が「運ばれなかった」側へ落ちている\
         （一覧に偽のスキップが 1 行出る）"
    );
}

/// **移動で既存フォルダーへマージしても、器はアプリの実績（`dests`）に載る**（#2502）。
///
/// 成功時の推定は「届かなかったと名乗った項目」を外す（`not_arrived_keys`）。マージの器が
/// 実宛先なしの成功コード（＝スキップ）で届くなら、運べたフォルダーが実績から落ち、移動の
/// Undo の戻しが成功しても記録が Undo に居残って次の `Z` で破棄される。コピーの器は
/// `probe_merging_into_an_existing_folder` が測っている。こちらは移動をアプリの経路で測る。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証"]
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

    // 衝突はフォルダーだけ（中身は衝突しない）なので確認は出ない。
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

    assert!(result.is_ok(), "マージの移動は成功で返ること: {result:?}");
    assert!(dst.join("box").join("a.txt").exists(), "配下が運ばれること");
    assert!(
        outcome
            .dests
            .iter()
            .any(|d| d.src.file_name() == Some(std::ffi::OsStr::new("box"))),
        "マージした器が実績から落ちている（移動の Undo が成功でも居残る）: {:?}",
        outcome.dests
    );
}

/// **`FOF_NOERRORUI` を付けないと、項目の失敗でシェルがモーダルを出して止まる。**
///
/// 無人モード（#1448）の「確認で止まらない」は、これを付けて初めて失敗時にも成立する。
/// 別スレッドで転送し、その間にトップレベルの `#32770` を探す。見つけたら文言を控えて
/// 閉じる（放置するとテストプロセスに残る）。
#[test]
#[ignore = "実 FS とシェルを動かすライブ検証"]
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
        .expect("宛先を排他で開けること");

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();
    let srcs = vec![src.join("ok.txt"), src.join("locked.txt")];
    let dst2 = dst.clone();
    let worker = std::thread::spawn(move || {
        let _com = ComScope::new();
        // SAFETY: 現在のスレッド ID を取るだけ。
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        let _ = tid_tx.send(tid);
        // **`FOF_NOERRORUI` を付けない**（#1904 より前のアプリと同じフラグ）。
        run_copy(&srcs, &dst2, FOF_SILENT | FOF_NOCONFIRMATION)
    });

    let tid = tid_rx.recv().expect("worker のスレッド ID");
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let seen: RefCell<Option<String>> = RefCell::new(None);
    // 締切は共通の上限で測る（#1689）。**ここで秒を直書きしない**——機械が混んでいるだけの
    // ときも同じ形で落ち、しかも「ダイアログが出なかった」という検査の結論に化ける。
    // 転送が終わってしまったらもうダイアログは出ないので、そこでも待ちを打ち切る
    // （出なかったことは下の `assert!` が言う）。
    crate::tests::wait::until(
        || {
            let mut prev: Option<HWND> = None;
            loop {
                // SAFETY: クラス名は null 終端 UTF-16。親 None ＝ トップレベルを走査。
                match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
                    Ok(h) if !h.is_invalid() => {
                        // SAFETY: `h` は有効なウィンドウ。
                        if unsafe { GetWindowThreadProcessId(h, None) } == tid {
                            let mut buf = [0u16; 512];
                            // SAFETY: `buf` は呼び出しの間だけ渡す固定長バッファ。
                            let len = unsafe { GetWindowTextW(h, &mut buf) };
                            *seen.borrow_mut() =
                                Some(String::from_utf16_lossy(&buf[..len.max(0) as usize]));
                            // SAFETY: `h` は有効。モーダルループの外からなので Post。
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
        "シェルのエラー UI、または転送の完了",
    );
    let seen = seen.into_inner();
    let run = worker.join().expect("worker");
    run.dump("no FOF_NOERRORUI");
    println!("  エラー UI（#32770）: {seen:?}");

    assert!(
        seen.is_some(),
        "FOF_NOERRORUI を付けないとシェルがエラー UI を出して止まること\
         （無人モードがこれを付ける根拠）"
    );
    assert!(
        dst.join("ok.txt").exists(),
        "エラー UI を閉じるまでに他の項目は運ばれている"
    );
}
