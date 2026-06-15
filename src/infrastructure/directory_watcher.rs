//! ローカルフォルダーの非再帰ファイル監視（Issue #536 / 改善候補テーマ2 T2-1〜T2-3）。
//!
//! 1 フォルダーにつき専用スレッドで overlapped [`ReadDirectoryChangesW`] を回し、外部
//! （Explorer・他プロセス）での変更を検知したら `msg`（呼び出し側が渡す `WM_APP_*`）を
//! UI スレッドへ `PostMessageW` する。受信側はデバウンス付きフル再列挙で取り込むため、
//! ここでは変更内容を解析せず「変化があった」ことだけを通知する。バッファ溢れ
//! （`ReadDirectoryChangesW` が 0 バイトで返る）も同じく 1 回の通知に集約され、フル
//! 再列挙で自然に吸収される。
//!
//! 監視対象は実体のあるローカルディレクトリ（[`VirtualPath::Physical`]）のみ。生成に失敗
//! （実体のないパス等）したら呼び出し側は監視なしへフォールバックする。停止は [`Drop`] で
//! 停止イベントを発火し、ワーカースレッド側で `CancelIoEx` → ハンドル解放 → スレッド終了
//! まで確実に行う（ハンドルリーク無し）。
//!
//! # 変更内容の収集（Issue #548 / #549）
//!
//! 「どのエントリがどう変わったか」を知る必要がある呼び出し側（リスト差分更新 #548・ツリー
//! 差分更新 #549）は、`events`（`Arc<Mutex<Vec<FsEvent>>>`）を渡す。するとワーカースレッドが
//! `FILE_NOTIFY_INFORMATION` を解析し、監視ルート直下の基底名を運ぶ正規化済み [`FsEvent`]
//! （rename ペアリング込み）を列へ蓄積する。受信側は通知を受けたら列をドレインし、種別ごとに
//! 差分適用する。バッファ溢れ時は `Overflow` を入れ、受信側にフル再列挙を促す。`events = None`
//! （リスト監視 #536）のときは従来どおり解析せず「変化あり」だけを通知する。いずれも
//! `bWatchSubtree=FALSE` の非再帰監視で、ツリーは展開中ノードごとに浅い監視を張ることで
//! 再帰監視のコストを避ける。
//!
//! [`VirtualPath::Physical`]: crate::domain::virtual_path::VirtualPath::Physical

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
    FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::PCWSTR;

/// リスト差分更新（#548）の正規化済みファイルシステムイベント。監視ルート直下の **基底名**
/// （非再帰監視なので相対名 = 直下の子の名前）を運ぶ。`Renamed` は監視スレッド側で
/// `FILE_ACTION_RENAMED_OLD_NAME` + `RENAMED_NEW_NAME` をペアリングして 1 件に合成したもの。
/// `Overflow` は `ReadDirectoryChangesW` のバッファ溢れ（情報欠落）で、受信側はフル再列挙へ
/// フォールバックする。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsEvent {
    /// エントリ追加。
    Added(String),
    /// エントリ削除。
    Removed(String),
    /// 既存エントリの内容変更（サイズ / 更新日時 / 属性）。
    Modified(String),
    /// リネーム（OLD/NEW ペアを 1 件に合成）。
    Renamed { old_name: String, new_name: String },
    /// バッファ溢れ。差分適用不能としてフル再列挙へフォールバックさせる。
    Overflow,
}

/// 変更検知後、追加の変更をまとめるデバウンス窓（ミリ秒）。窓内に変更が続けば延長し、
/// 落ち着いてから 1 回だけ通知する。大量変更（一括コピー/削除）や overflow を 1 回の
/// フル再列挙に収束させる。デバウンスはこのワーカースレッド側のみに集約する。
const DEBOUNCE_MS: u32 = 150;

/// 監視する通知種別。作成/削除/リネーム（FILE_NAME・DIR_NAME）、サイズ・更新日時・属性。
const NOTIFY_FILTER: windows::Win32::Storage::FileSystem::FILE_NOTIFY_CHANGE =
    windows::Win32::Storage::FileSystem::FILE_NOTIFY_CHANGE(
        FILE_NOTIFY_CHANGE_FILE_NAME.0
            | FILE_NOTIFY_CHANGE_DIR_NAME.0
            | FILE_NOTIFY_CHANGE_SIZE.0
            | FILE_NOTIFY_CHANGE_LAST_WRITE.0
            | FILE_NOTIFY_CHANGE_ATTRIBUTES.0,
    );

/// 1 フォルダーの非再帰監視スレッドを保持するハンドル。`Drop` で確実に停止する。
pub struct DirectoryWatcher {
    /// ワーカースレッドへ停止を伝える手動リセットイベント（生ハンドルを `isize` で保持）。
    stop_event: isize,
    thread: Option<JoinHandle<()>>,
}

// SAFETY: 保持する `stop_event` は OS のイベントハンドルを表す `isize` 値で、`SetEvent` は
// スレッド安全。スレッドは生成時にハンドルの所有権を受け取り、内部で完結して解放する。
unsafe impl Send for DirectoryWatcher {}
unsafe impl Sync for DirectoryWatcher {}

impl DirectoryWatcher {
    /// `path` フォルダーの非再帰監視を開始する。変更検知時に `PostMessageW(hwnd, msg,
    /// WPARAM(token), 0)` を送る。`token` は受信側が対象（ペイン等）を識別するための値。
    ///
    /// - `events`: `Some` のとき、変更を [`FsEvent`] へ正規化（rename ペアリング込み）して列へ
    ///   蓄積する（リスト差分更新 #548・ツリー差分更新 #549）。`None`（従来のフル再列挙 #536）
    ///   では解析せず通知のみ。
    ///
    /// 監視ハンドルを開けない（実体のないパス・アクセス不可）場合は `Err` を返すので、
    /// 呼び出し側は監視なしにフォールバックする。
    pub fn new(
        path: &Path,
        hwnd: windows::Win32::Foundation::HWND,
        msg: u32,
        token: usize,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
    ) -> windows::core::Result<Self> {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // ディレクトリハンドルは overlapped + BACKUP_SEMANTICS（ディレクトリを開くのに必須）。
        // 監視中に他プロセスが読み書き・削除できるよう共有モードを広く取る。
        let dir = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )?
        };

        // 停止用の手動リセットイベント。Drop から SetEvent し、スレッドが待機を抜ける。
        let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) };
        let stop_event = match stop_event {
            Ok(h) => h,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(dir);
                }
                return Err(e);
            }
        };

        let dir_raw = dir.0 as isize;
        let stop_raw = stop_event.0 as isize;
        let hwnd_raw = hwnd.0 as isize;

        let thread = std::thread::spawn(move || {
            watch_loop(dir_raw, stop_raw, hwnd_raw, msg, token, events);
        });

        Ok(Self {
            stop_event: stop_raw,
            thread: Some(thread),
        })
    }
}

impl Drop for DirectoryWatcher {
    fn drop(&mut self) {
        // 停止イベントを発火 → スレッドが CancelIoEx で保留 IO を中断しハンドルを解放して終了。
        unsafe {
            let _ = SetEvent(HANDLE(self.stop_event as *mut _));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // 停止イベント自体はここで閉じる（ディレクトリ/IO イベントはスレッド側で解放済み）。
        unsafe {
            let _ = CloseHandle(HANDLE(self.stop_event as *mut _));
        }
    }
}

/// ワーカースレッド本体。`dir` を所有し、終了時に IO イベントと共に解放する。
fn watch_loop(
    dir_raw: isize,
    stop_raw: isize,
    hwnd_raw: isize,
    msg: u32,
    token: usize,
    events: Option<Arc<Mutex<Vec<FsEvent>>>>,
) {
    let dir = HANDLE(dir_raw as *mut _);
    let stop_event = HANDLE(stop_raw as *mut _);

    // overlapped 完了用の自動リセットイベント。WaitForMultipleObjects 後に自動でリセットされる。
    let io_event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(h) => h,
        Err(_) => {
            unsafe {
                let _ = CloseHandle(dir);
            }
            return;
        }
    };

    // FILE_NOTIFY_INFORMATION は DWORD 境界に整列する必要があるため u32 バッファで確保する。
    let mut buf = vec![0u32; 1024]; // 4 KiB
    let buf_len = (buf.len() * std::mem::size_of::<u32>()) as u32;

    // 保留中の overlapped IO はカーネルが完了まで参照するため、ループ外で保持する。
    let mut overlapped = OVERLAPPED {
        hEvent: io_event,
        ..Default::default()
    };
    let handles = [io_event, stop_event];
    // `io_pending`: ReadDirectoryChangesW が発行済みで完了待ち。
    // `pending_change`: 未通知の変更を保留中（デバウンス窓を計測中）。
    let mut io_pending = false;
    let mut pending_change = false;
    // リスト差分（events=Some）の rename ペアリング用。`RENAMED_OLD_NAME` を保持し、続く
    // `RENAMED_NEW_NAME`（同一バッファ or 次バッファ）と合成する。窓跨ぎで NEW が来ないまま
    // デバウンス満了したら削除として確定する (#548)。
    let mut pending_old: Option<String> = None;

    loop {
        if !io_pending {
            overlapped = OVERLAPPED {
                hEvent: io_event,
                ..Default::default()
            };
            let issued = unsafe {
                ReadDirectoryChangesW(
                    dir,
                    buf.as_mut_ptr().cast(),
                    buf_len,
                    false, // bWatchSubtree = FALSE（非再帰）
                    NOTIFY_FILTER,
                    None,
                    Some(&mut overlapped),
                    None,
                )
            };
            if issued.is_err() {
                break;
            }
            io_pending = true;
        }

        // 変更保留中はデバウンス窓で待ち、追加変更が来なければ TIMEOUT で確定通知する。
        // 保留が無ければ次の変更まで無限待機する。
        let timeout = if pending_change {
            DEBOUNCE_MS
        } else {
            windows::Win32::System::Threading::INFINITE
        };
        let wait = unsafe { WaitForMultipleObjects(&handles, false, timeout) };

        if wait == WAIT_OBJECT_0 {
            // 変更通知。ここでは通知せず保留にし、デバウンス窓が満了したらまとめて 1 回通知する。
            let mut bytes = 0u32;
            let io_ok = unsafe { GetOverlappedResult(dir, &overlapped, &mut bytes, false) };
            // 監視対象ディレクトリ自身が削除/リネームされ I/O が異常終了した場合、
            // `GetOverlappedResult` はエラーを返す。ここで再発行すると、削除済みハンドルへの
            // `ReadDirectoryChangesW` が即時エラー完了 → io_event が常時シグナル → 最小 index の
            // io_event を `WaitForMultipleObjects` が毎回返し stop_event が飢餓 → `FsEvent::Overflow`
            // を無限に蓄積するタイトループに陥る（Drop の `join()` も永久ブロック、Issue #572）。
            // 自身の削除/リネームは親ディレクトリ監視 (#552) と存在確認タイマーが検知するため、
            // この監視はここで終了してよい。
            if io_ok.is_err() {
                break;
            }
            // 差分更新（events=Some）: 変更を FsEvent へ正規化（rename ペアリング込み）して
            // 列へ蓄積する。bytes==0 は溢れなので Overflow を入れ、受信側にフル再列挙を促す。
            // リスト監視（None）は解析せず通知に集約する。
            if let Some(ev) = &events {
                if bytes == 0 {
                    pending_old = None;
                    if let Ok(mut g) = ev.lock() {
                        g.push(FsEvent::Overflow);
                    }
                } else {
                    let raw = parse_raw_events(&buf, bytes as usize);
                    let mut out = Vec::new();
                    pair_events(&raw, &mut pending_old, &mut out);
                    if !out.is_empty()
                        && let Ok(mut g) = ev.lock()
                    {
                        g.extend(out);
                    }
                }
            }
            io_pending = false;
            pending_change = true;
        } else if wait == WAIT_TIMEOUT {
            // デバウンス窓が満了。保留中の変更を 1 回だけ UI へ通知する。
            // 発行済みの IO はそのまま（io_pending=true）で次の変更を待ち続ける。
            if pending_change {
                // 窓内に NEW が来なかった rename OLD は削除として確定する（窓跨ぎ救済 #548）。
                if let (Some(ev), Some(old)) = (&events, pending_old.take())
                    && let Ok(mut g) = ev.lock()
                {
                    g.push(FsEvent::Removed(old));
                }
                unsafe {
                    let _ = PostMessageW(
                        Some(windows::Win32::Foundation::HWND(hwnd_raw as *mut _)),
                        msg,
                        WPARAM(token),
                        LPARAM(0),
                    );
                }
                pending_change = false;
            }
        } else {
            // 停止要求（WAIT_OBJECT_0 + 1）または待機失敗。保留中の IO を中断して終了する。
            if io_pending {
                unsafe {
                    let _ = CancelIoEx(dir, Some(&overlapped));
                    let mut bytes = 0u32;
                    // キャンセル完了まで待ってからハンドルを閉じる（カーネルのバッファ書き込み防止）。
                    let _ = GetOverlappedResult(dir, &overlapped, &mut bytes, true);
                }
            }
            break;
        }
    }

    unsafe {
        let _ = CloseHandle(io_event);
        let _ = CloseHandle(dir);
    }
}

/// `ReadDirectoryChangesW` が書き込んだ `FILE_NOTIFY_INFORMATION` 列を走査し、`(Action, 名前)` の
/// 生イベント列を返す（リスト差分更新 #548）。非再帰監視なので `FileName` は監視ルート直下の
/// 基底名。ペアリング前の素のイベント列で、合成は [`pair_events`] が行う。
fn parse_raw_events(buf: &[u32], bytes: usize) -> Vec<(FILE_ACTION, String)> {
    let mut out = Vec::new();
    let base = buf.as_ptr() as *const u8;
    let mut offset = 0usize;
    loop {
        if offset + std::mem::size_of::<FILE_NOTIFY_INFORMATION>() > bytes {
            break;
        }
        // SAFETY: offset はバッファ範囲内で、FILE_NOTIFY_INFORMATION は DWORD 整列。
        let info = unsafe { &*(base.add(offset) as *const FILE_NOTIFY_INFORMATION) };
        let name_len = info.FileNameLength as usize / std::mem::size_of::<u16>();
        let name_ptr = info.FileName.as_ptr();
        // SAFETY: FileName は FileNameLength バイト分の UTF-16 列がバッファ内に連続する。
        let name = unsafe { std::slice::from_raw_parts(name_ptr, name_len) };
        let rel = String::from_utf16_lossy(name);
        if !rel.is_empty() {
            out.push((info.Action, rel));
        }
        let next = info.NextEntryOffset as usize;
        if next == 0 {
            break;
        }
        offset += next;
    }
    out
}

/// 保持中の rename OLD があれば削除イベントとして確定し、`pending_old` をクリアする。
fn flush_pending(pending_old: &mut Option<String>, out: &mut Vec<FsEvent>) {
    if let Some(old) = pending_old.take() {
        out.push(FsEvent::Removed(old));
    }
}

/// 生イベント列 `raw`（`(Action, 名前)`）を正規化済み [`FsEvent`] へ変換する（rename coherence #548）。
///
/// `FILE_ACTION_RENAMED_OLD_NAME` を `pending_old` に保持し、続く `RENAMED_NEW_NAME` と合成して
/// 1 件の `Renamed` にする。OLD/NEW はバッファを跨ぐことがあるため `pending_old` は呼び出し間で
/// 持ち越す。OLD の直後に NEW 以外が来た場合（ありえないが防御的に）保持中の OLD を削除として
/// 確定する。NEW が単独で来た場合（先行 OLD が窓外）は追加として扱う。
fn pair_events(
    raw: &[(FILE_ACTION, String)],
    pending_old: &mut Option<String>,
    out: &mut Vec<FsEvent>,
) {
    // FILE_ACTION は newtype のため const パターンに使えず `==` 比較で分岐する。
    for (action, name) in raw {
        let a = *action;
        if a == FILE_ACTION_ADDED {
            flush_pending(pending_old, out);
            out.push(FsEvent::Added(name.clone()));
        } else if a == FILE_ACTION_REMOVED {
            flush_pending(pending_old, out);
            out.push(FsEvent::Removed(name.clone()));
        } else if a == FILE_ACTION_MODIFIED {
            flush_pending(pending_old, out);
            out.push(FsEvent::Modified(name.clone()));
        } else if a == FILE_ACTION_RENAMED_OLD_NAME {
            flush_pending(pending_old, out);
            *pending_old = Some(name.clone());
        } else if a == FILE_ACTION_RENAMED_NEW_NAME {
            match pending_old.take() {
                Some(old) => out.push(FsEvent::Renamed {
                    old_name: old,
                    new_name: name.clone(),
                }),
                None => out.push(FsEvent::Added(name.clone())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(action: FILE_ACTION, name: &str) -> (FILE_ACTION, String) {
        (action, name.to_string())
    }

    #[test]
    fn pairs_adjacent_old_and_new_into_single_rename() {
        let input = vec![
            raw(FILE_ACTION_RENAMED_OLD_NAME, "old.txt"),
            raw(FILE_ACTION_RENAMED_NEW_NAME, "new.txt"),
        ];
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(&input, &mut pending, &mut out);
        assert_eq!(
            out,
            vec![FsEvent::Renamed {
                old_name: "old.txt".into(),
                new_name: "new.txt".into(),
            }]
        );
        assert!(pending.is_none());
    }

    #[test]
    fn pairs_old_and_new_across_buffers() {
        // OLD がバッファ末尾、NEW が次バッファ先頭に分かれても 1 件に合成する。
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(
            &[raw(FILE_ACTION_RENAMED_OLD_NAME, "a")],
            &mut pending,
            &mut out,
        );
        assert!(out.is_empty());
        assert_eq!(pending, Some("a".to_string()));
        pair_events(
            &[raw(FILE_ACTION_RENAMED_NEW_NAME, "b")],
            &mut pending,
            &mut out,
        );
        assert_eq!(
            out,
            vec![FsEvent::Renamed {
                old_name: "a".into(),
                new_name: "b".into(),
            }]
        );
        assert!(pending.is_none());
    }

    #[test]
    fn lone_new_name_becomes_added() {
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(
            &[raw(FILE_ACTION_RENAMED_NEW_NAME, "moved-in.txt")],
            &mut pending,
            &mut out,
        );
        assert_eq!(out, vec![FsEvent::Added("moved-in.txt".into())]);
    }

    #[test]
    fn translates_basic_actions() {
        let input = vec![
            raw(FILE_ACTION_ADDED, "a"),
            raw(FILE_ACTION_MODIFIED, "b"),
            raw(FILE_ACTION_REMOVED, "c"),
        ];
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(&input, &mut pending, &mut out);
        assert_eq!(
            out,
            vec![
                FsEvent::Added("a".into()),
                FsEvent::Modified("b".into()),
                FsEvent::Removed("c".into()),
            ]
        );
    }

    #[test]
    fn pending_old_followed_by_unrelated_action_flushes_as_removed() {
        // OLD の直後に NEW でない動作が来たら、保持中の OLD は削除として確定する。
        let input = vec![
            raw(FILE_ACTION_RENAMED_OLD_NAME, "x"),
            raw(FILE_ACTION_ADDED, "y"),
        ];
        let mut pending = None;
        let mut out = Vec::new();
        pair_events(&input, &mut pending, &mut out);
        assert_eq!(
            out,
            vec![FsEvent::Removed("x".into()), FsEvent::Added("y".into())]
        );
        assert!(pending.is_none());
    }

    /// Issue #572 関連スモークテスト: 監視中ディレクトリ自身が削除されても、`watch_loop` が
    /// 暴走（`FsEvent::Overflow` 無限蓄積）せず `Drop`（= 停止イベント発火 + ワーカースレッド
    /// `join`）が短時間で完了することを確認する。
    ///
    /// 注意: #572 の本質的な暴走は、削除済みハンドルへの `ReadDirectoryChangesW` が即時
    /// **エラー**完了し続けることで起きる（`GetOverlappedResult` がエラーを返す経路）。この
    /// エラー完了は実環境のごみ箱送り（DELETE_PENDING）で発生するが、`remove_dir_all` による
    /// ハード削除では再現しない場合があり、本テストだけでは退行を必ずしも捕捉できない。OS 依存の
    /// 暴走そのものの検証は実機再現で担保する。ここでは「監視対象削除後にテアダウンが破綻しない」
    /// という基本不変条件のみを守る。
    #[test]
    fn drop_completes_promptly_when_watched_dir_deleted() {
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        use windows::Win32::Foundation::HWND;

        let dir = tempfile::tempdir().unwrap();
        let watched = dir.path().join("watched");
        std::fs::create_dir(&watched).unwrap();
        std::fs::write(watched.join("a.txt"), b"x").unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let watcher = DirectoryWatcher::new(
            &watched,
            HWND(std::ptr::null_mut()),
            0,
            0,
            Some(events.clone()),
        )
        .expect("watcher creation");

        // ワーカーが ReadDirectoryChangesW を発行するまで待つ。
        std::thread::sleep(Duration::from_millis(200));

        // 監視対象自身をハード削除する（FILE_SHARE_DELETE 付きハンドルがあるため DELETE_PENDING
        // となり、保留中の I/O がエラー完了する）。
        std::fs::remove_dir_all(&watched).unwrap();

        // 別スレッドで Drop（= join）を実行し、タイムアウト内に完了することを確認する。
        // 暴走していると join が返らず、recv_timeout が失敗してテストが落ちる。
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(watcher);
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(10)).is_ok(),
            "DirectoryWatcher::drop hung: watch_loop spun on the deleted directory"
        );

        // 暴走していれば Overflow が無限に積まれる。健全なら高々数件。
        let count = events.lock().unwrap().len();
        assert!(count < 1000, "watch_loop accumulated {count} events (spin)");
    }
}
