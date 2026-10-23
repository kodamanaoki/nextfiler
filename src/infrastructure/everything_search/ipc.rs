//! Everything 1.4 の IPC（`WM_COPYDATA` / `EVERYTHING_IPC_COPYDATA_QUERY2W`）クライアント（#651）。
//!
//! SDK の DLL（`Everything64.dll`）は Everything 本体に同梱されておらず、HTTP サーバーも既定で
//! 無効なので、常駐する `Everything.exe` と話せる経路は **`WM_COPYDATA` の IPC だけ**である
//! （2026-09-14 開発機で実測）。プロトコルは `Everything_IPC.h` の QUERY2 に従い、依存を足さず
//! ここで直接組む。
//!
//! # 往復の形
//!
//! 1. `FindWindowW("EVERYTHING_TASKBAR_NOTIFICATION")` で Everything の IPC 窓を引く。
//! 2. 自分のスレッドに**メッセージ専用窓**（`HWND_MESSAGE`）を作り、その `HWND` を要求に載せる。
//! 3. `EVERYTHING_IPC_QUERY2`（7 DWORD のヘッダー + UTF-16 の検索文字列 + NUL）を
//!    `WM_COPYDATA` で送る（`dwData = 18`）。
//! 4. Everything は結果一覧（`EVERYTHING_IPC_LIST2`）を**自分の窓へ `WM_COPYDATA` で送り返す**。
//!    返信は `SendMessage` で届くので、受け取るにはこちらがメッセージを取り出していなければ
//!    ならない——[`ReplyWindow::query`] は締切とキャンセルを見ながら `PeekMessageW` を回す。
//!
//! この形は**列挙ワーカーのスレッド**で完結させる。UI スレッドで回すと、返信を待つ間に
//! 無関係なメッセージ（描画・入力）まで捌くことになる。
//!
//! # 返信の読み方
//!
//! `EVERYTHING_IPC_LIST2` = ヘッダー 5 DWORD（`totitems` / `numitems` / `offset` /
//! `request_flags` / `sort_type`）+ `numitems` 個の `{ flags, data_offset }` + データ本体。各項目の
//! データは**要求フラグのビット順**に並び、文字列は `DWORD len` + `(len + 1)` WCHAR（NUL 込み）、
//! サイズは `LARGE_INTEGER`、日時は `FILETIME`、属性は `DWORD`。実測の落とし穴:
//!
//! - **ドライブ直下の項目は `PATH` が `C:`（`\` 無し）で返る。** `Path::join` すると
//!   `C:pagefile.sys`（ドライブ相対）になるので、`FULL_PATH_AND_NAME` を要求してそれを使う。
//! - `index_attributes=0` の索引でも `ATTRIBUTES` / `DATE_CREATED` は返る（Everything が
//!   ディスクから拾う。20000 件で +0.3 秒）。
//!
//! バイト列の解釈（[`parse_reply`]）は Win32 に触れない純関数で、手組みのバイト列でテストする。

use crate::infrastructure::filetime_utils::filetime_to_system_time;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GWLP_USERDATA,
    GetWindowLongPtrW, HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, QS_ALLINPUT, RegisterClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA, WM_USER,
    WNDCLASSW,
};
use windows::core::{PCWSTR, w};

/// Everything 1.4 の IPC 窓のクラス名。
///
/// 1.5 alpha の既定の窓（`…_(1.5a)`）は**引かない**。QUERY2 自体は互換だが、設定ファイルが
/// `Everything-1.5a.ini` で鍵の綴りも 1.4 と違い、[`coverage`](super::coverage) が基底の被覆を
/// 証明できない。1.5 が `alpha_instance=0` で 1.4 と同じ窓を出しているときは
/// [`is_supported_version`] が版で弾く。
const IPC_WINDOW_CLASSES: [PCWSTR; 1] = [w!("EVERYTHING_TASKBAR_NOTIFICATION")];

/// `COPYDATASTRUCT.dwData`: `EVERYTHING_IPC_COPYDATA_QUERY2W`。
const COPYDATA_QUERY2W: usize = 18;

/// 返信の `dwData`。要求に載せて Everything がそのまま返す値。Everything 以外から届いた
/// `WM_COPYDATA` を取り違えないための目印で、値そのものに意味は無い。
const REPLY_ID: usize = 0x4E46_3635; // "NF65"

/// `EVERYTHING_WM_IPC`（`WM_USER`）で引ける版番号の `wParam`。
const IPC_GET_MAJOR_VERSION: usize = 0;
const IPC_GET_MINOR_VERSION: usize = 1;
const IPC_GET_REVISION: usize = 2;
const IPC_GET_BUILD_NUMBER: usize = 3;

/// `EVERYTHING_IPC_QUERY2.request_flags` のビット。返信データはこの順に並ぶ。
pub const REQUEST_NAME: u32 = 0x0000_0001;
pub const REQUEST_PATH: u32 = 0x0000_0002;
pub const REQUEST_FULL_PATH_AND_NAME: u32 = 0x0000_0004;
pub const REQUEST_EXTENSION: u32 = 0x0000_0008;
pub const REQUEST_SIZE: u32 = 0x0000_0010;
pub const REQUEST_DATE_CREATED: u32 = 0x0000_0020;
pub const REQUEST_DATE_MODIFIED: u32 = 0x0000_0040;
pub const REQUEST_DATE_ACCESSED: u32 = 0x0000_0080;
pub const REQUEST_ATTRIBUTES: u32 = 0x0000_0100;

/// このクライアントが要求するフィールド。[`parse_reply`] はこの組み合わせだけを解釈する。
pub const REQUEST_FLAGS: u32 = REQUEST_NAME
    | REQUEST_FULL_PATH_AND_NAME
    | REQUEST_SIZE
    | REQUEST_DATE_CREATED
    | REQUEST_DATE_MODIFIED
    | REQUEST_ATTRIBUTES;

/// 解釈できるビットの集合。返信にこれ以外が立っていたら（要求と違う返信）壊れているとみなす。
const KNOWN_REQUEST_FLAGS: u32 = REQUEST_NAME
    | REQUEST_PATH
    | REQUEST_FULL_PATH_AND_NAME
    | REQUEST_EXTENSION
    | REQUEST_SIZE
    | REQUEST_DATE_CREATED
    | REQUEST_DATE_MODIFIED
    | REQUEST_DATE_ACCESSED
    | REQUEST_ATTRIBUTES;

/// `EVERYTHING_IPC_SORT_PATH_ASCENDING`。ページ送りの間で並びが動かないよう決定的な順を頼む。
pub const SORT_PATH_ASCENDING: u32 = 3;

/// `EVERYTHING_IPC_ITEM2.flags`: フォルダー。
const ITEM_FOLDER: u32 = 0x0000_0001;

/// 返信の 1 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub name: String,
    /// 絶対パス（`FULL_PATH_AND_NAME`）。ドライブ直下でも `C:\name` の形で来る。
    pub full_path: String,
    pub is_folder: bool,
    pub size: u64,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    /// Win32 の `FILE_ATTRIBUTE_*`。
    pub attributes: u32,
}

/// 返信 1 ページ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// 条件に一致した総件数（ページを跨いだ全体）。
    pub total: u32,
    /// このページの先頭の位置（要求した `offset` の写し）。
    pub offset: u32,
    pub hits: Vec<Hit>,
}

/// 往復の失敗。呼び出し元（`EverythingIndex`）は `covers` ではすべて「答えられない」へ、
/// `search` では途中失敗のエラーへ畳む。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcError {
    /// Everything の IPC 窓が無い（起動していない）。
    NoWindow,
    /// 返信窓を作れなかった。
    WindowCreation,
    /// Everything が要求を受け取らなかった（`SendMessage` が 0 を返した。QUERY2 を知らない
    /// 古い版、または窓が消えた）。
    Rejected,
    /// 締切までに返信が来なかった。
    Timeout,
    /// 待っている間にキャンセルされた。
    Cancelled,
    /// 返信のバイト列が読めなかった。
    Malformed(&'static str),
}

impl std::fmt::Display for IpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoWindow => write!(f, "Everything IPC window not found"),
            Self::WindowCreation => write!(f, "failed to create the reply window"),
            Self::Rejected => write!(f, "Everything rejected the query"),
            Self::Timeout => write!(f, "Everything did not reply in time"),
            Self::Cancelled => write!(f, "cancelled while waiting for Everything"),
            Self::Malformed(what) => write!(f, "malformed reply from Everything: {what}"),
        }
    }
}

/// Everything の IPC 窓。居なければ `None`（＝起動していない）。
pub fn find_everything_window() -> Option<HWND> {
    IPC_WINDOW_CLASSES.iter().find_map(|class| {
        // SAFETY: クラス名は静的な NUL 終端の UTF-16。窓名は指定しない。
        unsafe { FindWindowW(*class, PCWSTR::null()) }.ok()
    })
}

/// [`probe_version`] が Everything を待つ**合計**の上限。
///
/// 設定ダイアログは全パネルを開く前にまとめて作るので、この問い合わせは UI スレッドで
/// 同期に走る。`SMTO_ABORTIFHUNG` は「ハング」と判定されたときしか切らず、索引化中で
/// 単に忙しい Everything は締切いっぱい待たせる（`subst` 直後に検索が 7 秒待った実測がある）。
/// 4 回の問い合わせに個別の締切を置くと最悪その 4 倍固まるので、1 つの予算を分け合う。
const VERSION_PROBE_BUDGET: Duration = Duration::from_millis(300);

/// 常駐している Everything の版（`1.4.1.1032` の形）。居ない・応答しないなら `None`。
///
/// `WM_USER` 系の問い合わせは戻り値で答えるので返信窓が要らず、UI スレッド（設定パネル）から
/// 呼べる。待つのは合計で [`VERSION_PROBE_BUDGET`] まで——超えたら「起動していない」側に
/// 倒す（表示が保守的になるだけで、検索の可否には影響しない。可否は列挙時の `covers` が
/// 別に見る）。
pub fn probe_version() -> Option<String> {
    let hwnd = find_everything_window()?;
    let [major, minor, revision, build] = probe_version_parts(hwnd)?;
    Some(format!("{major}.{minor}.{revision}.{build}"))
}

/// 索引を引き受けてよい版か。**1.4.x だけ**。
///
/// 1.5 alpha は `alpha_instance=0` で 1.4 と同じ IPC 窓を出せるが、設定は `Everything-1.5a.ini`
/// で鍵の綴りも違うので、[`coverage`](super::coverage) が 1.4 の `Everything.ini` を読んで
/// 被覆を誤証明する（PR#2096 のレビュー指摘）。窓では区別できないが版は区別できるので、
/// 1.4 以外は引き受けない。将来の版も同じ理由で、設定の形を確かめてから足す。
pub fn is_supported_version(parts: [usize; 4]) -> bool {
    matches!(parts, [1, 4, ..])
}

/// 版番号の 4 つ組（major / minor / revision / build）。応答しなければ `None`。
pub fn probe_version_parts(hwnd: HWND) -> Option<[usize; 4]> {
    let started = Instant::now();
    let ask = |what: usize| -> Option<usize> {
        let remaining = VERSION_PROBE_BUDGET.checked_sub(started.elapsed())?;
        let mut result: usize = 0;
        // SAFETY: `hwnd` は直前に見つけた窓。`result` はこの呼び出しの間だけ有効な出力先。
        let sent = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_USER,
                WPARAM(what),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                remaining.as_millis().max(1) as u32,
                Some(&mut result),
            )
        };
        (sent.0 != 0).then_some(result)
    };
    Some([
        ask(IPC_GET_MAJOR_VERSION)?,
        ask(IPC_GET_MINOR_VERSION)?,
        ask(IPC_GET_REVISION)?,
        ask(IPC_GET_BUILD_NUMBER)?,
    ])
}

/// `EVERYTHING_IPC_QUERY2` のバイト列を組む。
///
/// ヘッダーは `reply_hwnd` / `reply_copydata_message` / `search_flags` / `offset` / `max_results`
/// / `request_flags` / `sort_type` の 7 DWORD、続けて検索文字列の UTF-16（NUL 終端）。
/// `search_flags` は 0（大文字小文字を区別せず・全語一致・正規表現なし）——語の解釈は
/// [`syntax`](super::syntax) が引用で固定しているので、ここでフラグを立てる理由が無い。
pub fn encode_request(reply_hwnd: HWND, search: &str, offset: u32, max_results: u32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(28 + search.len() * 2 + 2);
    // `HWND` は 64 bit だが IPC のヘッダーは DWORD。Everything は下位 32 bit を `HWND` へ戻す
    // （窓ハンドルは 32 bit に収まる、という Win32 の保証に乗っている。SDK も同じ）。
    let hwnd_dword = (reply_hwnd.0 as usize & 0xFFFF_FFFF) as u32;
    for dword in [
        hwnd_dword,
        REPLY_ID as u32,
        0,
        offset,
        max_results,
        REQUEST_FLAGS,
        SORT_PATH_ASCENDING,
    ] {
        bytes.extend_from_slice(&dword.to_le_bytes());
    }
    for unit in search.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

/// `EVERYTHING_IPC_LIST2` のバイト列を読む。要求と違う組み合わせのフラグが立っている・
/// 途中で切れている・文字列長が本体を超えている、のいずれも `Malformed`（panic しない）。
pub fn parse_reply(data: &[u8]) -> Result<Reply, IpcError> {
    let mut cursor = Cursor { data, pos: 0 };
    let total = cursor.u32("totitems")?;
    let count = cursor.u32("numitems")?;
    let offset = cursor.u32("offset")?;
    let request_flags = cursor.u32("request_flags")?;
    let _sort_type = cursor.u32("sort_type")?;
    if request_flags & !KNOWN_REQUEST_FLAGS != 0 {
        return Err(IpcError::Malformed("unknown request flags in reply"));
    }
    let mut items = Vec::with_capacity(count.min(4096) as usize);
    for _ in 0..count {
        let flags = cursor.u32("item flags")?;
        let data_offset = cursor.u32("item data offset")?;
        items.push((flags, data_offset as usize));
    }
    let mut hits = Vec::with_capacity(items.len());
    for (flags, data_offset) in items {
        let mut item = Cursor {
            data,
            pos: data_offset,
        };
        let mut hit = Hit {
            name: String::new(),
            full_path: String::new(),
            is_folder: flags & ITEM_FOLDER != 0,
            size: 0,
            created: None,
            modified: None,
            attributes: 0,
        };
        // 要求フラグのビット順に読む。要求していないフィールドは返信にも無い。
        if request_flags & REQUEST_NAME != 0 {
            hit.name = item.wide_string("name")?;
        }
        if request_flags & REQUEST_PATH != 0 {
            let _ = item.wide_string("path")?;
        }
        if request_flags & REQUEST_FULL_PATH_AND_NAME != 0 {
            hit.full_path = item.wide_string("full path")?;
        }
        if request_flags & REQUEST_EXTENSION != 0 {
            let _ = item.wide_string("extension")?;
        }
        if request_flags & REQUEST_SIZE != 0 {
            hit.size = item.u64("size")?;
        }
        if request_flags & REQUEST_DATE_CREATED != 0 {
            hit.created = item.filetime("date created")?;
        }
        if request_flags & REQUEST_DATE_MODIFIED != 0 {
            hit.modified = item.filetime("date modified")?;
        }
        if request_flags & REQUEST_DATE_ACCESSED != 0 {
            let _ = item.filetime("date accessed")?;
        }
        if request_flags & REQUEST_ATTRIBUTES != 0 {
            hit.attributes = item.u32("attributes")?;
        }
        hits.push(hit);
    }
    Ok(Reply {
        total,
        offset,
        hits,
    })
}

/// 境界を確かめながら読む小さな読み手。
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Cursor<'_> {
    fn take(&mut self, len: usize, what: &'static str) -> Result<&[u8], IpcError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.data.len())
            .ok_or(IpcError::Malformed(what))?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn u32(&mut self, what: &'static str) -> Result<u32, IpcError> {
        let b = self.take(4, what)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self, what: &'static str) -> Result<u64, IpcError> {
        let b = self.take(8, what)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn filetime(&mut self, what: &'static str) -> Result<Option<SystemTime>, IpcError> {
        let ticks = self.u64(what)?;
        Ok(filetime_to_system_time(FILETIME {
            dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        }))
    }

    /// `DWORD len` + `(len + 1)` WCHAR。NUL は読み飛ばす。
    fn wide_string(&mut self, what: &'static str) -> Result<String, IpcError> {
        let len = self.u32(what)? as usize;
        let bytes = self.take(len * 2, what)?;
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let _nul = self.take(2, what)?;
        Ok(String::from_utf16_lossy(&units))
    }
}

/// 返信を受け取るメッセージ専用窓。作ったスレッドでだけ使い、`Drop` で破棄する。
///
/// 窓の `GWLP_USERDATA` に [`ReplySlot`] のポインタを置き、`WM_COPYDATA` が来たらそこへ
/// バイト列を写す。スロットは窓と同じ寿命の `Box` で、窓を破棄してから解放する。
pub struct ReplyWindow {
    hwnd: HWND,
    slot: Box<ReplySlot>,
}

/// 届いた返信の置き場。単一スレッドでしか触らないので `Cell` で足りる。
#[derive(Default)]
struct ReplySlot(std::cell::Cell<Option<Vec<u8>>>);

fn reply_window_class() -> PCWSTR {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    let name = w!("NextFilerEverythingReply");
    REGISTERED.get_or_init(|| {
        // SAFETY: クラス名は静的。プロシージャは下の `reply_wnd_proc`。二重登録は
        // `RegisterClassW` が 0 を返すだけで害は無い（プロセス内で一度しか通らないが）。
        let class = WNDCLASSW {
            lpfnWndProc: Some(reply_wnd_proc),
            lpszClassName: name,
            ..Default::default()
        };
        unsafe { RegisterClassW(&class) != 0 }
    });
    name
}

/// `WM_COPYDATA` で届いた返信をスロットへ写す。それ以外は既定処理。
unsafe extern "system" fn reply_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COPYDATA {
        // SAFETY: `lparam` は送信側が用意した `COPYDATASTRUCT` で、このメッセージの処理中は有効。
        let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
        if cds.dwData == REPLY_ID {
            // SAFETY: `GWLP_USERDATA` には `ReplyWindow::new` が置いた `ReplySlot` のポインタが
            // 入っている（窓の寿命の間ずっと有効）。置く前に届いた `WM_COPYDATA` は捨てる。
            let slot = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ReplySlot;
            if let Some(slot) = unsafe { slot.as_ref() } {
                // SAFETY: `lpData` は `cbData` バイトの有効な読み取り領域。
                let bytes = unsafe {
                    std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
                };
                slot.0.set(Some(bytes.to_vec()));
                return LRESULT(1);
            }
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

impl ReplyWindow {
    pub fn new() -> Result<Self, IpcError> {
        let class = reply_window_class();
        let slot = Box::new(ReplySlot::default());
        // SAFETY: メッセージ専用窓（親 `HWND_MESSAGE`）。スロットのポインタは `Box` の中身で、
        // `Drop` が窓を壊した後に解放されるまで動かない。
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .map_err(|_| IpcError::WindowCreation)?;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*slot as *const ReplySlot as isize);
        }
        Ok(Self { hwnd, slot })
    }

    /// 1 ページ分を問い合わせて返信を待つ。
    ///
    /// 要求は `SendMessageTimeoutW`（`SMTO_ABORTIFHUNG`、`deadline`）で送る。Everything が
    /// 応答しない（DB 読み込み中・ハング）ときにここで固まらないため。返信はこの窓へ
    /// `WM_COPYDATA` で届くので、`PeekMessageW` で取り出しながら `deadline` と `cancel` を見る。
    pub fn query(
        &self,
        everything: HWND,
        search: &str,
        offset: u32,
        max_results: u32,
        deadline: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<Reply, IpcError> {
        let started = Instant::now();
        let request = encode_request(self.hwnd, search, offset, max_results);
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_QUERY2W,
            cbData: request.len() as u32,
            lpData: request.as_ptr() as *mut _,
        };
        self.slot.0.set(None);
        let mut accepted: usize = 0;
        // SAFETY: `everything` は見つけた IPC 窓、`cds` と `request` はこの呼び出しの間生きている。
        let sent = unsafe {
            SendMessageTimeoutW(
                everything,
                WM_COPYDATA,
                WPARAM(self.hwnd.0 as usize),
                LPARAM(&cds as *const COPYDATASTRUCT as isize),
                SMTO_ABORTIFHUNG,
                deadline.as_millis().min(u32::MAX as u128) as u32,
                Some(&mut accepted),
            )
        };
        if sent.0 == 0 {
            return Err(IpcError::Timeout);
        }
        if accepted == 0 {
            return Err(IpcError::Rejected);
        }
        loop {
            self.pump();
            if let Some(bytes) = self.slot.0.take() {
                return parse_reply(&bytes);
            }
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(IpcError::Cancelled);
            }
            let elapsed = started.elapsed();
            if elapsed >= deadline {
                return Err(IpcError::Timeout);
            }
            let remaining = (deadline - elapsed).as_millis().min(100) as u32;
            // SAFETY: 待つハンドルは無し。メッセージが届くか `remaining` ms で戻る。
            unsafe {
                MsgWaitForMultipleObjectsEx(None, remaining, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }

    /// 溜まったメッセージを捌く。他スレッドからの `SendMessage`（＝返信）は取り出しの中で
    /// 配送されるので、`PeekMessageW` を 1 度回すだけで `reply_wnd_proc` が呼ばれる。
    fn pump(&self) {
        let mut msg = MSG::default();
        // SAFETY: このスレッドの窓は返信窓だけ。
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for ReplyWindow {
    fn drop(&mut self) {
        // SAFETY: 自分が作った窓。破棄してからスロットが解放される（フィールドの drop 順は
        // 宣言順で、`slot` は `hwnd` の後）。破棄後は `reply_wnd_proc` が呼ばれない。
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
