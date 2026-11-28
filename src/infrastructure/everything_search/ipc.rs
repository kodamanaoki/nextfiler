//! Client of Everything 1.4's IPC (`WM_COPYDATA` / `EVERYTHING_IPC_COPYDATA_QUERY2W`) (#651).
//!
//! The SDK DLL (`Everything64.dll`) is not bundled with Everything itself, and the HTTP server is
//! disabled by default, so the only route that can talk to the resident `Everything.exe` is **the
//! `WM_COPYDATA` IPC** (measured on the development machine on 2026-09-14). The protocol follows
//! QUERY2 of `Everything_IPC.h`, and it is built directly here without adding a dependency.
//!
//! # Shape of a round trip
//!
//! 1. Look up Everything's IPC window with `FindWindowW("EVERYTHING_TASKBAR_NOTIFICATION")`.
//! 2. Create a **message-only window** (`HWND_MESSAGE`) on the current thread and put its `HWND` in
//!    the request.
//! 3. Send `EVERYTHING_IPC_QUERY2` (a 7-DWORD header + the UTF-16 search string + NUL) by
//!    `WM_COPYDATA` (`dwData = 18`).
//! 4. Everything **sends the result list (`EVERYTHING_IPC_LIST2`) back to our own window by
//!    `WM_COPYDATA`**. The reply arrives by `SendMessage`, so to receive it we must be pulling
//!    messages — [`ReplyWindow::query`] runs `PeekMessageW` while watching the deadline and the
//!    cancellation. Only the `WM_COPYDATA` that carries this request's random id and Everything's
//!    window as `wParam` is taken as the reply (#3283).
//!
//! This round trip is completed on the **listing worker's thread**. Running it on the UI thread
//! would also dispatch unrelated messages (painting, input) while waiting for the reply.
//!
//! # How to read the reply
//!
//! `EVERYTHING_IPC_LIST2` = a 5-DWORD header (`totitems` / `numitems` / `offset` /
//! `request_flags` / `sort_type`) + `numitems` entries of `{ flags, data_offset }` + the data body.
//! The data of each item is laid out in the **bit order of the request flags**: a string is
//! `DWORD len` + `(len + 1)` WCHAR (NUL included), a size is a `LARGE_INTEGER`, a time is a
//! `FILETIME` and attributes are a `DWORD`. Pitfalls found by measurement:
//!
//! - **For an item directly under a drive, `PATH` comes back as `C:` (without `\`).** Joining it
//!   with `Path::join` gives `C:pagefile.sys` (drive-relative), so request `FULL_PATH_AND_NAME` and
//!   use that.
//! - Even for an index with `index_attributes=0`, `ATTRIBUTES` / `DATE_CREATED` are returned
//!   (Everything fetches them from the disk; +0.3 seconds for 20000 rows).
//!
//! Interpreting the bytes ([`parse_reply`]) is a pure function that does not touch Win32, and it is
//! tested with hand-built byte strings.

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

/// The class name of Everything 1.4's IPC window.
///
/// The default window of the 1.5 alpha (`…_(1.5a)`) is **not looked up**. QUERY2 itself is
/// compatible, but the settings file is `Everything-1.5a.ini` and the spelling of the keys differs
/// from 1.4 too, so [`coverage`](super::coverage) cannot prove the coverage of the base. When 1.5
/// shows the same window as 1.4 with `alpha_instance=0`, [`is_supported_version`] rejects it by
/// version.
const IPC_WINDOW_CLASSES: [PCWSTR; 1] = [w!("EVERYTHING_TASKBAR_NOTIFICATION")];

/// `COPYDATASTRUCT.dwData`: `EVERYTHING_IPC_COPYDATA_QUERY2W`.
const COPYDATA_QUERY2W: usize = 18;

/// A fresh `dwData` for the reply to one request (#3283).
///
/// It is put in the request (`reply_copydata_message`) and Everything returns it as the reply's
/// `dwData` (zero-extended; measured with a value that has the top bit set). Any process on the
/// desktop can send our reply window a `WM_COPYDATA`, and a fixed value would let it answer with a
/// failure or rows of its own choosing; a per-request random value is not visible from outside (the
/// request goes only to Everything's window). It is only 32 bits (the header holds a DWORD), so a
/// sender could try many values within one deadline; [`judge_reply`] therefore gives each request
/// one try. 0 is avoided so that a zeroed `dwData` never matches.
pub(super) fn new_reply_id() -> u32 {
    rand::random::<u32>().max(1)
}

/// The reply one request is waiting for (#3283): the id put in the request, and Everything's IPC
/// window, which Everything passes as the reply's `wParam` (measured: the same `HWND` that
/// `FindWindowW` returns).
///
/// The `wParam` is chosen by the sender, so this half only drops stray messages and does not prove
/// who sent them; the id that is not visible from outside is what keeps a fake reply out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ExpectedReply {
    pub id: u32,
    pub sender: HWND,
}

/// What the reply window does with one `WM_COPYDATA`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReplyVerdict {
    /// The reply being waited for.
    Take,
    /// Not addressed to this request (no request outstanding, or another window): dropped.
    Ignore,
    /// Names Everything's window but carries the wrong id: someone is guessing. Dropped, and the
    /// request stops waiting for any reply, so a guess gets one try per request (it then times out
    /// and the search falls back to a walk, which a fake reply could cause anyway).
    Abandon,
}

/// Judges a `WM_COPYDATA` with this `dwData` / `wParam` against the reply being waited for. With no
/// request outstanding nothing is taken. Everything itself always echoes the id it was given, so
/// it never causes [`ReplyVerdict::Abandon`].
pub(super) fn judge_reply(
    expected: Option<ExpectedReply>,
    dw_data: usize,
    wparam: usize,
) -> ReplyVerdict {
    match expected {
        Some(e) if wparam == e.sender.0 as usize => {
            if dw_data == e.id as usize {
                ReplyVerdict::Take
            } else {
                ReplyVerdict::Abandon
            }
        }
        _ => ReplyVerdict::Ignore,
    }
}

/// The `wParam` values for the version numbers that `EVERYTHING_WM_IPC` (`WM_USER`) can look up.
const IPC_GET_MAJOR_VERSION: usize = 0;
const IPC_GET_MINOR_VERSION: usize = 1;
const IPC_GET_REVISION: usize = 2;
const IPC_GET_BUILD_NUMBER: usize = 3;

/// The bits of `EVERYTHING_IPC_QUERY2.request_flags`. The reply data is laid out in this order.
pub const REQUEST_NAME: u32 = 0x0000_0001;
pub const REQUEST_PATH: u32 = 0x0000_0002;
pub const REQUEST_FULL_PATH_AND_NAME: u32 = 0x0000_0004;
pub const REQUEST_EXTENSION: u32 = 0x0000_0008;
pub const REQUEST_SIZE: u32 = 0x0000_0010;
pub const REQUEST_DATE_CREATED: u32 = 0x0000_0020;
pub const REQUEST_DATE_MODIFIED: u32 = 0x0000_0040;
pub const REQUEST_DATE_ACCESSED: u32 = 0x0000_0080;
pub const REQUEST_ATTRIBUTES: u32 = 0x0000_0100;

/// The fields this client requests. [`parse_reply`] interprets only this combination.
pub const REQUEST_FLAGS: u32 = REQUEST_NAME
    | REQUEST_FULL_PATH_AND_NAME
    | REQUEST_SIZE
    | REQUEST_DATE_CREATED
    | REQUEST_DATE_MODIFIED
    | REQUEST_ATTRIBUTES;

/// The set of bits that can be interpreted. If the reply has any other bit set (a reply that
/// differs from the request), it is regarded as broken.
const KNOWN_REQUEST_FLAGS: u32 = REQUEST_NAME
    | REQUEST_PATH
    | REQUEST_FULL_PATH_AND_NAME
    | REQUEST_EXTENSION
    | REQUEST_SIZE
    | REQUEST_DATE_CREATED
    | REQUEST_DATE_MODIFIED
    | REQUEST_DATE_ACCESSED
    | REQUEST_ATTRIBUTES;

/// `EVERYTHING_IPC_SORT_PATH_ASCENDING`. It asks for a deterministic order so that the order does
/// not move between pages.
pub const SORT_PATH_ASCENDING: u32 = 3;

/// `EVERYTHING_IPC_ITEM2.flags`: folder.
const ITEM_FOLDER: u32 = 0x0000_0001;

/// One row of the reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub name: String,
    /// The absolute path (`FULL_PATH_AND_NAME`). Even directly under a drive it comes in the form
    /// `C:\name`.
    pub full_path: String,
    pub is_folder: bool,
    pub size: u64,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    /// Win32 `FILE_ATTRIBUTE_*`.
    pub attributes: u32,
}

/// One page of the reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The total number of rows that matched the condition (across all pages).
    pub total: u32,
    /// The position of the head of this page (a copy of the requested `offset`).
    pub offset: u32,
    pub hits: Vec<Hit>,
}

/// A failure of the round trip. The caller (`EverythingIndex`) folds every one of them into "cannot
/// answer" in `covers`, and into the error of a mid-way failure in `search`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcError {
    /// There is no IPC window of Everything (it is not running).
    NoWindow,
    /// The reply window could not be created.
    WindowCreation,
    /// Everything did not accept the request (`SendMessage` returned 0: an old version that does
    /// not know QUERY2, or the window disappeared).
    Rejected,
    /// No reply came before the deadline.
    Timeout,
    /// Canceled while waiting.
    Cancelled,
    /// The bytes of the reply could not be read.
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

/// Everything's IPC window. `None` if it is not there (= not running).
pub fn find_everything_window() -> Option<HWND> {
    IPC_WINDOW_CLASSES.iter().find_map(|class| {
        // SAFETY: the class name is a static NUL-terminated UTF-16 string. No window name is given.
        unsafe { FindWindowW(*class, PCWSTR::null()) }.ok()
    })
}

/// The upper limit on the **total** time [`probe_version`] waits for Everything.
///
/// The settings dialog creates all panels together before opening any, so this query runs
/// synchronously on the UI thread. `SMTO_ABORTIFHUNG` gives up only when the target is judged
/// "hung", and an Everything that is merely busy indexing makes the caller wait the full deadline
/// (a search once waited 7 seconds right after `subst`, measured). Giving each of the 4 queries its
/// own deadline would freeze for 4 times that in the worst case, so they share one budget.
const VERSION_PROBE_BUDGET: Duration = Duration::from_millis(300);

/// The version of the resident Everything (in the form `1.4.1.1032`). `None` if it is not there or
/// does not respond.
///
/// A `WM_USER`-style query answers with its return value, so no reply window is needed and it can
/// be called from the UI thread (the settings panel). It waits for at most [`VERSION_PROBE_BUDGET`]
/// in total — beyond that it falls to the "not running" side (the display merely becomes
/// conservative and whether a search is possible is not affected; that is decided separately by
/// `covers` at listing time).
pub fn probe_version() -> Option<String> {
    let hwnd = find_everything_window()?;
    let [major, minor, revision, build] = probe_version_parts(hwnd)?;
    Some(format!("{major}.{minor}.{revision}.{build}"))
}

/// Whether this is a version whose index may be taken on. **Only 1.4.x**.
///
/// The 1.5 alpha can show the same IPC window as 1.4 with `alpha_instance=0`, but its settings are
/// in `Everything-1.5a.ini` and the spelling of the keys differs too, so
/// [`coverage`](super::coverage) would read 1.4's `Everything.ini` and wrongly prove coverage (a
/// review finding of PR#2096). The window cannot tell them apart but the version can, so anything
/// other than 1.4 is not taken on. A future version is added only after its settings form is
/// confirmed, for the same reason.
pub fn is_supported_version(parts: [usize; 4]) -> bool {
    matches!(parts, [1, 4, ..])
}

/// The 4-tuple of version numbers (major / minor / revision / build). `None` if it does not
/// respond.
pub fn probe_version_parts(hwnd: HWND) -> Option<[usize; 4]> {
    let started = Instant::now();
    let ask = |what: usize| -> Option<usize> {
        let remaining = VERSION_PROBE_BUDGET.checked_sub(started.elapsed())?;
        let mut result: usize = 0;
        // SAFETY: `hwnd` is the window found just before. `result` is an output destination that is
        // valid only during this call.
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

/// Builds the bytes of `EVERYTHING_IPC_QUERY2`.
///
/// The header is 7 DWORDs: `reply_hwnd` / `reply_copydata_message` / `search_flags` / `offset` /
/// `max_results` / `request_flags` / `sort_type`, followed by the UTF-16 search string
/// (NUL-terminated). `search_flags` is 0 (case-insensitive, match whole words, no regular
/// expression) — the interpretation of words is fixed by quoting in [`syntax`](super::syntax), so
/// there is no reason to raise a flag here.
pub fn encode_request(
    reply_hwnd: HWND,
    reply_id: u32,
    search: &str,
    offset: u32,
    max_results: u32,
) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(28 + search.len() * 2 + 2);
    // `HWND` is 64 bits but the IPC header holds a DWORD. Everything turns the low 32 bits back
    // into an `HWND` (it relies on the Win32 guarantee that a window handle fits in 32 bits. The
    // SDK does the same).
    let hwnd_dword = (reply_hwnd.0 as usize & 0xFFFF_FFFF) as u32;
    for dword in [
        hwnd_dword,
        reply_id,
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

/// Reads the bytes of `EVERYTHING_IPC_LIST2`. A combination of flags different from the request
/// being set, truncation midway, and a string length that exceeds the body are all `Malformed`
/// (it does not panic).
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
        // Read in the bit order of the request flags. A field that was not requested is not in the
        // reply either.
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

/// A small reader that reads while checking the bounds.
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

    /// `DWORD len` + `(len + 1)` WCHAR. The NUL is skipped.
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

/// The message-only window that receives the reply. It is used only on the thread that created it,
/// and is destroyed by `Drop`.
///
/// A pointer to [`ReplySlot`] is put in the window's `GWLP_USERDATA`, and when `WM_COPYDATA`
/// arrives the bytes are copied there. The slot is a `Box` with the same lifetime as the window,
/// and is freed after the window is destroyed.
pub struct ReplyWindow {
    hwnd: HWND,
    slot: Box<ReplySlot>,
}

/// The place where the arrived reply is kept, and the reply the outstanding request waits for. Only
/// one thread touches it, so a `Cell` is enough.
#[derive(Default)]
struct ReplySlot {
    reply: std::cell::Cell<Option<Vec<u8>>>,
    expected: std::cell::Cell<Option<ExpectedReply>>,
}

fn reply_window_class() -> PCWSTR {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    let name = w!("NextFilerEverythingReply");
    REGISTERED.get_or_init(|| {
        // SAFETY: the class name is static. The procedure is `reply_wnd_proc` below. A double
        // registration only makes `RegisterClassW` return 0 and does no harm (though this passes
        // only once per process).
        let class = WNDCLASSW {
            lpfnWndProc: Some(reply_wnd_proc),
            lpszClassName: name,
            ..Default::default()
        };
        unsafe { RegisterClassW(&class) != 0 }
    });
    name
}

/// Copies the payload of a `WM_COPYDATA` out of the sender's buffer (#3226).
///
/// Any process on the desktop can send `cbData == 0` with `lpData == NULL`, and
/// `slice::from_raw_parts` requires a non-null pointer even for length 0, so an empty length or a
/// null pointer is an empty payload. Whether the bytes form a reply is `parse_reply`'s job.
///
/// # Safety
///
/// When `lpData` is non-null and `cbData` is non-zero, `lpData` must point to `cbData` readable
/// bytes (the system guarantees this for a received `WM_COPYDATA`).
pub(super) unsafe fn copydata_payload(cds: &COPYDATASTRUCT) -> Vec<u8> {
    if cds.cbData == 0 || cds.lpData.is_null() {
        return Vec::new();
    }
    // SAFETY: non-null and `cbData` readable bytes, by the caller's contract.
    unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) }.to_vec()
}

/// Copies the reply that arrived by `WM_COPYDATA` into the slot. A `WM_COPYDATA` that is not the
/// reply the outstanding request waits for ([`judge_reply`]) is dropped as if it never came
/// (#3283), and anything else gets the default handling.
unsafe extern "system" fn reply_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_COPYDATA {
        // SAFETY: `GWLP_USERDATA` holds the pointer to the `ReplySlot` that `ReplyWindow::new` put
        // there (valid for the whole lifetime of the window). A `WM_COPYDATA` that arrives before it
        // is set is dropped.
        let slot = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ReplySlot;
        if let Some(slot) = unsafe { slot.as_ref() } {
            // SAFETY: `lparam` is a `COPYDATASTRUCT` prepared by the sender, valid while this
            // message is being handled.
            let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            match judge_reply(slot.expected.get(), cds.dwData, wparam.0) {
                ReplyVerdict::Take => {
                    // SAFETY: `cds` is the sender's `COPYDATASTRUCT`; the system marshals `lpData`
                    // into this process as `cbData` readable bytes whenever it is non-null.
                    let bytes = unsafe { copydata_payload(cds) };
                    // One reply per request: a later copy cannot overwrite the one taken.
                    slot.expected.set(None);
                    slot.reply.set(Some(bytes));
                    return LRESULT(1);
                }
                ReplyVerdict::Abandon => slot.expected.set(None),
                ReplyVerdict::Ignore => {}
            }
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

impl ReplyWindow {
    pub fn new() -> Result<Self, IpcError> {
        let class = reply_window_class();
        let slot = Box::new(ReplySlot::default());
        // SAFETY: a message-only window (parent `HWND_MESSAGE`). The slot pointer is the content of
        // the `Box`, and it does not move until it is freed after `Drop` destroys the window.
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

    /// The reply window, for tests that send it messages directly.
    #[cfg(test)]
    pub(super) fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Takes what the window procedure stored, for tests.
    #[cfg(test)]
    pub(super) fn take_reply(&self) -> Option<Vec<u8>> {
        self.slot.reply.take()
    }

    /// Sets the reply being waited for as [`query`](Self::query) does, for tests.
    #[cfg(test)]
    pub(super) fn expect_reply(&self, expected: ExpectedReply) {
        self.slot.expected.set(Some(expected));
    }

    /// Queries one page and waits for the reply.
    ///
    /// The request is sent with `SendMessageTimeoutW` (`SMTO_ABORTIFHUNG`, `deadline`), so that we
    /// do not freeze here when Everything does not respond (loading its DB, or hung). The reply
    /// arrives at this window by `WM_COPYDATA`, so we watch `deadline` and `cancel` while pulling
    /// messages with `PeekMessageW`.
    ///
    /// Only the reply that carries this request's fresh id and comes from `everything` is taken
    /// (#3283); anything else is dropped, so a fake reply at most makes this wait until `deadline`.
    pub fn query(
        &self,
        everything: HWND,
        search: &str,
        offset: u32,
        max_results: u32,
        deadline: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<Reply, IpcError> {
        let reply_id = new_reply_id();
        self.slot.reply.set(None);
        self.slot.expected.set(Some(ExpectedReply {
            id: reply_id,
            sender: everything,
        }));
        let result = self.round_trip(
            everything,
            reply_id,
            search,
            offset,
            max_results,
            deadline,
            cancel,
        );
        // A reply that arrives after we stopped waiting (timeout, cancel) belongs to no request.
        self.slot.expected.set(None);
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn round_trip(
        &self,
        everything: HWND,
        reply_id: u32,
        search: &str,
        offset: u32,
        max_results: u32,
        deadline: Duration,
        cancel: Option<&AtomicBool>,
    ) -> Result<Reply, IpcError> {
        let started = Instant::now();
        let request = encode_request(self.hwnd, reply_id, search, offset, max_results);
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_QUERY2W,
            cbData: request.len() as u32,
            lpData: request.as_ptr() as *mut _,
        };
        let mut accepted: usize = 0;
        // SAFETY: `everything` is the IPC window that was found, and `cds` and `request` live for
        // this call.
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
            if let Some(bytes) = self.slot.reply.take() {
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
            // SAFETY: there is no handle to wait on. It returns when a message arrives or after
            // `remaining` ms.
            unsafe {
                MsgWaitForMultipleObjectsEx(None, remaining, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }

    /// Handles the accumulated messages. A `SendMessage` from another thread (= the reply) is
    /// delivered during the retrieval, so a single run of `PeekMessageW` is enough to call
    /// `reply_wnd_proc`.
    fn pump(&self) {
        let mut msg = MSG::default();
        // SAFETY: the only window of this thread is the reply window.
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
        // SAFETY: a window we created. The slot is freed after the window is destroyed (fields are
        // dropped in declaration order, and `slot` comes after `hwnd`). After destruction
        // `reply_wnd_proc` is not called.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
