//! IPreviewHandler を UI スレッドの外でホストする（#1363）。
//!
//! #849 のホスティングは生成から `DoPreview`・`SetRect`・`Unload` までを UI スレッドの同期 COM
//! 呼び出しで行っていた。ハンドラーはほぼすべて prevhost.exe（サロゲート）か LocalServer で
//! 動くので**クラッシュは既に隔離されている**が、**フリーズは隔離されていなかった**——
//! サロゲートが応答しない間、UI スレッドは STA のモーダルループに入ったままになる。このループは
//! 送信メッセージには答える（`WM_NULL` は即答し、OS も「応答なし」と判定しない）が、**キーや
//! マウスの入力を配送しない**ので、利用者から見れば固まっている（prevhost をサスペンドして実測:
//! 投函した `↓` が 15 秒以上処理されず、再開した直後に処理された）。
//!
//! そこで COM 呼び出しはすべて**表示 1 回につき 1 本の専用 STA スレッド**で行い、UI スレッドは
//! 命令を投函するだけで待たない。
//!
//! - 生成の完了は [`NFPV_HANDLER_DONE`] でホストへ届く。届くまでの締切を [`SessionTable`] が持ち、
//!   過ぎたらホストはフォールバックへ切り替えてそのスレッドを**放棄**する（止められないので）。
//! - 放棄したスレッドのハンドラー（CLSID）は、そのスレッドが戻ってくるまで**隔離**する。
//!   同じサロゲートは次の生成でもまた止まるので、待たずにフォールバックへ落とし、宙吊りの
//!   スレッドを積み上げない。戻ってきたら（遅れて完了が届いたら）隔離を解く。
//! - スレッドは 1 表示ごとに分ける。`Unload` が止まっても次の表示はそれを待たない。
//! - ただし**同じハンドラー（CLSID）の生成は [`MAX_LOADING_PER_CLSID`] 本までしか並べない**
//!   （#2482）。超えた要求はスレッドを立てずに 1 枠だけ保留し（後から来た要求が上書きする）、
//!   先行が戻った時点で始める。隔離は最初の締切まで働かないので、上限が無いと止まった
//!   サロゲートへ選択を送り続ける間に生成が数十本並び、戻った後もそれらの処理待ちで次の表示が
//!   10 秒以上遅れた（実測）。
//!
//! holder（ハンドラー窓を収める子ウィンドウ）は**ワーカーが作って所有する**。破棄はワーカーが
//! 自分で行い、UI 側からは非同期の窓操作（`ShowWindowAsync` / `SWP_ASYNCWINDOWPOS`）だけを
//! 掛ける。同期の窓操作は、相手のスレッドが止まっていれば UI スレッドも一緒に止まる。
//!
//! **隔離できないもの**: サロゲートを持たない in-proc ハンドラーはこのワーカーの中で動くので、
//! クラッシュはプロセスごと落ちる。そのハンドラーが自前のコードで止まった（メッセージを汲まない）
//! 場合、holder 越しに UI の窓と結ばれているので、ホストの破棄（ウィンドウを閉じる）は待たされる。
//! holder を初期化（ファイルの同期 I/O）の**後**に作るのは、NAS で止まる間まで結ばれないため。
//! out-of-proc のハンドラーが止まっただけなら、ワーカーは COM の待ちの中で送信メッセージを汲むので
//! UI は待たされない。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostMessageW,
    PostThreadMessageW, SW_HIDE, SW_SHOWNA, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER,
    SetWindowPos, ShowWindowAsync, TranslateMessage, WM_APP, WM_USER,
};

/// ワーカーが生成を終えた（成否は [`HandlerSession::outcome`]）。`wparam` に [`SessionId`]。
pub const NFPV_HANDLER_DONE: u32 = WM_USER + 0x129;

/// 締切を見回るタイマーの ID（ホスト窓の `SetTimer`）。
pub const HANDLER_WATCH_TIMER: usize = 0x1363;

/// 見回りの間隔。締切の判定はこの粒度で遅れる。
pub const HANDLER_WATCH_INTERVAL_MS: u32 = 500;

/// 生成（`CoCreateInstance` から `DoPreview` まで）を待つ上限。
///
/// Office 系のハンドラーは初回に `WINWORD.EXE -Embedding` などを起こすので、数秒は普通に
/// かかる。それより十分長く、しかし「固まった」と感じる前に打ち切れる値にしてある。
pub const HANDLER_TIMEOUT: Duration = Duration::from_secs(15);

/// 同じハンドラー（CLSID）で同時に走らせる生成の上限（#2482）。
///
/// 1 本にしてある。同じサロゲートの中では生成はほぼ直列にしか進まないので、並べても速くならず、
/// 止まったときに放棄する本数が増えるだけになる。
pub const MAX_LOADING_PER_CLSID: usize = 1;

/// ワーカーを起こすだけのスレッドメッセージ。中身は channel で運ぶ。
const WM_WAKE: u32 = WM_APP + 0x363;

pub type SessionId = u64;

// ─── 締切と隔離の表（純粋ロジック） ──────────────────────────────────────────

/// 表示を始めようとしたときの答え。
#[derive(Debug, PartialEq, Eq)]
pub enum Begin {
    /// このハンドラーで生成を始めてよい。
    Start(SessionId),
    /// このハンドラーは前回応答せず、まだ戻ってきていない。待たずにフォールバックへ落とす。
    Quarantined,
    /// 同じハンドラーの生成が上限まで走っている。スレッドを立てずに保留する
    /// （先行が決着したら [`SessionTable::poll_pending`] が答えを出す）。
    Deferred,
}

/// 保留中の要求の行き先（[`SessionTable::poll_pending`]）。
#[derive(Debug, PartialEq, Eq)]
pub enum Pending {
    /// 保留している要求は無い。
    Idle,
    /// まだ先行が走っている。待ち続ける。
    Waiting,
    /// 空いたので始めてよい。
    Start(SessionId),
    /// 先行が締切を過ぎてハンドラーが隔離された。待たずにフォールバックへ落とす。
    Quarantined,
}

/// 完了が届いたときに UI がすること。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoneAction {
    /// いま映すべきセッションが成功した。holder を見せる。
    Show,
    /// いま映すべきセッションが失敗した。生成時のフォールバックへ落とす。
    Fallback,
    /// もう映していないセッション（差し替え済み・放棄済み）。何もしない（破棄はワーカーが
    /// 既に受け取った `Unload` で行う）。
    Discard,
}

/// 生成中のセッションの締切と、応答しなかったハンドラーの隔離を持つ。UI スレッドだけが触る。
#[derive(Debug, Default)]
pub struct SessionTable {
    next_id: SessionId,
    /// いまペインに映すべきセッション。
    current: Option<SessionId>,
    /// 完了がまだ届いていないセッション → (CLSID, 締切)。差し替えたものも締切まで追う
    /// （差し替えた側が止まっていれば、同じサロゲートへの次の生成も止まるため）。
    loading: HashMap<SessionId, (u128, Instant)>,
    /// 締切を過ぎて放棄したセッション → CLSID。完了が届くまで、その CLSID を隔離する。
    hung: HashMap<SessionId, u128>,
    /// 上限に当たって保留している、いまペインに映すべき要求の CLSID（#2482）。`current` とは
    /// 同時に立たない（どちらも「いま映すべきもの」）。
    pending: Option<u128>,
}

impl SessionTable {
    /// `clsid` で新しく表示を始める。隔離中なら始めず、同じハンドラーの生成が上限まで走って
    /// いれば保留する。いずれにせよ前のセッション（と前の保留）はもう映さない。
    pub fn begin(&mut self, clsid: u128, now: Instant) -> Begin {
        self.current = None;
        let begin = self.try_start(clsid, now);
        self.pending = (begin == Begin::Deferred).then_some(clsid);
        begin
    }

    /// 保留している要求を進められるか見る。先行が決着した（[`Self::on_done`] /
    /// [`Self::on_tick`]）後に呼ぶ。`Start` / `Quarantined` を返したら保留は消える。
    pub fn poll_pending(&mut self, now: Instant) -> Pending {
        let Some(clsid) = self.pending else {
            return Pending::Idle;
        };
        let begin = self.try_start(clsid, now);
        if begin != Begin::Deferred {
            self.pending = None;
        }
        match begin {
            Begin::Start(id) => Pending::Start(id),
            Begin::Quarantined => Pending::Quarantined,
            Begin::Deferred => Pending::Waiting,
        }
    }

    /// 隔離・上限を見て、始められるなら表へ載せていま映すべきセッションにする。
    fn try_start(&mut self, clsid: u128, now: Instant) -> Begin {
        if self.is_quarantined(clsid) {
            return Begin::Quarantined;
        }
        let running = self.loading.values().filter(|(c, _)| *c == clsid).count();
        if running >= MAX_LOADING_PER_CLSID {
            return Begin::Deferred;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.loading.insert(id, (clsid, now + HANDLER_TIMEOUT));
        self.current = Some(id);
        Begin::Start(id)
    }

    /// 映している（映そうとしている）セッションと保留を手放す。内容の差し替え・ペインの破棄。
    pub fn release_current(&mut self) {
        self.current = None;
        self.pending = None;
    }

    /// 始めたセッションを、ワーカーを立てられなかったので無かったことにする。締切の表に
    /// 残すと、完了が永遠に届かないまま締切を過ぎ、その CLSID を恒久に隔離してしまう。
    pub fn abandon(&mut self, id: SessionId) {
        self.loading.remove(&id);
        if self.current == Some(id) {
            self.current = None;
        }
    }

    /// 完了が届いた。
    pub fn on_done(&mut self, id: SessionId, ok: bool) -> DoneAction {
        // 放棄したものが戻ってきた＝そのサロゲートは動いている。**その CLSID の隔離をまるごと
        // 解く**——上限（#2482）より前は速く送り続けた間に放棄したセッションが数十本になり、
        // 全部が戻るのを待つと動いているハンドラーを長く呼ばないままになった（実機: 再開から
        // 25 秒後も 10 本残った）。上限 1 のいまは同じ CLSID が 2 本並ばないが、上限を上げても
        // 全部は待たない。
        // 後から戻る残りは、表に無いので下で `Discard` になる。
        if let Some(clsid) = self.hung.remove(&id) {
            self.hung.retain(|_, c| *c != clsid);
            return DoneAction::Discard;
        }
        self.loading.remove(&id);
        if self.current != Some(id) {
            return DoneAction::Discard;
        }
        if ok {
            DoneAction::Show
        } else {
            self.current = None;
            DoneAction::Fallback
        }
    }

    /// 締切を過ぎたセッションを放棄する。**いま映すべきセッションが含まれていれば**その ID を
    /// 返す（UI はフォールバックへ切り替える）。
    pub fn on_tick(&mut self, now: Instant) -> Option<SessionId> {
        let expired: Vec<SessionId> = self
            .loading
            .iter()
            .filter(|(_, (_, deadline))| *deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        let mut current_expired = None;
        for id in expired {
            if let Some((clsid, _)) = self.loading.remove(&id) {
                self.hung.insert(id, clsid);
            }
            if self.current == Some(id) {
                self.current = None;
                current_expired = Some(id);
            }
        }
        current_expired
    }

    /// 締切を見回る必要があるか（タイマーを張り続けるか）。
    pub fn is_watching(&self) -> bool {
        !self.loading.is_empty()
    }

    pub fn is_quarantined(&self, clsid: u128) -> bool {
        self.hung.values().any(|c| *c == clsid)
    }

    pub fn current(&self) -> Option<SessionId> {
        self.current
    }
}

// ─── ワーカー ────────────────────────────────────────────────────────────────

/// ワーカーの中で生きているハンドラーへの操作。**ワーカースレッドでだけ**作られ、呼ばれる
/// （COM の STA 束縛）。
pub trait HostedOps {
    fn set_rect(&self, rc: RECT);
    fn set_focus(&self);
    /// `Unload` して holder を破棄する。
    fn unload(self: Box<Self>);
}

/// ワーカーの中でハンドラーを生成する。`holder` には作った holder を（作った時点で）書く——
/// 生成が止まっても UI がそれを隠せるように。
pub trait HandlerLoader: Send + 'static {
    fn load(self: Box<Self>, holder: &AtomicIsize) -> Option<Box<dyn HostedOps>>;
}

/// 生成の成否。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Ok,
    Failed,
}

enum Command {
    SetRect(RECT),
    SetFocus,
    Unload,
}

/// UI 側が持つ、1 回の表示ぶんのワーカーへの取っ手。drop しても待たない（[`Self::dispose`]）。
pub struct HandlerSession {
    id: SessionId,
    tx: Sender<Command>,
    thread_id: u32,
    holder: Arc<AtomicIsize>,
    outcome: Arc<Mutex<Outcome>>,
    disposed: bool,
}

impl HandlerSession {
    /// ワーカーを起こして生成を始める。**生成を待たずに返る。** 終わると `notify` が
    /// （ワーカースレッドから）呼ばれる。
    ///
    /// `keep_alive` はハンドラーがファイルを掴んでいる間生かしておくもの（仮想ファイルの一時
    /// ディレクトリ）。ワーカーが終わるときに一緒に落ちる。
    pub fn start<K: Send + 'static>(
        id: SessionId,
        loader: Box<dyn HandlerLoader>,
        keep_alive: K,
        notify: Box<dyn FnOnce() + Send>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = channel::<Command>();
        let holder = Arc::new(AtomicIsize::new(0));
        let outcome = Arc::new(Mutex::new(Outcome::Pending));
        // スレッド ID だけはここで待つ（メッセージキューを作り終えた合図。COM はまだ呼ばない
        // ので一瞬で返る）。キューが無いうちの `PostThreadMessageW` は黙って失敗する。
        let (tid_tx, tid_rx) = channel::<u32>();
        let w_holder = holder.clone();
        let w_outcome = outcome.clone();
        std::thread::Builder::new()
            .name(format!("preview-handler-{id}"))
            .spawn(move || {
                worker_main(loader, rx, tid_tx, &w_holder, &w_outcome, notify);
                drop(keep_alive);
            })?;
        let thread_id = tid_rx
            .recv()
            .map_err(|_| std::io::Error::other("preview handler worker exited before start"))?;
        Ok(Self {
            id,
            tx,
            thread_id,
            holder,
            outcome,
            disposed: false,
        })
    }

    pub fn id(&self) -> SessionId {
        self.id
    }

    pub fn outcome(&self) -> Outcome {
        *self.outcome.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// ワーカーが作った holder（まだなら `None`）。
    pub fn holder(&self) -> Option<HWND> {
        let raw = self.holder.load(Ordering::Acquire);
        (raw != 0).then_some(HWND(raw as *mut _))
    }

    /// holder を `rc`（ホストのクライアント座標）へ動かし、ハンドラーへ新しい矩形を伝える。
    /// どちらも待たない。
    pub fn set_bounds(&self, rc: RECT) {
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if let Some(holder) = self.holder() {
            // SAFETY: holder はワーカー所有の窓。非同期の位置変更は相手を待たない。
            unsafe {
                let _ = SetWindowPos(
                    holder,
                    None,
                    rc.left,
                    rc.top,
                    w,
                    h,
                    SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        self.send(Command::SetRect(RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        }));
    }

    /// holder を見せる（待たない）。
    pub fn show(&self) {
        if let Some(holder) = self.holder() {
            // SAFETY: 非同期の表示切り替え。
            unsafe {
                let _ = ShowWindowAsync(holder, SW_SHOWNA);
            }
        }
    }

    pub fn set_focus(&self) {
        self.send(Command::SetFocus);
    }

    /// 表示をやめる。holder を隠し、ワーカーへ `Unload` を投函する。**ワーカーが止まっていても
    /// 待たない**——止まっているなら、戻ってきた時点で `Unload` を拾って片付ける。
    pub fn dispose(&mut self) {
        if self.disposed {
            return;
        }
        self.disposed = true;
        if let Some(holder) = self.holder() {
            // SAFETY: 非同期の表示切り替え。
            unsafe {
                let _ = ShowWindowAsync(holder, SW_HIDE);
            }
        }
        self.send(Command::Unload);
    }

    fn send(&self, cmd: Command) {
        if self.tx.send(cmd).is_ok() {
            // SAFETY: 起こすだけ。取りこぼしてもワーカーは各命令の後で channel を読み直す。
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for HandlerSession {
    fn drop(&mut self) {
        self.dispose();
    }
}

/// `notify` の実体: ホスト窓へ [`NFPV_HANDLER_DONE`] を投函する。
pub fn post_done_to(host: HWND, id: SessionId) -> Box<dyn FnOnce() + Send> {
    let host = host.0 as isize;
    Box::new(move || {
        // SAFETY: 投函だけ。ホストが既に無ければ失敗して捨てられる。
        unsafe {
            let _ = PostMessageW(
                Some(HWND(host as *mut _)),
                NFPV_HANDLER_DONE,
                WPARAM(id as usize),
                LPARAM(0),
            );
        }
    })
}

/// ワーカーの OLE 初期化（RAII）。UI スレッドと同じく `OleInitialize` にする——in-proc で動く
/// ハンドラーはこのスレッドで窓を作り、`RegisterDragDrop` や OLE クリップボードを使いうる。
/// `CoInitializeEx` だけでは、それらが `CO_E_NOTINITIALIZED` で黙って失敗する。
struct OleScope {
    initialized: bool,
}

impl OleScope {
    fn new() -> Self {
        // SAFETY: このスレッドを STA + OLE として初期化するだけ。
        let initialized = unsafe { windows::Win32::System::Ole::OleInitialize(None) }.is_ok();
        Self { initialized }
    }
}

impl Drop for OleScope {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: `new` で成功した初期化と対にする。
            unsafe { windows::Win32::System::Ole::OleUninitialize() };
        }
    }
}

fn worker_main(
    loader: Box<dyn HandlerLoader>,
    rx: Receiver<Command>,
    tid_tx: Sender<u32>,
    holder: &AtomicIsize,
    outcome: &Mutex<Outcome>,
    notify: Box<dyn FnOnce() + Send>,
) {
    let _ole = OleScope::new();
    // SAFETY: このスレッドのメッセージキューを作るだけ。
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let _ = tid_tx.send(windows::Win32::System::Threading::GetCurrentThreadId());
    }
    // ローダーが panic しても完了は必ず届ける。届かないと、締切を過ぎたところでその CLSID が
    // 恒久に隔離される（戻ってくる見込みが無いので解けない）。
    let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| loader.load(holder)))
        .ok()
        .flatten();
    if loaded.is_none() {
        // holder はワーカーが既に壊している。UI がその古い値へ窓操作を投げないよう消す。
        holder.store(0, Ordering::Release);
    }
    *outcome.lock().unwrap_or_else(|e| e.into_inner()) = if loaded.is_some() {
        Outcome::Ok
    } else {
        Outcome::Failed
    };
    notify();
    let Some(ops) = loaded else {
        return;
    };
    let mut ops = Some(ops);
    loop {
        // 命令を先に全部さばく。COM 呼び出し中のモーダルループが起こし役のメッセージを
        // 食べても、ここで読み直すので取りこぼさない。
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                Command::SetRect(rc) => {
                    if let Some(o) = ops.as_ref() {
                        o.set_rect(rc);
                    }
                }
                Command::SetFocus => {
                    if let Some(o) = ops.as_ref() {
                        o.set_focus();
                    }
                }
                Command::Unload => {
                    if let Some(o) = ops.take() {
                        o.unload();
                    }
                    holder.store(0, Ordering::Release);
                    return;
                }
            }
        }
        // SAFETY: このスレッドの窓（holder・in-proc ハンドラーの窓）へメッセージを配る。
        unsafe {
            let mut msg = MSG::default();
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 == 0 || r.0 == -1 {
                // WM_QUIT / エラー。取っ手が落ちた後の片付けは drop に任せる。
                if let Some(o) = ops.take() {
                    o.unload();
                }
                return;
            }
            if msg.hwnd.0.is_null() && msg.message == WM_WAKE {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ─── 実物のローダー（COM） ───────────────────────────────────────────────────

/// CLSID からハンドラーを生成し、`host` の子に作った holder の中で `DoPreview` する。
pub struct ComLoader {
    /// ホスト窓（`HWND` は `Send` でないので数値で運ぶ）。
    pub host: isize,
    pub clsid: u128,
    pub file_path: PathBuf,
    /// holder の初期矩形（ホストのクライアント座標）。
    pub rect: RECT,
}

impl HandlerLoader for ComLoader {
    fn load(self: Box<Self>, holder_out: &AtomicIsize) -> Option<Box<dyn HostedOps>> {
        // SAFETY: このワーカーは `ComScope` で STA を初期化済み。
        unsafe {
            com::create_hosted_handler(
                self.host,
                self.clsid,
                &self.file_path,
                self.rect,
                holder_out,
            )
        }
        .map(|h| Box::new(h) as Box<dyn HostedOps>)
        .inspect_err(|e| {
            log::debug!(
                "preview: handler create failed clsid={:032x} err={e:?}",
                self.clsid
            );
        })
        .ok()
    }
}

mod com {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows::Win32::UI::Shell::IPreviewHandler;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetClientRect, WS_CHILD, WS_CLIPCHILDREN,
    };
    use windows::core::{PCWSTR, w};

    /// ワーカーの中で生きているハンドラーと、それを収める holder。
    pub struct ComHosted {
        handler: IPreviewHandler,
        holder: HWND,
    }

    impl HostedOps for ComHosted {
        fn set_rect(&self, rc: RECT) {
            // SAFETY: ハンドラーを作ったワーカースレッドから呼ぶ。
            unsafe {
                let _ = self.handler.SetRect(&rc);
            }
        }

        fn set_focus(&self) {
            // SAFETY: 同上。
            unsafe {
                let _ = self.handler.SetFocus();
            }
        }

        fn unload(self: Box<Self>) {
            // まずハンドラーへ Unload を促し、続けて holder を破棄する（#849）。holder は
            // このスレッドの窓なので DestroyWindow でき、その配下のハンドラー窓（別プロセス窓を
            // 含む）も一緒に片付く。Unload/Release だけでは孤児のプレビュー窓がペインに残る。
            // SAFETY: ハンドラーと holder を作ったワーカースレッドから呼ぶ。
            unsafe {
                let _ = self.handler.Unload();
                let _ = DestroyWindow(self.holder);
            }
        }
    }

    /// CLSID からプレビューハンドラーを生成し、`host` の子に作った holder の中で `DoPreview`
    /// する（#849）。
    ///
    /// ハンドラーを `host` 直下ではなく専用 holder の中でホストするのは、out-of-proc ハンドラー
    /// （例: Adobe PDF）が `Unload()`/`Release()` してもウィンドウを即座に破棄しないため。
    /// 破棄時に holder を `DestroyWindow` すれば、その配下のハンドラー窓ごと片付けられる。
    ///
    /// holder は**非表示で作る**。見せるかどうかは UI が完了を受けてから決める（締切を過ぎて
    /// 放棄した後に遅れて成功した表示を、ペインへ出さないため）。
    ///
    /// # Safety
    /// STA を初期化したワーカースレッドから呼ぶこと。
    pub unsafe fn create_hosted_handler(
        host: isize,
        clsid: u128,
        file_path: &Path,
        rect: RECT,
        holder_out: &AtomicIsize,
    ) -> windows::core::Result<ComHosted> {
        use windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance,
        };
        use windows::core::{GUID, Interface};

        unsafe {
            let guid = GUID::from_u128(clsid);
            // プレビューハンドラーは prevhost.exe サロゲート（LOCAL_SERVER）での隔離実行を
            // 前提に登録されているものが多く（AppID に DllSurrogate）、in-proc で生成すると
            // DoPreview が失敗する（例: Adobe PDF Preview Handler は E_FAIL）。Explorer と
            // 同様にサロゲートを優先し、サロゲート未登録のハンドラーのみ in-proc へ落とす。
            // **両フラグの同時指定は COM が INPROC を優先するので不可。**
            let obj: windows::core::IUnknown =
                match CoCreateInstance(&guid, None, CLSCTX_LOCAL_SERVER) {
                    Ok(o) => o,
                    Err(_) => CoCreateInstance(&guid, None, CLSCTX_INPROC_SERVER)?,
                };
            initialize_handler_object(&obj, file_path)?;
            let handler: IPreviewHandler = obj.cast()?;

            // **holder はここまで済んでから作る。** holder は UI スレッドの窓の子なので、作った
            // 時点で両スレッドが結ばれ、UI 側の同期の窓操作（ホストの破棄など）がこのスレッドを
            // 待つようになる。上の初期化はファイルを同期 I/O で開く（NAS なら数十秒止まり、その
            // 間メッセージを汲まない）ので、その間に結ばれていると UI まで止まる。作った値は
            // すぐ UI へ見せる——この先（`DoPreview`）で止まっても UI はそれを隠せる。
            let holder = CreateWindowExW(
                Default::default(),
                w!("Static"),
                w!(""),
                WS_CHILD | WS_CLIPCHILDREN,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                Some(HWND(host as *mut _)),
                None,
                None,
                None,
            )?;
            holder_out.store(holder.0 as isize, Ordering::Release);

            let mut hrc = RECT::default();
            let _ = GetClientRect(holder, &mut hrc);
            let hosted = (|| -> windows::core::Result<()> {
                handler.SetWindow(holder, &hrc)?;
                handler.SetRect(&hrc)?;
                handler.DoPreview()?;
                Ok(())
            })();
            match hosted {
                Ok(()) => Ok(ComHosted { handler, holder }),
                Err(e) => {
                    let _ = handler.Unload();
                    let _ = DestroyWindow(holder);
                    Err(e)
                }
            }
        }
    }

    /// プレビューハンドラーの COM オブジェクトを、対応する初期化インターフェースで初期化する。
    ///
    /// `IInitializeWithFile`（実ファイルパス）→ `IInitializeWithItem`（`IShellItem`）→
    /// `IInitializeWithStream`（`IStream`）の順に試し、いずれもハンドラーが実装していなければ
    /// `E_NOINTERFACE` を返す（Adobe は Stream のみ実装）。すべて読み取り専用（`STGM_READ`）で開く。
    ///
    /// # Safety
    /// STA を初期化したスレッドから呼ぶこと。
    unsafe fn initialize_handler_object(
        obj: &windows::core::IUnknown,
        file_path: &Path,
    ) -> windows::core::Result<()> {
        use windows::Win32::Foundation::E_NOINTERFACE;
        use windows::Win32::System::Com::STGM_READ;
        use windows::Win32::UI::Shell::PropertiesSystem::{
            IInitializeWithFile, IInitializeWithStream,
        };
        use windows::Win32::UI::Shell::{
            IInitializeWithItem, IShellItem, SHCreateItemFromParsingName, SHCreateStreamOnFileEx,
        };
        use windows::core::Interface;

        unsafe {
            let wide: Vec<u16> = file_path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let path_pcwstr = PCWSTR(wide.as_ptr());

            // 1. IInitializeWithFile（最も一般的・実ファイルパスを直接渡す）。
            if let Ok(init) = obj.cast::<IInitializeWithFile>() {
                return init.Initialize(path_pcwstr, STGM_READ.0);
            }

            // 2. IInitializeWithItem（IShellItem 経由）。
            if let Ok(init) = obj.cast::<IInitializeWithItem>() {
                let item: IShellItem = SHCreateItemFromParsingName(path_pcwstr, None)?;
                return init.Initialize(&item, STGM_READ.0);
            }

            // 3. IInitializeWithStream（読み取り専用の IStream 経由）。
            if let Ok(init) = obj.cast::<IInitializeWithStream>() {
                let stream = SHCreateStreamOnFileEx(
                    path_pcwstr,
                    STGM_READ.0,
                    windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL.0,
                    false,
                    None,
                )?;
                return init.Initialize(&stream, STGM_READ.0);
            }

            Err(E_NOINTERFACE.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::wait::ASYNC_RESULT_TIMEOUT;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::RecvTimeoutError;

    const A: u128 = 0xA;
    const B: u128 = 0xB;

    #[test]
    fn loading_session_times_out_and_quarantines_clsid() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(id) = t.begin(A, t0) else {
            panic!("should start")
        };
        assert_eq!(
            t.on_tick(t0 + HANDLER_TIMEOUT - Duration::from_millis(1)),
            None
        );
        assert!(!t.is_quarantined(A));
        assert_eq!(t.on_tick(t0 + HANDLER_TIMEOUT), Some(id));
        assert!(t.is_quarantined(A));
        assert!(!t.is_quarantined(B));
        assert_eq!(t.current(), None);
        assert!(!t.is_watching());
    }

    #[test]
    fn late_completion_after_timeout_is_disposed_and_lifts_quarantine() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(id) = t.begin(A, t0) else {
            panic!("should start")
        };
        t.on_tick(t0 + HANDLER_TIMEOUT);
        // 遅れて成功しても映さない（既にフォールバックを出している）。
        assert_eq!(t.on_done(id, true), DoneAction::Discard);
        assert!(!t.is_quarantined(A));
        assert!(matches!(t.begin(A, t0), Begin::Start(_)));
    }

    #[test]
    fn one_returning_session_lifts_quarantine_for_its_clsid() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(first) = t.begin(A, t0) else {
            panic!()
        };
        let Begin::Start(other) = t.begin(B, t0) else {
            panic!()
        };
        t.on_tick(t0 + HANDLER_TIMEOUT);
        assert!(t.is_quarantined(A) && t.is_quarantined(B));

        assert_eq!(t.on_done(first, false), DoneAction::Discard);
        assert!(!t.is_quarantined(A), "1 本戻れば A は動いている");
        assert!(t.is_quarantined(B), "別のハンドラーの隔離は残す");
        assert_eq!(t.on_done(other, false), DoneAction::Discard);
        assert!(!t.is_quarantined(B));
    }

    /// 同じハンドラーで放棄が複数本あっても、1 本戻れば隔離をまるごと解く。上限 1 のもとでは
    /// `begin` 経由で 2 本並ばないので、表へ直接積んで押さえる（上限を上げたときの保険）。
    #[test]
    fn one_returning_session_lifts_quarantine_even_with_several_hung() {
        let mut t = SessionTable::default();
        t.hung.insert(1, A);
        t.hung.insert(2, A);
        t.hung.insert(3, B);
        assert_eq!(t.on_done(1, true), DoneAction::Discard);
        assert!(!t.is_quarantined(A), "残りの 1 本を待たない");
        assert!(t.is_quarantined(B));
        assert_eq!(t.on_done(2, true), DoneAction::Discard);
    }

    #[test]
    fn completion_for_replaced_session_is_not_shown() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(first) = t.begin(A, t0) else {
            panic!()
        };
        let Begin::Start(second) = t.begin(B, t0) else {
            panic!()
        };
        assert_eq!(t.on_done(first, true), DoneAction::Discard);
        assert_eq!(t.on_done(second, true), DoneAction::Show);

        // 内容が非ハンドラーへ差し替わった後の完了も映さない。
        let Begin::Start(third) = t.begin(A, t0) else {
            panic!()
        };
        t.release_current();
        assert_eq!(t.on_done(third, true), DoneAction::Discard);
    }

    #[test]
    fn replaced_but_hung_session_still_quarantines() {
        // 差し替えた側が締切までに戻らなければ、同じサロゲートへの次の生成も止まる。
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(_first) = t.begin(A, t0) else {
            panic!()
        };
        let Begin::Start(_second) = t.begin(B, t0) else {
            panic!()
        };
        t.release_current();
        assert_eq!(
            t.on_tick(t0 + HANDLER_TIMEOUT),
            None,
            "映していないので切り替え不要"
        );
        assert!(t.is_quarantined(A));
        assert!(t.is_quarantined(B));
    }

    #[test]
    fn abandoned_session_never_quarantines() {
        // ワーカーを立てられなかったセッションは完了が届かない。締切の表に残ると、締切を
        // 過ぎたところでその CLSID を恒久に隔離してしまう。
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(id) = t.begin(A, t0) else {
            panic!()
        };
        t.abandon(id);
        assert_eq!(t.current(), None);
        assert!(!t.is_watching());
        assert_eq!(t.on_tick(t0 + HANDLER_TIMEOUT), None);
        assert!(!t.is_quarantined(A));
    }

    #[test]
    fn failed_completion_falls_back() {
        let mut t = SessionTable::default();
        let Begin::Start(id) = t.begin(A, Instant::now()) else {
            panic!()
        };
        assert_eq!(t.on_done(id, false), DoneAction::Fallback);
        assert_eq!(t.current(), None);
        assert!(!t.is_watching());
    }

    #[test]
    fn quarantined_clsid_skips_loading() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        t.begin(A, t0);
        t.on_tick(t0 + HANDLER_TIMEOUT);
        assert_eq!(t.begin(A, t0 + HANDLER_TIMEOUT), Begin::Quarantined);
        assert!(
            !t.is_watching(),
            "隔離中は締切を張らない（スレッドを立てない）"
        );
        assert!(matches!(t.begin(B, t0), Begin::Start(_)));
    }

    // ─── 同じハンドラーの並行生成の上限（#2482） ───

    #[test]
    fn second_load_of_same_clsid_is_deferred_until_first_returns() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(first) = t.begin(A, t0) else {
            panic!()
        };
        assert_eq!(
            t.begin(A, t0),
            Begin::Deferred,
            "先行が走っている間は立てない"
        );
        assert_eq!(
            t.begin(A, t0),
            Begin::Deferred,
            "後の要求が保留を上書きする"
        );
        assert_eq!(t.current(), None);
        assert_eq!(t.poll_pending(t0), Pending::Waiting);

        // 先行は差し替え済みなので映さないが、空いたので保留が始まる。
        assert_eq!(t.on_done(first, true), DoneAction::Discard);
        let Pending::Start(latest) = t.poll_pending(t0) else {
            panic!("先行が戻れば保留が始まる")
        };
        assert_eq!(t.current(), Some(latest));
        assert_eq!(t.poll_pending(t0), Pending::Idle, "保留は 1 回だけ始まる");
        assert_eq!(t.on_done(latest, true), DoneAction::Show);
    }

    #[test]
    fn deferred_request_falls_back_when_occupant_times_out() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        t.begin(A, t0);
        assert_eq!(t.begin(A, t0), Begin::Deferred);
        assert_eq!(
            t.on_tick(t0 + HANDLER_TIMEOUT),
            None,
            "映すべきものは保留側なのでセッションの切り替えは無い"
        );
        assert_eq!(t.poll_pending(t0 + HANDLER_TIMEOUT), Pending::Quarantined);
        assert_eq!(t.poll_pending(t0 + HANDLER_TIMEOUT), Pending::Idle);
        assert!(!t.is_watching());
    }

    /// 止まったハンドラーへ締切まで選択を送り続けても、放棄するのは上限ぶんだけ（受け入れ条件）。
    #[test]
    fn rapid_selection_on_hung_handler_abandons_at_most_cap() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let mut last = t0;
        for i in 0..50 {
            last = t0 + Duration::from_millis(i * 280);
            t.begin(A, last);
        }
        assert!(t.loading.len() <= MAX_LOADING_PER_CLSID, "並べていない");
        // **どの要求の締切も過ぎた時刻**で見回る。最初の締切だけで見ると、上限が無くても
        // 期限切れは 1 本しか数えられない。
        t.on_tick(last + HANDLER_TIMEOUT);
        assert_eq!(t.hung.len(), MAX_LOADING_PER_CLSID);
        assert!(!t.is_watching());
    }

    #[test]
    fn other_clsid_is_not_deferred() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        t.begin(A, t0);
        assert!(matches!(t.begin(B, t0), Begin::Start(_)));
    }

    #[test]
    fn release_drops_deferred_request() {
        let mut t = SessionTable::default();
        let t0 = Instant::now();
        let Begin::Start(first) = t.begin(A, t0) else {
            panic!()
        };
        assert_eq!(t.begin(A, t0), Begin::Deferred);
        t.release_current();
        assert_eq!(t.on_done(first, true), DoneAction::Discard);
        assert_eq!(t.poll_pending(t0), Pending::Idle, "手放した要求は始めない");
        assert!(!t.is_watching());
    }

    // ─── ワーカー ───

    /// 合図が来るまで生成を止めておく偽のローダー。
    struct GatedLoader {
        gate: Receiver<bool>,
        unloaded: Arc<AtomicBool>,
    }

    struct FakeHosted {
        unloaded: Arc<AtomicBool>,
    }

    impl HostedOps for FakeHosted {
        fn set_rect(&self, _: RECT) {}
        fn set_focus(&self) {}
        fn unload(self: Box<Self>) {
            self.unloaded.store(true, Ordering::SeqCst);
        }
    }

    impl HandlerLoader for GatedLoader {
        fn load(self: Box<Self>, _: &AtomicIsize) -> Option<Box<dyn HostedOps>> {
            match self.gate.recv() {
                Ok(true) => Some(Box::new(FakeHosted {
                    unloaded: self.unloaded,
                })),
                _ => None,
            }
        }
    }

    fn gated() -> (Sender<bool>, Box<GatedLoader>, Arc<AtomicBool>) {
        let (gate_tx, gate) = channel();
        let unloaded = Arc::new(AtomicBool::new(false));
        (
            gate_tx,
            Box::new(GatedLoader {
                gate,
                unloaded: unloaded.clone(),
            }),
            unloaded,
        )
    }

    /// 生成を関門で止めたまま `start` が**戻ってくること自体**が「待たない」ことの証明になる
    /// （待つ実装ならここで永久に止まる）。所要時間は表明しない——負荷の高い機械では
    /// スレッドの起動だけで数百 ms かかり、遅延の検査に化ける（#1689）。
    #[test]
    fn blocking_loader_does_not_block_start() {
        let (gate, loader, _) = gated();
        let (done_tx, done_rx) = channel();
        let session = HandlerSession::start(
            1,
            loader,
            (),
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        )
        .expect("spawn");
        assert_eq!(
            done_rx.recv_timeout(Duration::from_millis(200)),
            Err(RecvTimeoutError::Timeout),
            "止まっている間は完了しない"
        );
        assert_eq!(session.outcome(), Outcome::Pending);
        gate.send(true).unwrap();
        done_rx
            .recv_timeout(ASYNC_RESULT_TIMEOUT)
            .expect("合図の後に完了が届く");
        assert_eq!(session.outcome(), Outcome::Ok);
    }

    /// 止まったワーカーの破棄が戻ってくること自体が「待たない」ことの証明（同上）。
    #[test]
    fn dispose_of_hung_session_returns_immediately() {
        let (gate, loader, unloaded) = gated();
        let (done_tx, done_rx) = channel();
        let mut session = HandlerSession::start(
            2,
            loader,
            (),
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        )
        .expect("spawn");
        session.dispose();
        drop(session);
        assert!(!unloaded.load(Ordering::SeqCst));
        // 戻ってきたら、先に投函しておいた Unload を拾って片付ける。
        gate.send(true).unwrap();
        done_rx.recv_timeout(ASYNC_RESULT_TIMEOUT).expect("完了");
        crate::tests::wait::until(|| unloaded.load(Ordering::SeqCst), "戻った後の Unload");
    }

    #[test]
    fn failed_load_reports_failure() {
        let (gate, loader, _) = gated();
        let (done_tx, done_rx) = channel();
        let session = HandlerSession::start(
            3,
            loader,
            (),
            Box::new(move || {
                let _ = done_tx.send(());
            }),
        )
        .expect("spawn");
        gate.send(false).unwrap();
        done_rx.recv_timeout(ASYNC_RESULT_TIMEOUT).expect("完了");
        assert_eq!(session.outcome(), Outcome::Failed);
    }
}
