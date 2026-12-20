use crate::domain::file_system::{ByteProgressScope, ProgressInfo};
use crate::infrastructure::local_filesystem::sparse::{self, HeldSource};
use crate::infrastructure::local_filesystem::total_bytes::{ScanStatus, TotalBytesScan};
use crate::infrastructure::local_filesystem::win32_error_codes;
use crate::infrastructure::local_filesystem::win32_error_codes::PostItemVerdict;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::{
    Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{
            IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
            SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
        },
    },
    core::{HRESULT, PCWSTR, Ref, Result, implement},
};

struct SinkState {
    total_items: usize,
    processed_items: usize,
    current_item_name: String,
}

/// The setting for capturing the actual destination in a native copy/move (#560 / #1904).
///
/// `captured` is a shared buffer that collects `(src, actual destination)` for each successful
/// PostCopy/PostMove. Narrowing to the top level and the check of src (including the long-path
/// normalization between the short name and the long form) are done by the transfer side.
///
/// `verdicts` is a shared buffer that collects **the items that did not arrive** (#1904). It
/// stacks `(src, outcome, hr)` as they are in arrival order — **the transfer side does the
/// folding**. Several events come for the same item (the real outcome comes after
/// `COPYENGINE_S_PENDING`; measurement), so overwriting here would split the convention "decide
/// by the last event" between the sink side and the buffer side.
pub struct TransferCapture {
    pub captured: Rc<RefCell<Vec<(PathBuf, PathBuf)>>>,
    /// The outcomes of the items that did not arrive (#1904). In arrival order, with duplicates.
    pub verdicts: Rc<RefCell<Vec<(PathBuf, PostItemVerdict, u32)>>>,
}

impl TransferCapture {
    /// Sorts one Post event. **It does not touch COM, so it can be measured on its own** —
    /// `capture_event` is responsible only for extracting the path, and the convention is placed
    /// here.
    ///
    /// **Every event goes into the outcome buffer** (including the items that were transferred).
    /// The folding rides on the convention "the last event of each item is the real outcome", and
    /// failing to put in even one kind breaks that convention. In fact, when only successes were
    /// sent to `captured` and the outcome was not recorded, an item that was carried by
    /// [Copy and Replace] after the OS's overwrite confirmation **was listed with the reason
    /// "Unknown"** — because `COPYENGINE_S_PENDING` (while the confirmation UI was shown) stayed,
    /// and the success that came later did not overwrite it (found in the in-app verification of
    /// PR#1915).
    ///
    /// The items that were transferred are removed from the list **after** folding
    /// (`unfinished_from_verdicts`).
    pub fn record(&self, src: PathBuf, dest: PathBuf, hr: u32) {
        let verdict = win32_error_codes::classify_post_item(hr, !dest.as_os_str().is_empty());
        if verdict == PostItemVerdict::Transferred {
            self.captured.borrow_mut().push((src.clone(), dest));
        }
        self.verdicts.borrow_mut().push((src, verdict, hr));
    }
}

/// The actual destination of `PostNewItem` (#2344). A pure function that does not touch COM.
///
/// If the path of the new item (`psinewitem`) can be obtained, that is it. If it cannot but the
/// event is a success (`S_OK`), build it from **the name the shell actually gave** (`psznewname`;
/// on a collision, `name (2)`; measurement) — inferring from the existence of the requested name
/// would record in the history, as our own created item, a same-named item that another process
/// created while a confirmation was shown, and Undo would delete it (review P2 of PR#2371). If
/// neither is available, empty (= the created item cannot be identified).
fn new_item_dest(
    folder: &std::path::Path,
    item_path: OsString,
    new_name: Option<&str>,
    hr: u32,
) -> PathBuf {
    if !item_path.is_empty() {
        return PathBuf::from(item_path);
    }
    match new_name {
        Some(n) if hr == 0 && !n.is_empty() => folder.join(n),
        _ => PathBuf::new(),
    }
}

#[implement(IFileOperationProgressSink)]
pub struct ProgressSink {
    cancellation_token: Option<*const AtomicBool>,
    progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
    state: RefCell<SinkState>,
    capture: Option<TransferCapture>,
    /// The computation of the real total byte count of the transfer targets (#904 / #1234). `None`
    /// for an operation that involves no transfer (delete).
    total_bytes_scan: Option<Arc<TotalBytesScan>>,
    /// The sparse sources noted at `Pre{Copy,Move}Item`, by source path, until their
    /// `Post{Copy,Move}Item` punches the holes back into the destination (#3377). Each is held
    /// open without write sharing until then ([`HeldSource`]). `None` for an operation that does
    /// not carry file contents (create, rename, delete).
    sparse: Option<RefCell<HashMap<OsString, HeldSource>>>,
    /// The folders of a move that are carried item by item and tell names apart by case (#3446).
    exact_folders: Option<Rc<RefCell<Vec<PathBuf>>>>,
}

// SAFETY: windows-rs 0.101 requires every `#[implement]` type to be `Send + Sync`; these impls
// state the threading the sink already relies on. `IFileOperation` calls an advised sink
// synchronously from inside `PerformOperations`, on the thread that called it, and that thread
// also creates, releases and drops the sink (every caller in `crud.rs` / `transfer.rs` builds it,
// runs the operation and lets it go in one function). So the `RefCell` / `Rc` inside (`state`,
// `TransferCapture`) are only touched on that one thread. The raw pointers point at an
// `AtomicBool` and a `Fn + Send + Sync`, both `Sync`, which the caller keeps alive until the
// operation has returned. "On the calling thread" is a measured fact, not a guarantee that COM
// gives: the sink is agile (the `#[implement]` default), so the apartment that created it does not
// by itself decide where calls land — for the MSAA objects handed out through
// `LresultFromObject`, #3361 measured out-of-process calls arriving on an RPC worker thread
// although an STA created them. What #3361 measured here, for a plain move and for a copy the user
// elevated through UAC (the callers run in an STA, `ComScope::new()` on the job threads), is that
// every sink call — including those after the elevation — arrived on the job thread that created
// the sink, which suggests the shell calls the sink in-process. The sink was left agile on
// that basis (the owner's decision in #3361). A new route that may hand the sink to another
// process needs the same measurement; if its calls land off the job thread, make the sink
// `Agile = false` and measure again.
unsafe impl Send for ProgressSink {}
// SAFETY: See `Send` above.
unsafe impl Sync for ProgressSink {}

impl ProgressSink {
    pub fn new(
        cancellation_token: Option<*const AtomicBool>,
        progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
    ) -> Self {
        Self::with_capture(cancellation_token, progress_callback, None, None)
    }

    pub fn with_capture(
        cancellation_token: Option<*const AtomicBool>,
        progress_callback: Option<*const (dyn Fn(ProgressInfo) + Send + Sync)>,
        capture: Option<TransferCapture>,
        total_bytes_scan: Option<Arc<TotalBytesScan>>,
    ) -> Self {
        Self {
            cancellation_token,
            progress_callback,
            state: RefCell::new(SinkState {
                total_items: 0,
                processed_items: 0,
                current_item_name: String::new(),
            }),
            capture,
            total_bytes_scan,
            sparse: None,
            exact_folders: None,
        }
    }

    /// Collects the source folders of a move that are carried item by item and tell names apart by
    /// case (#3446). For the sink of a move.
    pub fn noting_exact_folders(mut self, folders: Rc<RefCell<Vec<PathBuf>>>) -> Self {
        self.exact_folders = Some(folders);
        self
    }

    /// `PostMoveItem`: the event of such a folder comes before those of its children (measured), so it
    /// is still there to be asked. At the end of the move it is gone.
    fn note_exact_folder(
        &self,
        src_item: windows::core::Result<&IShellItem>,
        new_item: windows::core::Result<&IShellItem>,
        hr: HRESULT,
    ) {
        let Some(folders) = &self.exact_folders else {
            return;
        };
        let hr = hr.0 as u32;
        // A file is carried in one piece, so it is not asked.
        if win32_error_codes::carried_in_one_piece(hr)
            || win32_error_codes::classify_post_item(hr, !Self::get_item_path(new_item).is_empty())
                != PostItemVerdict::Transferred
        {
            return;
        }
        let src = PathBuf::from(Self::get_item_path(src_item));
        if crate::infrastructure::local_filesystem::query::directory_name_equivalence(&src, &[])
            == crate::domain::file_system::NameEquivalence::Exact
        {
            folders.borrow_mut().push(src);
        }
    }

    /// Keeps the sparse files this operation copies or moves sparse (#3377; see
    /// [`sparse`](crate::infrastructure::local_filesystem::sparse)). For the sinks of a copy, a
    /// move and a duplicate.
    pub fn keeping_sparse(mut self) -> Self {
        self.sparse = Some(RefCell::new(HashMap::new()));
        self
    }

    /// `Pre{Copy,Move}Item`: notes the source while it is still there (#3377). In a move to
    /// another volume it is gone by `PostMoveItem` (measured). `how` decides whether the shell may
    /// delete it while it is held (a move).
    fn note_sparse(&self, src_item: windows::core::Result<&IShellItem>, how: sparse::Hold) {
        let Some(noted) = &self.sparse else { return };
        let src = Self::get_item_path(src_item);
        if src.is_empty() {
            return;
        }
        if let Some(held) = sparse::hold(std::path::Path::new(&src), how) {
            noted.borrow_mut().insert(src, held);
        }
    }

    /// `Post{Copy,Move}Item`: punches the holes of a noted sparse source back into the
    /// destination it was carried to (#3377). `source_remains` is true for a copy, whose source is
    /// noted again so that only the gaps it kept through the copy are punched.
    ///
    /// A failure only goes to the log: the destination already holds the right contents and only
    /// takes more space than the source (the owner's decision in #3377).
    fn restore_sparse(
        &self,
        src_item: windows::core::Result<&IShellItem>,
        new_item: windows::core::Result<&IShellItem>,
        hr: HRESULT,
        source_remains: bool,
    ) {
        let Some(noted) = &self.sparse else { return };
        let dest = Self::get_item_path(new_item);
        // Several Post events can come for an item (`COPYENGINE_S_PENDING` while a confirmation
        // is shown, then the real outcome), so the note is kept until the item arrives.
        if win32_error_codes::classify_post_item(hr.0 as u32, !dest.is_empty())
            != PostItemVerdict::Transferred
        {
            return;
        }
        let src = Self::get_item_path(src_item);
        // Held until the end of this function: the source stays unwritable until its copy has
        // been punched.
        let Some(held) = noted.borrow_mut().remove(&src) else {
            return;
        };
        let before = &held.snapshot;
        let src = std::path::Path::new(&src);
        let dest = std::path::Path::new(&dest);
        let after = if source_remains {
            match sparse::snapshot(src) {
                Some(after) => Some(after),
                None => {
                    log::info!("sparse: {src:?} is no longer sparse; leaving {dest:?} as copied");
                    return;
                }
            }
        } else {
            None
        };
        match sparse::restore_holes(before, after.as_ref(), dest) {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => log::info!("sparse: left {dest:?} as copied ({reason:?})"),
            Err(e) => log::warn!("sparse: cannot punch the holes back into {dest:?}: {e}"),
        }
    }

    /// Common to PostCopyItem/PostMoveItem: captures `(src, actual destination)` and **the outcome
    /// of the items that did not arrive**. Narrowing to the top level is done by the transfer side
    /// with the src check (everything is collected here).
    ///
    /// **The decision is entrusted to the single function [`classify_post_item`]** (#1904). If
    /// `hr.is_err()` were written again here, the existing hole that drops the skip with a
    /// success code (`COPYENGINE_S_USER_IGNORED`) to the "transferred" side would come back on the
    /// sink side alone.
    fn capture_event(
        &self,
        src_item: windows::core::Result<&IShellItem>,
        new_item: windows::core::Result<&IShellItem>,
        hr: HRESULT,
    ) {
        let Some(cap) = &self.capture else { return };
        let src_path = Self::get_item_path(src_item);
        // An event whose src cannot be obtained cannot go into either buffer (there is no check
        // key).
        if src_path.is_empty() {
            return;
        }
        // The sorting convention is placed in [`TransferCapture::record`] (so that it can be
        // measured without COM).
        cap.record(
            PathBuf::from(src_path),
            PathBuf::from(Self::get_item_path(new_item)),
            hr.0 as u32,
        );
    }

    /// For PostDeleteItem: captures `(original path, path in the Recycle Bin)` of a successful
    /// delete (#563). The original path is obtained with `SIGDN_FILESYSPATH`, and the item in the
    /// Recycle Bin with `SIGDN_DESKTOPABSOLUTEPARSING` (the canonical parsing name inside the
    /// Recycle Bin), which `restore_items` can parse again to run the undelete verb. Narrowing to
    /// the top level is done by the crud side by checking the original path (everything is
    /// collected here).
    ///
    /// **Even if the path in the Recycle Bin cannot be obtained, the fact that the item
    /// disappeared is captured** (#1764). For a permanent deletion `psinewlycreated` does not
    /// come, so the second element is an empty path — there is no "material for restoring", but
    /// the mark "the real item is gone" is needed (the less a deletion can be undone, the less it
    /// must be dropped from the history). Dropping what is unusable as material is the job of the
    /// receiving side (`build_trashed_items`).
    ///
    /// **Failures are recorded too (#1348).** `FOF_NOERRORUI` returns success from
    /// `PerformOperations` if even one item was carried, so if failures were discarded here the
    /// caller could not notice that "a locked file was silently not deleted". A cancel is handled
    /// on another route (`check_cancel` / the caller's decision), so it is excluded here.
    fn capture_delete(
        &self,
        src_item: windows::core::Result<&IShellItem>,
        trash_item: windows::core::Result<&IShellItem>,
        hr: HRESULT,
    ) {
        let Some(cap) = &self.capture else { return };
        if hr.is_err() {
            if !win32_error_codes::is_cancelled(hr.0 as u32) {
                let src_path = Self::get_item_path(src_item);
                if !src_path.is_empty() {
                    cap.verdicts.borrow_mut().push((
                        PathBuf::from(src_path),
                        PostItemVerdict::Failed,
                        hr.0 as u32,
                    ));
                }
            }
            return;
        }
        let src_path = Self::get_item_path(src_item);
        if src_path.is_empty() {
            return;
        }
        let trash_path = Self::get_display_name_of(trash_item, SIGDN_DESKTOPABSOLUTEPARSING);
        let src = PathBuf::from(src_path);
        if !delete_post_is_done(hr.0 as u32, !trash_path.is_empty(), || {
            crate::infrastructure::local_filesystem::query::try_exists(&src)
        }) {
            return;
        }
        cap.captured
            .borrow_mut()
            .push((src, PathBuf::from(trash_path)));
    }

    fn check_cancel(&self) -> Result<()> {
        if let Some(token_ptr) = self.cancellation_token {
            let token = unsafe { &*token_ptr };
            if token.load(Ordering::Relaxed) {
                return Err(windows::core::Error::from(HRESULT(
                    win32_error_codes::HRESULT_USER_CANCELLED as i32,
                )));
            }
        }
        Ok(())
    }

    /// Merges and notifies one piece of progress.
    ///
    /// `work_total` / `work_done` are the work units of `UpdateProgress` (`None` means "do not
    /// update this time" = a notification like Pre\*Item where only the file name is known).
    /// The same goes for `item_name`.
    fn notify_progress(
        &self,
        work_total: Option<usize>,
        work_done: Option<usize>,
        item_name: Option<String>,
    ) {
        let (total, processed, name) = {
            let mut state = self.state.borrow_mut();
            if let Some(t) = work_total.filter(|t| *t > 0) {
                state.total_items = t;
            }
            if let Some(d) = work_done {
                state.processed_items = d;
            }
            if let Some(n) = item_name.filter(|n| !n.is_empty()) {
                state.current_item_name = n;
            }
            (
                state.total_items,
                state.processed_items,
                state.current_item_name.clone(),
            )
        };

        if let Some(cb_ptr) = self.progress_callback {
            let cb = unsafe { &*cb_ptr };
            let (total_bytes, processed_bytes, byte_scope) = self.bytes_for(total, processed);
            cb(ProgressInfo {
                total_items: total,
                processed_items: processed,
                total_bytes,
                processed_bytes,
                current_item_name: name,
                byte_scope,
            });
        }
    }

    /// Maps the progress of the work units to a real byte count (#904).
    ///
    /// `IFileOperation` does not tell us the byte count, but the work units of `UpdateProgress`
    /// are **proportional to bytes** (measurement: 1 unit = 32 KiB plus a fixed cost of 2 units
    /// per file). So not the unit itself but the **ratio** is multiplied back by the real total
    /// byte count. Because the ratio is used, it does not depend on the 32 KiB granularity, and
    /// the progress merely runs slightly ahead by the amount of the fixed cost.
    ///
    /// A transfer that includes folders needs a recursive scan to settle the total, and waiting
    /// for it would delay the start of the transfer (#1198). During the scan it returns
    /// [`ByteProgressScope::Calculating`] to indicate that "there is no denominator yet", and
    /// switches to `Job` from the moment it is settled (#1234). When the scan is given up, and for
    /// an operation that has no total in the first place (delete), it is 0 of `Item` = no byte
    /// progress, as before.
    fn bytes_for(&self, work_total: usize, work_done: usize) -> (u64, u64, ByteProgressScope) {
        let Some(scan) = &self.total_bytes_scan else {
            return (0, 0, ByteProgressScope::Item);
        };
        match scan.status() {
            ScanStatus::Ready(total_bytes) if work_total > 0 => {
                let done = (total_bytes as u128 * work_done.min(work_total) as u128
                    / work_total as u128) as u64;
                (total_bytes, done, ByteProgressScope::Job)
            }
            // The total is known but no work units have come yet (the stage with only Pre*Item).
            ScanStatus::Ready(_) => (0, 0, ByteProgressScope::Item),
            ScanStatus::Scanning => (0, 0, ByteProgressScope::Calculating),
            ScanStatus::Unavailable => (0, 0, ByteProgressScope::Item),
        }
    }

    // A helper that obtains the file system path (`SIGDN_FILESYSPATH`)
    fn get_item_path(item: windows::core::Result<&IShellItem>) -> OsString {
        Self::get_display_name_of(item, SIGDN_FILESYSPATH)
    }

    /// The file name for progress display. It is display only, so lossy is fine (it is not used
    /// for capturing paths).
    fn get_item_display(item: windows::core::Result<&IShellItem>) -> String {
        Self::get_item_path(item).to_string_lossy().into_owned()
    }

    /// Obtains the display name of an item in the specified `SIGDN` form. For an item in the
    /// Recycle Bin, `SIGDN_FILESYSPATH` can return empty, so the parsing name is used for
    /// restoring (#563).
    ///
    /// The return value is an `OsString` because this value becomes the captured path for Undo
    /// (`TrashedItem` / `TransferDest`) (#1563). `PWSTR::to_string()` is a **strict** UTF-16
    /// decode, and on Windows a name that contains a valid lone surrogate gives `Err` and falls to
    /// an empty string with `unwrap_or_default()` = the Undo of that item silently disappears.
    fn get_display_name_of(
        item: windows::core::Result<&IShellItem>,
        kind: windows::Win32::UI::Shell::SIGDN,
    ) -> OsString {
        if let Ok(item) = item
            && let Ok(name_pwstr) = unsafe { item.GetDisplayName(kind) }
        {
            if name_pwstr.is_null() {
                return OsString::new();
            }
            // SAFETY: `name_pwstr` is a null-terminated wide string that GetDisplayName allocated
            //         with CoTaskMemAlloc (non-null was confirmed just before). The borrow of
            //         `as_wide` ends once the copy by `from_wide` is done, so it is freed after
            //         that.
            let name = unsafe { OsString::from_wide(name_pwstr.as_wide()) };
            unsafe { CoTaskMemFree(Some(name_pwstr.as_ptr() as *const _)) };
            return name;
        }
        OsString::new()
    }
}

impl IFileOperationProgressSink_Impl for ProgressSink_Impl {
    fn StartOperations(&self) -> Result<()> {
        self.check_cancel()
    }

    fn FinishOperations(&self, _hrresult: HRESULT) -> Result<()> {
        Ok(())
    }

    fn PreRenameItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(
            None,
            None,
            Some(ProgressSink::get_item_display(psiitem.ok())),
        );
        Ok(())
    }

    fn PostRenameItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrrename: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        // Rename (both single and batch go through `crud::rename_batch`; #2346) captures the
        // outcome of each item here. [Skip] arrives with a success code but there is no new item,
        // so it is not counted as renamed.
        self.capture_event(psiitem.ok(), psinewlycreated.ok(), hrrename);
        self.check_cancel()
    }

    fn PreMoveItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(
            None,
            None,
            Some(ProgressSink::get_item_display(psiitem.ok())),
        );
        self.note_sparse(psiitem.ok(), sparse::Hold::Move);
        Ok(())
    }

    fn PostMoveItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrmove: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.capture_event(psiitem.ok(), psinewlycreated.ok(), hrmove);
        self.note_exact_folder(psiitem.ok(), psinewlycreated.ok(), hrmove);
        self.restore_sparse(psiitem.ok(), psinewlycreated.ok(), hrmove, false);
        self.check_cancel()
    }

    fn PreCopyItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(
            None,
            None,
            Some(ProgressSink::get_item_display(psiitem.ok())),
        );
        self.note_sparse(psiitem.ok(), sparse::Hold::Copy);
        Ok(())
    }

    fn PostCopyItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
        hrcopy: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        self.capture_event(psiitem.ok(), psinewlycreated.ok(), hrcopy);
        self.restore_sparse(psiitem.ok(), psinewlycreated.ok(), hrcopy, true);
        self.check_cancel()
    }

    fn PreDeleteItem(&self, _dwflags: u32, psiitem: Ref<'_, IShellItem>) -> Result<()> {
        self.check_cancel()?;
        self.notify_progress(
            None,
            None,
            Some(ProgressSink::get_item_display(psiitem.ok())),
        );
        Ok(())
    }

    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        psiitem: Ref<'_, IShellItem>,
        hrdelete: HRESULT,
        psinewlycreated: Ref<'_, IShellItem>,
    ) -> Result<()> {
        // Captures the new path created by sending to the Recycle Bin (`psinewlycreated`) (Undo of
        // Delete, #563).
        self.capture_delete(psiitem.ok(), psinewlycreated.ok(), hrdelete);
        self.check_cancel()
    }

    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: Ref<'_, IShellItem>,
        _psznewname: &PCWSTR,
    ) -> Result<()> {
        self.check_cancel()
    }

    fn PostNewItem(
        &self,
        _dwflags: u32,
        psidestinationfolder: Ref<'_, IShellItem>,
        psznewname: &PCWSTR,
        _psztemplatename: &PCWSTR,
        _dwfileattributes: u32,
        hrnew: HRESULT,
        psinewitem: Ref<'_, IShellItem>,
    ) -> Result<()> {
        // New creation (#2344): one operation is one item, so the folder of the creation target is
        // enough for the collation key. The new name (`psznewname`) changes to `name (2)` on a
        // collision (measurement), so it is not used as the key.
        if let Some(cap) = &self.capture {
            let folder = PathBuf::from(ProgressSink::get_item_path(psidestinationfolder.ok()));
            if !folder.as_os_str().is_empty() {
                // SAFETY: A null-terminated string passed by the shell (None if null).
                let new_name = (!psznewname.is_null())
                    .then(|| unsafe { psznewname.to_string() }.ok())
                    .flatten();
                let dest = new_item_dest(
                    &folder,
                    ProgressSink::get_item_path(psinewitem.ok()),
                    new_name.as_deref(),
                    hrnew.0 as u32,
                );
                cap.record(folder, dest, hrnew.0 as u32);
            }
        }
        self.check_cancel()
    }

    fn UpdateProgress(&self, iworktotal: u32, iworksofar: u32) -> Result<()> {
        self.check_cancel()?;
        // IFileOperation fires UpdateProgress(0,0) right after PerformOperations() starts. This
        // notification is an initialization call that means "before the scan is complete" and
        // carries no actual progress information. If PostMessage were done here, the 100ms
        // throttle would be updated and the UpdateProgress(N,0) right after would be discarded by
        // the throttle, so (0,0) is skipped.
        if iworktotal == 0 && iworksofar == 0 {
            return Ok(());
        }
        self.notify_progress(Some(iworktotal as usize), Some(iworksofar as usize), None);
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

/// Whether a Post event of a delete may be counted as "gone" (review P2 of PR#2349).
///
/// **A success HRESULT does not mean "gone".** The shell notifies an item for which the user chose
/// [Skip] as `COPYENGINE_S_USER_IGNORED`, and the time while a confirmation UI is shown as
/// `COPYENGINE_S_PENDING`, both as **success codes**. The confirmation UI of a delete is not shown
/// because of `FOF_NOERRORUI`, so these did not arrive before, but they do arrive when [Skip] is
/// chosen in the retry after elevation (#1450; the second pass that allows the error UI). If
/// counted by success alone, an item that remains would be listed in the delete results (Undo
/// history, re-attaching tags), and the tags of an item that was not deleted would be lost.
///
/// Success codes are not enumerated and matched (the same reason as `classify_post_item` — a
/// spelling not in the table would be silently misclassified the day it arrives). Instead **the
/// result itself** is looked at: whether an item in the Recycle Bin was returned, or otherwise
/// whether the real item is gone from the original location.
///
/// **Only an absence confirmed by a query is counted as "gone"** (re-review P2 of PR#2349). When
/// the query fails (access denial, a momentary NAS drop, and so on), it falls to the "exists"
/// side — an item counted here is passed on to irreversible decisions (re-attaching tags, the
/// history), so, as the contract of `query::try_exists` says, an undecidable result is placed on
/// the exists side. `query::exists` (the compatibility form that folds an undecidable result into
/// "gone") is not used.
pub(crate) fn delete_post_is_done(
    hr: u32,
    has_trash: bool,
    still_exists: impl FnOnce() -> std::result::Result<bool, crate::domain::error::AppError>,
) -> bool {
    if hr & 0x8000_0000 != 0 {
        return false;
    }
    has_trash || !still_exists().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #2344 (review P2 of PR#2371): if the path of the new item cannot be obtained, build it from
    /// the name the shell actually gave (`name (2)` on a collision). It never goes back to the
    /// requested name (`folder`).
    #[test]
    fn new_item_dest_prefers_the_item_then_the_actual_name() {
        let folder = std::path::Path::new(r"C:\p");
        assert_eq!(
            new_item_dest(folder, OsString::from(r"C:\p\folder (2)"), Some("x"), 0),
            PathBuf::from(r"C:\p\folder (2)")
        );
        assert_eq!(
            new_item_dest(folder, OsString::new(), Some("folder (2)"), 0),
            PathBuf::from(r"C:\p\folder (2)")
        );
        // The name of an event that is not a success (such as "elevation required") does not
        // represent a created item.
        assert_eq!(
            new_item_dest(folder, OsString::new(), Some("folder"), 0x8027_0002),
            PathBuf::new()
        );
        assert_eq!(
            new_item_dest(folder, OsString::new(), None, 0),
            PathBuf::new()
        );
    }

    /// [Skip] (`COPYENGINE_S_USER_IGNORED`) and while shown (`COPYENGINE_S_PENDING`) are not
    /// counted as "gone" as long as the real item remains. A success where an item in the Recycle
    /// Bin was returned / the real item is gone is counted (a permanent deletion has no item in
    /// the Recycle Bin, so it is decided by whether the real item exists). **It is not counted
    /// when the existence query fails, either.** Review P2 and re-review P2 of PR#2349.
    #[test]
    fn delete_post_is_done_only_when_the_item_is_actually_gone() {
        use crate::domain::error::AppError;
        const USER_IGNORED: u32 = 0x0027_0005;
        const PENDING: u32 = 0x0027_000B;
        let present = || Ok(true);
        let gone = || Ok(false);
        let unknown = || Err(AppError::Io(std::io::Error::from_raw_os_error(5)));
        assert!(!delete_post_is_done(USER_IGNORED, false, present), "skip");
        assert!(
            !delete_post_is_done(PENDING, false, present),
            "confirmation UI shown"
        );
        assert!(!delete_post_is_done(0x8027_0021, false, present), "failure");
        assert!(
            delete_post_is_done(0, true, present),
            "sent to the Recycle Bin"
        );
        assert!(delete_post_is_done(0, false, gone), "permanent deletion");
        assert!(
            !delete_post_is_done(0, false, present),
            "not counted if it remains even with S_OK"
        );
        assert!(
            !delete_post_is_done(USER_IGNORED, false, unknown),
            "a skip that cannot be queried is not counted as gone"
        );
        assert!(
            !delete_post_is_done(0, false, unknown),
            "a permanent deletion that cannot be queried is not a confirmed absence either"
        );
    }
    use crate::infrastructure::local_filesystem::total_bytes::{scanning_handle, settled_handle};

    fn capture() -> TransferCapture {
        TransferCapture {
            captured: Rc::new(RefCell::new(Vec::new())),
            verdicts: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// **An item that was transferred also goes into the outcome buffer** (#1904 / regression of
    /// the hole found in the in-app verification of PR#1915).
    ///
    /// The folding decides by "the last event of each item is the real outcome". If a success is
    /// only sent to `captured` and the outcome is not recorded, the `COPYENGINE_S_PENDING` from
    /// while the confirmation UI was shown stays as the last one, and **an item that could be
    /// overwritten is listed with the reason "Unknown"**.
    #[test]
    fn a_transferred_event_is_recorded_in_both_buffers() {
        let cap = capture();
        cap.record(
            PathBuf::from("C:\\s\\a.txt"),
            PathBuf::from("C:\\d\\a.txt"),
            0,
        );
        assert_eq!(
            cap.captured.borrow().len(),
            1,
            "the capture of the actual destination (material for Undo) is missing"
        );
        let verdicts = cap.verdicts.borrow();
        assert_eq!(
            verdicts.len(),
            1,
            "the outcome of the transferred item is not recorded (`Pending` can no longer be overwritten)"
        );
        assert_eq!(verdicts[0].1, PostItemVerdict::Transferred);
    }

    /// The sequence for an item that went through the overwrite confirmation. Two are recorded in
    /// the order **pending → success**, and if folded afterwards the outcome is success. If this
    /// is one (pending only), "Unknown" appears in the list.
    #[test]
    fn a_pending_event_is_followed_by_its_real_outcome() {
        let cap = capture();
        let src = PathBuf::from("C:\\s\\dup.txt");
        // While the confirmation UI is shown (COPYENGINE_S_PENDING). There is no actual
        // destination yet.
        cap.record(src.clone(), PathBuf::new(), 0x0027_000B);
        // The success after choosing [Copy and Replace].
        cap.record(src.clone(), PathBuf::from("C:\\d\\dup.txt"), 0);

        let verdicts = cap.verdicts.borrow();
        assert_eq!(
            verdicts.len(),
            2,
            "both the pending and the outcome must remain: {verdicts:?}"
        );
        assert_eq!(verdicts[0].1, PostItemVerdict::Pending);
        assert_eq!(
            verdicts[1].1,
            PostItemVerdict::Transferred,
            "the outcome did not go into the outcome buffer (pending stays as the last one)"
        );
    }

    /// An item that did not arrive does not go into `captured`. This detects **the mutation that
    /// puts it into both** — if it went in, an item that was not transferred would be recorded in
    /// the history as material for Undo (the actual destination).
    #[test]
    fn a_skipped_event_never_reaches_the_destination_buffer() {
        let cap = capture();
        cap.record(
            PathBuf::from("C:\\s\\kept.txt"),
            PathBuf::new(),
            0x0027_0005, // COPYENGINE_S_USER_IGNORED
        );
        assert!(
            cap.captured.borrow().is_empty(),
            "an item that was not transferred is mixed into the capture of the actual destination"
        );
        assert_eq!(cap.verdicts.borrow()[0].1, PostItemVerdict::Skipped);
    }

    fn sink(scan: Option<Arc<TotalBytesScan>>) -> ProgressSink {
        ProgressSink::with_capture(None, None, None, scan)
    }

    #[test]
    fn ready_total_is_scaled_by_the_work_ratio() {
        // Multiply the ratio of the work units (1/4) back by the real total byte count (#904).
        let sink = sink(Some(settled_handle(Some(1000))));
        assert_eq!(
            sink.bytes_for(4, 1),
            (1000, 250, ByteProgressScope::Job),
            "the byte progress of the Job scope should be produced from the settled total"
        );
    }

    #[test]
    fn scanning_is_reported_as_calculating_not_as_no_progress() {
        // If this falls to `Item`, it cannot be told apart from a transfer that yields no values,
        // and the UI has no choice but to stay silent. Notifying that a scan is in progress is the
        // point of #1234.
        let sink = sink(Some(scanning_handle()));
        assert_eq!(sink.bytes_for(4, 1), (0, 0, ByteProgressScope::Calculating));
    }

    #[test]
    fn giving_up_on_the_scan_falls_back_to_no_byte_progress() {
        // Time budget overrun, abort, a total of 0 bytes. The same as before #904: "neither speed
        // nor remaining time is shown".
        let sink = sink(Some(settled_handle(None)));
        assert_eq!(sink.bytes_for(4, 1), (0, 0, ByteProgressScope::Item));
    }

    #[test]
    fn a_known_total_without_work_units_yet_is_not_job_scoped() {
        // The stage where only Pre*Item has arrived (zero work units). There is no ratio, so no
        // percentage can be made.
        let sink = sink(Some(settled_handle(Some(1000))));
        assert_eq!(sink.bytes_for(0, 0), (0, 0, ByteProgressScope::Item));
    }

    #[test]
    fn operations_without_a_scan_report_no_byte_progress() {
        // A delete (`crud`) carries no bytes, so it has no scan.
        let sink = sink(None);
        assert_eq!(sink.bytes_for(4, 1), (0, 0, ByteProgressScope::Item));
    }

    #[test]
    fn processed_never_exceeds_the_total() {
        // `UpdateProgress` can send work_done > work_total on completion.
        let sink = sink(Some(settled_handle(Some(1000))));
        assert_eq!(sink.bytes_for(4, 9), (1000, 1000, ByteProgressScope::Job));
    }
}
