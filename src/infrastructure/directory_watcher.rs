//! ローカルフォルダーの非再帰ファイル監視（Issue #536 / 改善候補テーマ2 T2-1〜T2-3）。
//!
//! 1 フォルダーにつき専用スレッドで overlapped [`ReadDirectoryChangesW`] を回し、外部
//! （Explorer・他プロセス）での変更を検知したら呼び出し側が渡した `on_change` クロージャを
//! 呼ぶ。UI へどう通知するか（`AppMessage` の構築と post）は presentation 側の責務で、
//! ここは `WM_APP` を知らない (#685)。`events = None` の場合は変更内容を解析せず「変化が
//! あった」ことだけを伝える（バッファ溢れ = `ReadDirectoryChangesW` が 0 バイトで返る場合も
//! 同じく 1 回の通知に集約される）。その通知を受けて何をするかは呼び出し側次第で、現在の
//! 唯一の利用先は表示フォルダー自身の削除/リネームを検知するための親ディレクトリ監視
//! (#552)。受信側はこれを存在確認のきっかけとして使う。
//!
//! 監視対象は実体のあるローカルディレクトリ（[`VirtualPath::Physical`]）のみ。監視ハンドルの
//! オープン（`CreateFileW`）はワーカースレッド側で行う (#1214)。ネットワークドライブでは
//! オープンが数十秒返らないことがあり、呼び出しスレッド（UI）で開くとナビゲーション・
//! タブ切替・ツリー展開の直後に UI が固まるため。したがって [`DirectoryWatcher::new`] の復帰は
//! 「監視の立ち上げを開始した」ことしか意味せず、オープン失敗（実体のないパス等）は
//! [`DirectoryWatch::wait_until_armed`] が `false` を返すこと（とイベントが届かないこと）として
//! 現れ、ワーカーが停止要求を待ちながらオープンをリトライして一時的な失敗（ネットワーク断等）
//! から自力で回復する。停止は [`Drop`] で停止イベントを発火し、ワーカースレッド側で `CancelIoEx` →
//! ハンドル解放 → スレッド終了まで確実に行う（ハンドルリーク無し）。`Drop` 自体はワーカーを
//! 待たない（ワーカーがオープンでブロック中でも UI を巻き込まない）。
//!
//! # 変更内容の収集（Issue #548 / #549）
//!
//! 「どのエントリがどう変わったか」を知る必要がある呼び出し側（リスト差分更新 #548・ツリー
//! 差分更新 #549）は、`events`（`Arc<Mutex<Vec<FsEvent>>>`）を渡す。するとワーカースレッドが
//! `FILE_NOTIFY_INFORMATION` を解析し、監視ルート直下の基底名を運ぶ正規化済み [`FsEvent`]
//! （rename ペアリング込み）を列へ蓄積する。受信側は通知を受けたら列をドレインし、種別ごとに
//! 差分適用する。バッファ溢れ時は `Overflow` を入れ、受信側にフル再列挙を促す。`events = None`
//! （現在は親ディレクトリ監視 #552 のみ）のときは解析せず「変化あり」だけを通知する。既定は
//! `bWatchSubtree=FALSE` の非再帰監視で、ツリーは展開中ノードごとに浅い監視を張ることで
//! 再帰監視のコストを避ける。[`DirectoryWatcher::new`] の `subtree` 引数で `bWatchSubtree=TRUE`
//! の再帰監視も張れる（#2250 M1。検索結果ビューの追従などサブツリー全体の変更を要る呼び出し
//! 元向け）。再帰監視では受信バッファを 64 KiB へ拡げる（ネットワーク共有越しの
//! `ReadDirectoryChangesW` はそれを超えるバッファ長だと `ERROR_INVALID_PARAMETER` になるため、
//! その上限に合わせる）。非再帰は従来どおり 4 KiB のまま。
//!
//! [`VirtualPath::Physical`]: crate::domain::virtual_path::VirtualPath::Physical

use crate::domain::watcher::{DirectoryWatch, FsEvent};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ACTION, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
    FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_NOTIFY_INFORMATION, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::PCWSTR;

/// 変更検知後、追加の変更をまとめるデバウンス窓。窓内に変更が続けば延長し、落ち着いてから
/// 1 回だけ通知する。大量変更（一括コピー/削除）や overflow を 1 回のフル再列挙に収束させる。
/// デバウンスはこのワーカースレッド側のみに集約する。
///
/// 窓の長さは呼び出し側が [`DirectoryWatcher::new`] へ渡す（#1375。既定とクランプは
/// application 層の `WatchTuning` が持つ）。ワーカーは受け取った値をそのまま使い、設定を知らない。
/// `WaitForMultipleObjects` のタイムアウトはミリ秒なので、飽和変換で `u32` へ落とす。
fn debounce_timeout_ms(debounce: Duration) -> u32 {
    debounce.as_millis().min(u128::from(u32::MAX - 1)) as u32
}

/// 監視ハンドルのオープンに失敗したときのリトライ間隔（ミリ秒, #1214）。
///
/// オープンの非同期化で、失敗は呼び出し側からは観測できない（`new()` は `Ok` を返す）うえ、
/// 呼び出し側の「同一パスなら張り替えない」ガードにより refresh でも再試行されない。同期
/// オープン時代の `Err` → 監視なしフォールバック → refresh のたび再試行、という回復経路の
/// 代わりに、ワーカー自身が停止要求を待ちながらリトライして回復を担う（PR#1218 レビュー P2）。
/// 一時的なネットワーク断・アクセス不可からの復帰がこの間隔で拾われる。恒久的に開けない
/// パスでもリトライは続くが、監視の寿命は呼び出し側が管理しており、ナビゲーション離脱・
/// 折りたたみ・ペイン削除で `Drop` されて止まる。
const REOPEN_RETRY_MS: u32 = 2000;

/// 監視する通知種別。作成/削除/リネーム（FILE_NAME・DIR_NAME）、サイズ・更新日時・属性。
const NOTIFY_FILTER: windows::Win32::Storage::FileSystem::FILE_NOTIFY_CHANGE =
    windows::Win32::Storage::FileSystem::FILE_NOTIFY_CHANGE(
        FILE_NOTIFY_CHANGE_FILE_NAME.0
            | FILE_NOTIFY_CHANGE_DIR_NAME.0
            | FILE_NOTIFY_CHANGE_SIZE.0
            | FILE_NOTIFY_CHANGE_LAST_WRITE.0
            | FILE_NOTIFY_CHANGE_ATTRIBUTES.0,
    );

/// arming（ワーカーによる `ReadDirectoryChangesW` 初回発行）の結果を待ち合わせる状態 (#1155)。
/// `None` = 未確定、`Some(true)` = 発行成功（以後の変更は検知対象）、`Some(false)` = 発行できず
/// 監視が立ち上がらなかった。待ち側がタイムアウト満了まで固まらないよう、失敗も必ず publish する。
type ArmState = Arc<(Mutex<Option<bool>>, Condvar)>;

/// arming の結果を一度だけ確定させ、待ち側を起こす。再発行（2 回目以降のループ）では既に確定済み
/// なので何もしない。
fn publish_arm_result(armed: &ArmState, ok: bool) {
    let (lock, cv) = &**armed;
    if let Ok(mut state) = lock.lock()
        && state.is_none()
    {
        *state = Some(ok);
        cv.notify_all();
    }
}

/// 1 フォルダーの監視スレッドを保持するハンドル（既定は非再帰、`subtree=true` で再帰）。`Drop` で確実に停止する。
///
/// `Send` / `Sync` は**自動導出**に任せる（#2044）。`stop_event` を `HANDLE` でなく `isize` で
/// 持つのはそのためで、`SetEvent` はスレッド安全、スレッドはハンドルの所有権を受け取って内部で
/// 完結して解放する。`unsafe impl` を書かないことで、`Send` でないフィールドを足したときに
/// `DirectoryWatch: Send` の impl 地点で診断が出る。
pub struct DirectoryWatcher {
    /// ワーカースレッドへ停止を伝える手動リセットイベント（生ハンドルを `isize` で保持）。
    stop_event: isize,
    thread: Option<JoinHandle<()>>,
    /// ワーカーが監視要求を発行し終えたか（[`DirectoryWatch::wait_until_armed`] の観測点, #1155）。
    armed: ArmState,
}

// 稼働ハンドルとしてケイパビリティ抽象へ接続する（#693）。停止処理は `Drop` が担う。
impl DirectoryWatch for DirectoryWatcher {
    /// ワーカースレッドが終わっていなければ生きている（#2250）。監視中のフォルダーが消えると
    /// ワーカーはループを抜けて終わる（#572）。オープンのリトライ中（#1214）は生きている扱い。
    fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// ワーカースレッドが `ReadDirectoryChangesW` を発行し終える（= arming 完了）まで待つ (#1155)。
    ///
    /// `new()` はスレッドを起こした時点で復帰するため、復帰直後に起こした変更は発行前に落ちて
    /// 取りこぼされる。この窓を閉じたい呼び出し側はここで待ってから変更を起こす。発行に失敗して
    /// 監視が立ち上がらなかった場合はタイムアウトを待たずに `false` を返す。
    fn wait_until_armed(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.armed;
        // 締切は Instant の加算（オーバーフローで panic する）ではなく経過時間で持つ。
        let start = Instant::now();
        let Ok(mut state) = lock.lock() else {
            return false;
        };
        while state.is_none() {
            let Some(remaining) = timeout.checked_sub(start.elapsed()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let Ok((next, _)) = cv.wait_timeout(state, remaining) else {
                return false;
            };
            state = next;
        }
        state.unwrap_or(false)
    }
}

impl DirectoryWatcher {
    /// `path` フォルダーの監視を開始する（`subtree=true` で `bWatchSubtree` 相当の再帰監視）。変更検知時（デバウンス満了時）に `on_change`
    /// コールバックを呼ぶ。`on_change` は presentation 側で `AppMessage` を構築して UI スレッドへ
    /// post するクロージャを渡す想定（infra は WM_APP を知らない）。
    ///
    /// - `events`: `Some` のとき、変更を [`FsEvent`] へ正規化（rename ペアリング込み）して列へ
    ///   蓄積する（リスト差分更新 #548・ツリー差分更新 #549）。`None` では解析せず通知のみで、
    ///   通知後の処理は呼び出し側次第（現在の唯一の利用先は親ディレクトリ監視 #552 で、受信側は
    ///   表示フォルダー自身の存在確認のきっかけに使う）。
    ///
    /// **呼び出しスレッドではファイルシステムに触らない (#1214)。** 監視ハンドルのオープン
    /// （`CreateFileW`）はワーカースレッド側で行う。ネットワークドライブではオープンが数十秒
    /// 返らないことがあり、UI スレッド（唯一の呼び出し元）で開くとユーザー操作の直後に固まる。
    /// このため復帰は「立ち上げ開始」しか意味せず、ハンドルを開けない（実体のないパス・
    /// アクセス不可）場合も `Ok` を返す。オープン失敗は [`DirectoryWatch::wait_until_armed`] が
    /// `false` を返すこと（とイベントが届かないこと）として現れ、ワーカーが
    /// [`REOPEN_RETRY_MS`] 間隔のリトライで回復を試み続ける。`Err` はスレッド/イベント生成の
    /// 失敗（資源枯渇）のみ。
    pub fn new(
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: Duration,
        subtree: bool,
    ) -> windows::core::Result<Self> {
        // 監視ハンドルは `CreateFileW`（kernel32）で開くので `\\?\` を付ける。付けないと
        // `MAX_PATH` 超のフォルダーだけ**開けず、リトライし続けて永久に監視が立たない**（#1327）。
        // 相手は表示中の実在フォルダーなので `existing_item_wide` を通す——既定の変換だと
        // 異常名のフォルダーで**隣のフォルダーを監視する**（#1719）。
        let wide = crate::infrastructure::win32_path::existing_item_wide(path);
        let path_for_log = path.to_path_buf();

        // 停止用の手動リセットイベント。Drop から SetEvent し、スレッドが待機を抜ける。
        let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR::null())? };
        let stop_raw = stop_event.0 as isize;

        let armed: ArmState = Arc::new((Mutex::new(None), Condvar::new()));
        let armed_worker = armed.clone();
        let thread = std::thread::Builder::new()
            .name("nf-dir-watch".to_string())
            .spawn(move || {
                watch_loop(
                    wide,
                    path_for_log,
                    stop_raw,
                    on_change,
                    events,
                    armed_worker,
                    LoopSettings {
                        debounce_ms: debounce_timeout_ms(debounce),
                        subtree,
                    },
                );
            });
        let thread = match thread {
            Ok(t) => t,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(stop_event);
                }
                return Err(windows::core::Error::new(
                    windows::Win32::Foundation::E_FAIL,
                    format!("failed to spawn watcher thread: {e}"),
                ));
            }
        };

        Ok(Self {
            stop_event: stop_raw,
            thread: Some(thread),
            armed,
        })
    }
}

impl Drop for DirectoryWatcher {
    fn drop(&mut self) {
        // 停止イベントを発火 → スレッドが CancelIoEx で保留 IO を中断しハンドルを解放して終了。
        unsafe {
            let _ = SetEvent(HANDLE(self.stop_event as *mut _));
        }
        let stop_raw = self.stop_event;
        let Some(t) = self.thread.take() else {
            unsafe {
                let _ = CloseHandle(HANDLE(stop_raw as *mut _));
            }
            return;
        };
        // join はここ（呼び出しスレッド = UI）では待たず、回収専用スレッドに任せる (#1214)。
        // ワーカーが `CreateFileW` でブロック中（ネットワークドライブで数十秒）に張り替えで
        // Drop されると、同期 join では UI 停止が「装着」から「旧監視の停止」へ移るだけになる。
        // 停止イベントはワーカー終了を見届けてから閉じる。ワーカー自身に閉じさせると、自然終了
        // （監視対象の削除等）で閉じた後の Drop が再利用済みハンドル値へ SetEvent する競合があり、
        // join 済みを確認できるこの回収スレッドが唯一安全に閉じられる。
        let reaper = std::thread::Builder::new()
            .name("nf-dir-watch-reaper".to_string())
            .spawn(move || {
                let _ = t.join();
                unsafe {
                    let _ = CloseHandle(HANDLE(stop_raw as *mut _));
                }
            });
        // 回収スレッドを作れない（資源枯渇）場合、ワーカーは停止イベント発火済みなので自力で
        // ディレクトリ/IO ハンドルを解放して終わる。停止イベント 1 個のリークだけ許容して進む
        // （ここで同期 join に倒すと上記の UI 停止が戻ってしまう）。
        if let Err(e) = reaper {
            log::warn!("Failed to spawn watcher reaper thread (stop event leaked): {e}");
        }
    }
}

/// ワーカーへ渡し切る監視の設定（#1375 のデバウンス窓・#2250 の再帰指定）。
#[derive(Clone, Copy)]
struct LoopSettings {
    /// デバウンス窓（ミリ秒、[`debounce_timeout_ms`] で飽和変換済み）。
    debounce_ms: u32,
    /// `bWatchSubtree`（再帰監視）か。受信バッファ長もこれで決まる。
    subtree: bool,
}

/// ワーカースレッド本体。監視ハンドルを自分で開いて所有し、終了時に IO イベントと共に解放する。
fn watch_loop(
    wide: Vec<u16>,
    path: std::path::PathBuf,
    stop_raw: isize,
    on_change: Box<dyn Fn() + Send + 'static>,
    events: Option<Arc<Mutex<Vec<FsEvent>>>>,
    armed: ArmState,
    settings: LoopSettings,
) {
    let LoopSettings {
        debounce_ms,
        subtree,
    } = settings;
    let stop_event = HANDLE(stop_raw as *mut _);

    // ディレクトリハンドルは overlapped + BACKUP_SEMANTICS（ディレクトリを開くのに必須）。
    // 監視中に他プロセスが読み書き・削除できるよう共有モードを広く取る。呼び出しスレッド
    // （UI）ではなくここで開く (#1214): ネットワークドライブではオープンが数十秒返らない
    // ことがある。
    //
    // 開けない間は停止要求を待ちながらリトライし続ける（PR#1218 レビュー P2）。失敗は呼び出し
    // 側から観測できず再装着もされないため、一時的なネットワーク断などからの回復はここが担う。
    // 初回試行の失敗は arming 失敗として確定させる（#1155 の観測点は「初回の立ち上げの成否」を
    // 保ち、確定後に回復してもここでは覆さない。回復はイベントが届き始めることとして現れる）。
    let mut first_attempt = true;
    let dir = loop {
        match unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        } {
            Ok(h) => break h,
            Err(e) => {
                if first_attempt {
                    log::warn!("Failed to open watch handle for {path:?} (will retry): {e}");
                    publish_arm_result(&armed, false);
                    first_attempt = false;
                }
                // 停止イベントを待ちながら間隔をあける。Drop 中でも即座に抜けられる。
                if unsafe { WaitForSingleObject(stop_event, REOPEN_RETRY_MS) } == WAIT_OBJECT_0 {
                    return;
                }
            }
        }
    };

    // オープンの完了と停止要求（Drop）は競合し得る。`CreateFileW` のブロック中やリトライ待ちの
    // タイムアウト直後に停止が要求されていたら、監視 I/O を発行せずここで畳む。これは削減で
    // あって保証ではない（この確認の直後に要求が来れば、発行済み I/O は従来どおり下のループの
    // 停止観測 → `CancelIoEx` が畳む）。
    if unsafe { WaitForSingleObject(stop_event, 0) } == WAIT_OBJECT_0 {
        publish_arm_result(&armed, false);
        unsafe {
            let _ = CloseHandle(dir);
        }
        return;
    }

    // overlapped 完了用の自動リセットイベント。WaitForMultipleObjects 後に自動でリセットされる。
    let io_event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(h) => h,
        Err(_) => {
            // 監視は立ち上がらない。待ち側をタイムアウト満了まで待たせないよう失敗を確定させる。
            publish_arm_result(&armed, false);
            unsafe {
                let _ = CloseHandle(dir);
            }
            return;
        }
    };

    // FILE_NOTIFY_INFORMATION は DWORD 境界に整列する必要があるため u32 バッファで確保する。
    // 非再帰は 4 KiB。再帰監視（subtree=true）はサブツリー全体の変更を拾うため取りこぼし
    // （Overflow → フル再列挙）を避けたく 64 KiB へ拡げる。ネットワーク共有越しの
    // `ReadDirectoryChangesW` は 64 KiB を超えるバッファ長だと `ERROR_INVALID_PARAMETER` になる
    // ため、その上限を超えない。
    let buf_words = if subtree { 16 * 1024 } else { 1024 };
    let mut buf = vec![0u32; buf_words];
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
                    subtree, // bWatchSubtree
                    NOTIFY_FILTER,
                    None,
                    Some(&mut overlapped),
                    None,
                )
            };
            if issued.is_err() {
                publish_arm_result(&armed, false);
                break;
            }
            io_pending = true;
            // ここまで来れば監視要求はカーネルに積まれた = arming 完了。以後に起こった変更は
            // 検知対象になるので、待っている呼び出し側 (#1155) を解放する。
            publish_arm_result(&armed, true);
        }

        // 変更保留中はデバウンス窓で待ち、追加変更が来なければ TIMEOUT で確定通知する。
        // 保留が無ければ次の変更まで無限待機する。
        let timeout = if pending_change {
            debounce_ms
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
                on_change();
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

    /// 実監視を張るテストが使うデバウンス窓。値そのものは検証対象ではないので、既定と同じ
    /// 150ms を置いて #1375 以前と同じ条件で回す。
    const TEST_DEBOUNCE: Duration = Duration::from_millis(150);

    fn raw(action: FILE_ACTION, name: &str) -> (FILE_ACTION, String) {
        (action, name.to_string())
    }

    /// デバウンス窓のミリ秒変換は `INFINITE` へ化けない（#1375）。
    ///
    /// `WaitForMultipleObjects` のタイムアウトは `u32::MAX` が `INFINITE` そのもので、
    /// 大きすぎる窓が飽和してこの値になると**保留中の変更が永久に通知されない**
    /// （次の変更が来るまで待ち続ける）。設定側は 10 秒でクランプしているが、変換の側でも
    /// 上限の手前で止まることを固定する。
    #[test]
    fn debounce_timeout_never_becomes_infinite() {
        assert_eq!(debounce_timeout_ms(Duration::from_millis(150)), 150);
        assert_eq!(debounce_timeout_ms(Duration::ZERO), 0);
        assert_eq!(
            debounce_timeout_ms(Duration::MAX),
            u32::MAX - 1,
            "飽和先が INFINITE（u32::MAX）だと保留中の変更が通知されなくなる"
        );
        assert_ne!(
            debounce_timeout_ms(Duration::MAX),
            windows::Win32::System::Threading::INFINITE
        );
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
    /// 暴走（`FsEvent::Overflow` 無限蓄積）せずワーカースレッドが短時間で終了することを確認する。
    ///
    /// `Drop` は join をワーカー回収スレッドへ任せて即復帰する (#1214) ため、Drop の完了では
    /// 暴走を検出できない。ワーカーの終了そのものを「ワーカーが持つ `events` の clone が
    /// 手放され `strong_count` が 1 に戻る」ことで観測する。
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

        let dir = tempfile::tempdir().unwrap();
        let watched = dir.path().join("watched");
        std::fs::create_dir(&watched).unwrap();
        std::fs::write(watched.join("a.txt"), b"x").unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let watcher = DirectoryWatcher::new(
            &watched,
            Box::new(|| {}),
            Some(events.clone()),
            TEST_DEBOUNCE,
            false,
        )
        .expect("watcher creation");

        // ワーカーが ReadDirectoryChangesW を発行し終える（arming 完了）まで待つ。固定 sleep だと
        // 高負荷で発行前に削除してしまい、「保留中の I/O がエラー完了する」という検証条件が成立
        // しないまま緑になる（#572 の退行を取り逃がす）ため、観測点で待って成立を保証する (#1155)。
        assert!(
            watcher.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
            "watcher did not arm: the deletion below would not exercise a pending I/O"
        );

        // 監視対象自身をハード削除する（FILE_SHARE_DELETE 付きハンドルがあるため DELETE_PENDING
        // となり、保留中の I/O がエラー完了する）。
        std::fs::remove_dir_all(&watched).unwrap();

        // Drop は即復帰する。暴走していると watch_loop が回り続け events の clone が手放されず、
        // タイムアウトまで strong_count が下がらないことで検出される。
        drop(watcher);
        crate::tests::wait::until(
            || Arc::strong_count(&events) == 1,
            "watch_loop の終了（届かなければ、削除されたディレクトリの上で回り続けている）",
        );

        // 暴走していれば Overflow が無限に積まれる。健全なら高々数件。
        let count = events.lock().unwrap().len();
        assert!(count < 1000, "watch_loop accumulated {count} events (spin)");
    }

    /// 監視ハンドルのオープンは**呼び出しスレッドで行わない** (#1214)。
    ///
    /// 実在しないパスを渡す。同期実装なら `CreateFileW` がその場で失敗し `new()` が `Err` を
    /// 返すため、`Ok` で復帰すること自体がオープンが呼び出しスレッドから外れている検出になる
    /// （ローカルの速い FS でも非同期性を検出できる #1192/#1198 型のテスト）。オープン失敗は
    /// arming 失敗として現れ、タイムアウト満了を待たずに `false` が確定する。
    #[test]
    fn new_does_not_open_handle_on_caller_thread() {
        use std::time::Duration;

        // tempdir を作って即削除し、「確実に存在しない」パスを得る。
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        drop(dir);

        let watcher = DirectoryWatcher::new(&missing, Box::new(|| {}), None, TEST_DEBOUNCE, false)
            .expect("new() must not touch the filesystem on the caller thread");
        assert!(
            !watcher.wait_until_armed(Duration::from_secs(10)),
            "arming must fail for a missing path"
        );
    }

    /// オープンに失敗した監視は、ワーカーがリトライして**自力で回復する** (#1214, PR#1218 P2)。
    ///
    /// 非同期化でオープン失敗は呼び出し側から観測できず（`Err` は返らない）、呼び出し側の
    /// 「同一パスなら張り替えない」ガードにより refresh でも再試行されない。同期オープン時代の
    /// `Err` → 監視なしフォールバック → refresh のたび再試行、という回復経路の代わりが
    /// このリトライで、一時的に開けなかった対象が後から現れれば監視が立ち上がることを見る。
    #[test]
    fn worker_retries_open_until_directory_appears() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        let root = tempfile::tempdir().unwrap();
        let watched = root.path().join("late");

        let notified = Arc::new(AtomicBool::new(false));
        let notified_cb = notified.clone();
        let watcher = DirectoryWatcher::new(
            &watched,
            Box::new(move || notified_cb.store(true, Ordering::SeqCst)),
            None,
            TEST_DEBOUNCE,
            false,
        )
        .expect("watcher creation");
        // 初回試行の失敗は arming 失敗として確定する（回復してもこの観測点は覆さない）。
        assert!(
            !watcher.wait_until_armed(Duration::from_secs(10)),
            "arming must fail while the directory does not exist"
        );

        // 監視対象が現れる。以後のリトライでハンドルが開き、監視が立ち上がる。
        std::fs::create_dir(&watched).unwrap();

        // 立ち上がりの正確な瞬間は観測できない（armed は false で確定済み）ので、変更を
        // 起こし続けながら通知をポーリングで待つ。1 回だけの作成だと「監視が張られる前」に
        // 落ちて取りこぼされ、リトライが機能していても偽赤になる。
        let started = Instant::now();
        let mut i = 0;
        while !notified.load(Ordering::SeqCst)
            && started.elapsed() < crate::tests::wait::ASYNC_RESULT_TIMEOUT
        {
            let _ = std::fs::write(watched.join(format!("f{i}.txt")), b"x");
            i += 1;
            std::thread::sleep(Duration::from_millis(200));
        }
        assert!(
            notified.load(Ordering::SeqCst),
            "watcher did not recover after the watched directory appeared"
        );
    }

    /// 再帰監視（`subtree=true`）は監視ルート配下の**サブフォルダー内**の変更も検知し、
    /// [`FsEvent`] が運ぶ名前は監視ルートからの相対パス（`\` 区切り）になる（#2250 M1）。
    /// 非再帰監視だとこの変更は届かない——それが本テストの守る対象。
    #[test]
    fn subtree_watch_reports_paths_relative_to_the_root() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("a")).unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let watcher = DirectoryWatcher::new(
            root.path(),
            Box::new(|| {}),
            Some(events.clone()),
            TEST_DEBOUNCE,
            true,
        )
        .expect("watcher creation");
        assert!(
            watcher.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
            "subtree watcher did not arm"
        );

        std::fs::write(root.path().join("a").join("b.txt"), b"x").unwrap();

        crate::tests::wait::until(
            || {
                events
                    .lock()
                    .unwrap()
                    .contains(&FsEvent::Added("a\\b.txt".to_string()))
            },
            "FsEvent::Added(\"a\\\\b.txt\") from the subtree watch",
        );
    }

    /// 再帰監視でサブフォルダー間の rename（同一ボリューム内の move）が来たときの実際の挙動を
    /// 固定する（#2250 M1）。**実測**: `std::fs::rename` によるサブフォルダー間移動
    /// （`a\x.txt` → `c\x.txt`、同一ボリューム内）は `RENAMED_OLD_NAME`/`RENAMED_NEW_NAME` の
    /// ペアではなく、`FILE_ACTION_REMOVED`（旧親 `a` 側）+ `FILE_ACTION_ADDED`（新親 `c` 側）の
    /// 2 件として届く（`FILE_ACTION_RENAMED_*` は同一ディレクトリ内の名前変更のみで、親が
    /// 変わる move はこの通知系統に乗らない）。よって `FsEvent::Removed("a\\x.txt")` +
    /// `FsEvent::Added("c\\x.txt")` になる——これは非再帰の単一ディレクトリ内 rename とは異なる
    /// 経路なので、`pair_events` 側の変更は不要（名前は監視ルートからの相対パスとしてそのまま
    /// 通る）。
    #[test]
    fn subtree_watch_reports_cross_subfolder_move_as_remove_and_add() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("a")).unwrap();
        std::fs::create_dir(root.path().join("c")).unwrap();
        std::fs::write(root.path().join("a").join("x.txt"), b"x").unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let watcher = DirectoryWatcher::new(
            root.path(),
            Box::new(|| {}),
            Some(events.clone()),
            TEST_DEBOUNCE,
            true,
        )
        .expect("watcher creation");
        assert!(
            watcher.wait_until_armed(crate::tests::wait::ASYNC_RESULT_TIMEOUT),
            "subtree watcher did not arm"
        );

        std::fs::rename(
            root.path().join("a").join("x.txt"),
            root.path().join("c").join("x.txt"),
        )
        .unwrap();

        crate::tests::wait::until(
            || {
                let g = events.lock().unwrap();
                g.contains(&FsEvent::Removed("a\\x.txt".to_string()))
                    && g.contains(&FsEvent::Added("c\\x.txt".to_string()))
            },
            "Removed(\"a\\\\x.txt\") + Added(\"c\\\\x.txt\") from the subtree watch",
        );
    }
}
