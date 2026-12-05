//! Drag from a cloud / archive FS to an external app (Explorer, etc.) (delayed rendering, #597).
//!
//! The existing NextFiler → external drag (#589) hands over data as `CF_HDROP` (an array of
//! physical file paths), so virtual paths such as `gdrive://<id>` and not-yet-extracted files
//! inside an archive have no real entity and cannot be handed over. This module provides its own
//! [`IDataObject`] that supplies a non-local source to the outside by **delayed rendering**.
//!
//! - `CFSTR_FILEDESCRIPTORW` (`FILEGROUPDESCRIPTORW`): during the drag, provides only the
//!   meta information of file name, size and attributes.
//! - `CFSTR_FILECONTENTS` (`TYMED_ISTREAM`, `lindex=i`): at the moment the drop target requests the
//!   i-th file, downloads / extracts it on the spot with [`FileSystem::open_read`] and supplies
//!   the body through a [`ReadStream`] (`IStream`).
//! - `CFSTR_ZONEIDENTIFIER` (a `DWORD`): the zone the receiver marks the file with (#3259, see
//!   [`zone`]). The shell applies it to the first entry only; for the other files Explorer is also
//!   offered `<file>:Zone.Identifier` descriptors (#3260, see [`mark_streams`]).
//!
//! It implements `IDataObjectAsyncCapability` so that the body transfer after the drop is done on
//! the drop target's worker thread, and `DoDragDrop` returns immediately without freezing the UI
//! thread.
//!
//! # Threads (#3365)
//!
//! The data object and its [`ReadStream`] are **agile on purpose** (the `#[implement]` default,
//! pinned by `virtual_data_object_and_stream_stay_agile`). Measured with a temporary probe:
//!
//! - An Explorer drop and an Explorer paste call every method, including `StartOperation`, the body
//!   `GetData`, every `IStream` call and `EndOperation`, on an RPC worker thread (neutral apartment
//!   on the MTA). So did the one other app the measured drag passed over on its way (Orca).
//! - Calls from this process (the drag image helper, [`is_own_virtual_source`]) arrive on the UI
//!   thread.
//! - A process that reads the clipboard with plain `GetClipboardData` instead of OLE gets the
//!   format rendered through `WM_RENDERFORMAT`, on the UI thread (#3370). Such a reader cannot
//!   take a body anyway (`GetClipboardData(FileContents)` returned NULL), so on the UI thread
//!   `GetData` refuses the body without opening it, and serves the descriptors only once the
//!   collection has finished instead of waiting for it.
//! - A paste into another NextFiler window reads the same formats on the UI thread too (measured
//!   in #3370: descriptors, then the body with `lindex=0`), because the record of our own copy is
//!   per window and that paste goes through `file_group`. It marks itself with
//!   [`reading_as_own_paste`], and is served as before.
//!
//! Windows' own clipboard history (Win+V) did not read these formats between a copy and a paste
//! (measured in #3370). Neither does the shell's "Paste" of a folder's context menu, which runs
//! on the UI thread too: it asks only for other formats and pastes nothing, with or without this
//! guard (measured in #3370; a real file pasted through the same call).
//!
//! Their state is either thread-safe (`Mutex`, atomics, `Arc`, `OnceLock`) or immutable after
//! construction, and the only thing they do with the UI is
//! `PostMessage`, so any thread may call them. `Agile = false` would move the body download and the
//! wait for the collection onto the UI thread, which is what this module avoids, and
//! [`receiver::caller_is_explorer`] reads the caller from the RPC binding of the call.
//!
//! The same data object is also put on the clipboard (#874,
//! [`make_virtual_clipboard_data_object`]). There are two differences from the D&D: (1) the way the
//! effect is conveyed is `CFSTR_PREFERREDDROPEFFECT` (a format the pasting side reads) rather than
//! `dwOKEffects` of `DoDragDrop`, so it is supplied on its own, and (2) move (cut) is not handled.
//! Deleting the source while rendering is delayed is consistent with none of: before the paste
//! happens, pasting several times, or never being pasted at all, so the clipboard is fixed to copy
//! (`allow_move = false`, `move_sources` empty).
//!
//! # The entry list itself is also resolved lazily (#1521)
//!
//! The entry list put into the descriptors (`CFSTR_FILEDESCRIPTORW`) becomes a **recursive
//! enumeration** of what is underneath for a selection that includes folders. Doing this at the
//! start of the D&D / at clipboard placement would freeze the UI thread in the meantime on a
//! non-local FS. So the entry list is prepared by [`collect::EntrySet`] on a background thread,
//! and awaited at the time `GetData` is requested (see the module documentation of [`collect`]).
//! Drag start and clipboard placement do not wait, so the UI thread does not stop.

pub mod collect;
mod mark_streams;
mod receiver;
mod zone;

/// Collection does not follow a reparse point (#1535). It uses the real local FS and a real
/// junction, so it is in a separate file from the tests inside [`collect`] that are self-contained
/// with mocks.
#[cfg(test)]
mod collect_reparse_tests;

use crate::domain::FileSystem;
use crate::domain::file_system::ExportPlan;
use crate::domain::zone_identifier::ZoneId;
use collect::EntrySet;
use mark_streams::BodiesTaken;
use std::borrow::Cow;
use std::ffi::c_void;
use std::io::Read;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use windows::Win32::Foundation::{
    DV_E_FORMATETC, E_FAIL, E_NOTIMPL, ERROR_CANCELLED, HGLOBAL, HWND, OLE_E_ADVISENOTSUPPORTED,
    S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE,
    STATFLAG, STATSTG, STGC, STGMEDIUM, STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR,
    STREAM_SEEK_END, STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, DoDragDrop, ReleaseStgMedium,
};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Shell::{
    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, CFSTR_ZONEIDENTIFIER, FD_ATTRIBUTES, FD_FILESIZE,
    FD_PROGRESSUI, FD_UNICODE, FILEDESCRIPTORW, IDataObjectAsyncCapability,
    IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
};
use windows::core::{BOOL, HRESULT, PCWSTR, Ref, Result as WinResult, implement, w};
use zone::ZoneSlot;

/// A private clipboard format that identifies "virtual data that NextFiler itself put". When it is
/// dropped (#597) / pasted (#874) into an internal pane, the data carries the own process ID so
/// that the receiving side can confirm it comes from the same instance and join the efficient
/// cross-FS transfer (`handle_internal_drop` / `submit_transfer`) instead of delayed rendering.
const VIRTUAL_SOURCE_FORMAT: PCWSTR = w!("NextFilerVirtualSource");

/// Judges whether the given `IDataObject` is a drag / clipboard placement of virtual files "of
/// this very process". Returns `true` only when the marker-format data (the own process ID) matches
/// the current process ID. It is `false` for virtual data of another app / another instance (so
/// that one's own selection and one's own record are not misused as the source).
pub fn is_own_virtual_source(data: &IDataObject) -> bool {
    let cf = unsafe { RegisterClipboardFormatW(VIRTUAL_SOURCE_FORMAT) } as u16;
    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&fmt) else {
            return false;
        };
        let p = GlobalLock(medium.u.hGlobal) as *const u32;
        let same = if p.is_null() {
            false
        } else {
            let pid = *p;
            let _ = GlobalUnlock(medium.u.hGlobal);
            pid == GetCurrentProcessId()
        };
        ReleaseStgMedium(&mut medium);
        same
    }
}

/// How long the UI thread waits for the zone of a requested file (#3259).
const OWNER_ZONE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

thread_local! {
    /// How deep this thread is inside [`reading_as_own_paste`] (#3370).
    static OWN_PASTE_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Runs `f` as NextFiler's own paste of virtual files, which the data object serves in full on
/// the thread that built it (#3370).
///
/// Without this mark, a request on that thread (the UI thread) comes from a process that reads
/// the clipboard without OLE, through `WM_RENDERFORMAT`, and is not served a body or a wait for
/// the collection ("Threads" at the top of the module). A paste into another NextFiler window
/// reads our own copy on the UI thread too, and must still get it.
pub fn reading_as_own_paste<R>(f: impl FnOnce() -> R) -> R {
    struct Mark;
    impl Drop for Mark {
        fn drop(&mut self) {
            OWN_PASTE_DEPTH.with(|d| d.set(d.get() - 1));
        }
    }
    OWN_PASTE_DEPTH.with(|d| d.set(d.get() + 1));
    let _mark = Mark;
    f()
}

fn in_own_paste() -> bool {
    OWN_PASTE_DEPTH.with(|d| d.get() > 0)
}

/// Meta information of one dragged entry. Corresponds to one descriptor of
/// `FILEGROUPDESCRIPTORW`.
#[derive(Clone, Debug)]
pub struct VirtualEntry {
    /// Path on the FS (`gdrive://<id>` or a relative path inside an archive). Unused when `is_dir`.
    pub path: PathBuf,
    /// Relative display name within the drag. Underneath a folder it is `"dir/sub/file"`
    /// (Phase 3).
    ///
    /// **For an item that is converted when written out it differs from the name of the source**
    /// (#1874; `メモ` → `メモ.docx`).
    pub rel_name: String,
    /// Size in bytes. `None` is **unknown** (#1874).
    ///
    /// **Distinguish it from `0`.** `0` is the firm answer "an empty file", and the descriptor may
    /// advertise that. If something unknown were advertised as `0`, the drop target would prepare
    /// to create an empty file. When `None`, [`make_descriptor`] does not set `FD_FILESIZE` and
    /// conveys that "the size is not written".
    pub size: Option<u64>,
    /// Whether it is a directory. When `true`, the body (`CFSTR_FILECONTENTS`) is not supplied.
    pub is_dir: bool,
    /// For an item that is converted when written out, its plan (#1874). When the body
    /// (`CFSTR_FILECONTENTS`) is requested, it goes through
    /// [`ExportableFileSystem::open_export`](crate::domain::file_system::ExportableFileSystem::open_export)
    /// rather than [`FileSystem::open_read`].
    ///
    /// **Use the same plan as when the descriptor was built** — the decision is closed into a
    /// single time so that a form cannot be produced that gives only the name `.docx` and returns
    /// the contents in another format.
    pub export: Option<ExportPlan>,
}

// ===================== IStream (supplying the body of delayed rendering) =====================

struct ReadStreamState {
    reader: Box<dyn Read + Send>,
    pos: u64,
}

/// A wrapper that exposes a `Box<dyn Read>` as a forward-read-only `IStream`. `Read` pulls
/// sequentially, `Stat` returns the known size, and `Seek` supports only getting the current
/// position and skipping forward (no rewinding).
#[implement(IStream)]
struct ReadStream {
    inner: Mutex<ReadStreamState>,
    size: u64,
    /// The entry to record as taken when the body was handed over whole (#3260).
    on_complete: Mutex<Option<(Arc<BodiesTaken>, usize)>>,
}

impl ReadStream {
    fn new(reader: Box<dyn Read + Send>, size: u64) -> Self {
        Self {
            inner: Mutex::new(ReadStreamState { reader, pos: 0 }),
            size,
            on_complete: Mutex::new(None),
        }
    }

    /// Records the body of `entry` as taken once it was handed over whole.
    fn recording(self, taken: &Arc<BodiesTaken>, entry: usize) -> Self {
        Self {
            on_complete: Mutex::new(Some((taken.clone(), entry))),
            ..self
        }
    }

    /// The bytes up to `pos` were handed over; `end` is whether the reader had no more.
    fn handed_over(&self, pos: u64, end: bool) {
        // A size of 0 means it is not known, where only the end of the reader tells. An end before
        // a known size is a body cut short.
        let whole = if self.size > 0 { pos >= self.size } else { end };
        if whole {
            let recorded = lock_ignoring_poison(&self.on_complete).take();
            if let Some((taken, entry)) = recorded {
                taken.record(entry);
            }
        }
    }

    /// The body is not handed over whole: its mark must not be written to whatever has that name.
    fn incomplete(&self) {
        lock_ignoring_poison(&self.on_complete).take();
    }
}

fn lock_ignoring_poison<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ISequentialStream_Impl for ReadStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if pv.is_null() {
            return E_FAIL;
        }
        let buf = unsafe { std::slice::from_raw_parts_mut(pv as *mut u8, cb as usize) };
        let mut st = self.inner.lock().unwrap();
        match st.reader.read(buf) {
            Ok(n) => {
                st.pos += n as u64;
                self.handed_over(st.pos, n == 0 && cb > 0);
                if !pcbread.is_null() {
                    unsafe { *pcbread = n as u32 };
                }
                S_OK
            }
            Err(_) => {
                self.incomplete();
                if !pcbread.is_null() {
                    unsafe { *pcbread = 0 };
                }
                E_FAIL
            }
        }
    }

    fn Write(&self, _pv: *const c_void, _cb: u32, _pcbwritten: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for ReadStream_Impl {
    fn Seek(
        &self,
        dlibmove: i64,
        dworigin: STREAM_SEEK,
        plibnewposition: *mut u64,
    ) -> WinResult<()> {
        let mut st = self.inner.lock().unwrap();
        let target: i64 = if dworigin == STREAM_SEEK_SET {
            dlibmove
        } else if dworigin == STREAM_SEEK_CUR {
            st.pos as i64 + dlibmove
        } else if dworigin == STREAM_SEEK_END {
            self.size as i64 + dlibmove
        } else {
            return Err(STG_E_INVALIDFUNCTION.into());
        };
        if target < st.pos as i64 {
            // This is a forward-read-only stream, so rewinding is not possible.
            return Err(STG_E_INVALIDFUNCTION.into());
        }
        let mut to_skip = target as u64 - st.pos;
        if to_skip > 0 {
            self.incomplete();
        }
        let mut tmp = [0u8; 8192];
        while to_skip > 0 {
            let want = to_skip.min(tmp.len() as u64) as usize;
            match st.reader.read(&mut tmp[..want]) {
                Ok(0) => break,
                Ok(n) => {
                    st.pos += n as u64;
                    to_skip -= n as u64;
                }
                Err(_) => {
                    self.incomplete();
                    return Err(E_FAIL.into());
                }
            }
        }
        if !plibnewposition.is_null() {
            unsafe { *plibnewposition = st.pos };
        }
        Ok(())
    }

    fn SetSize(&self, _libnewsize: u64) -> WinResult<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        pstm: Ref<IStream>,
        cb: u64,
        pcbread: *mut u64,
        pcbwritten: *mut u64,
    ) -> WinResult<()> {
        let dest = pstm.ok()?;
        let mut total_read = 0u64;
        let mut total_written = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        let mut remaining = cb;
        let mut st = self.inner.lock().unwrap();
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let n = st.reader.read(&mut buf[..want]).map_err(|_| {
                self.incomplete();
                E_FAIL
            })?;
            if n == 0 {
                self.handed_over(st.pos, true);
                break;
            }
            st.pos += n as u64;
            total_read += n as u64;
            let mut written = 0u32;
            let wrote =
                unsafe { dest.Write(buf.as_ptr() as *const c_void, n as u32, Some(&mut written)) };
            if wrote.is_err() || written as usize != n {
                self.incomplete();
            }
            wrote.ok()?;
            self.handed_over(st.pos, false);
            total_written += written as u64;
            remaining -= n as u64;
        }
        if !pcbread.is_null() {
            unsafe { *pcbread = total_read };
        }
        if !pcbwritten.is_null() {
            unsafe { *pcbwritten = total_written };
        }
        Ok(())
    }

    fn Commit(&self, _grfcommitflags: &STGC) -> WinResult<()> {
        Ok(())
    }

    fn Revert(&self) -> WinResult<()> {
        Ok(())
    }

    fn LockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: &LOCKTYPE) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _liboffset: u64, _cb: u64, _dwlocktype: u32) -> WinResult<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, _grfstatflag: &STATFLAG) -> WinResult<()> {
        if pstatstg.is_null() {
            return Err(E_FAIL.into());
        }
        let stat = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.size,
            ..Default::default()
        };
        unsafe { *pstatstg = stat };
        Ok(())
    }

    fn Clone(&self) -> WinResult<IStream> {
        Err(E_NOTIMPL.into())
    }
}

// ============== IDataObject (descriptors of virtual files + supplying the body) ==============

/// Payload of the source-deletion request after a non-local → external move completes
/// (`AppMessage::VirtualMoveDelete`). `EndOperation` (async transfer completion) posts it from the
/// worker thread, and the UI-thread handler submits an FS-aware, Undo-integrated deletion with
/// `submit_delete`.
pub struct VirtualMoveDeletePayload {
    pub fs: Arc<dyn FileSystem>,
    /// The top-level (path, display name) to delete. Settled when the drag starts (not affected by
    /// later selection changes).
    pub items: Vec<(PathBuf, String)>,
}

/// A dedicated `IDataObject` that supplies a non-local source to the outside. It produces only
/// `CFSTR_FILEDESCRIPTORW` and `CFSTR_FILECONTENTS`, and accepts and discards helper writes such as
/// the drag image (`SetData`). `performed_effect` is the actual effect the drop target notified
/// with `CFSTR_PERFORMEDDROPEFFECT` (for the move decision, Phase 4).
///
/// `IDataObjectAsyncCapability` enables async transfer (`async_mode` defaults to true), so
/// `GetData`/`open_read` may continue on a worker thread even after the drop completes (the return
/// of `DoDragDrop`). Therefore the source deletion of an external move is deferred until
/// `EndOperation` so that it does not collide with reads during the transfer, and
/// `AppMessage::VirtualMoveDelete` is posted to `main_hwnd` to leave it to the UI thread.
#[implement(IDataObject, IDataObjectAsyncCapability)]
struct VirtualFileDataObject {
    fs: Arc<dyn FileSystem>,
    /// The entry list to put into the descriptors. If the collection has not finished, the thread
    /// that called `GetData` waits (#1521).
    entries: Arc<EntrySet>,
    /// The top-level (path, display name) to delete when an external move completes.
    move_sources: Vec<(PathBuf, String)>,
    /// The main window to post the deletion request to (it holds the `WindowState`). `HWND` is not
    /// Send, so it is held as isize.
    main_hwnd: isize,
    /// Whether the source is writable (whether deleting the source of a move is possible). A
    /// read-only archive is false.
    allow_move: bool,
    /// The effect supplied as `CFSTR_PREFERREDDROPEFFECT` (#874). `Some(DROPEFFECT_COPY)` only at
    /// clipboard placement. D&D conveys the effect through `dwOKEffects` of `DoDragDrop`, so
    /// `None`.
    preferred_effect: Option<u32>,
    cf_filedescriptor: u16,
    cf_filecontents: u16,
    cf_preferred: u16,
    cf_performed: u16,
    cf_marker: u16,
    cf_zone: u16,
    /// Starts a resolution of the zone to mark the received file with, in the background (#3259).
    resolve_zone: Box<dyn Fn() -> Arc<ZoneSlot> + Send + Sync>,
    /// Whether the call being served comes from Explorer ([`receiver::caller_is_explorer`]).
    caller_is_explorer: fn() -> bool,
    /// The bodies handed over whose mark was not asked for yet (#3260).
    bodies_taken: Arc<BodiesTaken>,
    mark_targets: OnceLock<Vec<usize>>,
    /// The thread that built the object (the UI thread), which must not wait for `zone` for long.
    owner_thread: u32,
    /// The actual effect the drop target notified with `CFSTR_PERFORMEDDROPEFFECT`. Even when the
    /// value is `DROPEFFECT_NONE` (= in an optimized move the target already deleted the source /
    /// no effect), the fact that it "was notified" is meaningful, so whether it was notified is
    /// held separately in [`Self::performed_notified`] (the value alone cannot be told from the
    /// initial value).
    performed_effect: Arc<AtomicU32>,
    /// Whether `SetData(CFSTR_PERFORMEDDROPEFFECT)` was received. Only when `false` may it fall
    /// back to the effect returned by `DoDragDrop` / `dwEffects` of `EndOperation`.
    performed_notified: Arc<AtomicBool>,
    async_mode: AtomicBool,
    in_operation: AtomicBool,
    /// Whether `StartOperation` was called (= the drop target adopted async transfer).
    /// `run_virtual_file_drag` consults it after `DoDragDrop` returns, and if true it leaves the
    /// source deletion to `EndOperation`.
    async_started: Arc<AtomicBool>,
    /// A guard so that the source-deletion request is not posted twice.
    delete_posted: AtomicBool,
}

/// Returns only the top-level items **that may be deleted** when an external move completes
/// (#1535).
///
/// Only items that were "carried completely" may be deleted. For a top-level item whose link
/// underneath was omitted, the link was not created at the destination, so deleting would silently
/// lose the link itself even though the real entity at the link target is intact (the same as what
/// `copy_one_item` prevents with `skipped_descendant`; #1516). When the collection is incomplete /
/// failed, nothing is returned — the descriptors were not handed over = nothing was transferred.
///
/// **There are two routes for source deletion, async (`EndOperation`) and the synchronous fallback
/// (the return of `run_virtual_file_drag`), so the decision is concentrated in this one place.**
/// Writing it per entry point misses one each time an entry point is added (the same form as what
/// recurred three times in #1274).
///
/// `move_sources` has the same order as the collection's input `top`
/// (`drag_source_virtual_entries` builds both from the same `Vec`), so the indexes of
/// [`Collected::retained_tops`] correspond as they are.
fn deletable_move_sources(
    entries: &EntrySet,
    move_sources: &[(PathBuf, String)],
) -> Vec<(PathBuf, String)> {
    let Some(collected) = entries.finished() else {
        return Vec::new();
    };
    move_sources
        .iter()
        .enumerate()
        .filter(|(i, _)| !collected.retained_tops.contains(i))
        .map(|(_, item)| item.clone())
        .collect()
}

/// Decides the top-level items to delete immediately in the synchronous fallback (at the time
/// `DoDragDrop` returns).
///
/// It is split out of [`run_virtual_file_drag`] so that this decision alone can be pinned by a test
/// without entering the modal `DoDragDrop`. It goes through the same [`deletable_move_sources`] as
/// the async route ([`VirtualFileDataObject::post_move_delete_if_needed`]).
fn sync_fallback_delete_targets(
    allow_move: bool,
    effective: u32,
    entries: &EntrySet,
    sources: &[(PathBuf, String)],
) -> Vec<(PathBuf, String)> {
    if !allow_move || effective != DROPEFFECT_MOVE.0 {
        return Vec::new();
    }
    deletable_move_sources(entries, sources)
}

impl VirtualFileDataObject {
    fn new(
        fs: Arc<dyn FileSystem>,
        entries: Arc<EntrySet>,
        move_sources: Vec<(PathBuf, String)>,
        main_hwnd: HWND,
        allow_move: bool,
        preferred_effect: Option<DROPEFFECT>,
    ) -> Self {
        let reg = |s: PCWSTR| unsafe { RegisterClipboardFormatW(s) } as u16;
        let (zone_fs, zone_entries) = (fs.clone(), entries.clone());
        let resolve_zone: Box<dyn Fn() -> Arc<ZoneSlot> + Send + Sync> =
            Box::new(move || ZoneSlot::spawn(zone_fs.clone(), zone_entries.clone()));
        Self {
            fs,
            entries,
            move_sources,
            main_hwnd: main_hwnd.0 as isize,
            allow_move,
            preferred_effect: preferred_effect.map(|e| e.0),
            cf_filedescriptor: reg(CFSTR_FILEDESCRIPTORW),
            cf_filecontents: reg(CFSTR_FILECONTENTS),
            cf_preferred: reg(w!("Preferred DropEffect")),
            cf_performed: reg(w!("Performed DropEffect")),
            cf_marker: reg(VIRTUAL_SOURCE_FORMAT),
            cf_zone: reg(CFSTR_ZONEIDENTIFIER),
            resolve_zone,
            caller_is_explorer: receiver::caller_is_explorer,
            bodies_taken: Arc::default(),
            mark_targets: OnceLock::new(),
            owner_thread: unsafe { GetCurrentThreadId() },
            performed_effect: Arc::new(AtomicU32::new(DROPEFFECT_NONE.0)),
            performed_notified: Arc::new(AtomicBool::new(false)),
            // Advertise async transfer, so the drop target (Explorer, etc.) pulls the body on a
            // worker thread and `DoDragDrop` returns immediately (the UI thread is not frozen,
            // the main purpose of #597).
            async_mode: AtomicBool::new(true),
            in_operation: AtomicBool::new(false),
            async_started: Arc::new(AtomicBool::new(false)),
            delete_posted: AtomicBool::new(false),
        }
    }

    /// The zone for `GetData`. It is resolved anew for each request: the body is also opened when it
    /// is requested, and a clipboard can be pasted long after the copy, when the origin's mark may
    /// have changed. For the same reason the format is always offered, and it is refused here when
    /// there is no zone.
    ///
    /// The shell asks on an RPC worker, right before the body, for both a drop and a paste
    /// (measured in #3259), where this waits. On the UI thread (`WM_RENDERFORMAT`) the wait is
    /// bounded, and an origin that cannot be told by then is Internet, as in [`zone`].
    fn zone_for_get_data(&self) -> WinResult<ZoneId> {
        self.wait_for_zone(&(self.resolve_zone)())
            .ok_or_else(|| DV_E_FORMATETC.into())
    }

    /// Whether this request is another process reading the clipboard without OLE, served on the
    /// thread that built the object (the UI thread) through `WM_RENDERFORMAT` (#3370). Our own
    /// paste on that thread is marked by [`reading_as_own_paste`].
    fn foreign_reader_on_owner(&self) -> bool {
        let on_owner = unsafe { GetCurrentThreadId() } == self.owner_thread;
        on_owner && !in_own_paste()
    }

    fn wait_for_zone(&self, slot: &ZoneSlot) -> Option<ZoneId> {
        if unsafe { GetCurrentThreadId() } == self.owner_thread {
            slot.wait_timeout(OWNER_ZONE_WAIT).unwrap_or_else(|| {
                log::warn!("#3259: the zone was not resolved in time on the UI thread");
                Some(ZoneId::Internet)
            })
        } else {
            slot.wait()
        }
    }

    /// The entries of the descriptor for this caller: those collected, and for Explorer the streams
    /// that mark the files (#3260).
    ///
    /// All the streams or none are offered, so the index of each does not depend on the answer.
    /// None when no file has a zone (an unmarked archive): the shell would show them in the progress
    /// for nothing.
    fn descriptor_entries<'a>(&self, entries: &'a [VirtualEntry]) -> Cow<'a, [VirtualEntry]> {
        if !(self.caller_is_explorer)()
            || !self
                .mark_targets(entries)
                .iter()
                .any(|&i| self.entry_zone(&entries[i]).is_some())
        {
            return Cow::Borrowed(entries);
        }
        let mut all = entries.to_vec();
        all.extend(mark_streams::descriptors(
            entries,
            self.mark_targets(entries),
        ));
        Cow::Owned(all)
    }

    /// [`mark_streams::targets`], found once: the entries do not change after the collection.
    fn mark_targets(&self, entries: &[VirtualEntry]) -> &[usize] {
        self.mark_targets
            .get_or_init(|| mark_streams::targets(entries))
    }

    /// The zone of `entry`, read anew for each request as in [`Self::zone_for_get_data`].
    fn entry_zone(&self, entry: &VirtualEntry) -> Option<ZoneId> {
        let fs = self.fs.clone();
        if unsafe { GetCurrentThreadId() } != self.owner_thread {
            return fs.fetched_copy_zone(&entry.path);
        }
        let slot = ZoneSlot::spawn(fs, EntrySet::ready(vec![entry.clone()]));
        self.wait_for_zone(&slot)
    }

    /// The body of a stream that marks `entries[target]` (#3260).
    ///
    /// Refused with `ERROR_CANCELLED` when there is nothing to mark: the shell skips that descriptor
    /// alone and shows nothing. Measured: with `E_ABORT` it shows an error, and with
    /// `DV_E_FORMATETC` it fails the whole transfer.
    fn mark_stream(&self, entries: &[VirtualEntry], target: usize) -> WinResult<STGMEDIUM> {
        let refused = || windows::core::Error::from(ERROR_CANCELLED.to_hresult());
        if !self.bodies_taken.take(target) {
            return Err(refused());
        }
        let body = self
            .entry_zone(&entries[target])
            .ok_or_else(refused)?
            .stream_body()
            .into_bytes();
        let size = body.len() as u64;
        let stream: IStream = ReadStream::new(Box::new(std::io::Cursor::new(body)), size).into();
        Ok(istream_medium(stream))
    }

    /// When an external move completes, posts the source-deletion request to the UI thread at the
    /// time of `EndOperation`, when the transfer has finished. A double post is guarded against,
    /// and it is sent only for a writable source, a move effect, and when there is something to
    /// delete.
    ///
    /// **A top-level item that was not carried completely is not deleted** (#1535). For a
    /// top-level item whose link underneath the collection omitted, the link was not created at the
    /// destination, so deleting would silently lose the link itself even though the real entity at
    /// the link target is intact (the same as what `copy_one_item` prevents with
    /// `skipped_descendant`; #1516). It is likewise not deleted when the collection has not
    /// completed / failed — because it is not confirmed to have been "carried completely".
    fn post_move_delete_if_needed(&self, effective: u32) {
        if !self.allow_move
            || effective & DROPEFFECT_MOVE.0 == 0
            || self.move_sources.is_empty()
            || self.main_hwnd == 0
        {
            return;
        }
        let items = deletable_move_sources(&self.entries, &self.move_sources);
        if items.is_empty() {
            return;
        }
        if self
            .delete_posted
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let payload = VirtualMoveDeletePayload {
            fs: self.fs.clone(),
            items,
        };
        crate::presentation::windows::main_window::app_message::post_app_message(
            HWND(self.main_hwnd as *mut _),
            crate::presentation::windows::main_window::app_message::AppMessage::VirtualMoveDelete(
                payload,
            ),
        );
    }
}

/// When nobody needs the data object any more, cuts off the collection in progress (#1521).
///
/// It comes here when a drag ended without being dropped, and for the clipboard when it was
/// replaced by other data. During an async transfer the OS side holds a reference, so there is no
/// worry of it being cut off midway.
impl Drop for VirtualFileDataObject {
    fn drop(&mut self) {
        self.entries.cancel();
    }
}

/// Serializes a `FILEGROUPDESCRIPTORW` (`cItems` + a `FILEDESCRIPTORW` array, both `packed(1)`)
/// into bytes. A pure function that does not depend on `open_read`.
fn serialize_group_descriptor(entries: &[VirtualEntry]) -> Vec<u8> {
    let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
    let mut buf = Vec::with_capacity(4 + entries.len() * fd_size);
    buf.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        let fd = make_descriptor(e);
        let bytes = unsafe { std::slice::from_raw_parts(&fd as *const _ as *const u8, fd_size) };
        buf.extend_from_slice(bytes);
    }
    buf
}

/// Builds the `FILEDESCRIPTORW` of one entry.
/// **If the size is not known, do not set `FD_FILESIZE`** (#1874). Each field of
/// `FILEDESCRIPTORW` is valid / invalid according to a flag by specification, so there is a way
/// to say "not written". The real byte count of an item converted when written out (a Google
/// native format) is not known until the response of `export`, and the list's value is not the
/// amount of body bytes — if the flag were left set with a false value in it, the drop target
/// would judge progress and free space by that total.
fn make_descriptor(entry: &VirtualEntry) -> FILEDESCRIPTORW {
    let mut fd = FILEDESCRIPTORW::default();
    let mut flags = FD_UNICODE.0 as u32 | FD_ATTRIBUTES.0 as u32;
    if !entry.is_dir {
        flags |= FD_PROGRESSUI.0 as u32;
        if entry.size.is_some() {
            flags |= FD_FILESIZE.0 as u32;
        }
    }
    fd.dwFlags = flags;
    fd.dwFileAttributes = if entry.is_dir {
        FILE_ATTRIBUTE_DIRECTORY.0
    } else {
        FILE_ATTRIBUTE_NORMAL.0
    };
    if let Some(size) = entry.size.filter(|_| !entry.is_dir) {
        fd.nFileSizeHigh = (size >> 32) as u32;
        fd.nFileSizeLow = (size & 0xFFFF_FFFF) as u32;
    }
    // cFileName has 260 elements. Up to 259 elements at most, to leave the trailing NUL. Taking a
    // direct reference to a field of a packed struct would be an unaligned reference, so build a
    // local array and assign it whole.
    let mut name = [0u16; 260];
    for (i, c) in entry.rel_name.encode_utf16().take(259).enumerate() {
        name[i] = c;
    }
    fd.cFileName = name;
    fd
}

/// Decides the actual effect of a drop / paste. `performed` is the actual result (the
/// authoritative route) that the drop target notified with `SetData` of
/// `CFSTR_PERFORMEDDROPEFFECT`, and **if it was notified, it is taken even when the value is
/// `DROPEFFECT_NONE`**. It falls back to `reported` (the effect returned by `DoDragDrop` /
/// `dwEffects` of `EndOperation`) only when there was no notification at all (`None`).
///
/// A notified `NONE` means "the target already deleted the source in an optimized move" or "no
/// effect", so falling back to the `MOVE` of `reported` here would delete the source a second time
/// and lose data. The same handling as the drag of local paths
/// ([`super::drag_source::should_delete_source`]).
fn effective_effect(performed: Option<u32>, reported: u32) -> u32 {
    performed.unwrap_or(reported)
}

/// Builds a `FORMATETC` of `TYMED_HGLOBAL` (`DVASPECT_CONTENT` / whole).
fn hglobal_format(cf: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// Builds a `STGMEDIUM` that holds an `HGLOBAL` (the receiver frees it with `ReleaseStgMedium`).
fn hglobal_medium(h: HGLOBAL) -> STGMEDIUM {
    STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: h },
        pUnkForRelease: ManuallyDrop::new(None),
    }
}

/// Builds a `STGMEDIUM` that holds an `IStream` (the receiver frees it with `Release`).
fn istream_medium(stream: IStream) -> STGMEDIUM {
    STGMEDIUM {
        tymed: TYMED_ISTREAM.0 as u32,
        u: STGMEDIUM_0 {
            pstm: ManuallyDrop::new(Some(stream)),
        },
        pUnkForRelease: ManuallyDrop::new(None),
    }
}

/// Copies the bytes into a movable, zero-initialized (`GHND`) `HGLOBAL`.
unsafe fn alloc_hglobal(bytes: &[u8]) -> WinResult<HGLOBAL> {
    let h = unsafe { GlobalAlloc(GHND, bytes.len())? };
    let p = unsafe { GlobalLock(h) } as *mut u8;
    if p.is_null() {
        return Err(E_FAIL.into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
    }
    Ok(h)
}

impl IDataObject_Impl for VirtualFileDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> WinResult<STGMEDIUM> {
        let f = unsafe { &*pformatetcin };
        if f.cfFormat == self.cf_filedescriptor && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            // If the collection has not finished, wait here (#1521). An OLE caller is a thread of
            // the drop target / paste target, not the UI thread of NextFiler. A plain
            // `GetClipboardData` reader gets here on the UI thread, which does not wait for it: it
            // gets the descriptors once the collection has finished (#3370, "Threads" above).
            let collected = if self.foreign_reader_on_owner() {
                self.entries.finished().ok_or_else(|| {
                    log::debug!("#3370: descriptors not ready for a reader on the UI thread");
                    windows::core::Error::from(E_FAIL)
                })?
            } else {
                self.entries
                    .wait()
                    .ok_or(windows::core::Error::from(E_FAIL))?
            };
            // A receiver asking for the descriptors is where what was left out for its name goes
            // missing, so the user is told here, once (#3235).
            self.entries.report_omitted(&collected);
            let bytes = serialize_group_descriptor(&self.descriptor_entries(&collected.entries));
            let h = unsafe { alloc_hglobal(&bytes)? };
            Ok(hglobal_medium(h))
        } else if f.cfFormat == self.cf_filecontents && f.tymed & TYMED_ISTREAM.0 as u32 != 0 {
            // A plain `GetClipboardData` reader cannot take the stream (it got NULL in #3365), so
            // the body is not opened for it, nor the collection awaited (#3370).
            if self.foreign_reader_on_owner() {
                log::debug!("#3370: refused a body to a reader on the UI thread");
                return Err(DV_E_FORMATETC.into());
            }
            let idx = if f.lindex < 0 {
                0usize
            } else {
                f.lindex as usize
            };
            // The body request comes after the descriptors, so normally it does not wait (it
            // presumes the descriptors' index, so it must see the same entry list).
            let collected = self
                .entries
                .wait()
                .ok_or(windows::core::Error::from(E_FAIL))?;
            if let Some(target) = idx
                .checked_sub(collected.entries.len())
                .and_then(|i| self.mark_targets(&collected.entries).get(i).copied())
            {
                if !(self.caller_is_explorer)() {
                    return Err(DV_E_FORMATETC.into());
                }
                return self.mark_stream(&collected.entries, target);
            }
            let entry = collected
                .entries
                .get(idx)
                .ok_or_else(|| windows::core::Error::from(DV_E_FORMATETC))?;
            if entry.is_dir {
                return Err(DV_E_FORMATETC.into());
            }
            // An item converted when written out goes through `export` (#1874). It **uses the plan
            // from when the descriptor was built as is**, so the advertised name and the format of
            // the contents do not disagree. The real byte count the response advertised is first
            // known here, so put it in `IStream::Stat` (a value that was unknown at the descriptor
            // stage is settled at the stage of handing over the body).
            //
            // A Google Vids plan waits here for Drive to prepare the MP4 (#3079). A drop target
            // has no way to cancel this call, so it passes `|| false` and the wait is bounded by
            // the reader's own deadline. For a drop or an OLE paste the drop target's thread, not
            // NextFiler's UI thread, is the one that waits; on the UI thread a marked paste into
            // another NextFiler window gets here (#3370), which reads the body there anyway.
            let (reader, size) = match &entry.export {
                Some(plan) => self
                    .fs
                    .as_exportable()
                    .ok_or_else(|| windows::core::Error::from(E_FAIL))?
                    .open_export(&entry.path, plan, &|| false)
                    .map(|(reader, size)| (reader, size.unwrap_or(0)))
                    .map_err(|_| windows::core::Error::from(E_FAIL))?,
                None => (
                    self.fs
                        .open_read(&entry.path)
                        .map_err(|_| windows::core::Error::from(E_FAIL))?,
                    entry.size.unwrap_or(0),
                ),
            };
            // Only Explorer asks for the stream that uses the record up (#3260).
            let mut stream = ReadStream::new(reader, size);
            if (self.caller_is_explorer)() {
                // A file known to be empty may not be read at all.
                if entry.size == Some(0) {
                    self.bodies_taken.record(idx);
                } else {
                    stream = stream.recording(&self.bodies_taken, idx);
                }
            }
            Ok(istream_medium(stream.into()))
        } else if f.cfFormat == self.cf_marker && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            // Put the own process ID to identify the own instance (for judging an internal drop /
            // internal paste).
            let pid = unsafe { GetCurrentProcessId() };
            let h = unsafe { alloc_hglobal(&pid.to_ne_bytes())? };
            Ok(hglobal_medium(h))
        } else if f.cfFormat == self.cf_zone && f.tymed & TYMED_HGLOBAL.0 as u32 != 0 {
            let zone = self.zone_for_get_data()?.id();
            let h = unsafe { alloc_hglobal(&zone.to_ne_bytes())? };
            Ok(hglobal_medium(h))
        } else if let Some(effect) = self.preferred_effect
            && f.cfFormat == self.cf_preferred
            && f.tymed & TYMED_HGLOBAL.0 as u32 != 0
        {
            // The pasting side of the clipboard (#874) cannot see `dwOKEffects`, so it learns copy
            // / move through this format. Virtual data is fixed to copy
            // (`make_virtual_clipboard_data_object`).
            let h = unsafe { alloc_hglobal(&effect.to_ne_bytes())? };
            Ok(hglobal_medium(h))
        } else {
            Err(DV_E_FORMATETC.into())
        }
    }

    fn GetDataHere(
        &self,
        _pformatetc: *const FORMATETC,
        _pmedium: *mut STGMEDIUM,
    ) -> WinResult<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        let f = unsafe { &*pformatetc };
        let descr = f.cfFormat == self.cf_filedescriptor && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        let cont = f.cfFormat == self.cf_filecontents && f.tymed & TYMED_ISTREAM.0 as u32 != 0;
        let marker = f.cfFormat == self.cf_marker && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        let preferred = self.preferred_effect.is_some()
            && f.cfFormat == self.cf_preferred
            && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        let zone = f.cfFormat == self.cf_zone && f.tymed & TYMED_HGLOBAL.0 as u32 != 0;
        if descr || cont || marker || preferred || zone {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn GetCanonicalFormatEtc(
        &self,
        _pformatectin: *const FORMATETC,
        _pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        E_NOTIMPL
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> WinResult<()> {
        let f = unsafe { &*pformatetc };
        // Pick up only the actual effect the drop target notifies (for the move decision, Phase 4),
        // and discard other helper writes.
        if f.cfFormat == self.cf_performed {
            let medium = unsafe { &*pmedium };
            if medium.tymed == TYMED_HGLOBAL.0 as u32 {
                let p = unsafe { GlobalLock(medium.u.hGlobal) } as *const u32;
                if !p.is_null() {
                    self.performed_effect.store(unsafe { *p }, Ordering::SeqCst);
                    // Place the value first and then set notified (when a reader sees true, the
                    // value is settled).
                    self.performed_notified.store(true, Ordering::SeqCst);
                    unsafe {
                        let _ = GlobalUnlock(medium.u.hGlobal);
                    }
                }
            }
        }
        if frelease.as_bool() {
            unsafe { ReleaseStgMedium(pmedium as *mut STGMEDIUM) };
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> WinResult<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        // Put the marker in the enumeration too. Via the clipboard (#874), the receiving side can
        // judge whether it is its own data with `IsClipboardFormatAvailable` before trying
        // `GetData`, and that is based on the enumeration result.
        let mut fmts = vec![
            hglobal_format(self.cf_filedescriptor),
            FORMATETC {
                cfFormat: self.cf_filecontents,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_ISTREAM.0 as u32,
            },
            hglobal_format(self.cf_marker),
            hglobal_format(self.cf_zone),
        ];
        if self.preferred_effect.is_some() {
            fmts.push(hglobal_format(self.cf_preferred));
        }
        unsafe { SHCreateStdEnumFmtEtc(&fmts) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<IAdviseSink>,
    ) -> WinResult<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> WinResult<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> WinResult<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

impl IDataObjectAsyncCapability_Impl for VirtualFileDataObject_Impl {
    fn SetAsyncMode(&self, fdoopasync: BOOL) -> WinResult<()> {
        self.async_mode
            .store(fdoopasync.as_bool(), Ordering::SeqCst);
        Ok(())
    }

    fn GetAsyncMode(&self) -> WinResult<BOOL> {
        Ok(self.async_mode.load(Ordering::SeqCst).into())
    }

    fn StartOperation(
        &self,
        _pbcreserved: Ref<windows::Win32::System::Com::IBindCtx>,
    ) -> WinResult<()> {
        self.in_operation.store(true, Ordering::SeqCst);
        self.bodies_taken.transfer_started();
        // A mark that async transfer was adopted. run_virtual_file_drag consults it after
        // DoDragDrop returns, and leaves the source deletion to the EndOperation side (it does not
        // delete immediately).
        self.async_started.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn InOperation(&self) -> WinResult<BOOL> {
        Ok(self.in_operation.load(Ordering::SeqCst).into())
    }

    fn EndOperation(
        &self,
        hresult: HRESULT,
        _pbcreserved: Ref<windows::Win32::System::Com::IBindCtx>,
        dweffects: u32,
    ) -> WinResult<()> {
        self.in_operation.store(false, Ordering::SeqCst);
        self.bodies_taken.transfer_ended();
        // After the transfer completes (once the body reads have finished), post the source
        // deletion of an external move. For the actual effect, performed (the authoritative
        // notification) has top priority, and the dwEffects of EndOperation is used only when
        // there is no notification.
        if hresult.is_ok() {
            let performed = self.performed_notified.load(Ordering::SeqCst);
            let performed = performed.then(|| self.performed_effect.load(Ordering::SeqCst));
            self.post_move_delete_if_needed(effective_effect(performed, dweffects));
        }
        Ok(())
    }
}

/// The `dwOKEffects` of a virtual drag (see the doc of [`run_virtual_file_drag`]). Move only for a
/// writable source, link always. The rule is one with the local drag ([`file_drag_ok_effects`],
/// #2447).
///
/// [`file_drag_ok_effects`]: super::drag_source::file_drag_ok_effects
fn ok_effects(allow_move: bool) -> DROPEFFECT {
    super::drag_source::file_drag_ok_effects(allow_move)
}

/// Starts `DoDragDrop` (modal) with the selected entries of a non-local source (cloud / archive).
///
/// Move is included in `dwOKEffects` only for a writable source (cloud). This is to make the
/// cross-FS move of an internal drop (`handle_internal_drop`) work (OLE masks the target effect
/// with `dwOKEffects`, so with COPY alone a move becomes NONE) and to make source deletion after an
/// external move possible. A read-only source (archive) is kept at COPY.
///
/// **Link is always included** (#1770). A drop onto a tag node of the tree is answered with
/// `DROPEFFECT_LINK` (tag assignment, which is neither copy nor move), so without it here OLE masks
/// it to NONE and **only cloud / archive items get the prohibited cursor on a tag node** (hit on a
/// real machine; the local `CF_HDROP` drag already included link in `drag_source.rs`). Link is not
/// counted as a move in the source-deletion decision (`sync_fallback_delete_targets` /
/// `post_move_delete_if_needed`), so even if an external drop target chooses link, the source is
/// not deleted.
///
/// `main_hwnd` is the main window that holds the `WindowState` (where the source-deletion request
/// is posted when the async transfer completes). `move_sources` is the top-level (path, display
/// name) to delete when an external move completes.
///
/// `entries` **may be mid-collection** (#1521). `DoDragDrop` starts without waiting, and the drop
/// target's thread waits when the descriptors are requested. The emptiness check (early return) is
/// done by the number of top-level items, so it does not wait for the collection to complete
/// either. If it never reached a drop, the collection is cut off on return.
///
/// The return value is [`VirtualDragOutcome`]. `delete_targets` is the "top-level items the caller
/// should delete immediately in the **synchronous fallback**", and if empty nothing is deleted.
/// `transferred` is whether the drag carried anything (judged by [`virtual_drag_transferred`]; the
/// caller uses it to decide whether to keep or discard the note of the marks, #2463). When async
/// transfer was adopted (`StartOperation` was called), source deletion is left to `EndOperation`,
/// so it is always empty. Only when the drop target did not take async and it became a synchronous
/// drop is the transfer already complete at the time `DoDragDrop` returns, so the targets are
/// returned for a writable source and MOVE. An internal drop returns `COPY` (`LINK` for tag
/// assignment) if `ExternalDropTarget` accepted it and `NONE` if not, and in neither case sets
/// performed (`handle_internal_drop` has already deleted the source on a move), so it is empty.
///
/// **It returns the targets themselves rather than a bool** because the top-level items whose link
/// underneath was omitted have to be taken out of the deletion targets (#1535). With a bool the
/// caller would restore "all top-level items", and even if only the async route were fixed the
/// same hole would remain in the synchronous fallback. The decision is concentrated in
/// [`deletable_move_sources`]. If the entries are empty it does not enter `DoDragDrop` and
/// `transferred` is false.
pub fn run_virtual_file_drag(
    main_hwnd: HWND,
    fs: Arc<dyn FileSystem>,
    entries: Arc<EntrySet>,
    move_sources: Vec<(PathBuf, String)>,
    right: bool,
) -> VirtualDragOutcome {
    if entries.is_empty() {
        return VirtualDragOutcome {
            delete_targets: Vec::new(),
            transferred: false,
        };
    }
    let allow_move = fs.as_writable().is_some();
    // The effect is conveyed by `dwOKEffects`, so `CFSTR_PREFERREDDROPEFFECT` is not supplied
    // (None).
    let pending = entries.clone();
    let sources = move_sources.clone();
    let obj = VirtualFileDataObject::new(fs, entries, move_sources, main_hwnd, allow_move, None);
    let performed = obj.performed_effect.clone();
    let performed_notified = obj.performed_notified.clone();
    let async_started = obj.async_started.clone();
    let data: IDataObject = obj.into();
    let source = crate::presentation::itemviews::drag_source::make_drop_source(right);

    let mut effect = DROPEFFECT_NONE;
    let _ = unsafe { DoDragDrop(&data, &source, ok_effects(allow_move), &mut effect) };

    let started_async = async_started.load(Ordering::SeqCst);
    let performed = performed_notified
        .load(Ordering::SeqCst)
        .then(|| performed.load(Ordering::SeqCst));
    let transferred = virtual_drag_transferred(started_async, effect.0, performed);

    // If async transfer was adopted, EndOperation defers the source deletion (so it does not
    // collide with reads during the transfer).
    if started_async {
        return VirtualDragOutcome {
            delete_targets: Vec::new(),
            transferred,
        };
    }

    // If async transfer was not entered, the descriptors are no longer requested at this point (for
    // a synchronous drop, reading has finished by the time `DoDragDrop` returns). Cut off any
    // collection still running (#1521). A drag that ended without being dropped — including a drop
    // onto an internal pane — comes here.
    pending.cancel();

    // Synchronous fallback: the transfer is already complete when DoDragDrop returns. performed
    // (the authoritative notification) has top priority, and only when there is no notification
    // does it fall back to the effect DoDragDrop returned to make the move decision.
    let effective = effective_effect(performed, effect.0);
    VirtualDragOutcome {
        delete_targets: sync_fallback_delete_targets(allow_move, effective, &pending, &sources),
        transferred,
    }
}

/// The result of [`run_virtual_file_drag`].
pub struct VirtualDragOutcome {
    /// The top-level items the caller should delete immediately in the synchronous fallback (if
    /// empty, nothing is deleted).
    pub delete_targets: Vec<(PathBuf, String)>,
    /// Whether the drag carried anything ([`virtual_drag_transferred`]).
    pub transferred: bool,
}

/// Whether a virtual drag carried anything (#2463). If async transfer was adopted
/// (`StartOperation` was called), it has carried. The synchronous route follows the same rule as
/// [`drag_transferred`](super::drag_source::drag_transferred).
fn virtual_drag_transferred(async_started: bool, returned: u32, performed: Option<u32>) -> bool {
    async_started
        || super::drag_source::drag_transferred(DROPEFFECT(returned), performed.map(DROPEFFECT))
}

/// Turns the selected entries of a non-local source (cloud / archive) into an `IDataObject` that
/// can be put on the clipboard (#874). The content is the same delayed rendering as the D&D
/// ([`run_virtual_file_drag`]), and [`FileSystem::open_read`] runs the moment the pasting side
/// requests `CFSTR_FILECONTENTS`.
///
/// The effect is fixed to `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_COPY`. Move (cut) is not handled
/// because with delayed rendering "when and how many times it is pasted" is not settled, so the
/// trigger for source deletion cannot be defined (the policy of Issue #874). `allow_move = false`,
/// so no source-deletion request comes from `EndOperation` either.
pub fn make_virtual_clipboard_data_object(
    fs: Arc<dyn FileSystem>,
    entries: Arc<EntrySet>,
) -> IDataObject {
    VirtualFileDataObject::new(
        fs,
        entries,
        // No source deletion (fixed to copy), so it has neither deletion targets nor a window to
        // post to.
        Vec::new(),
        HWND::default(),
        false,
        Some(DROPEFFECT_COPY),
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::main_window::app_message::{
        AppMessage, WM_APP_DISPATCH, from_lparam,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::path::Path;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{DATADIR_SET, IBindCtx};
    use windows::Win32::System::Ole::DROPEFFECT_LINK;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW,
        RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
    };
    use windows::core::Interface;

    fn file_entry(name: &str, size: u64) -> VirtualEntry {
        VirtualEntry {
            path: PathBuf::from(name),
            rel_name: name.to_string(),
            size: Some(size),
            is_dir: false,
            export: None,
        }
    }

    #[test]
    fn group_descriptor_layout_matches_count_and_size() {
        let fd_size = std::mem::size_of::<FILEDESCRIPTORW>();
        let entries = vec![file_entry("a.txt", 10), file_entry("b.bin", 0x1_0000_0002)];
        let buf = serialize_group_descriptor(&entries);

        // The first 4 bytes are cItems, followed by consecutive FILEDESCRIPTORWs.
        assert_eq!(buf.len(), 4 + 2 * fd_size);
        assert_eq!(u32::from_le_bytes(buf[..4].try_into().unwrap()), 2);
    }

    #[test]
    fn descriptor_encodes_size_and_name() {
        let entry = file_entry("hello.txt", 0x1_0000_0005);
        let fd = make_descriptor(&entry);
        let high = fd.nFileSizeHigh;
        let low = fd.nFileSizeLow;
        assert_eq!(high, 1);
        assert_eq!(low, 5);
        let name: String = {
            // To avoid a reference to a packed field, copy the array whole and then scan it.
            let chars = fd.cFileName;
            let end = chars.iter().position(|&c| c == 0).unwrap_or(260);
            String::from_utf16_lossy(&chars[..end])
        };
        assert_eq!(name, "hello.txt");
    }

    /// Builds a data object for tests (the content is not pulled, so an empty mock FS will do).
    fn clipboard_object() -> IDataObject {
        make_virtual_clipboard_data_object(
            Arc::new(MockFileSystem::new(vec![])),
            EntrySet::ready(vec![file_entry("a.txt", 3)]),
        )
    }

    /// Pulls a `TYMED_HGLOBAL` format from `data` and reads it as a `DWORD`.
    fn read_dword_format(data: &IDataObject, cf: u16) -> Option<u32> {
        let fmt = hglobal_format(cf);
        unsafe {
            let mut medium = data.GetData(&fmt).ok()?;
            let p = GlobalLock(medium.u.hGlobal) as *const u32;
            let value = if p.is_null() {
                None
            } else {
                let v = *p;
                let _ = GlobalUnlock(medium.u.hGlobal);
                Some(v)
            };
            ReleaseStgMedium(&mut medium);
            value
        }
    }

    #[test]
    fn clipboard_object_advertises_copy_as_preferred_effect() {
        // The pasting side of the clipboard cannot see `dwOKEffects`, so this format is the only
        // clue. Virtual data is fixed to copy (cut is not handled).
        let data = clipboard_object();
        let cf = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) } as u16;
        assert_eq!(unsafe { data.QueryGetData(&hglobal_format(cf)) }, S_OK);
        assert_eq!(read_dword_format(&data, cf), Some(DROPEFFECT_COPY.0));
    }

    #[test]
    fn drag_object_does_not_advertise_preferred_effect() {
        // D&D conveys the effect through `dwOKEffects` of `DoDragDrop`, so this format is not
        // supplied (if it were, the drop target might read it in preference to the modifier keys
        // and Ctrl / Shift might stop working).
        let data: IDataObject = VirtualFileDataObject::new(
            Arc::new(MockFileSystem::new(vec![])),
            EntrySet::ready(vec![file_entry("a.txt", 3)]),
            Vec::new(),
            HWND::default(),
            false,
            None,
        )
        .into();
        let cf = unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) } as u16;
        assert_eq!(unsafe { data.QueryGetData(&hglobal_format(cf)) }, S_FALSE);
        assert_eq!(read_dword_format(&data, cf), None);
    }

    #[test]
    fn clipboard_object_is_recognized_as_own_virtual_source() {
        // Precisely because it is recognized as coming from the own instance, the pasting side can
        // join the cross-FS transfer from the recorded source without going through delayed
        // rendering (#874).
        assert!(is_own_virtual_source(&clipboard_object()));
    }

    #[test]
    fn directory_descriptor_has_directory_attribute() {
        let entry = VirtualEntry {
            path: PathBuf::from("dir"),
            rel_name: "dir".to_string(),
            size: Some(0),
            is_dir: true,
            export: None,
        };
        let fd = make_descriptor(&entry);
        let attrs = fd.dwFileAttributes;
        assert_eq!(attrs, FILE_ATTRIBUTE_DIRECTORY.0);
    }

    // ===================== Lazy resolution of the entry list (#1521) =====================

    fn dir_source(path: &str, rel_name: &str) -> collect::SourceItem {
        collect::SourceItem {
            path: PathBuf::from(path),
            rel_dir: String::new(),
            name: rel_name.to_string(),
            size: 0,
            file_type: crate::domain::FileType::Directory,
            subkind: None,
        }
    }

    /// An FS with a folder `gdrive://d` that has just one `f.txt` directly under it.
    fn fs_with_one_child() -> Arc<MockFileSystem> {
        let fs = MockFileSystem::new(vec!["gdrive://d"]);
        fs.set_directory_listing(
            PathBuf::from("gdrive://d"),
            vec![crate::domain::FileItem::new(
                "f.txt".to_string(),
                PathBuf::from("gdrive://d/f.txt"),
                crate::domain::FileType::File,
                7,
                None,
                0,
            )],
        );
        Arc::new(fs)
    }

    /// Pulls `CFSTR_FILEDESCRIPTORW` and returns the number of descriptors (`cItems`, the first 4
    /// bytes), as a receiver that waits for the collection: our own paste on this (the owner)
    /// thread, which is served like a drop target's thread (#3370).
    fn descriptor_count(data: &IDataObject) -> WinResult<u32> {
        reading_as_own_paste(|| raw_descriptor_count(data))
    }

    /// [`descriptor_count`] without the mark: on the owner thread, a reader without OLE.
    fn raw_descriptor_count(data: &IDataObject) -> WinResult<u32> {
        let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) } as u16;
        let mut medium = unsafe { data.GetData(&hglobal_format(cf)) }?;
        unsafe {
            let p = GlobalLock(medium.u.hGlobal) as *const u32;
            let count = if p.is_null() { 0 } else { *p };
            let _ = GlobalUnlock(medium.u.hGlobal);
            ReleaseStgMedium(&mut medium);
            Ok(count)
        }
    }

    /// Even from a data object built without waiting for the collection, the descriptors come out
    /// as **all the flattened entries** (the folder descriptor + what is underneath).
    ///
    /// "Waiting for a collection that has not finished yet" itself is pinned on the [`collect`]
    /// side (`spawn_returns_before_the_slow_listing_finishes` /
    /// `cancel_while_pending_releases_waiters`) with a slow FS. What is checked here goes only as
    /// far as the data object correctly picking up the collection result.
    #[test]
    fn descriptor_is_served_from_a_background_collection() {
        let fs = fs_with_one_child();
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://d", "d")], None);
        let data = VirtualFileDataObject::new(
            fs,
            set,
            Vec::new(),
            HWND::default(),
            false,
            Some(DROPEFFECT_COPY),
        );
        let data: IDataObject = data.into();
        assert_eq!(descriptor_count(&data).expect("descriptor"), 2);
    }

    /// If the collection failed, the descriptors are not supplied (a transfer error, not
    /// `DV_E_FORMATETC` = "no such format"). It corresponds to the branch that abandoned starting
    /// the drag itself in the synchronous implementation.
    #[test]
    fn descriptor_fails_when_the_collection_failed() {
        // A folder that does not exist = the enumeration fails with `PathNotFound`.
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://missing", "d")], None);
        let data: IDataObject =
            VirtualFileDataObject::new(fs, set, Vec::new(), HWND::default(), false, None).into();
        assert_eq!(
            descriptor_count(&data)
                .expect_err("collection failed")
                .code(),
            E_FAIL
        );
    }

    /// The data object and its stream must stay agile ("Threads" at the top of the module, #3365).
    /// **Fails when** `Agile = false` is added to either: Explorer's calls, the body download and
    /// the wait for the collection would then move onto the UI thread.
    #[test]
    fn virtual_data_object_and_stream_stay_agile() {
        use windows::Win32::System::Com::IAgileObject;
        let data: IDataObject = VirtualFileDataObject::new(
            Arc::new(MockFileSystem::new(vec![])),
            EntrySet::ready(Vec::new()),
            Vec::new(),
            HWND::default(),
            false,
            None,
        )
        .into();
        assert!(data.cast::<IAgileObject>().is_ok());
        let stream: IStream = ReadStream::new(Box::new(std::io::empty()), 0).into();
        assert!(stream.cast::<IAgileObject>().is_ok());
    }

    /// When the data object is released, the collection is cut off (a drag that ended without being
    /// dropped, a clipboard replaced by other data).
    #[test]
    fn dropping_the_data_object_cancels_the_collection() {
        let fs = fs_with_one_child();
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://d", "d")], None);
        let obj =
            VirtualFileDataObject::new(fs, set.clone(), Vec::new(), HWND::default(), false, None);
        assert!(!set.is_cancelled());
        drop(obj);
        assert!(
            set.is_cancelled(),
            "once released it does not keep running (a cut-off is requested)"
        );
    }

    // ===================== Readers on the owner (UI) thread (#3370) =====================

    /// A reader without OLE is served on the owner thread through `WM_RENDERFORMAT`, and cannot
    /// take a stream. **Fails when** the body is opened for it or handed over.
    #[test]
    fn owner_thread_refuses_the_body_to_a_reader_without_the_mark() {
        let fs = fs_with(&[("gdrive://a", b"body")]);
        let data = drag_object(fs.clone(), vec![file_entry("gdrive://a", 4)]);
        let got = unsafe { data.GetData(&contents_format(0)) };
        assert_eq!(got.err().map(|e| e.code()), Some(DV_E_FORMATETC));
        assert!(
            fs.get_calls().is_empty(),
            "the body was opened: {:?}",
            fs.get_calls()
        );
    }

    /// On the owner thread a reader without the mark is not kept waiting for a collection that has
    /// not finished, for the descriptors or for a body. **Fails when** either request waits for it.
    #[test]
    fn owner_thread_does_not_wait_for_an_unfinished_collection() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let data: IDataObject = VirtualFileDataObject::new(
                Arc::new(MockFileSystem::new(vec![])),
                EntrySet::never_finishing(1),
                Vec::new(),
                HWND::default(),
                false,
                Some(DROPEFFECT_COPY),
            )
            .into();
            let descriptor = raw_descriptor_count(&data).map_err(|e| e.code());
            let body = unsafe { data.GetData(&contents_format(0)) }
                .err()
                .map(|e| e.code());
            let _ = tx.send((descriptor, body));
        });
        let got = rx
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the owner thread waited for the collection");
        assert_eq!(got, (Err(E_FAIL), Some(DV_E_FORMATETC)));
    }

    /// Once the collection has finished, the owner thread serves the descriptors to a reader
    /// without the mark. **Fails when** they are refused there regardless.
    #[test]
    fn owner_thread_serves_a_finished_collection() {
        let data = drag_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![file_entry("a", 1), file_entry("b", 2)],
        );
        assert_eq!(raw_descriptor_count(&data).expect("descriptor"), 2);
    }

    /// A paste into another NextFiler window reads our own copy on the owner thread, marked by
    /// [`reading_as_own_paste`], and takes the body; the mark ends with the paste. **Fails when**
    /// the mark is not consulted, or outlives the paste.
    #[test]
    fn own_paste_on_the_owner_thread_takes_the_body() {
        let fs = fs_with(&[("gdrive://a", b"body")]);
        let data = drag_object(fs, vec![file_entry("gdrive://a", 4)]);
        let (_, got) = read_once(&file_contents(&data, 0).expect("own paste"), 16);
        assert_eq!(got, b"body");
        assert!(
            unsafe { data.GetData(&contents_format(0)) }.is_err(),
            "the mark outlived the paste"
        );
    }

    /// Another thread — a drop target's or an OLE paste's RPC worker — still gets the body without
    /// the mark. **Fails when** the refusal is not limited to the owner thread.
    #[test]
    fn another_thread_takes_the_body_without_the_mark() {
        let fs = fs_with(&[("gdrive://a", b"body")]);
        let data = drag_object(fs, vec![file_entry("gdrive://a", 4)]);
        let agile = windows::core::AgileReference::new(&data).expect("agile");
        let got = std::thread::spawn(move || {
            let data = agile.resolve().expect("resolve");
            let mut medium = unsafe { data.GetData(&contents_format(0)) }.map_err(|e| e.code())?;
            let stream = unsafe { (*medium.u.pstm).clone() }.expect("stream");
            unsafe { ReleaseStgMedium(&mut medium) };
            Ok::<_, HRESULT>(read_once(&stream, 16).1)
        })
        .join()
        .expect("join");
        assert_eq!(got, Ok(b"body".to_vec()));
    }

    // ===================== The zone to mark the file with (#3259) =====================

    fn zone_format() -> FORMATETC {
        hglobal_format(unsafe { RegisterClipboardFormatW(CFSTR_ZONEIDENTIFIER) } as u16)
    }

    fn enumerates_zone(data: &IDataObject) -> bool {
        let cf = zone_format().cfFormat;
        enumerated_formats(data)
            .iter()
            .any(|f| f.cfFormat == cf && f.tymed == TYMED_HGLOBAL.0 as u32 && f.lindex == -1)
    }

    /// Asks `data` for the zone on another thread than the owner, where it waits without a bound.
    fn zone_off_owner(data: &IDataObject) -> Result<u32, HRESULT> {
        let agile = windows::core::AgileReference::new(data).expect("agile");
        std::thread::spawn(move || {
            let data = agile.resolve().expect("resolve");
            let mut medium = unsafe { data.GetData(&zone_format()) }.map_err(|e| e.code())?;
            unsafe {
                let value = *(GlobalLock(medium.u.hGlobal) as *const u32);
                let _ = GlobalUnlock(medium.u.hGlobal);
                ReleaseStgMedium(&mut medium);
                Ok(value)
            }
        })
        .join()
        .expect("join")
    }

    /// A drag object over one file whose zone is answered by `query`.
    fn object_with_zone(
        query: impl Fn() -> Option<ZoneId> + Send + Sync + Clone + 'static,
    ) -> IDataObject {
        let mut obj = VirtualFileDataObject::new(
            fs_with(&[("gdrive://a", b"x")]),
            EntrySet::ready(vec![file_entry("gdrive://a", 1)]),
            Vec::new(),
            HWND::default(),
            false,
            None,
        );
        obj.resolve_zone = Box::new(move || {
            let query = query.clone();
            ZoneSlot::spawn_with(EntrySet::ready(vec![file_entry("a", 1)]), move |_| query())
        });
        obj.into()
    }

    /// Both the drag and the clipboard offer the zone the FS answers. Fails when `new` does not
    /// ask the FS, or when one of the three entry points leaves the format out.
    #[test]
    fn zone_of_the_file_system_is_offered_on_both_routes() {
        for effect in [None, Some(DROPEFFECT_COPY)] {
            let fs = MockFileSystem::new(vec![]).with_fetched_copy_zone(Some(ZoneId::Restricted));
            let obj = VirtualFileDataObject::new(
                Arc::new(fs),
                EntrySet::ready(vec![file_entry("gdrive://a", 1)]),
                Vec::new(),
                HWND::default(),
                false,
                effect,
            );
            let data: IDataObject = obj.into();
            let fmt = zone_format();
            assert_eq!(zone_off_owner(&data), Ok(4));
            assert_eq!(unsafe { data.QueryGetData(&fmt) }, S_OK);
            assert!(enumerates_zone(&data));
        }
    }

    /// With no zone (an unmarked archive) `GetData` refuses the format, which stays offered: the
    /// answer can change by the next request. Fails when a zone is made up, or when a "none" hides
    /// the format.
    #[test]
    fn no_zone_is_refused_but_still_offered() {
        let data = object_with_zone(|| None);
        let fmt = zone_format();
        assert_eq!(zone_off_owner(&data), Err(DV_E_FORMATETC));
        assert_eq!(unsafe { data.QueryGetData(&fmt) }, S_OK);
        assert!(enumerates_zone(&data));
    }

    /// The origin's mark can change between the copy and the paste (PR#3262 review). Fails when
    /// `GetData` answers the zone of the copy, or when the earlier "none" hides the format.
    #[test]
    fn each_request_reads_the_zone_again() {
        let marked = Arc::new(AtomicBool::new(false));
        let now = marked.clone();
        let data = object_with_zone(move || now.load(Ordering::SeqCst).then_some(ZoneId::Internet));
        assert_eq!(zone_off_owner(&data), Err(DV_E_FORMATETC));
        marked.store(true, Ordering::SeqCst);
        assert_eq!(unsafe { data.QueryGetData(&zone_format()) }, S_OK);
        assert!(enumerates_zone(&data));
        assert_eq!(zone_off_owner(&data), Ok(3));
    }

    /// While the zone is being resolved, the UI thread gives up on it as Internet instead of losing
    /// the mark (PR#3262 review), and another thread waits for the answer. Fails when the owner waits
    /// without a bound or answers an error, or when the other thread does not wait.
    #[test]
    fn a_pending_zone_does_not_block_the_owner_or_lose_the_mark() {
        let released = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let gate = released.clone();
        let data = object_with_zone(move || {
            let guard = gate.0.lock().expect("gate");
            // Bounded, so that a `GetData` that waits on the owner fails the test, not hangs it.
            let _ = gate
                .1
                .wait_timeout_while(guard, crate::tests::wait::ASYNC_RESULT_TIMEOUT, |r| !*r)
                .expect("gate");
            Some(ZoneId::Restricted)
        });
        let cf = zone_format().cfFormat;
        assert_eq!(read_dword_format(&data, cf), Some(3));

        let agile = windows::core::AgileReference::new(&data).expect("agile");
        let other =
            std::thread::spawn(move || read_dword_format(&agile.resolve().expect("resolve"), cf));
        *released.0.lock().expect("gate") = true;
        released.1.notify_all();
        assert_eq!(other.join().expect("join"), Some(4));
    }

    // ===================== Descriptors (FILEGROUPDESCRIPTORW) =====================

    /// Turns `FILEDESCRIPTORW::cFileName` (up to the NUL terminator) into a string.
    fn descriptor_name(fd: &FILEDESCRIPTORW) -> String {
        let chars = fd.cFileName;
        let end = chars.iter().position(|&c| c == 0).unwrap_or(chars.len());
        String::from_utf16_lossy(&chars[..end])
    }

    #[test]
    fn descriptor_keeps_relative_path_and_unicode() {
        // Underneath a folder (Phase 3), it is handed over with a relative name `"dir/sub/file"`
        // (the separator is kept).
        let entry = VirtualEntry {
            path: PathBuf::from("gdrive://abc"),
            rel_name: "フォルダー/サブ/ファイル 🐈.txt".to_string(),
            size: Some(1),
            is_dir: false,
            export: None,
        };
        assert_eq!(
            descriptor_name(&make_descriptor(&entry)),
            "フォルダー/サブ/ファイル 🐈.txt"
        );
    }

    #[test]
    fn descriptor_name_is_truncated_leaving_a_terminator() {
        // `cFileName` has 260 elements. Pack up to 259 elements and always leave the trailing NUL
        // (otherwise the receiving side reads into the neighboring field).
        let long = "a".repeat(400);
        let entry = VirtualEntry {
            path: PathBuf::from("x"),
            rel_name: long,
            size: Some(0),
            is_dir: false,
            export: None,
        };
        let fd = make_descriptor(&entry);
        assert_eq!(descriptor_name(&fd).chars().count(), 259);
        let chars = fd.cFileName;
        assert_eq!(chars[259], 0);
    }

    #[test]
    fn file_descriptor_flags_include_size_and_progress() {
        // Unless the size is advertised, the drop target cannot show progress. A directory has no
        // size.
        let file = make_descriptor(&file_entry("a.txt", 7));
        let flags = file.dwFlags;
        assert_ne!(flags & FD_FILESIZE.0 as u32, 0);
        assert_ne!(flags & FD_PROGRESSUI.0 as u32, 0);
        assert_ne!(flags & FD_UNICODE.0 as u32, 0);

        let dir = make_descriptor(&VirtualEntry {
            path: PathBuf::from("d"),
            rel_name: "d".into(),
            size: Some(0),
            is_dir: true,
            export: None,
        });
        let dir_flags = dir.dwFlags;
        assert_eq!(dir_flags & FD_FILESIZE.0 as u32, 0);
    }

    /// **A file whose size is unknown does not get `FD_FILESIZE` set** (#1874).
    ///
    /// The real byte count of an item converted when written out (a Google native format) is not
    /// known until the response of `export`. Advertising `0` would become the firm answer "an
    /// empty file", and the drop target would judge progress and free space by that total.
    /// Lowering the flag is the way to say "not written".
    ///
    /// **Distinguish it from a file of `0` bytes.** Unless the test also checks that the flag is
    /// set in the arm below, an "never set" implementation would come out green.
    #[test]
    fn descriptor_omits_the_size_when_it_is_unknown() {
        let unknown = make_descriptor(&VirtualEntry {
            path: PathBuf::from("gdrive://DOC"),
            rel_name: "メモ.docx".into(),
            size: None,
            is_dir: false,
            export: None,
        });
        // Taking a reference to a field of a packed struct would be an unaligned reference, so
        // copy first.
        let unknown_flags = unknown.dwFlags;
        let (low, high) = (unknown.nFileSizeLow, unknown.nFileSizeHigh);
        assert_eq!(
            unknown_flags & FD_FILESIZE.0 as u32,
            0,
            "an unknown total must not be advertised"
        );
        assert_eq!((low, high), (0, 0));
        assert_ne!(
            unknown_flags & FD_PROGRESSUI.0 as u32,
            0,
            "the progress UI is requested even if the total is unknown"
        );

        let empty_flags = make_descriptor(&file_entry("empty.txt", 0)).dwFlags;
        assert_ne!(
            empty_flags & FD_FILESIZE.0 as u32,
            0,
            "0 bytes is a \"firm answer\", so it must be advertised"
        );
    }

    #[test]
    fn group_descriptor_of_no_entries_has_zero_count() {
        let buf = serialize_group_descriptor(&[]);
        assert_eq!(buf.len(), 4);
        assert_eq!(u32::from_le_bytes(buf[..4].try_into().unwrap()), 0);
    }

    #[test]
    fn empty_entries_do_not_start_a_drag() {
        // With no entries it leaves without entering `DoDragDrop` (modal). Of course it does not
        // delete the source either.
        assert!(
            run_virtual_file_drag(
                HWND::default(),
                Arc::new(MockFileSystem::new(vec![])),
                EntrySet::ready(Vec::new()),
                vec![(PathBuf::from("gdrive://a"), "a.txt".to_string())],
                false
            )
            .delete_targets
            .is_empty()
        );
    }

    /// Adopting async transfer counts as a transfer (#2463). **Fails when**: `async_started` is not
    /// looked at (the note is discarded with the returned NONE even though it carried
    /// asynchronously), or a synchronous acceptance is not counted.
    #[test]
    fn async_operation_counts_as_a_transfer() {
        assert!(virtual_drag_transferred(true, 0, None));
        assert!(!virtual_drag_transferred(false, 0, None));
        assert!(virtual_drag_transferred(false, DROPEFFECT_COPY.0, None));
    }

    // ===================== Deciding the actual effect =====================

    #[test]
    fn performed_effect_wins_over_reported() {
        // The actual result the drop target notified with `SetData` is authoritative.
        assert_eq!(
            effective_effect(Some(DROPEFFECT_COPY.0), DROPEFFECT_MOVE.0),
            DROPEFFECT_COPY.0
        );
        assert_eq!(
            effective_effect(Some(DROPEFFECT_MOVE.0), DROPEFFECT_COPY.0),
            DROPEFFECT_MOVE.0
        );
    }

    #[test]
    fn notified_none_does_not_fall_back_to_reported() {
        // If a notified `NONE` (in an optimized move the target already deleted the source / no
        // effect) were mistaken for "no notification" and fell to the MOVE of `reported`, the
        // source would be deleted a second time and data would be lost.
        assert_eq!(
            effective_effect(Some(DROPEFFECT_NONE.0), DROPEFFECT_MOVE.0),
            DROPEFFECT_NONE.0
        );
    }

    #[test]
    fn reported_effect_is_used_without_performed() {
        // Only when there is no notification at all (`None`) does it fall back to the returned
        // effect.
        assert_eq!(effective_effect(None, DROPEFFECT_MOVE.0), DROPEFFECT_MOVE.0);
        assert_eq!(effective_effect(None, DROPEFFECT_NONE.0), DROPEFFECT_NONE.0);
    }

    // ============== ReadStream (supplying the body of delayed rendering) ==============

    fn read_stream(data: &[u8]) -> IStream {
        ReadStream::new(
            Box::new(std::io::Cursor::new(data.to_vec())),
            data.len() as u64,
        )
        .into()
    }

    /// Calls `IStream::Read` once and returns the bytes that could be read.
    fn read_once(stream: &IStream, want: usize) -> (HRESULT, Vec<u8>) {
        let mut buf = vec![0u8; want];
        let mut got = 0u32;
        let hr = unsafe {
            stream.Read(
                buf.as_mut_ptr().cast::<c_void>(),
                want as u32,
                Some(&mut got),
            )
        };
        buf.truncate(got as usize);
        (hr, buf)
    }

    #[test]
    fn read_stream_delivers_all_bytes_in_chunks() {
        let stream = read_stream(b"abcdefghij");
        let (hr, first) = read_once(&stream, 4);
        assert_eq!(hr, S_OK);
        assert_eq!(first, b"abcd");
        let (hr, rest) = read_once(&stream, 64);
        assert_eq!(hr, S_OK);
        assert_eq!(rest, b"efghij");
    }

    #[test]
    fn read_stream_reports_eof_as_zero_bytes() {
        // EOF is not an error but "0 bytes were read". Returning E_FAIL would make the drop target
        // regard it as a transfer failure.
        let stream = read_stream(b"ab");
        let _ = read_once(&stream, 2);
        let (hr, got) = read_once(&stream, 2);
        assert_eq!(hr, S_OK);
        assert!(got.is_empty());
    }

    #[test]
    fn read_stream_rejects_null_buffer() {
        let stream = read_stream(b"ab");
        let mut got = 0u32;
        let hr = unsafe { stream.Read(std::ptr::null_mut(), 2, Some(&mut got)) };
        assert_eq!(hr, E_FAIL);
    }

    #[test]
    fn read_stream_is_read_only() {
        let stream = read_stream(b"ab");
        let hr = unsafe { stream.Write(b"x".as_ptr().cast::<c_void>(), 1, None) };
        assert_eq!(hr, STG_E_ACCESSDENIED);
        assert!(unsafe { stream.SetSize(4) }.is_err());
    }

    #[test]
    fn read_stream_seek_skips_forward() {
        let stream = read_stream(b"abcdefghij");
        let mut pos = 0u64;
        unsafe { stream.Seek(3, STREAM_SEEK_CUR, Some(&mut pos)) }.expect("seek");
        assert_eq!(pos, 3);
        let (_, got) = read_once(&stream, 2);
        assert_eq!(got, b"de");
    }

    #[test]
    fn read_stream_seek_to_end_consumes_everything() {
        let stream = read_stream(b"abcdefghij");
        let mut pos = 0u64;
        unsafe { stream.Seek(0, STREAM_SEEK_END, Some(&mut pos)) }.expect("seek");
        assert_eq!(pos, 10);
        let (_, got) = read_once(&stream, 4);
        assert!(got.is_empty());
    }

    #[test]
    fn read_stream_rejects_rewind() {
        // Forward-read-only (originally a sequential stream from `open_read`). If a rewind were
        // silently ignored, the drop target would write the same range twice.
        let stream = read_stream(b"abcdefghij");
        let _ = read_once(&stream, 5);
        let err = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.expect_err("rewind");
        assert_eq!(err.code(), STG_E_INVALIDFUNCTION);
        let err = unsafe { stream.Seek(-1, STREAM_SEEK_CUR, None) }.expect_err("rewind");
        assert_eq!(err.code(), STG_E_INVALIDFUNCTION);
    }

    #[test]
    fn read_stream_rejects_unknown_seek_origin() {
        let stream = read_stream(b"ab");
        let err = unsafe { stream.Seek(0, STREAM_SEEK(99), None) }.expect_err("origin");
        assert_eq!(err.code(), STG_E_INVALIDFUNCTION);
    }

    #[test]
    fn read_stream_stat_reports_declared_size() {
        // The drop target decides progress and allocation by the size it sees here.
        let stream = read_stream(b"abcde");
        let mut stat = STATSTG::default();
        unsafe { stream.Stat(&mut stat, STATFLAG(0)) }.expect("stat");
        assert_eq!(stat.cbSize, 5);
        assert_eq!(stat.r#type, STGTY_STREAM.0 as u32);
    }

    #[test]
    fn read_stream_clone_and_locking_are_unsupported() {
        let stream = read_stream(b"ab");
        assert_eq!(
            unsafe { stream.Clone() }.expect_err("clone").code(),
            E_NOTIMPL
        );
        assert_eq!(
            unsafe { stream.LockRegion(0, 1, LOCKTYPE(1)) }
                .expect_err("lock")
                .code(),
            STG_E_INVALIDFUNCTION
        );
        assert_eq!(
            unsafe { stream.UnlockRegion(0, 1, 1) }
                .expect_err("unlock")
                .code(),
            STG_E_INVALIDFUNCTION
        );
        // Commit / Revert are treated as successful even for a read-only stream (the drop target
        // calls them as a finishing step).
        unsafe { stream.Commit(STGC(0)) }.expect("commit");
        unsafe { stream.Revert() }.expect("revert");
    }

    #[test]
    fn read_stream_copy_to_transfers_bytes() {
        let stream = read_stream(b"abcdefghij");
        let dest = unsafe { CreateStreamOnHGlobal(HGLOBAL(std::ptr::null_mut()), true) }
            .expect("dest stream");
        let mut read = 0u64;
        let mut written = 0u64;
        unsafe { stream.CopyTo(&dest, 6, Some(&mut read), Some(&mut written)) }.expect("copy");
        assert_eq!(read, 6);
        assert_eq!(written, 6);

        unsafe { dest.Seek(0, STREAM_SEEK_SET, None) }.expect("rewind dest");
        let (_, got) = read_once(&dest, 16);
        assert_eq!(got, b"abcdef");
        // It advanced only by the copied amount, and the rest can be read on from the original
        // stream.
        let (_, rest) = read_once(&stream, 16);
        assert_eq!(rest, b"ghij");
    }

    // ===================== IDataObject (supplying formats) =====================

    /// A `MockFileSystem` that returns the contents of the specified files.
    fn fs_with(files: &[(&str, &[u8])]) -> Arc<MockFileSystem> {
        let fs = MockFileSystem::new(files.iter().map(|(name, _)| *name).collect());
        for (name, data) in files {
            fs.set_read_data(PathBuf::from(name), data.to_vec());
        }
        Arc::new(fs)
    }

    fn drag_object(fs: Arc<dyn FileSystem>, entries: Vec<VirtualEntry>) -> IDataObject {
        VirtualFileDataObject::new(
            fs,
            EntrySet::ready(entries),
            Vec::new(),
            HWND::default(),
            false,
            None,
        )
        .into()
    }

    fn contents_format(index: i32) -> FORMATETC {
        FORMATETC {
            cfFormat: unsafe { RegisterClipboardFormatW(CFSTR_FILECONTENTS) } as u16,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: index,
            tymed: TYMED_ISTREAM.0 as u32,
        }
    }

    /// Pulls `CFSTR_FILECONTENTS` and takes out the `IStream`, as a receiver that takes bodies: our
    /// own paste on this (the owner) thread, which is served like a drop target's thread (#3370).
    fn file_contents(data: &IDataObject, index: i32) -> WinResult<IStream> {
        reading_as_own_paste(|| unsafe {
            let mut medium = data.GetData(&contents_format(index))?;
            assert_eq!(medium.tymed, TYMED_ISTREAM.0 as u32);
            let stream = (*medium.u.pstm).clone();
            ReleaseStgMedium(&mut medium);
            stream.ok_or_else(|| windows::core::Error::from(E_FAIL))
        })
    }

    #[test]
    fn file_contents_streams_bytes_from_the_file_system() {
        // The body of delayed rendering: `open_read` runs the moment the drop target requests it.
        let fs = fs_with(&[("gdrive://a", b"hello virtual world")]);
        let data = drag_object(fs.clone(), vec![file_entry("gdrive://a", 19)]);
        assert!(
            fs.get_calls().is_empty(),
            "must not read before the request"
        );

        let stream = file_contents(&data, 0).expect("stream");
        let (_, got) = read_once(&stream, 64);
        assert_eq!(got, b"hello virtual world");
    }

    // ===================== The streams that mark the other files (#3260) =====================

    /// A data object over real files, each with its own mark, asked by Explorer or not.
    fn object_over_files(files: &[(&Path, Option<ZoneId>)], explorer: bool) -> IDataObject {
        let mut entries = Vec::new();
        for (i, (path, zone)) in files.iter().enumerate() {
            std::fs::write(path, format!("body {i}")).expect("write");
            if let Some(zone) = zone {
                crate::infrastructure::zone_identifier::write(path, *zone).expect("mark");
            }
            let mut entry = file_entry(&path.to_string_lossy(), 6);
            entry.rel_name = format!("f{i}");
            entries.push(entry);
        }
        let mut obj = VirtualFileDataObject::new(
            Arc::new(crate::infrastructure::local_filesystem::LocalFileSystem::new()),
            EntrySet::ready(entries),
            Vec::new(),
            HWND::default(),
            false,
            None,
        );
        obj.caller_is_explorer = if explorer { || true } else { || false };
        obj.into()
    }

    fn contents_text(data: &IDataObject, index: i32) -> Result<String, HRESULT> {
        let stream = file_contents(data, index).map_err(|e| e.code())?;
        Ok(String::from_utf8(read_once(&stream, 64).1).expect("utf-8"))
    }

    /// Each stream carries the zone of its own file, after the body was taken, and the bodies keep
    /// their indexes. Fails when another file's zone is written, when a stream is answered without
    /// its body (the user kept the existing file), when an unmarked file is marked, or when the
    /// refusal is one the shell reports.
    #[test]
    fn explorer_gets_a_stream_for_each_file_after_the_bodies() {
        let dir = tempfile::tempdir().expect("dir");
        let paths: Vec<_> = (0..4).map(|i| dir.path().join(i.to_string())).collect();
        let data = object_over_files(
            &[
                (&paths[0], Some(ZoneId::Internet)),
                (&paths[1], Some(ZoneId::Restricted)),
                (&paths[2], None),
                (&paths[3], Some(ZoneId::Trusted)),
            ],
            true,
        );
        assert_eq!(descriptor_count(&data).expect("descriptor"), 4 + 3);
        let refused = Err(ERROR_CANCELLED.to_hresult());

        assert_eq!(contents_text(&data, 4), refused);
        for i in 0..4 {
            assert_eq!(contents_text(&data, i), Ok(format!("body {i}")));
        }
        assert_eq!(
            contents_text(&data, 4),
            Ok("[ZoneTransfer]\r\nZoneId=4\r\n".to_string())
        );
        assert_eq!(contents_text(&data, 4), refused);
        assert_eq!(contents_text(&data, 5), refused);
        assert_eq!(
            contents_text(&data, 6),
            Ok("[ZoneTransfer]\r\nZoneId=2\r\n".to_string())
        );
    }

    /// Fails when a body taken by another receiver, or one of a transfer that has ended, lets a
    /// stream through, or when transfers that overlap, which cannot be
    /// told apart, use each other's bodies.
    #[test]
    fn a_body_that_did_not_arrive_in_this_transfer_lets_no_stream_through() {
        let dir = tempfile::tempdir().expect("dir");
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let files = [(a.as_path(), None), (b.as_path(), Some(ZoneId::Internet))];
        let refused = Err(ERROR_CANCELLED.to_hresult());
        let mark = Ok("[ZoneTransfer]\r\nZoneId=3\r\n".to_string());

        let other = object_over_files(&files, false);
        contents_text(&other, 1).expect("body");
        assert_eq!(contents_text(&other, 2), Err(DV_E_FORMATETC));

        let data = object_over_files(&files, true);
        let ops: IDataObjectAsyncCapability = data.cast().expect("async");
        let start = || unsafe { ops.StartOperation(None::<&IBindCtx>) }.expect("start");
        let end = || unsafe { ops.EndOperation(E_FAIL, None::<&IBindCtx>, 0) }.expect("end");
        start();
        contents_text(&data, 1).expect("body");
        end();
        assert_eq!(contents_text(&data, 2), refused);

        // One of two overlapping pastes takes the body, the other keeps the existing file.
        start();
        contents_text(&data, 1).expect("body");
        start();
        assert_eq!(contents_text(&data, 2), refused);
        end();
        contents_text(&data, 1).expect("body");
        assert_eq!(contents_text(&data, 2), refused);
        end();
        start();
        assert_eq!(contents_text(&data, 2), refused);
        contents_text(&data, 1).expect("body");
        assert_eq!(contents_text(&data, 2), mark);
        end();
    }

    /// Fails when a body released unread, broken off, skipped, or not written by the destination of
    /// `CopyTo` counts as taken, or when one handed over whole does not.
    #[test]
    fn only_a_body_handed_over_whole_counts_as_taken() {
        let taken = Arc::new(BodiesTaken::default());
        let body = |size: u64| -> IStream {
            ReadStream::new(Box::new(std::io::Cursor::new(b"abcd".to_vec())), size)
                .recording(&taken, 1)
                .into()
        };
        drop(body(4));
        assert!(!taken.take(1));

        let part = body(4);
        let _ = read_once(&part, 2);
        assert!(!taken.take(1));
        let _ = read_once(&part, 2);
        assert!(taken.take(1));

        // The source shrank after it was collected.
        let short = body(8);
        let _ = read_once(&short, 4);
        let _ = read_once(&short, 4);
        assert!(!taken.take(1));
        let memory = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }.expect("memory");
        unsafe { body(8).CopyTo(&memory, 16, None, None) }.expect("copy");
        assert!(!taken.take(1));

        let unknown = body(0);
        let _ = read_once(&unknown, 4);
        assert!(!taken.take(1));
        let _ = read_once(&unknown, 4);
        assert!(taken.take(1));

        let skipped = body(4);
        unsafe { skipped.Seek(2, STREAM_SEEK_SET, None) }.expect("seek");
        let _ = read_once(&skipped, 4);
        assert!(!taken.take(1));

        // A `ReadStream` refuses to be written to.
        let refusing: IStream = ReadStream::new(Box::new(std::io::empty()), 0).into();
        assert!(unsafe { body(4).CopyTo(&refusing, 4, None, None) }.is_err());
        assert!(!taken.take(1));
        let memory = unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }.expect("memory");
        unsafe { body(4).CopyTo(&memory, 4, None, None) }.expect("copy");
        assert!(taken.take(1));

        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
        }
        let stream: IStream = ReadStream::new(Box::new(Broken), 4)
            .recording(&taken, 1)
            .into();
        let mut buf = [0u8; 4];
        let hr = unsafe { stream.Read(buf.as_mut_ptr() as *mut c_void, 4, None) };
        assert!(hr.is_err());
        assert!(!taken.take(1));
    }

    /// Fails when a receiver that would show the streams as files is offered them, or when they are
    /// offered though no file has a mark.
    #[test]
    fn no_streams_for_another_receiver_or_without_a_mark() {
        let dir = tempfile::tempdir().expect("dir");
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        let marked = [(a.as_path(), None), (b.as_path(), Some(ZoneId::Internet))];
        let other = object_over_files(&marked, false);
        assert_eq!(descriptor_count(&other).expect("descriptor"), 2);

        let (c, d) = (dir.path().join("c"), dir.path().join("d"));
        let unmarked = object_over_files(&[(&c, None), (&d, None)], true);
        assert_eq!(descriptor_count(&unmarked).expect("descriptor"), 2);
    }

    #[test]
    fn file_contents_selects_entry_by_lindex() {
        let fs = fs_with(&[("gdrive://a", b"first"), ("gdrive://b", b"second")]);
        let data = drag_object(
            fs,
            vec![file_entry("gdrive://a", 5), file_entry("gdrive://b", 6)],
        );
        let (_, first) = read_once(&file_contents(&data, 0).expect("0"), 16);
        let (_, second) = read_once(&file_contents(&data, 1).expect("1"), 16);
        assert_eq!(first, b"first");
        assert_eq!(second, b"second");
    }

    #[test]
    fn negative_lindex_falls_back_to_the_first_entry() {
        // Some drop targets pull with `lindex = -1` for a single file.
        let fs = fs_with(&[("gdrive://a", b"only")]);
        let data = drag_object(fs, vec![file_entry("gdrive://a", 4)]);
        let (_, got) = read_once(&file_contents(&data, -1).expect("stream"), 16);
        assert_eq!(got, b"only");
    }

    #[test]
    fn file_contents_out_of_range_is_rejected() {
        let fs = fs_with(&[("gdrive://a", b"x")]);
        let data = drag_object(fs, vec![file_entry("gdrive://a", 1)]);
        assert_eq!(
            file_contents(&data, 5).expect_err("range").code(),
            DV_E_FORMATETC
        );
    }

    #[test]
    fn directory_entry_supplies_no_contents() {
        // For a directory only the descriptor is handed over, and the drop target builds the body
        // from the entries underneath.
        let data = drag_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![VirtualEntry {
                path: PathBuf::from("gdrive://d"),
                rel_name: "d".into(),
                size: Some(0),
                is_dir: true,
                export: None,
            }],
        );
        assert_eq!(
            file_contents(&data, 0).expect_err("dir").code(),
            DV_E_FORMATETC
        );
    }

    #[test]
    fn open_read_failure_becomes_e_fail() {
        // A download failure is returned as a transfer error, not `DV_E_FORMATETC` ("no such
        // format").
        let data = drag_object(
            Arc::new(MockFileSystem::new(vec!["gdrive://a"])),
            vec![file_entry("gdrive://a", 1)],
        );
        assert_eq!(file_contents(&data, 0).expect_err("io").code(), E_FAIL);
    }

    #[test]
    fn file_descriptor_is_served_as_hglobal() {
        let fs = fs_with(&[("gdrive://a", b"x")]);
        let data = drag_object(
            fs,
            vec![file_entry("gdrive://a", 1), file_entry("gdrive://b", 2)],
        );
        let cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) } as u16;
        unsafe {
            let mut medium = data.GetData(&hglobal_format(cf)).expect("descriptor");
            assert_eq!(medium.tymed, TYMED_HGLOBAL.0 as u32);
            let p = GlobalLock(medium.u.hGlobal) as *const u8;
            assert!(!p.is_null());
            let count = std::ptr::read_unaligned(p as *const u32);
            let _ = GlobalUnlock(medium.u.hGlobal);
            ReleaseStgMedium(&mut medium);
            assert_eq!(count, 2);
        }
    }

    #[test]
    fn unknown_format_is_rejected() {
        let data = drag_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![file_entry("a", 1)],
        );
        let cf = unsafe { RegisterClipboardFormatW(w!("NextFilerNoSuchFormat")) } as u16;
        let fmt = hglobal_format(cf);
        assert_eq!(unsafe { data.QueryGetData(&fmt) }, S_FALSE);
        // `STGMEDIUM` has no Debug, so discard the success side and then take out the error.
        let err = unsafe { data.GetData(&fmt) }
            .map(|_| ())
            .expect_err("unknown");
        assert_eq!(err.code(), DV_E_FORMATETC);
    }

    #[test]
    fn tymed_must_match_the_format() {
        // The descriptors are HGLOBAL and the body is ISTREAM. If `tymed` does not match, it is not
        // supplied.
        let data = drag_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![file_entry("a", 1)],
        );
        let descriptor_cf = unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) } as u16;
        let wrong = FORMATETC {
            tymed: TYMED_ISTREAM.0 as u32,
            ..hglobal_format(descriptor_cf)
        };
        assert_eq!(unsafe { data.QueryGetData(&wrong) }, S_FALSE);

        let contents_as_hglobal = FORMATETC {
            tymed: TYMED_HGLOBAL.0 as u32,
            ..contents_format(0)
        };
        assert_eq!(unsafe { data.QueryGetData(&contents_as_hglobal) }, S_FALSE);
    }

    /// Collects the enumeration result of `EnumFormatEtc(DATADIR_GET)`.
    fn enumerated_formats(data: &IDataObject) -> Vec<FORMATETC> {
        let e = unsafe { data.EnumFormatEtc(DATADIR_GET.0 as u32) }.expect("enum");
        let mut out = Vec::new();
        loop {
            let mut one = [FORMATETC::default()];
            let mut fetched = 0u32;
            let hr = unsafe { e.Next(&mut one, Some(&mut fetched)) };
            if hr.is_err() || fetched == 0 {
                break;
            }
            out.push(one[0]);
        }
        out
    }

    #[test]
    fn enum_format_etc_lists_get_formats_only() {
        let drag = drag_object(
            Arc::new(MockFileSystem::new(vec![])),
            vec![file_entry("a", 1)],
        );
        // D&D has 4 formats: the descriptors, the body, the marker of the own instance and the zone
        // (#3259).
        assert_eq!(enumerated_formats(&drag).len(), 4);
        // The clipboard (#874) adds `CFSTR_PREFERREDDROPEFFECT`, for 5 formats.
        assert_eq!(enumerated_formats(&clipboard_object()).len(), 5);
        // The write direction is not handled.
        assert_eq!(
            unsafe { drag.EnumFormatEtc(DATADIR_SET.0 as u32) }
                .expect_err("set")
                .code(),
            E_NOTIMPL
        );
    }

    // ===================== SetData / async transfer =====================

    fn move_object(main_hwnd: HWND, allow_move: bool) -> VirtualFileDataObject {
        VirtualFileDataObject::new(
            Arc::new(MockFileSystem::new(vec![])),
            EntrySet::ready(vec![file_entry("gdrive://a", 1)]),
            vec![(PathBuf::from("gdrive://a"), "a.txt".to_string())],
            main_hwnd,
            allow_move,
            None,
        )
    }

    /// Passes a `TYMED_HGLOBAL` of one `DWORD` with `SetData` (imitating the drop target's
    /// notification).
    fn set_dword_format(data: &IDataObject, cf: u16, value: u32) {
        unsafe {
            let h = alloc_hglobal(&value.to_ne_bytes()).expect("alloc");
            let medium = hglobal_medium(h);
            // `frelease = true`, so the data object side frees it (the usual way OLE calls).
            data.SetData(&hglobal_format(cf), &medium, true)
                .expect("SetData");
        }
    }

    /// The clipboard format ID of `CFSTR_PERFORMEDDROPEFFECT`.
    fn performed_cf() -> u16 {
        unsafe { RegisterClipboardFormatW(w!("Performed DropEffect")) as u16 }
    }

    #[test]
    fn set_data_records_performed_drop_effect() {
        let obj = move_object(HWND::default(), true);
        let performed = obj.performed_effect.clone();
        let notified = obj.performed_notified.clone();
        let data: IDataObject = obj.into();
        set_dword_format(&data, performed_cf(), DROPEFFECT_MOVE.0);
        assert_eq!(performed.load(Ordering::SeqCst), DROPEFFECT_MOVE.0);
        assert!(notified.load(Ordering::SeqCst));
    }

    #[test]
    fn set_data_none_is_recorded_as_a_notification() {
        // Even when the value is `NONE`, the fact that it "was notified" is recorded. The value
        // alone cannot be told from the initial value.
        let obj = move_object(HWND::default(), true);
        let performed = obj.performed_effect.clone();
        let notified = obj.performed_notified.clone();
        let data: IDataObject = obj.into();
        set_dword_format(&data, performed_cf(), DROPEFFECT_NONE.0);
        assert_eq!(performed.load(Ordering::SeqCst), DROPEFFECT_NONE.0);
        assert!(notified.load(Ordering::SeqCst));
    }

    #[test]
    fn set_data_discards_other_formats() {
        // Helper writes such as the drag image are accepted and discarded (if rejected, the helper
        // treats it as a failure).
        let obj = move_object(HWND::default(), true);
        let performed = obj.performed_effect.clone();
        let notified = obj.performed_notified.clone();
        let data: IDataObject = obj.into();
        let cf = unsafe { RegisterClipboardFormatW(w!("DragImageBits")) } as u16;
        set_dword_format(&data, cf, DROPEFFECT_MOVE.0);
        assert_eq!(performed.load(Ordering::SeqCst), DROPEFFECT_NONE.0);
        assert!(!notified.load(Ordering::SeqCst));
    }

    #[test]
    fn async_mode_is_advertised_and_togglable() {
        // The default is true (the drop target's worker thread pulls the body, and the UI thread is
        // not frozen, #597).
        let obj: IDataObjectAsyncCapability = move_object(HWND::default(), true).into();
        assert!(unsafe { obj.GetAsyncMode() }.expect("get").as_bool());
        unsafe { obj.SetAsyncMode(false) }.expect("set");
        assert!(!unsafe { obj.GetAsyncMode() }.expect("get").as_bool());
    }

    #[test]
    fn start_and_end_operation_track_in_operation() {
        let obj = move_object(HWND::default(), true);
        let started = obj.async_started.clone();
        let async_obj: IDataObjectAsyncCapability = obj.into();
        assert!(!unsafe { async_obj.InOperation() }.expect("in").as_bool());

        unsafe { async_obj.StartOperation(None::<&IBindCtx>) }.expect("start");
        assert!(unsafe { async_obj.InOperation() }.expect("in").as_bool());
        // `run_virtual_file_drag` looks at this mark and judges "leave the source deletion to
        // EndOperation".
        assert!(started.load(Ordering::SeqCst));

        unsafe { async_obj.EndOperation(S_OK, None::<&IBindCtx>, DROPEFFECT_COPY.0) }.expect("end");
        assert!(!unsafe { async_obj.InOperation() }.expect("in").as_bool());
    }

    // ============== Source-deletion request after an external move completes ==============

    /// A window procedure that merely delegates to the default processing. `WM_APP_DISPATCH` is
    /// not dispatched but collected directly with `PeekMessageW`, so it never comes here.
    unsafe extern "system" fn message_only_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// A message-only window to post to. Destroyed in `Drop`.
    struct MessageWindow(HWND);

    impl MessageWindow {
        fn new() -> Self {
            use std::sync::atomic::AtomicU32;
            // Tests run in parallel, so make the class name unique (re-registering the same name
            // fails).
            static SEQ: AtomicU32 = AtomicU32::new(0);
            let name: Vec<u16> = format!(
                "NextFilerVirtualMoveDeleteTest{}\0",
                SEQ.fetch_add(1, Ordering::SeqCst)
            )
            .encode_utf16()
            .collect();
            unsafe {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(message_only_proc),
                    lpszClassName: PCWSTR(name.as_ptr()),
                    ..Default::default()
                };
                assert_ne!(RegisterClassW(&class), 0, "RegisterClassW");
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    PCWSTR(name.as_ptr()),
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
                .expect("CreateWindowExW");
                Self(hwnd)
            }
        }

        /// Collects the accumulated `WM_APP_DISPATCH` and returns the lists of deletion targets of
        /// `VirtualMoveDelete`. Ownership is reclaimed with `from_lparam` (if left posted, the
        /// `Box` leaks).
        fn drain_move_deletes(&self) -> Vec<Vec<(PathBuf, String)>> {
            let mut out = Vec::new();
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, Some(self.0), 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_APP_DISPATCH
                        && let AppMessage::VirtualMoveDelete(payload) = from_lparam(msg.lParam)
                    {
                        out.push(payload.items.clone());
                    }
                }
            }
            out
        }

        /// Collects the accumulated `WM_APP_DISPATCH` and returns the number of
        /// `VirtualEntriesFailed` (#1521).
        fn drain_entries_failed(&self) -> usize {
            let mut count = 0;
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, Some(self.0), 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_APP_DISPATCH
                        && matches!(from_lparam(msg.lParam), AppMessage::VirtualEntriesFailed)
                    {
                        count += 1;
                    }
                }
            }
            count
        }

        /// Collects the accumulated `WM_APP_DISPATCH` and returns each `VirtualEntriesOmitted` as
        /// `(count, example)` (#3235).
        fn drain_entries_omitted(&self) -> Vec<(usize, String)> {
            let mut out = Vec::new();
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, Some(self.0), 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_APP_DISPATCH
                        && let AppMessage::VirtualEntriesOmitted { count, example } =
                            from_lparam(msg.lParam)
                    {
                        out.push((count, example));
                    }
                }
            }
            out
        }
    }

    /// An FS with a folder `gdrive://d` holding `ok.txt` and two names that cannot be one segment
    /// of a dropped path (#3211).
    fn fs_with_unplaceable_children() -> Arc<MockFileSystem> {
        let fs = MockFileSystem::new(vec!["gdrive://d"]);
        let child = |name: &str| {
            crate::domain::FileItem::new(
                name.to_string(),
                PathBuf::from(format!("gdrive://d/{name}")),
                crate::domain::FileType::File,
                1,
                None,
                0,
            )
        };
        fs.set_directory_listing(
            PathBuf::from("gdrive://d"),
            vec![child("2024/Q1.pdf"), child("ok.txt"), child("..\\x.bat")],
        );
        Arc::new(fs)
    }

    /// The data object a drop target / paste target would be handed over `set`.
    fn data_object_over(fs: Arc<MockFileSystem>, set: Arc<EntrySet>) -> IDataObject {
        VirtualFileDataObject::new(
            fs,
            set,
            Vec::new(),
            HWND::default(),
            false,
            Some(DROPEFFECT_COPY),
        )
        .into()
    }

    /// Items left out for their name are told to the UI thread when a receiver asks for the
    /// descriptors, **once** however often it asks, with the count and the first one (#3235). A
    /// missing post would leave only a log line; one post per request would stack the toasts.
    #[test]
    fn left_out_names_post_one_notice_when_the_descriptors_are_asked_for() {
        let window = MessageWindow::new();
        let fs = fs_with_unplaceable_children();
        let set = EntrySet::spawn(
            fs.clone(),
            vec![dir_source("gdrive://d", "d")],
            Some(window.0.0 as isize),
        );
        let data = data_object_over(fs, set);
        assert_eq!(descriptor_count(&data).expect("descriptor"), 2);
        assert_eq!(descriptor_count(&data).expect("descriptor again"), 2);
        assert_eq!(
            window.drain_entries_omitted(),
            vec![(2, "d\\2024/Q1.pdf".to_string())]
        );
    }

    /// **Nothing is posted until a receiver asks for the descriptors** (#3235). A drop or paste into
    /// NextFiler itself goes through the internal transfer and never asks — there the items are
    /// carried by the transfer, which reports its own failures — and neither does a cancelled drag
    /// nor a copy never pasted. A notice from the collection alone would say "not passed on" for
    /// something that did not happen.
    #[test]
    fn a_finished_collection_alone_posts_no_notice() {
        let window = MessageWindow::new();
        let set = EntrySet::spawn(
            fs_with_unplaceable_children(),
            vec![dir_source("gdrive://d", "d")],
            Some(window.0.0 as isize),
        );
        assert_eq!(set.wait().expect("collected").omitted.len(), 2);
        assert_eq!(window.drain_entries_omitted(), Vec::new());
    }

    /// A collection that leaves nothing out posts no notice even when the descriptors are asked for
    /// (a notice on every drag would teach the user to ignore it).
    #[test]
    fn a_collection_that_leaves_nothing_out_posts_no_notice() {
        let window = MessageWindow::new();
        let fs = fs_with_one_child();
        let set = EntrySet::spawn(
            fs.clone(),
            vec![dir_source("gdrive://d", "d")],
            Some(window.0.0 as isize),
        );
        let data = data_object_over(fs, set);
        assert_eq!(descriptor_count(&data).expect("descriptor"), 2);
        assert_eq!(window.drain_entries_omitted(), Vec::new());
    }

    /// The files-only route, collected on the spot, posts the same notice (#3235) — the route that
    /// once skipped the name check altogether.
    #[test]
    fn a_files_only_omission_posts_the_notice_too() {
        let window = MessageWindow::new();
        let file = |name: &str| collect::SourceItem {
            path: PathBuf::from(format!("gdrive://{name}")),
            rel_dir: String::new(),
            name: name.to_string(),
            size: 1,
            file_type: crate::domain::FileType::File,
            subkind: None,
        };
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let set = EntrySet::collect_now(
            fs.as_ref(),
            vec![file("ok.txt"), file("C:x.txt")],
            Some(window.0.0 as isize),
        );
        let data = data_object_over(fs, set);
        assert_eq!(descriptor_count(&data).expect("descriptor"), 1);
        assert_eq!(
            window.drain_entries_omitted(),
            vec![(1, "C:x.txt".to_string())]
        );
    }

    /// If the collection fails, a warning is posted to the UI thread (#1521). With asynchrony this
    /// is the only place left to observe the failure, so if the post dropped out, only the paste
    /// would fail with nothing reaching the user.
    #[test]
    fn failed_collection_posts_a_warning_to_the_ui_thread() {
        let window = MessageWindow::new();
        // A folder that does not exist = the enumeration fails.
        let set = EntrySet::spawn(
            Arc::new(MockFileSystem::new(vec![])),
            vec![dir_source("gdrive://missing", "d")],
            Some(window.0.0 as isize),
        );
        assert!(set.wait().is_none(), "collection fails");
        assert_eq!(window.drain_entries_failed(), 1);
    }

    impl Drop for MessageWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    #[test]
    fn move_delete_is_posted_once_for_writable_move() {
        let window = MessageWindow::new();
        let obj = move_object(window.0, true);
        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);
        // Double-post guard: even if called twice for the same drag, only one deletion request
        // (double deletion = data loss).
        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);

        let posted = window.drain_move_deletes();
        assert_eq!(posted.len(), 1);
        assert_eq!(
            posted[0],
            vec![(PathBuf::from("gdrive://a"), "a.txt".to_string())]
        );
    }

    #[test]
    fn move_delete_is_not_posted_for_copy() {
        let window = MessageWindow::new();
        let obj = move_object(window.0, true);
        obj.post_move_delete_if_needed(DROPEFFECT_COPY.0);
        obj.post_move_delete_if_needed(DROPEFFECT_NONE.0);
        assert!(window.drain_move_deletes().is_empty());
    }

    #[test]
    fn move_delete_is_not_posted_from_read_only_source() {
        // A read-only source (archive) cannot have its source deleted.
        let window = MessageWindow::new();
        let obj = move_object(window.0, false);
        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);
        assert!(window.drain_move_deletes().is_empty());
    }

    /// Sets up the enumeration of a folder `gdrive://<name>` that has one link directly under it
    /// (equivalent to SFTP).
    fn add_dir_with_link(fs: &MockFileSystem, name: &str) {
        let dir = format!("gdrive://{name}");
        fs.set_directory_listing(
            PathBuf::from(&dir),
            vec![crate::domain::FileItem::new(
                "link".to_string(),
                PathBuf::from(format!("{dir}/link")),
                crate::domain::FileType::Symlink,
                0,
                None,
                0,
            )],
        );
    }

    /// **A top-level item whose link underneath was omitted is not deleted by an external MOVE**
    /// (#1535). The link was not created at the destination, so deleting would silently lose the
    /// link itself (the same rule as `skipped_descendant` of `copy_one_item`). Items without links
    /// in the same selection may be deleted as before.
    #[test]
    fn move_delete_excludes_tops_whose_links_were_skipped() {
        let window = MessageWindow::new();
        let fs = MockFileSystem::new(vec!["gdrive://withlink", "gdrive://clean"]);
        add_dir_with_link(&fs, "withlink");
        fs.set_directory_listing(
            PathBuf::from("gdrive://clean"),
            vec![crate::domain::FileItem::new(
                "f.txt".to_string(),
                PathBuf::from("gdrive://clean/f.txt"),
                crate::domain::FileType::File,
                1,
                None,
                0,
            )],
        );
        let fs = Arc::new(fs);
        let set = EntrySet::spawn(
            fs.clone(),
            vec![
                dir_source("gdrive://withlink", "withlink"),
                dir_source("gdrive://clean", "clean"),
            ],
            None,
        );
        assert!(set.wait().is_some(), "collection succeeds");
        let obj = VirtualFileDataObject::new(
            fs,
            set,
            vec![
                (PathBuf::from("gdrive://withlink"), "withlink".to_string()),
                (PathBuf::from("gdrive://clean"), "clean".to_string()),
            ],
            window.0,
            true,
            None,
        );

        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);

        let posted = window.drain_move_deletes();
        assert_eq!(posted.len(), 1);
        assert_eq!(
            posted[0],
            vec![(PathBuf::from("gdrive://clean"), "clean".to_string())],
            "withlink, whose link was omitted, drops out of the deletion targets"
        );
    }

    /// If every top-level item omitted a link, the deletion request itself is not issued (an empty
    /// request is not thrown).
    #[test]
    fn move_delete_is_not_posted_when_every_top_skipped_links() {
        let window = MessageWindow::new();
        let fs = MockFileSystem::new(vec!["gdrive://withlink"]);
        add_dir_with_link(&fs, "withlink");
        let fs = Arc::new(fs);
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://withlink", "d")], None);
        assert!(set.wait().is_some());
        let obj = VirtualFileDataObject::new(
            fs,
            set,
            vec![(PathBuf::from("gdrive://withlink"), "d".to_string())],
            window.0,
            true,
            None,
        );

        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);

        assert!(window.drain_move_deletes().is_empty());
    }

    /// **The synchronous fallback route also goes through the same narrowing** (#1535).
    /// `run_virtual_file_drag` enters `DoDragDrop` (modal) and so cannot be run whole from a test,
    /// so [`deletable_move_sources`], which both routes share, is pinned directly. Back when this
    /// returned a bool, the caller (`item_list_view/dnd.rs`) restored all the top-level items it
    /// had at hand and passed them to deletion.
    #[test]
    fn deletable_move_sources_is_shared_by_both_delete_paths() {
        let fs = MockFileSystem::new(vec!["gdrive://withlink", "gdrive://clean"]);
        add_dir_with_link(&fs, "withlink");
        fs.set_directory_listing(PathBuf::from("gdrive://clean"), Vec::new());
        let set = EntrySet::spawn(
            Arc::new(fs),
            vec![
                dir_source("gdrive://withlink", "withlink"),
                dir_source("gdrive://clean", "clean"),
            ],
            None,
        );
        assert!(set.wait().is_some());
        let sources = vec![
            (PathBuf::from("gdrive://withlink"), "withlink".to_string()),
            (PathBuf::from("gdrive://clean"), "clean".to_string()),
        ];

        assert_eq!(
            deletable_move_sources(&set, &sources),
            vec![(PathBuf::from("gdrive://clean"), "clean".to_string())],
            "a top whose link was omitted is not included in the items that may be deleted"
        );
    }

    /// **A top that was converted when written out is not deleted by an external MOVE** (#1874 /
    /// PR#1884 review P1).
    ///
    /// `copy_one_item` of the application guards the same invariant with
    /// `ItemOutcomeKind::Converted`, but **the external D&D does not pass through there** — the
    /// deletion decision point is separate (`deletable_move_sources`), so unless it is closed as a
    /// pair, the source Google document disappears **only when dragged outside**. Deletion on Drive
    /// does not go through a trash, so it cannot be restored.
    ///
    /// Both a selection of files only (`EntrySet::ready`) and a selection mixed with folders
    /// (`EntrySet::spawn`) are checked **because** in the form where `ready` built `retained_tops`
    /// empty, a hole would remain for the former alone.
    #[test]
    fn converted_tops_are_not_deleted_by_an_external_move() {
        use crate::domain::file_system::ExportPlan;

        let plan = ExportPlan {
            file_name: "メモ.docx".to_string(),
            mime_type: "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            route: crate::domain::file_system::ExportRoute::Export,
        };
        let sources = vec![
            (PathBuf::from("gdrive://DOC"), "メモ".to_string()),
            (PathBuf::from("gdrive://BIN"), "写真.jpg".to_string()),
        ];

        // A selection of files only (the route with zero round trips).
        let ready = EntrySet::ready(vec![
            VirtualEntry {
                path: PathBuf::from("gdrive://DOC"),
                rel_name: "メモ.docx".into(),
                size: None,
                is_dir: false,
                export: Some(plan),
            },
            VirtualEntry {
                path: PathBuf::from("gdrive://BIN"),
                rel_name: "写真.jpg".into(),
                size: Some(10),
                is_dir: false,
                export: None,
            },
        ]);
        assert_eq!(
            deletable_move_sources(&ready, &sources),
            vec![(PathBuf::from("gdrive://BIN"), "写真.jpg".to_string())],
            "a converted top is not included in the items that may be deleted (a top carried as is is included as before)"
        );

        // The synchronous fallback's decision goes through the same single route.
        assert_eq!(
            sync_fallback_delete_targets(true, DROPEFFECT_MOVE.0, &ready, &sources),
            vec![(PathBuf::from("gdrive://BIN"), "写真.jpg".to_string())],
        );
    }

    /// **A folder containing a conversion target underneath is not deleted either** (#1874 /
    /// PR#1884 review P1).
    ///
    /// The test above is the form where the top-level item itself is the conversion target. When a
    /// folder is dragged outside, the conversion happens **underneath**, so unless the collection's
    /// recursion attributes it to the top, the same hole remains.
    #[test]
    fn a_top_folder_holding_a_converted_child_is_not_deleted_either() {
        use crate::domain::file_system::ItemSubkind;
        use crate::domain::google_export::GoogleNativeKind;

        let fs = MockFileSystem::new(vec!["gdrive://withdoc", "gdrive://clean"]).exportable();
        fs.set_directory_listing(
            PathBuf::from("gdrive://withdoc"),
            vec![
                crate::domain::FileItem::new(
                    "メモ".to_string(),
                    PathBuf::from("gdrive://DOC"),
                    crate::domain::FileType::File,
                    25_403,
                    None,
                    0,
                )
                .with_subkind(Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document))),
            ],
        );
        fs.set_directory_listing(PathBuf::from("gdrive://clean"), Vec::new());
        let set = EntrySet::spawn(
            Arc::new(fs),
            vec![
                dir_source("gdrive://withdoc", "withdoc"),
                dir_source("gdrive://clean", "clean"),
            ],
            None,
        );
        assert!(set.wait().is_some());
        let sources = vec![
            (PathBuf::from("gdrive://withdoc"), "withdoc".to_string()),
            (PathBuf::from("gdrive://clean"), "clean".to_string()),
        ];

        assert_eq!(
            deletable_move_sources(&set, &sources),
            vec![(PathBuf::from("gdrive://clean"), "clean".to_string())],
            "a top holding a conversion target underneath is not included in the items that may be deleted"
        );
    }

    /// Pins **the decision of the synchronous fallback itself** (#1535). `run_virtual_file_drag`
    /// enters `DoDragDrop` (modal) and so cannot be run from a test, so it calls
    /// `sync_fallback_delete_targets` directly, which splits out only the decision after
    /// `DoDragDrop` returns.
    #[test]
    fn sync_fallback_filters_tops_whose_links_were_skipped() {
        let fs = MockFileSystem::new(vec!["gdrive://withlink", "gdrive://clean"]);
        add_dir_with_link(&fs, "withlink");
        fs.set_directory_listing(PathBuf::from("gdrive://clean"), Vec::new());
        let set = EntrySet::spawn(
            Arc::new(fs),
            vec![
                dir_source("gdrive://withlink", "withlink"),
                dir_source("gdrive://clean", "clean"),
            ],
            None,
        );
        assert!(set.wait().is_some());
        let sources = vec![
            (PathBuf::from("gdrive://withlink"), "withlink".to_string()),
            (PathBuf::from("gdrive://clean"), "clean".to_string()),
        ];

        assert_eq!(
            sync_fallback_delete_targets(true, DROPEFFECT_MOVE.0, &set, &sources),
            vec![(PathBuf::from("gdrive://clean"), "clean".to_string())],
            "a top whose link was omitted is not deleted even on MOVE"
        );
        assert!(
            sync_fallback_delete_targets(true, DROPEFFECT_COPY.0, &set, &sources).is_empty(),
            "COPY does not delete the source"
        );
        assert!(
            sync_fallback_delete_targets(false, DROPEFFECT_MOVE.0, &set, &sources).is_empty(),
            "a read-only source cannot have its source deleted"
        );
    }

    /// An FS that **does not let the collection progress**. `list_directory` does not return until
    /// the sender (the test) releases it, so [`EntrySet`] reliably stays `Pending` (#1690).
    ///
    /// "If `cancel` right after `spawn`, it does not become `Ready`" is a **race**, not a
    /// guarantee. With a one-item mock the collection finishes in an instant, and if the worker
    /// finishes `finish` before `cancel` is written, it becomes `Ready` (`finish` rewrites only
    /// when `Pending`, so a latecomer has no effect). In fact, introducing a mutation that waits
    /// 50ms right after `spawn` always turns it red.
    ///
    /// The wait is made a `Receiver` for cleanup. Even if an assert panics and the sender is
    /// dropped, `recv` returns with `Err`, so even if the cleanup that opens the gate is forgotten,
    /// no waiting worker remains.
    struct BlockingFs {
        /// The end that receives the release signal. `Receiver` is not `Sync`, so it is put in a
        /// `Mutex`.
        gate: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl FileSystem for BlockingFs {
        fn list_directory(
            &self,
            _path: &std::path::Path,
            _sink: &mut dyn crate::domain::ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), crate::domain::error::AppError> {
            // Do not look at the cancellation. If it did, it would go back to the race of "does the
            // cut-off make it in time".
            let _ = self.gate.lock().expect("gate").recv();
            Ok(())
        }

        fn exists(&self, _path: &std::path::Path) -> bool {
            true
        }

        fn list_drives(&self) -> Result<Vec<String>, crate::domain::error::AppError> {
            Ok(Vec::new())
        }

        fn get_item(
            &self,
            path: &std::path::Path,
        ) -> Result<crate::domain::FileItem, crate::domain::error::AppError> {
            panic!(
                "#1521: stat fired at an item whose kind is already decided: {}",
                path.display()
            );
        }
    }

    /// If the collection has not finished, nothing is returned (so the synchronous fallback does
    /// not mistake it for "carried completely").
    ///
    /// Incompleteness is **settled with a gated FS** (see [`BlockingFs`]). Relying on who arrives
    /// first between `spawn` → `cancel` would turn red the runs where the collection finished first
    /// and became `Ready` (#1690).
    #[test]
    fn deletable_move_sources_is_empty_while_pending() {
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let fs = Arc::new(BlockingFs {
            gate: Mutex::new(gate),
        });
        let set = EntrySet::spawn(fs, vec![dir_source("gdrive://d", "d")], None);
        let sources = vec![(PathBuf::from("gdrive://d"), "d".to_string())];

        assert!(
            set.is_pending(),
            "premise: the gate has not been opened, so the collection does not finish"
        );
        assert!(deletable_move_sources(&set, &sources).is_empty());

        // Open the gate and wind up the worker before leaving.
        drop(release);
        let _ = set.wait();
    }

    /// If the collection failed, the deletion request is not issued. The descriptors were not
    /// handed over = nothing was transferred, so deleting the source would lose it entirely.
    #[test]
    fn move_delete_is_not_posted_when_collection_failed() {
        let window = MessageWindow::new();
        let fs = Arc::new(MockFileSystem::new(vec![]));
        let set = EntrySet::spawn(fs.clone(), vec![dir_source("gdrive://missing", "d")], None);
        assert!(set.wait().is_none(), "collection fails");
        let obj = VirtualFileDataObject::new(
            fs,
            set,
            vec![(PathBuf::from("gdrive://missing"), "d".to_string())],
            window.0,
            true,
            None,
        );

        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);

        assert!(window.drain_move_deletes().is_empty());
    }

    #[test]
    fn move_delete_is_not_posted_without_sources() {
        let window = MessageWindow::new();
        let obj = VirtualFileDataObject::new(
            Arc::new(MockFileSystem::new(vec![])),
            EntrySet::ready(vec![file_entry("gdrive://a", 1)]),
            Vec::new(),
            window.0,
            true,
            None,
        );
        obj.post_move_delete_if_needed(DROPEFFECT_MOVE.0);
        assert!(window.drain_move_deletes().is_empty());
    }

    /// Goes through `EndOperation(dwEffects)`, switching with `performed` whether the drop target
    /// sent `SetData(CFSTR_PERFORMEDDROPEFFECT)`. The return value is the number of source-deletion
    /// requests posted.
    fn end_operation_delete_count(performed: Option<u32>, reported: u32) -> usize {
        let window = MessageWindow::new();
        let data: IDataObject = move_object(window.0, true).into();
        if let Some(effect) = performed {
            set_dword_format(&data, performed_cf(), effect);
        }
        let async_obj = data
            .cast::<IDataObjectAsyncCapability>()
            .expect("async capability");
        unsafe { async_obj.EndOperation(S_OK, None::<&IBindCtx>, reported) }.expect("end");
        window.drain_move_deletes().len()
    }

    /// The `dwOKEffects` of a virtual drag **always includes link** (#1770). A drop onto a tag node
    /// of the tree is answered with `DROPEFFECT_LINK`, so without it here OLE masks it to NONE and
    /// only cloud / archive items get the prohibited cursor on a tag node (hit on a real machine).
    /// Move is for writable sources only (as before).
    #[test]
    fn virtual_drag_always_allows_link_and_moves_only_writable_sources() {
        for (allow_move, why) in [(true, "cloud"), (false, "archive")] {
            let ok = ok_effects(allow_move);
            assert_ne!(ok & DROPEFFECT_LINK, DROPEFFECT_NONE, "allows link: {why}");
            assert_ne!(ok & DROPEFFECT_COPY, DROPEFFECT_NONE, "allows copy: {why}");
            assert_eq!(
                (ok & DROPEFFECT_MOVE) != DROPEFFECT_NONE,
                allow_move,
                "move only when writable: {why}"
            );
        }
        // Link is not counted as a move in the source-deletion decision (even if an external
        // target chooses link, the source is not deleted).
        assert!(
            sync_fallback_delete_targets(
                true,
                DROPEFFECT_LINK.0,
                &EntrySet::ready(Vec::new()),
                &[]
            )
            .is_empty()
        );
    }

    #[test]
    fn end_operation_falls_back_to_reported_without_notification() {
        // `dwEffects` is used only when the drop target does not return
        // `CFSTR_PERFORMEDDROPEFFECT`.
        assert_eq!(end_operation_delete_count(None, DROPEFFECT_MOVE.0), 1);
        assert_eq!(end_operation_delete_count(None, DROPEFFECT_COPY.0), 0);
    }

    #[test]
    fn end_operation_prefers_performed_effect_over_reported() {
        // If performed = COPY was notified, it is not deleted even if `dwEffects` is MOVE.
        assert_eq!(
            end_operation_delete_count(Some(DROPEFFECT_COPY.0), DROPEFFECT_MOVE.0),
            0
        );
        // Conversely, if performed = MOVE, it is deleted even if `dwEffects` is COPY.
        assert_eq!(
            end_operation_delete_count(Some(DROPEFFECT_MOVE.0), DROPEFFECT_COPY.0),
            1
        );
    }

    #[test]
    fn notified_none_does_not_delete_even_when_reported_move() {
        // A notification of an optimized move (the target already deleted the source) / no effect.
        // If it fell to the MOVE of `dwEffects` and posted the source deletion, it would be a
        // double deletion = data loss. If only the value were looked at without
        // `performed_notified`, it could not be told from the initial `NONE` and this would slip
        // through.
        assert_eq!(
            end_operation_delete_count(Some(DROPEFFECT_NONE.0), DROPEFFECT_MOVE.0),
            0
        );
    }

    #[test]
    fn failed_end_operation_does_not_delete_the_source() {
        // Deleting the source although the transfer failed would be data loss.
        let window = MessageWindow::new();
        let async_obj: IDataObjectAsyncCapability = move_object(window.0, true).into();
        unsafe { async_obj.EndOperation(E_FAIL, None::<&IBindCtx>, DROPEFFECT_MOVE.0) }
            .expect("end");
        assert!(window.drain_move_deletes().is_empty());
    }
}
