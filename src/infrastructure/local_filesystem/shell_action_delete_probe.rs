//! ごみ箱の `delete` verb を**実際に実行して**測るライブ検証（#1765、`#[ignore]`・CI 非対象）。
//!
//! `delete_recycle_bin_items` の実績判定は「`InvokeCommand` が返った時点で、消えた項目の実体
//! （`$R…`）は既に無い」という前提に乗っている。この前提は非保証の実行時挙動なので、
//! 変わっていないことをここで直に確かめられるようにしておく。
//!
//! `live_shell_tests`（同ディレクトリ）が `delete` を**実行しない**のは、この verb の確認
//! ダイアログが `CMIC_MASK_FLAG_NO_UI` でも抑止できず、自動実行がそこで止まるため。ここでは
//! 別スレッドからダイアログを探して押すことで先へ進める。**押す前に文言へプローブ自身の
//! ファイル名が載っていることを確かめ、載っていなければ必ず「いいえ」で止める**——利用者の
//! ごみ箱の中身に触れないための門番で、`delete` を自動実行する以上ここは外せない。
//!
//! 実行:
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

/// 「はい」/「いいえ」の標準コントロール id。
const IDYES: usize = 6;
const IDNO: usize = 7;

fn window_text(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: `buf` は呼び出しの間だけ渡す固定長バッファ。
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

/// `parent` の子ウィンドウを集める（ダイアログの Static / Button を読むため）。
fn children(parent: HWND) -> Vec<HWND> {
    let mut out = Vec::new();
    let mut prev: Option<HWND> = None;
    while out.len() <= 64 {
        // SAFETY: `parent` は有効。`prev` は直前に得た子。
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

/// 指定スレッドが持つ最初の `#32770`（ダイアログ）を探す。
///
/// **スレッドで絞る**のが要点。クラスだけで探すと、たまたま開いている他アプリのダイアログを
/// 掴みうる。`InvokeCommand` は呼び出しスレッドでモーダルループを回すので、対象は必ずそこにいる。
fn find_dialog_on_thread(thread_id: u32) -> Option<HWND> {
    let class: Vec<u16> = "#32770\0".encode_utf16().collect();
    let mut prev: Option<HWND> = None;
    loop {
        // SAFETY: クラス名は null 終端 UTF-16。親 None ＝ トップレベルを走査。
        match unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) } {
            Ok(h) if !h.is_invalid() => {
                // SAFETY: `h` は有効なウィンドウ。
                if unsafe { GetWindowThreadProcessId(h, None) } == thread_id {
                    return Some(h);
                }
                prev = Some(h);
            }
            _ => return None,
        }
    }
}

/// 確認ダイアログを待って押し、`(押したボタン, 文言)` を返す。
fn answer_confirm_dialog(
    thread_id: u32,
    expected_name: &str,
    answer_yes: bool,
    timeout: Duration,
) -> Option<(usize, String)> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(dlg) = find_dialog_on_thread(thread_id) {
            // 生成直後は Static が空のことがあるので、文言が載るのを少し待つ。
            std::thread::sleep(Duration::from_millis(300));
            let text = std::iter::once(window_text(dlg))
                .chain(children(dlg).into_iter().map(window_text))
                .collect::<Vec<_>>()
                .join(" | ");
            // **名前が一致しなければ必ずキャンセル**（対象の裏取り）。
            let button = if text.contains(expected_name) && answer_yes {
                IDYES
            } else {
                IDNO
            };
            // SAFETY: `dlg` は有効なダイアログ。`WM_COMMAND` は Post する（Send だと
            //         モーダルループの外から差し込むことになる）。
            unsafe {
                let _ = PostMessageW(Some(dlg), WM_COMMAND, WPARAM(button), LPARAM(0));
            }
            return Some((button, text));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

/// プローブ用のファイルを 1 つ作ってごみ箱へ送り、`(temp, ガード, 元パス, ごみ箱内パス)` を返す。
///
/// ガードは `Drop` でごみ箱から回収する（#1786）。**恒久削除できた回は既に `$R` が無く何も
/// しない**ので、「はい」を押す側でも同じ形で受け取れる。タプルの束縛は逆順に落ちるため、
/// ガードを 2 番目に置けば `temp` より先に落ちる（＝復元先の一時ディレクトリがまだ在る）。
fn recycled_probe_file(tag: &str) -> (recycle_bin::SweptTempDir, Recycled, PathBuf, Vec<PathBuf>) {
    recycled_probe_file_named(std::ffi::OsString::from(format!(
        "nextfiler_delete_probe_{tag}_{}.txt",
        std::process::id()
    )))
}

/// 名前を指定してごみ箱へ送る。妥当な UTF-16 でない名前（#1785）を渡すために分けてある。
fn recycled_probe_file_named(
    name: std::ffi::OsString,
) -> (recycle_bin::SweptTempDir, Recycled, PathBuf, Vec<PathBuf>) {
    let dir = recycle_bin::temp_dir();
    let file = dir.path().join(name);
    std::fs::write(&file, b"probe").expect("write");
    let (guard, result) = Recycled::send(&LocalFileSystem::new(), std::slice::from_ref(&file));
    result.expect("ごみ箱へ送れる");
    let trash = guard.trash_paths();
    assert_eq!(trash.len(), 1, "ごみ箱内パスを捕捉できていない（#563）");
    assert!(trash[0].exists(), "$R がごみ箱に無い");
    (dir, guard, file, trash)
}

/// 「はい」を押したら、`InvokeCommand` が返った時点で実体は消えている（同期）。
///
/// これが崩れると `delete_recycle_bin_items` の実績が常に「何も消えていない」に化け、
/// 恒久削除が履歴に載らなくなる（直後の `Z` が一つ前の無関係な操作を取り消す）。
#[test]
#[ignore = "実ごみ箱を使い、シェルの確認ダイアログを自動で押す（CI 非対象）"]
fn delete_probe_verb_is_synchronous() {
    let _com = ComScope::new();
    // SAFETY: 現在のスレッド ID を取るだけ。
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
        "「はい」を押せていない（対象名が文言に無かった＝裏取りで止めた可能性）"
    );
    assert!(
        gone_immediately,
        "InvokeCommand が返った時点で実体が残っている——実績の測り方（同期前提）を見直すこと"
    );
    assert!(
        outcome.deleted_any && outcome.deleted == trash,
        "消えたのに実績へ載っていない: {outcome:?}"
    );
}

/// 「いいえ」を押したら実体は残り、戻り値は `Ok` のまま（＝戻り値では区別できない）。
#[test]
#[ignore = "実ごみ箱を使い、シェルの確認ダイアログを自動で押す（CI 非対象）"]
fn delete_probe_cancel_is_ok_but_deletes_nothing() {
    let _com = ComScope::new();
    // SAFETY: 現在のスレッド ID を取るだけ。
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
    assert!(clicked.is_some(), "確認ダイアログを掴めていない");
    assert!(still_there, "キャンセルしたのに消えている");
    assert!(
        result.is_ok(),
        "キャンセルは失敗ではない（戻り値からは成功と区別できない）: {result:?}"
    );
    assert!(
        !outcome.deleted_any,
        "キャンセルなのに実績が立っている——この印で履歴に積むので、空振りで Z が塞がる"
    );

    // 残っているはずなので元の場所へ戻せること。後始末そのものはガードの `Drop` が持つ
    // ので、ここは「復元が効く」ことの検査（#1786）。
    shell_action::restore_items(&trash, None)
        .1
        .expect("元の場所へ戻せる");
    assert!(file.exists(), "復元されていない");
}

/// 妥当な UTF-16 でない名前の項目でも、恒久削除が**確認ダイアログまで到達する**（#1785）。
///
/// 修正前はここが突き合わせで見つからず、確認すら出ないまま `RecycleBinDeleteFailed(1)` に
/// なっていた。**押すのは「いいえ」**——確かめたいのは「対象を掴めたか」であって、実際に
/// 消してしまうと確かめる相手が無くなる。後始末は `undelete` で元の場所へ戻す。
///
/// 裏取りの名前照合は ASCII の接頭辞で行う。ダイアログの文言は元の名前（`$I…` 由来）を載せる
/// ので未対サロゲートを含み、`window_text` の `from_utf16_lossy` を通ると `U+FFFD` へ化ける。
#[test]
#[ignore = "実ごみ箱を使い、シェルの確認ダイアログを自動で押す（CI 非対象）"]
fn delete_probe_lone_surrogate_name_reaches_the_confirmation() {
    use std::os::windows::ffi::OsStringExt;

    let _com = ComScope::new();
    // SAFETY: 現在のスレッド ID を取るだけ。
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };

    // 拡張子に未対サロゲートを持つ名前（`$R` 名が元の名前から引き継ぐのはここだけ）。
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
        "確認ダイアログが出ていない——突き合わせで対象を掴めていない可能性（#1785）"
    );
    assert!(
        result.is_ok(),
        "妥当な UTF-16 でない名前の項目が見つからなかった（#1785）: {result:?}"
    );
    assert!(!outcome.deleted_any, "キャンセルなのに実績が立っている");

    // 後始末。残っているはずなので元の場所へ戻す。
    shell_action::restore_items(&trash, None)
        .1
        .expect("元の場所へ戻せる");
    assert!(file.exists(), "復元されていない");
}

/// 「ごみ箱に項目があるか」を 1 件だけ列挙して測る（#1765 の実測用）。
#[test]
#[ignore = "実ごみ箱の中身に依存する計測（CI 非対象）"]
fn delete_probe_measure_has_items_cost() {
    let _com = ComScope::new();
    for i in 0..3 {
        let t0 = Instant::now();
        let has = shell_action::sample_recycle_bin().expect("列挙できる");
        println!("try{i}: sample={has:?} elapsed={:?}", t0.elapsed());
    }
}
