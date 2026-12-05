//! Takes the collection of virtual entries (the descriptor list put into `FILEGROUPDESCRIPTORW`)
//! off the UI thread (#1521).
//!
//! The external D&D (#597) / clipboard copy (#874) need a [`VirtualEntry`] list that flattens the
//! selected items. For a selection that includes folders, that collection becomes a **recursive
//! enumeration** of what is underneath, so on a non-local FS (SFTP / FTP / WebDAV / S3 / cloud /
//! archive) it can take several to tens of seconds because of the round trips. Doing this on the UI
//! thread would freeze the whole app for that time (the same reason as the policy "do not call
//! network round trips from the UI thread" written at `fs_path_presence` in
//! `presentation/utils.rs`).
//!
//! So the collection is done by [`EntrySet`] on a background thread, and **the thread of the side
//! that requested the result waits**. What actually waits is
//!
//! - the thread on which the external drop target (Explorer, etc.) calls
//!   `GetData(CFSTR_FILEDESCRIPTORW)`
//! - the thread on which the pasting app requests the same format
//!
//! and not the UI thread of NextFiler: the data object is agile (the `#[implement]` default), and
//! #3365 measured an Explorer drop and an Explorer paste calling it on an RPC worker thread. The
//! collection is not awaited at the time of drag start / clipboard placement, so the UI thread does
//! not stop.
//!
//! **Two callers reach the UI thread** (measured in #3365 / #3370), and only one of them waits:
//!
//! - A process that reads the clipboard with plain `GetClipboardData` (not OLE) makes OLE render
//!   the format through `WM_RENDERFORMAT` on the UI thread. The data object does not wait for it:
//!   it serves the descriptors only once the collection has finished (#3370).
//! - A paste into another NextFiler window reads our own copy through `file_group` on the UI
//!   thread (the record of our own copy is per window). That paste already runs synchronously on
//!   the UI thread, so it waits here as before.
//!
//! # Fire `get_item` only for ambiguous kinds
//!
//! The old implementation called `FileSystem::get_item` for every selected item, and also for every
//! child at each level of the recursion. **The caller usually already has the kind and the size**
//! — for a top-level item, the model of the list view ([`FileItem`]); for what is underneath,
//! the [`FileItem`] that `list_directory` returns as is — so `File` / `Directory` / `Archive` use
//! it as is. For a selection of files only, no round trip happens at all.
//!
//! The exception is "what the enumerated kind alone does not decide" (`Symlink` and the like; see
//! [`resolve_kind`]), and only those are checked with `get_item`. This round trip also happens on
//! the worker thread.
//!
//! [`FileItem`]: crate::domain::FileItem

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use super::VirtualEntry;
use crate::domain::error::AppError;
use crate::domain::file_system::ItemSubkind;
use crate::domain::{FileSystem, FileType, VecSink};

/// The state of the collection. `Failed` includes both failure and cancellation (in both, "no
/// entries can be produced").
enum EntryState {
    Pending,
    Ready(Arc<Collected>),
    Failed,
}

/// The result of the collection.
#[derive(Debug)]
pub struct Collected {
    /// The entry list to put into the descriptors (already flattened in pre-order DFS).
    pub entries: Vec<VirtualEntry>,
    /// The indexes (the index into `top`; ascending, no duplicates) of the **top-level items whose
    /// source must not be deleted when an external MOVE completes**.
    ///
    /// The name is a **conclusion**, not a reason, because there are two reasons and they may
    /// grow. If one answer were held in two lists, the judging side ([`deletable_move_sources`])
    /// would overlook one of them — it is aligned with the form in which `copy_one_item` folds
    /// `skipped_descendant` and `converted` in one place at the end.
    ///
    /// - **A link underneath was omitted** (#1535). The link itself is not created at the
    ///   destination, so deleting would silently lose the link even though the real entity at the
    ///   link target is intact
    /// - **It contains an item that was converted when written out** (#1874). The `.docx` at the
    ///   destination is not the same thing as the native Google Drive document, and the state of
    ///   comments, revision history and co-editing is lost. It cannot be restored once deleted (the
    ///   application side guards the same invariant with `ItemOutcomeKind::Converted`, but **the
    ///   external D&D does not pass through there** — the deletion decision point is separate, so
    ///   it has to be closed as a pair. PR#1884 review P1)
    ///
    /// [`deletable_move_sources`]: super::deletable_move_sources
    pub retained_tops: Vec<usize>,
    /// The items left out **because of their name** (#3211), each by its location within the drag
    /// (`"parent\\name"`), in the order they were met. The user is told about them once
    /// ([`EntrySet::report_omitted`], #3235): nothing arrives at the drop target for them, and without the
    /// notice only a log line would say why.
    ///
    /// An omitted link is not listed here: it is left out by design (#1535), not because the user
    /// could not have it.
    pub omitted: Vec<String>,
}

/// A shared handle to the virtual entry list. It is either collected ([`ready`](Self::ready)) or
/// being collected on a background thread ([`spawn`](Self::spawn)).
///
/// Requesting the result during collection makes [`wait`](Self::wait) block until it completes.
/// **`wait` must not be called from the UI thread** (that is the reason this module exists).
pub struct EntrySet {
    state: Mutex<EntryState>,
    ready: Condvar,
    /// The request to cut off the collection. Passed as is to `list_directory` (fine-grained
    /// cancellation).
    cancel: Arc<AtomicBool>,
    /// The number of top-level items (the selection itself). So that "is there anything to put?"
    /// can be judged without waiting for the collection to complete.
    top_len: usize,
    /// The main window to tell (an `HWND` turned into `isize`; `HWND` is not `Send`). `None` for
    /// a set nobody is told about (tests, an entry wrapped for its zone).
    notify: Option<isize>,
    /// Whether the items left out for their name were already told ([`report_omitted`]), so a
    /// drop target that asks for the descriptors more than once shows one notice.
    ///
    /// [`report_omitted`]: Self::report_omitted
    omission_reported: AtomicBool,
}

impl EntrySet {
    /// A set whose collection is about to run.
    fn pending(top_len: usize, notify: Option<isize>) -> Self {
        Self {
            state: Mutex::new(EntryState::Pending),
            ready: Condvar::new(),
            cancel: Arc::new(AtomicBool::new(false)),
            top_len,
            notify,
            omission_reported: AtomicBool::new(false),
        }
    }

    /// Builds from an already-collected entry list, for tests and for wrapping one entry that was
    /// already collected. The drag and the clipboard build their sets through
    /// [`collect_now`](Self::collect_now) or [`spawn`](Self::spawn), which run the name check
    /// (#3211); this one does not.
    ///
    /// The order of the entries is taken as the order of the top-level items, so an entry converted
    /// on export (#1874) is put in `retained_tops` here. Omitting a link cannot happen here.
    pub fn ready(entries: Vec<VirtualEntry>) -> Arc<Self> {
        let top_len = entries.len();
        let retained_tops = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.export.is_some())
            .map(|(i, _)| i)
            .collect();
        let set = Self::pending(top_len, None);
        set.finish(Some(Collected {
            entries,
            retained_tops,
            omitted: Vec::new(),
        }));
        Arc::new(set)
    }

    /// A set whose collection never finishes, for tests that must not wait for it (#3370).
    #[cfg(test)]
    pub(crate) fn never_finishing(top_len: usize) -> Arc<Self> {
        Arc::new(Self::pending(top_len, None))
    }

    /// Collects the top-level items `top` **on the calling thread**, for a selection of files only
    /// (`File` / `Archive`).
    ///
    /// Such a selection needs no round trip ([`collect_entries`] neither lists nor fires
    /// `get_item` for a file whose kind is settled), so it is settled on the spot — but it goes
    /// through [`collect_entries`] and not straight to [`ready`](Self::ready), so the name check
    /// (#3211) and what it reports as left out (#3235) are the same as for a selection with
    /// folders. The files-only route used to build the descriptors itself and skipped the name
    /// check: a Drive file `2024/Q1.pdf` or an SFTP file `..\..\x.bat` dragged on its own went
    /// into `cFileName` as is.
    ///
    /// The caller guarantees the selection holds files only; anything else would make this do its
    /// round trips on the calling thread (the UI thread, for the drag and the clipboard).
    /// `notify` is as for [`spawn`](Self::spawn).
    pub fn collect_now(
        fs: &dyn FileSystem,
        top: Vec<SourceItem>,
        notify: Option<isize>,
    ) -> Arc<Self> {
        debug_assert!(
            top.iter()
                .all(|e| matches!(e.file_type, FileType::File | FileType::Archive)),
            "collect_now is for a selection of files only"
        );
        let set = Arc::new(Self::pending(top.len(), notify));
        let result = collect_entries(fs, &top, &set.cancel);
        if let Err(e) = &result {
            log::warn!("#1521: failed to collect virtual entries: {e:?}");
            if !matches!(e, AppError::OperationCancelled) {
                notify_failure(notify);
            }
        }
        set.finish(result.ok());
        set
    }

    /// Flattens the top-level items `top` on a background thread. **The call returns
    /// immediately.**
    ///
    /// A folder is enumerated recursively underneath. The check of items with an ambiguous kind
    /// (`get_item`) is also done on this thread.
    ///
    /// `notify` is the main window (an `HWND` turned into `isize`; `HWND` is not `Send`). If the
    /// collection **fails**, [`AppMessage::VirtualEntriesFailed`] is posted here to show a warning
    /// toast. In the synchronous implementation the caller could see the `Err` on the spot and
    /// warn, but with the asynchronous version this is the only place left to observe the failure
    /// (what #1214 taught: "when asynchrony makes a failure unobservable, recoverability goes
    /// away too"). Cancellation is not a failure, so it is not notified. The items left out for
    /// their name are told here too, but only when a receiver asks for the descriptors
    /// ([`report_omitted`](Self::report_omitted)).
    ///
    /// [`AppMessage::VirtualEntriesFailed`]: crate::presentation::windows::main_window::app_message::AppMessage::VirtualEntriesFailed
    pub fn spawn(
        fs: Arc<dyn FileSystem>,
        top: Vec<SourceItem>,
        notify: Option<isize>,
    ) -> Arc<Self> {
        let set = Arc::new(Self::pending(top.len(), notify));
        let worker = set.clone();
        let cancel = set.cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("virtual-entry-collect".into())
            .spawn(move || {
                // Wake the waiters even if it exits by panic (left `Pending`, `wait` would wait
                // forever).
                let _guard = FinishGuard(worker.clone());
                let result = collect_entries(fs.as_ref(), &top, &cancel);
                if let Err(e) = &result {
                    log::warn!("#1521: failed to collect virtual entries: {e:?}");
                    // Cancellation is not a failure (e.g. a drag that ended without being dropped).
                    if !matches!(e, AppError::OperationCancelled) {
                        notify_failure(notify);
                    }
                }
                worker.finish(result.ok());
            });
        if spawned.is_err() {
            // The thread could not be started: settle it as a failure and **raise the same
            // notification as a failure during collection**. If this is silently dropped, the
            // clipboard placement itself has succeeded, so the pasting side's `GetData` merely
            // becomes `E_FAIL` and nothing reaches the user.
            log::warn!("#1521: could not start the virtual entry collection thread");
            notify_failure(notify);
            set.finish(None);
        }
        set
    }

    /// Waits for the collection to complete and returns the result. `None` on failure or
    /// cancellation.
    ///
    /// **Do not call from the UI thread** for another process. `GetData` calls it there only for a
    /// paste into another NextFiler window (see the module documentation; #3370).
    pub fn wait(&self) -> Option<Arc<Collected>> {
        let mut state = lock(&self.state);
        loop {
            match &*state {
                EntryState::Ready(collected) => return Some(collected.clone()),
                EntryState::Failed => return None,
                EntryState::Pending => {
                    state = self
                        .ready
                        .wait(state)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        }
    }

    /// Returns the result **if the collection has completed**. `None` if it is still being
    /// collected / failed (does not wait).
    ///
    /// Used to decide "which top-level items may be deleted" when an external MOVE completes
    /// (#1535). Using [`wait`](Self::wait) here would stop the thread of the drop completion
    /// notification if the collection has not finished. `None` means "not confirmed to have been
    /// carried completely", so the caller does not delete.
    pub fn finished(&self) -> Option<Arc<Collected>> {
        match &*lock(&self.state) {
            EntryState::Ready(collected) => Some(collected.clone()),
            _ => None,
        }
    }

    /// Cuts off the collection. Does nothing if it has already completed (the result can be used
    /// as is).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Whether "there is not a single thing to put". Does not wait for the collection to complete
    /// (judged by the number of top-level items).
    pub fn is_empty(&self) -> bool {
        self.top_len == 0
    }

    /// Whether the collection is in progress (for tests and observation).
    pub fn is_pending(&self) -> bool {
        matches!(&*lock(&self.state), EntryState::Pending)
    }

    /// Whether a cut-off was requested (for tests and observation). Even if requested, the result
    /// of a collection that had already finished remains.
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Tells the user, **once per set**, about the items `collected` left out for their name
    /// (#3235). Called where a receiver asks for the descriptors (`GetData` of
    /// `CFSTR_FILEDESCRIPTORW`), because only then are they really missing somewhere: a drop or a
    /// paste into NextFiler itself goes through the internal transfer and never asks, and neither
    /// does a drag that is cancelled or a copy that is never pasted. Nothing is posted when nothing
    /// was left out or the set has no `notify`.
    ///
    /// The caller is the receiver's thread (an RPC worker for another process), so the notice is
    /// posted to the UI thread rather than shown.
    pub fn report_omitted(&self, collected: &Collected) {
        let (Some(hwnd), Some(example)) = (self.notify, collected.omitted.first()) else {
            return;
        };
        if self.omission_reported.swap(true, Ordering::SeqCst) {
            return;
        }
        crate::presentation::windows::main_window::app_message::post_app_message(
            windows::Win32::Foundation::HWND(hwnd as *mut _),
            crate::presentation::windows::main_window::app_message::AppMessage::VirtualEntriesOmitted {
                count: collected.omitted.len(),
                example: example.clone(),
            },
        );
    }

    /// Settles the result and wakes all the waiters. The second and later calls are ignored (a race
    /// with `FinishGuard`).
    fn finish(&self, collected: Option<Collected>) {
        let mut state = lock(&self.state);
        if !matches!(&*state, EntryState::Pending) {
            return;
        }
        *state = match collected {
            Some(collected) => EntryState::Ready(Arc::new(collected)),
            None => EntryState::Failed,
        };
        drop(state);
        self.ready.notify_all();
    }
}

/// Tells the UI thread about a collection failure (does nothing if there is no `notify`).
///
/// **Route every failure through here, including when the collection never started.** If a route
/// bypasses it, the clipboard placement / drag start has succeeded but only the other side's
/// `GetData` becomes `E_FAIL`, and nothing reaches the user (because with asynchrony this is the
/// only place left to observe the failure).
fn notify_failure(notify: Option<isize>) {
    let Some(hwnd) = notify else {
        return;
    };
    crate::presentation::windows::main_window::app_message::post_app_message(
        windows::Win32::Foundation::HWND(hwnd as *mut _),
        crate::presentation::windows::main_window::app_message::AppMessage::VirtualEntriesFailed,
    );
}

/// A gatekeeper that drops `Pending` to `Failed` when the worker exits by panic.
struct FinishGuard(Arc<EntrySet>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.finish(None);
    }
}

/// Uses the contents even of a poisoned `Mutex`. All it holds is the collection state, and there is
/// no room for a panic to break the invariant (`FinishGuard` writes `Failed` and exits).
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One item that is an input of the collection. `file_type` is the **kind as returned as is** by
/// the list model / enumeration, and the final judgment of whether it is a folder is made by
/// [`collect_entries`] (see [`resolve_kind`]).
#[derive(Clone, Debug)]
pub struct SourceItem {
    pub path: std::path::PathBuf,
    /// The **location** of this item within the drag. Empty for a top-level item; for what is
    /// underneath, `"parent"` / `"parent\\child"`.
    ///
    /// It is held **separately from the name** because for an item that is converted when written
    /// out (#1874) only the name changes. Holding the relative display name as one string would
    /// lean on the **implicit premise** that "the relative name ends with the name" in order to
    /// replace the trailing name.
    pub rel_dir: String,
    /// The display name within the drag (not including the location).
    pub name: String,
    pub size: u64,
    pub file_type: FileType,
    /// Material for judging whether the item is converted when written out (#1874). Holds as is the
    /// value the enumeration carried.
    pub subkind: Option<ItemSubkind>,
}

impl SourceItem {
    /// Builds from the [`FileItem`] returned by the list model / enumeration and the location of
    /// that item.
    pub fn new(item: crate::domain::FileItem, rel_dir: String) -> Self {
        Self {
            path: item.path,
            rel_dir,
            name: item.name,
            size: item.size,
            file_type: item.file_type,
            subkind: item.subkind,
        }
    }

    /// The relative display name to put into the descriptor (`"parent\\child"`).
    fn rel_name_of(&self, name: &str) -> String {
        if self.rel_dir.is_empty() {
            name.to_string()
        } else {
            format!("{}\\{}", self.rel_dir, name)
        }
    }

    /// For an item that is converted when written out, **the name changes and the size becomes
    /// unknown** (#1874).
    ///
    /// The size is made `None` because the real byte count of `export` is not known until the
    /// response header. Putting the list's value here would make `nFileSize` of the descriptor a
    /// lie off by orders of magnitude (about 119 times off for a Drive native format). The drop
    /// target looks at progress and free space by that value. A form that checks beforehand is not
    /// adopted — it would fire `export` for each selected item, which is no different from
    /// downloading everything when the drag starts.
    pub fn into_entry(self, fs: &dyn FileSystem, is_dir: bool) -> VirtualEntry {
        let export = (!is_dir)
            .then(|| fs.as_exportable())
            .flatten()
            .and_then(|e| e.export_plan(&self.name, self.subkind));
        let rel_name = match &export {
            Some(plan) => self.rel_name_of(&plan.file_name),
            None => self.rel_name_of(&self.name),
        };
        VirtualEntry {
            path: self.path,
            rel_name,
            size: match export {
                Some(_) => None,
                None => Some(self.size),
            },
            is_dir,
            export,
        }
    }
}

/// Records "the source of this top-level item cannot be deleted". Whatever the reason, it goes
/// into **the same single list** (see the description of [`Collected::retained_tops`]). Duplicates
/// are not added.
///
/// Only the last entry is compared: [`collect_entries`] finishes each top-level item, subtree
/// included, before it starts the next, so `top_index` never goes down and an index already
/// recorded can only be the last one. Searching the whole list made a selection of files that are
/// all converted on export — collected on the UI thread since #3235 — quadratic.
fn retain_top(retained: &mut Vec<usize>, top_index: usize) {
    debug_assert!(retained.last().is_none_or(|&last| last <= top_index));
    if retained.last() != Some(&top_index) {
        retained.push(top_index);
    }
}

/// One element of the scan stack. `top_index` is **which top-level item it descended from** (the
/// index into `top`), carried along to attribute an omitted link to the top-level item (#1535).
struct Pending {
    item: SourceItem,
    top_index: usize,
}

/// Decides from the kind whether it is a folder. What the enumerated kind alone does not decide is
/// checked with `fs.get_item`.
///
/// **Do not assume `Symlink` is a "file".** The SFTP enumeration returns the link itself, like
/// `lstat`, but `get_item` (`stat`) follows the link, so **for a link to a folder, what it leads
/// to is a `Directory`**. The old implementation fired `get_item` for every item and so saw the
/// followed side; if the kind were judged by the enumerated value alone, a link to a folder would
/// become a "file with no contents" and what is underneath would not be handed over.
///
/// Only `Symlink` / `Unknown` / `ShellNamespace` are ambiguous, so the round trips happen only for
/// them (and this function runs on the worker thread). The size also takes the value of what it
/// leads to.
///
/// Note that `Symlink` reaches here only for a **top-level item (`top`)**. A link underneath is
/// dropped by [`collect_entries`] before it is pushed onto the stack (#1535).
fn resolve_kind(fs: &dyn FileSystem, item: &mut SourceItem) -> Result<bool, AppError> {
    match item.file_type {
        FileType::Directory => Ok(true),
        FileType::File | FileType::Archive => Ok(false),
        _ => {
            let resolved = fs.get_item(&item.path)?;
            item.size = resolved.size;
            Ok(resolved.file_type == FileType::Directory)
        }
    }
}

/// Flattens the top-level items `top` in the order "directory descriptor → what is underneath"
/// (pre-order DFS).
///
/// The relative name of a child is `"<relative name of the parent>\\<name of the child>"` (the
/// `cFileName` of `FILEGROUPDESCRIPTORW` is backslash-separated, and the drop target reproduces
/// the hierarchy).
///
/// It descends with an explicit stack rather than recursion, so that even a deep hierarchy does
/// not overflow the stack of the worker thread. When `cancel` is set, it leaves immediately with
/// `Err(AppError::OperationCancelled)`.
///
/// **It does not descend into a link underneath (reparse point / `Symlink`)** (#1535). Only what
/// is underneath is not descended; `top` is descended one level — so as not to break the case where
/// the user selected and grabbed the link itself. The children one level below `top` go through
/// this guard again, so even if a junction pointing to an ancestor is given as `top`, it ends
/// finitely. The top-level items holding an omitted link, and the top-level items containing an
/// item that is converted when written out, are returned in [`Collected::retained_tops`] (#1535 /
/// #1874).
pub fn collect_entries(
    fs: &dyn FileSystem,
    top: &[SourceItem],
    cancel: &AtomicBool,
) -> Result<Collected, AppError> {
    let mut out = Vec::with_capacity(top.len());
    let mut retained_tops: Vec<usize> = Vec::new();
    let mut omitted: Vec<String> = Vec::new();
    // Push in reverse so that the pop order matches the order of top.
    let mut stack: Vec<Pending> = top
        .iter()
        .enumerate()
        .rev()
        .map(|(top_index, item)| Pending {
            item: item.clone(),
            top_index,
        })
        .collect();
    while let Some(Pending {
        mut item,
        top_index,
    }) = stack.pop()
    {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::OperationCancelled);
        }
        // **The name becomes a segment of `cFileName`** (#3211), which the drop target joins under
        // the folder it drops into. A name from the source FS can be `..`, `..\..\x` or `C:x` (a
        // file someone shared on Google Drive, an archive entry), and as one segment of
        // `"dir\\..\\..\\x"` it would point outside the drop folder — what the drop target does
        // with that is not ours to rely on. Such an item is left out like an omitted link: the
        // top-level item it belongs to keeps its source on an external MOVE. Checked before the
        // kind, so a folder named `..` is not descended either (it would go back to the parent).
        if !crate::domain::fs_boundary_path::is_plain_child_name(&item.name) {
            log::warn!(
                "drag out: leaving out {:?}, whose name {:?} cannot be one segment of a dropped path",
                item.path,
                item.name
            );
            retain_top(&mut retained_tops, top_index);
            omitted.push(item.rel_name_of(&item.name));
            continue;
        }
        if !resolve_kind(fs, &mut item)? {
            let entry = item.into_entry(fs, false);
            if entry.export.is_some() {
                retain_top(&mut retained_tops, top_index);
            }
            // A top-level item containing an item converted when written out must not have its
            // source deleted by an external MOVE (#1874). The same index comes here whether the
            // top-level item itself is the conversion target or one is mixed in underneath it.
            out.push(entry);
            continue;
        }
        // For a directory, emit the descriptor first and then push what is underneath (the drop
        // target creates the directory first).
        let dir_path = item.path.clone();
        let dir_rel = item.rel_name_of(&item.name);
        out.push(item.into_entry(fs, true));

        let mut sink = VecSink::default();
        fs.list_directory(&dir_path, &mut sink, Some(cancel))?;
        let base = stack.len();
        for child in sink.items {
            // The `..` entry of the enumeration itself is not an item. A `.` / `..` that comes as an
            // ordinary item (an archive provider keeps `x/../y` as a folder named `..`) is caught
            // by the name check at the top of the loop (#3211) — it is not descended, and unlike
            // this entry it holds real items that are not carried, so its top-level item keeps its
            // source.
            if child.file_type == FileType::ParentDir {
                continue;
            }
            // Do not descend into a link (junction / symbolic link) (#1535).
            //
            // The FS that comes here is non-local (a local one is branched to the `CF_HDROP` route
            // by `is_same_filesystem`), but **another instance that reads a local entity** slips
            // through. `SearchFileSystem` delegates the enumeration of search result items straight
            // to the base FS, so dragging a folder out of local search results lets the enumeration
            // result of `LocalFileSystem` flow in as is. The local FS returns a directory junction
            // as `FileType::Directory` + an attribute bit, so `resolve_kind` returns true, and
            // following a junction that points to its own ancestor (e.g.
            // `C:\Users\<user>\Application Data`) makes this stack deepen without limit. The only
            // brake is the accident of `MAX_PATH` (42 levels as measured in #1516).
            //
            // **Look at both the attribute bit and the domain kind.** Only the local FS sets
            // `FILE_ATTRIBUTE_REPARSE_POINT`, and SFTP / FTP return a link as `FileType::Symlink` +
            // `attributes = 0`. Looking only at the attribute lets an SFTP link slip through, and
            // `resolve_kind` returns the `Directory` it leads to via `get_item` (`stat`) and
            // descends as is, so at this entry point **what actually works is the kind side**.
            // Conversely, a local junction is `FileType::Directory`, so it is stopped only by the
            // attribute side. With only one of them, a hole remains.
            //
            // Even where it can be followed, it must not be descended: the real entity at the link
            // target would be transferred twice (the same rule as #1516 / duplicate_finder /
            // folder_sync). Dropping the descriptor altogether, rather than emitting it as an
            // "empty folder" or a "file", is the same too: the former leaves a junk folder at the
            // destination, and in the latter `GetData(CFSTR_FILECONTENTS)` fails by `open_read` on
            // a directory.
            //
            // The fact of omission is recorded to the top-level item it came from and returned.
            // Without conveying this, the top-level item would be deleted when the external MOVE
            // completes, and a link that was not created at the destination would be silently lost
            // (read by `post_move_delete_if_needed`; the same as `skipped_descendant` of
            // `copy_one_item`).
            //
            // A tag whose contents can be read transparently (deduplication, etc.) is a real
            // entity, so it is carried (#2402).
            if child.file_type == FileType::Symlink || child.is_opaque_reparse_point() {
                retain_top(&mut retained_tops, top_index);
                continue;
            }
            stack.push(Pending {
                item: SourceItem::new(child, dir_rel.clone()),
                top_index,
            });
        }
        // Reverse just what was pushed, to restore the pop order to the enumeration order.
        stack[base..].reverse();
    }
    retained_tops.sort_unstable();
    Ok(Collected {
        entries: out,
        retained_tops,
        omitted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{FileItem, ListingSink};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    /// The tree the test FS returns. `path` → the items directly under it (name, kind returned by
    /// the enumeration, size).
    type Tree = Vec<(&'static str, Vec<(&'static str, FileType, u64)>)>;

    /// The resolution result `get_item` (stat) returns. `path` → (kind of what it leads to, size).
    type Stats = Vec<(&'static str, FileType, u64)>;

    /// An FS that counts the enumerations and stats, honors cancellation, and can be given an
    /// arbitrary slowness.
    ///
    /// The common `MockFileSystem` is not used because it lacks the 3 observation points this test
    /// wants to see: it ignores the `cancel` token, it does not record `get_item` calls, and it
    /// cannot slow down the enumeration.
    ///
    /// `get_item` on a path not in `stats` panics. The point of #1521 is "do not fire stat at an
    /// item whose kind is already decided", so firing one turns it red.
    struct CountingFs {
        tree: Tree,
        stats: Stats,
        list_calls: AtomicUsize,
        stat_calls: AtomicUsize,
        /// The simulated slowness per enumeration.
        delay: Duration,
        /// Name → reparse tag. A matching child is returned with the `REPARSE_POINT | ARCHIVE`
        /// attributes and that tag.
        tags: Vec<(&'static str, u32)>,
    }

    impl CountingFs {
        fn new(tree: Tree) -> Arc<Self> {
            Self::build(tree, Vec::new(), Duration::ZERO)
        }

        fn with_stats(tree: Tree, stats: Stats) -> Arc<Self> {
            Self::build(tree, stats, Duration::ZERO)
        }

        fn with_tags(tree: Tree, tags: Vec<(&'static str, u32)>) -> Arc<Self> {
            Arc::new(Self {
                tree,
                stats: Vec::new(),
                list_calls: AtomicUsize::new(0),
                stat_calls: AtomicUsize::new(0),
                delay: Duration::ZERO,
                tags,
            })
        }

        fn slow(tree: Tree, delay: Duration) -> Arc<Self> {
            Self::build(tree, Vec::new(), delay)
        }

        fn build(tree: Tree, stats: Stats, delay: Duration) -> Arc<Self> {
            Arc::new(Self {
                tree,
                stats,
                list_calls: AtomicUsize::new(0),
                stat_calls: AtomicUsize::new(0),
                delay,
                tags: Vec::new(),
            })
        }
    }

    impl FileSystem for CountingFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            self.list_calls.fetch_add(1, Ordering::SeqCst);
            // Simulates a slow FS. It is also an observation point for fine-grained cancellation
            // (as with a real FS, it looks at the token while waiting and bails out).
            let deadline = std::time::Instant::now() + self.delay;
            loop {
                if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                    return Err(AppError::OperationCancelled);
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let key = path.to_string_lossy().to_string();
            let Some((_, children)) = self.tree.iter().find(|(p, _)| *p == key) else {
                return Err(AppError::PathNotFound(key));
            };
            let items = children
                .iter()
                .map(|(name, file_type, size)| {
                    let tag = self.tags.iter().find(|(n, _)| n == name).map(|(_, t)| *t);
                    let item = FileItem::new(
                        (*name).to_string(),
                        PathBuf::from(format!("{key}/{name}")),
                        *file_type,
                        *size,
                        None,
                        if tag.is_some() { 0x420 } else { 0 },
                    );
                    match tag {
                        Some(tag) => item.with_reparse_tag(tag),
                        None => item,
                    }
                })
                .collect();
            sink.push_batch(items);
            Ok(())
        }

        fn exists(&self, path: &Path) -> bool {
            let key = path.to_string_lossy().to_string();
            self.tree.iter().any(|(p, _)| *p == key)
        }

        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }

        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            self.stat_calls.fetch_add(1, Ordering::SeqCst);
            let key = path.to_string_lossy().to_string();
            let (_, file_type, size) = self
                .stats
                .iter()
                .find(|(p, _, _)| *p == key)
                .unwrap_or_else(|| {
                    panic!("#1521: stat fired at an item whose kind is already decided: {key}")
                });
            Ok(FileItem::new(
                key.clone(),
                PathBuf::from(&key),
                *file_type,
                *size,
                None,
                0,
            ))
        }
    }

    fn dir(name: &str, path: &str) -> SourceItem {
        SourceItem {
            path: PathBuf::from(path),
            rel_dir: String::new(),
            name: name.to_string(),
            size: 0,
            file_type: FileType::Directory,
            subkind: None,
        }
    }

    fn file(name: &str, path: &str, size: u64) -> SourceItem {
        SourceItem {
            path: PathBuf::from(path),
            rel_dir: String::new(),
            name: name.to_string(),
            size,
            file_type: FileType::File,
            subkind: None,
        }
    }

    fn link(name: &str, path: &str, size: u64) -> SourceItem {
        SourceItem {
            path: PathBuf::from(path),
            rel_dir: String::new(),
            name: name.to_string(),
            size,
            file_type: FileType::Symlink,
            subkind: None,
        }
    }

    fn names(out: &Collected) -> Vec<String> {
        out.entries.iter().map(|e| e.rel_name.clone()).collect()
    }

    /// A selection of files only performs neither enumeration nor stat (the most frequent case of
    /// #1521).
    #[test]
    fn files_only_selection_performs_no_io() {
        let fs = CountingFs::new(vec![]);
        let top = vec![
            file("a.txt", "x://a.txt", 10),
            file("b.txt", "x://b.txt", 20),
        ];
        let out = collect_entries(fs.as_ref(), &top, &AtomicBool::new(false)).unwrap();
        assert_eq!(names(&out), vec!["a.txt", "b.txt"]);
        assert_eq!(
            fs.list_calls.load(Ordering::SeqCst),
            0,
            "files only means 0 round trips"
        );
        assert_eq!(fs.stat_calls.load(Ordering::SeqCst), 0);
    }

    /// A folder is flattened in the order "descriptor → what is underneath", and the relative names
    /// are joined with backslashes.
    #[test]
    fn directory_is_flattened_pre_order_with_relative_names() {
        let fs = CountingFs::new(vec![
            (
                "x://d",
                vec![
                    ("sub", FileType::Directory, 0),
                    ("f.txt", FileType::File, 7),
                ],
            ),
            ("x://d/sub", vec![("deep.bin", FileType::File, 3)]),
        ]);
        let top = vec![dir("d", "x://d")];
        let out = collect_entries(fs.as_ref(), &top, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            names(&out),
            vec!["d", "d\\sub", "d\\sub\\deep.bin", "d\\f.txt"],
            "the directory descriptor comes before what is underneath"
        );
        assert_eq!(
            out.entries[2].size,
            Some(3),
            "the size uses the enumeration result as is"
        );
        assert!(out.entries[1].is_dir);
        assert_eq!(
            fs.list_calls.load(Ordering::SeqCst),
            2,
            "enumerations equal the number of folders (no per-child stat)"
        );
        assert_eq!(fs.stat_calls.load(Ordering::SeqCst), 0);
    }

    /// A `..` mixed into the enumeration is not descended again. It is dropped by name **even if
    /// the kind is `Directory`** (so that it does not go back to the parent and never end even if
    /// there is an FS that does not attach `ParentDir`).
    #[test]
    fn parent_dir_entry_is_skipped() {
        let fs = CountingFs::new(vec![(
            "x://d",
            vec![("..", FileType::Directory, 0), ("f.txt", FileType::File, 1)],
        )]);
        let out =
            collect_entries(fs.as_ref(), &[dir("d", "x://d")], &AtomicBool::new(false)).unwrap();
        assert_eq!(names(&out), vec!["d", "d\\f.txt"]);
    }

    /// A name that would not stay one segment of the dropped path (`..\..\x`, `a/b`, `C:x`) is left
    /// out of the descriptors, at the top level and underneath (#3211), and its top-level item keeps
    /// its source on an external MOVE — the item was not carried.
    #[test]
    fn names_that_would_leave_the_drop_folder_are_left_out() {
        let fs = CountingFs::new(vec![(
            "x://d",
            vec![
                ("..\\..\\evil.bat", FileType::File, 1),
                ("a/b.txt", FileType::File, 1),
                ("C:evil.txt", FileType::File, 1),
                ("f.txt", FileType::File, 1),
            ],
        )]);
        let top = vec![
            dir("d", "x://d"),
            file("ok.txt", "x://ok.txt", 1),
            file("..\\top.bat", "x://top", 1),
        ];
        let out = collect_entries(fs.as_ref(), &top, &AtomicBool::new(false)).unwrap();
        assert_eq!(names(&out), vec!["d", "d\\f.txt", "ok.txt"]);
        assert_eq!(out.retained_tops, vec![0, 2]);
        // What was left out is reported to the caller, by its location within the drag and in the
        // order met, so the user can be told (#3235).
        assert_eq!(
            out.omitted,
            vec![
                "d\\..\\..\\evil.bat",
                "d\\a/b.txt",
                "d\\C:evil.txt",
                "..\\top.bat",
            ]
        );
    }

    /// A selection of files only is collected on the spot through **the same name check** as a
    /// selection with folders (#3235). The files-only route used to build the descriptors itself
    /// and put `..\top.bat` into `cFileName` as is. It still makes no round trip: `CountingFs`
    /// panics on a `get_item` it has no answer for, and counts the listings.
    #[test]
    fn a_files_only_selection_goes_through_the_same_name_check() {
        let fs = CountingFs::new(vec![]);
        let set = EntrySet::collect_now(
            fs.as_ref(),
            vec![
                file("ok.txt", "x://ok.txt", 1),
                file("..\\top.bat", "x://top", 1),
            ],
            None,
        );
        assert!(!set.is_pending());
        let out = set.wait().expect("collected");
        assert_eq!(names(&out), vec!["ok.txt"]);
        assert_eq!(out.retained_tops, vec![1]);
        assert_eq!(out.omitted, vec!["..\\top.bat"]);
        assert_eq!(fs.list_calls.load(Ordering::SeqCst), 0);
        assert_eq!(fs.stat_calls.load(Ordering::SeqCst), 0);
    }

    /// A collection with ordinary names reports nothing left out, and neither does an omitted link
    /// (#1535): that one is left out by design, not because of its name.
    #[test]
    fn ordinary_names_and_omitted_links_are_not_reported() {
        let fs = CountingFs::new(vec![(
            "x://d",
            vec![("f.txt", FileType::File, 1), ("ln", FileType::Symlink, 0)],
        )]);
        let out =
            collect_entries(fs.as_ref(), &[dir("d", "x://d")], &AtomicBool::new(false)).unwrap();
        assert_eq!(names(&out), vec!["d", "d\\f.txt"]);
        assert!(out.omitted.is_empty(), "{:?}", out.omitted);
    }

    /// **A link underneath is not descended** (#1535). SFTP / FTP return a link as
    /// `FileType::Symlink` + `attributes = 0`, so a guard that looks only at the attribute bit lets
    /// it slip through, and `resolve_kind` returns the `Directory` it leads to via `stat` and
    /// descends (it would never end for a link pointing to an ancestor).
    ///
    /// `CountingFs` panics on `get_item` for a path not in `stats`, so "was stat fired before
    /// rejecting?" is also pinned here (it turns red if it was).
    #[test]
    fn symlink_child_is_not_descended() {
        let fs = CountingFs::new(vec![(
            "x://d",
            vec![("link", FileType::Symlink, 0), ("f.txt", FileType::File, 1)],
        )]);
        let out =
            collect_entries(fs.as_ref(), &[dir("d", "x://d")], &AtomicBool::new(false)).unwrap();
        assert_eq!(
            names(&out),
            vec!["d", "d\\f.txt"],
            "the link is not put in the descriptors"
        );
        assert_eq!(
            fs.list_calls.load(Ordering::SeqCst),
            1,
            "what is under the link is not enumerated"
        );
        assert_eq!(
            fs.stat_calls.load(Ordering::SeqCst),
            0,
            "no stat before rejecting"
        );
    }

    /// A child with a tag whose contents can be read transparently (deduplication) goes into the
    /// descriptors as a real entity and does not put the top-level item in `retained_tops`. A child
    /// with an unreadable tag (AF_UNIX) is dropped and attributed as before (#2402).
    ///
    /// Fails when: the collection's decision is changed back to `is_reparse_point()`.
    #[test]
    fn a_dedup_child_is_collected_but_an_unreadable_tag_is_not() {
        let fs = CountingFs::with_tags(
            vec![(
                "x://d",
                vec![
                    ("dedup.bin", FileType::File, 4),
                    ("sock", FileType::File, 0),
                    ("f.txt", FileType::File, 1),
                ],
            )],
            vec![("dedup.bin", 0x8000_0013), ("sock", 0x8000_0023)],
        );
        let out =
            collect_entries(fs.as_ref(), &[dir("d", "x://d")], &AtomicBool::new(false)).unwrap();
        let mut got = names(&out);
        got.sort();
        assert_eq!(got, vec!["d", "d\\dedup.bin", "d\\f.txt"]);
        assert_eq!(
            out.retained_tops,
            vec![0],
            "AF_UNIX was dropped, so the top-level item is kept"
        );

        let only_dedup = CountingFs::with_tags(
            vec![("x://d", vec![("dedup.bin", FileType::File, 4)])],
            vec![("dedup.bin", 0x8000_0013)],
        );
        let out = collect_entries(
            only_dedup.as_ref(),
            &[dir("d", "x://d")],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(names(&out), vec!["d", "d\\dedup.bin"]);
        assert!(
            out.retained_tops.is_empty(),
            "a deduplicated child is carried, so it does not stop deleting the source"
        );
    }

    /// **A symbolic link is followed with stat before its kind is decided.** The SFTP enumeration
    /// returns the link itself, like `lstat`, so deciding "file" from the enumerated kind alone
    /// would stop everything under a link to a folder from being handed over (the old
    /// implementation fired `get_item` for every item and so saw the followed side).
    ///
    /// This holds only for a **top-level item (`top`)**. It is the case where the user selected and
    /// grabbed the link itself, so it is descended one level. A link underneath is dropped as in
    /// `symlink_child_is_not_descended`.
    #[test]
    fn symlink_to_directory_is_resolved_and_descended() {
        let fs = CountingFs::with_stats(
            vec![("x://link", vec![("f.txt", FileType::File, 5)])],
            vec![("x://link", FileType::Directory, 0)],
        );
        let out = collect_entries(
            fs.as_ref(),
            &[link("link", "x://link", 0)],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(names(&out), vec!["link", "link\\f.txt"]);
        assert!(
            out.entries[0].is_dir,
            "if what it leads to is a folder, the descriptor is a folder too"
        );
        assert_eq!(
            fs.stat_calls.load(Ordering::SeqCst),
            1,
            "only the one ambiguous item"
        );
    }

    /// A link to a file puts the size of what it leads to in the descriptor (neither progress nor
    /// the transfer amount would match with the apparent size of the link itself).
    #[test]
    fn symlink_to_file_takes_the_resolved_size() {
        let fs = CountingFs::with_stats(vec![], vec![("x://link", FileType::File, 4096)]);
        let out = collect_entries(
            fs.as_ref(),
            &[link("link", "x://link", 0)],
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(!out.entries[0].is_dir);
        assert_eq!(out.entries[0].size, Some(4096));
    }

    /// If the enumeration fails, the whole collection fails (a partial descriptor is not handed to
    /// the outside).
    #[test]
    fn listing_failure_fails_the_whole_collection() {
        let fs = CountingFs::new(vec![]);
        let err = collect_entries(
            fs.as_ref(),
            &[dir("d", "x://missing")],
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(matches!(err, AppError::PathNotFound(_)));
    }

    /// A set cancel is passed to the enumeration, and the collection bails out with
    /// `OperationCancelled`.
    #[test]
    fn cancel_stops_the_collection() {
        let fs = CountingFs::new(vec![("x://d", vec![("f.txt", FileType::File, 1)])]);
        let cancel = AtomicBool::new(true);
        let err = collect_entries(fs.as_ref(), &[dir("d", "x://d")], &cancel).unwrap_err();
        assert!(matches!(err, AppError::OperationCancelled));
        assert_eq!(
            fs.list_calls.load(Ordering::SeqCst),
            0,
            "if set, it bails out before entering the enumeration"
        );
    }

    /// `ready` returns the result without waiting (the route for a selection of files only).
    #[test]
    fn ready_set_is_not_pending() {
        let set = EntrySet::ready(vec![VirtualEntry {
            path: PathBuf::from("x://a.txt"),
            rel_name: "a.txt".to_string(),
            size: Some(1),
            is_dir: false,
            export: None,
        }]);
        assert!(!set.is_pending());
        assert!(!set.is_empty());
        assert_eq!(set.wait().map(|c| c.entries.len()), Some(1));
    }

    /// `spawn` **does not wait on the spot**. Even with a slow FS the call returns immediately and
    /// the result is received with `wait`. A synchronous implementation would take 300ms at the
    /// time of `spawn`, so this pins that "it does not enumerate on the UI thread" (the same kind
    /// of test as #1192 / #1198).
    #[test]
    fn spawn_returns_before_the_slow_listing_finishes() {
        let fs = CountingFs::slow(
            vec![("x://d", vec![("f.txt", FileType::File, 1)])],
            Duration::from_millis(300),
        );
        let started = std::time::Instant::now();
        let set = EntrySet::spawn(fs.clone(), vec![dir("d", "x://d")], None);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(200),
            "spawn is waiting for the enumeration to complete ({elapsed:?})"
        );
        let entries = set.wait().expect("collection succeeds");
        assert_eq!(names(&entries), vec!["d", "d\\f.txt"]);
    }

    /// A `cancel` during collection releases the waiters, and the result becomes `None`.
    #[test]
    fn cancel_while_pending_releases_waiters() {
        let fs = CountingFs::slow(
            vec![("x://d", vec![("f.txt", FileType::File, 1)])],
            Duration::from_secs(30),
        );
        let set = EntrySet::spawn(fs, vec![dir("d", "x://d")], None);
        set.cancel();
        assert!(set.wait().is_none(), "cancellation settles with no result");
    }

    /// A failed collection also always releases `wait` (it is not left behind as `Pending`).
    #[test]
    fn failed_collection_releases_waiters() {
        let fs = CountingFs::new(vec![]);
        let set = EntrySet::spawn(fs, vec![dir("d", "x://missing")], None);
        assert!(set.wait().is_none());
        assert!(!set.is_pending());
    }

    // ─── Items converted when written out (#1874) ─────────────────────────────

    use crate::domain::file_system::{ExportPlan, ExportableFileSystem};
    use crate::domain::google_export::{DocumentFormat, GoogleExportFormats, GoogleNativeKind};

    /// One child the enumeration returns: `(name, kind, size, subkind)`.
    type Child = (&'static str, FileType, u64, Option<ItemSubkind>);

    /// A source equivalent to Google Drive. Native formats carry a subkind, and a conversion plan
    /// is returned.
    struct DriveFs {
        /// `(path, the children directly under it)`.
        tree: Vec<(&'static str, Vec<Child>)>,
        /// The choice of export formats (#1885). In the real implementation it corresponds to the
        /// value read from `ExportFormatCell`.
        formats: GoogleExportFormats,
    }

    impl FileSystem for DriveFs {
        fn list_directory(
            &self,
            path: &Path,
            sink: &mut dyn ListingSink,
            _cancel: Option<&AtomicBool>,
        ) -> Result<(), AppError> {
            let key = path.to_string_lossy().to_string();
            let Some((_, children)) = self.tree.iter().find(|(p, _)| *p == key) else {
                return Err(AppError::PathNotFound(key));
            };
            let items = children
                .iter()
                .map(|(name, file_type, size, subkind)| {
                    FileItem::new(
                        (*name).to_string(),
                        PathBuf::from(format!("{key}/{name}")),
                        *file_type,
                        *size,
                        None,
                        0,
                    )
                    .with_subkind(*subkind)
                })
                .collect();
            sink.push_batch(items);
            Ok(())
        }
        fn exists(&self, _path: &Path) -> bool {
            true
        }
        fn list_drives(&self) -> Result<Vec<String>, AppError> {
            Ok(Vec::new())
        }
        fn get_item(&self, path: &Path) -> Result<FileItem, AppError> {
            panic!("#1521: stat fired at an item whose kind is already decided: {path:?}")
        }
        fn as_exportable(&self) -> Option<&dyn ExportableFileSystem> {
            Some(self)
        }
    }

    impl ExportableFileSystem for DriveFs {
        fn export_plan(&self, name: &str, subkind: Option<ItemSubkind>) -> Option<ExportPlan> {
            match subkind {
                Some(ItemSubkind::GoogleNative(kind)) => Some(kind.plan(name, self.formats)),
                _ => None,
            }
        }
        fn open_export(
            &self,
            _path: &Path,
            _plan: &ExportPlan,
            _cancelled: &dyn Fn() -> bool,
        ) -> Result<(Box<dyn std::io::Read + Send>, Option<u64>), AppError> {
            unreachable!("the body is not opened when collecting descriptors")
        }
    }

    fn native(name: &'static str, kind: GoogleNativeKind) -> SourceItem {
        SourceItem {
            path: PathBuf::from(format!("gdrive://{name}")),
            rel_dir: String::new(),
            name: name.to_string(),
            // The list's `size` is not the amount of body bytes (#1874). It must not be carried
            // into the descriptor.
            size: 25_403,
            file_type: FileType::File,
            subkind: Some(ItemSubkind::GoogleNative(kind)),
        }
    }

    /// **The descriptor advertises the name after export, and the size becomes "unknown"**
    /// (#1874).
    ///
    /// If the name did not change, Explorer would create a file with no extension and could not
    /// open it. If the size were advertised as the list's value, a total off by about 119 times
    /// from the real byte count would be handed to the drop target.
    #[test]
    fn a_native_item_is_advertised_under_its_exported_name_with_an_unknown_size() {
        let fs = DriveFs {
            tree: Vec::new(),
            formats: GoogleExportFormats::default(),
        };
        let top = vec![native("メモ", GoogleNativeKind::Document)];
        let out = collect_entries(&fs, &top, &AtomicBool::new(false)).unwrap();

        assert_eq!(names(&out), vec!["メモ.docx"]);
        assert_eq!(
            out.entries[0].size, None,
            "the list's size must not be carried into the descriptor"
        );
        assert_eq!(
            out.entries[0].export.as_ref().map(|p| p.mime_type),
            Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
            "the format used when the body is requested is carried from the same decision as the descriptor"
        );
    }

    /// **Even underneath, the location stays as it is and only the name changes** (#1874).
    ///
    /// If the relative display name were held as one string and the tail replaced, it would search
    /// for `メモ` in `d\メモ`, and break when the same spelling appears in the location. This pins
    /// that the form of holding the location and the name separately is kept.
    #[test]
    fn a_native_child_keeps_its_location_and_changes_only_its_name() {
        let fs = DriveFs {
            tree: vec![(
                "gdrive://d",
                vec![
                    (
                        "メモ",
                        FileType::File,
                        25_403,
                        Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document)),
                    ),
                    ("写真.jpg", FileType::File, 12, None),
                ],
            )],
            formats: GoogleExportFormats::default(),
        };
        let top = vec![SourceItem {
            path: PathBuf::from("gdrive://d"),
            rel_dir: String::new(),
            name: "d".to_string(),
            size: 0,
            file_type: FileType::Directory,
            subkind: None,
        }];
        let out = collect_entries(&fs, &top, &AtomicBool::new(false)).unwrap();

        assert_eq!(names(&out), vec!["d", "d\\メモ.docx", "d\\写真.jpg"]);
        assert_eq!(
            out.entries[2].size,
            Some(12),
            "the size of an item carried as is stays as advertised"
        );
    }

    /// **A folder is never a conversion target** (#1874).
    ///
    /// A subkind is never put on a folder, but with an implementation that fires `export_plan` at
    /// directories too, an extension would sprout on the folder name the moment the FS side starts
    /// putting a kind on it in the future.
    #[test]
    fn a_directory_is_never_converted() {
        let fs = DriveFs {
            tree: vec![("gdrive://d", Vec::new())],
            formats: GoogleExportFormats::default(),
        };
        let top = vec![SourceItem {
            path: PathBuf::from("gdrive://d"),
            rel_dir: String::new(),
            name: "d".to_string(),
            size: 0,
            file_type: FileType::Directory,
            // Simulates the case where the FS put one on by mistake.
            subkind: Some(ItemSubkind::GoogleNative(GoogleNativeKind::Document)),
        }];
        let out = collect_entries(&fs, &top, &AtomicBool::new(false)).unwrap();

        assert_eq!(
            names(&out),
            vec!["d"],
            "do not add an extension to a folder name"
        );
        assert!(out.entries[0].export.is_none());
    }

    /// **The configured format also takes effect in the descriptor of the external D&D** (#1885).
    ///
    /// Copy (`copy_one_item`) and the external D&D are two routes that pass through export, with
    /// separate decision points (the same form as the deletion decision point that was closed on
    /// only one side in the review P1 of #1874). With wiring that works for only one of them, it
    /// would be "PDF when copied, but docx when dragged outside".
    ///
    /// It looks at **both** the advertised name and the requested format. Looking only at the name
    /// lets an implementation slip through that has the extension `.pdf` but fires docx when the
    /// body is requested.
    #[test]
    fn the_configured_format_reaches_the_drag_and_drop_descriptor() {
        let fs = DriveFs {
            tree: Vec::new(),
            formats: GoogleExportFormats {
                document: DocumentFormat::Pdf,
                ..GoogleExportFormats::default()
            },
        };
        let top = vec![native("メモ", GoogleNativeKind::Document)];
        let out = collect_entries(&fs, &top, &AtomicBool::new(false)).unwrap();

        assert_eq!(names(&out), vec!["メモ.pdf"]);
        assert_eq!(
            out.entries[0].export.as_ref().map(|p| p.mime_type),
            Some("application/pdf"),
            "the descriptor's name and the requested format come from the same choice"
        );
    }
}
