# Directory Watching (Automatic Refresh)

The design of the mechanism that detects external file system changes to the displayed folder and automatically refreshes the list view / tree view.

> [!IMPORTANT]
> Whether something can be watched is decided by `FileSystem::as_watchable()` (a capability, #693). Currently only the
> local FS responds to it, and only a local directory that actually exists (`VirtualPath::Physical` with an absolute path) can be watched.
> Virtual file systems such as cloud / archive / shell namespace return the default `None`, so they are not watched,
> and the watch is released when the display switches to a non-local path.

---

## 1. Watch capability abstraction (#693)

`src/domain/watcher.rs`. A receptacle that carves out the ability to "watch a folder for external changes" as an optional implementation per FS.
The presentation layer does not depend directly on the Win32 watch implementation; it attaches watches through this abstraction.

```rust
// src/domain/file_system.rs — the default is None (cannot be watched). Only the local FS returns Some.
fn as_watchable(&self) -> Option<&dyn WatchableFileSystem> { None }

// src/domain/watcher.rs
pub trait WatchableFileSystem: Send + Sync {
    fn watch(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError>;

    /// A recursive watch (the equivalent of `bWatchSubtree`) (#2250). The contract is the same as `watch`; only the names in `events` become
    /// paths relative to the watch root. The default is `Err(AppError::Unsupported)`.
    fn watch_subtree(
        &self,
        path: &Path,
        on_change: Box<dyn Fn() + Send + 'static>,
        events: Option<Arc<Mutex<Vec<FsEvent>>>>,
        debounce: Duration,
    ) -> Result<Box<dyn DirectoryWatch>, AppError> { Err(AppError::Unsupported) }
}

/// A running watch handle. `Drop` requests a stop, and the cleanup is completed in the background (non-blocking, #1214).
pub trait DirectoryWatch: Send {
    /// An observation point that waits until the watch is actually in place (arming complete) (#1155).
    fn wait_until_armed(&self, timeout: Duration) -> bool;

    /// Whether the watch is still running (#2250). The default is `true` (for implementations that have no way of stopping).
    fn is_alive(&self) -> bool { true }
}
```

- `on_change`: A callback invoked when a change is detected (when the debounce expires). **It is the presentation side that
  builds the UI message**; the infrastructure layer does not know `WM_APP` (#685).
- `debounce`: The window for gathering additional changes after a change is detected (#1375). It is **handed over completely per watch**, and
  changing it later means re-attaching the watch (re-attaching on a settings change is the caller's responsibility). The default and the clamp are in
  [5. Tuning](#5-tuning-pause-debounce-threshold-exclusion).
- `events`: When `Some`, the changes are accumulated as a sequence of normalized [`FsEvent`](#22-watch-filter-and-events)s.
  When `None`, nothing is parsed and only `on_change` is called, and how that notification is used is up to the caller (currently the only user is
  the parent directory watch that detects the disappearance of the displayed folder itself, #552, whose receiver uses it as a trigger for an existence check).
- `Err` is returned only when it is **known on the spot** that the watch cannot be started (an unsupported FS, resource exhaustion, etc.).
  The caller falls back to having no watch.
- `watch_subtree` (#2250): A recursive watch. The contract is the same as `watch`, and only the names carried by `events` become
  **paths relative to the watch root** (separated by `\`). The default is `Err(AppError::Unsupported)`, and only the local implementation responds. It is used
  to follow the search result list ([4.4](#44-following-the-search-result-list-2250)).
- `is_alive` (#2250): Returns whether the watch is still running. When the watched folder itself disappears, the local implementation
  folds up the watch and ends (#572). For the displayed folder this is not a problem because the pane moves to an ancestor (#552), but the
  origin of a search has no such mechanism, and the guard "do not re-attach if the origin is the same" would keep holding a stopped watch. The
  re-attachment decision looks at liveness here and re-attaches if it has stopped. The default is `true`.
- **`watch()` does not block (#1214).** Its only caller is the UI thread, and on a network drive
  opening the handle can fail to return for tens of seconds, so the implementation moves the time-consuming procedure onto a background thread.
  A failure to open the target (a path that does not exist or is inaccessible) appears not as an `Err` but as a `false` from `wait_until_armed()`
  (and as no events arriving). This failure is not observed by the caller, and the guard "do not re-attach for the same path" prevents re-attachment, so recovery from a transient failure (retries, etc.) is the implementation's responsibility
  (for the local implementation, see [2.3 Opening the handle and retrying](#23-opening-the-handle-and-retrying)).
- `wait_until_armed`: The return of `watch()` guarantees only that "the procedure to start the watch has been entered". In a structure such as the local implementation
  in which another thread issues the watch request to the OS, a change made right after the return can fall before the request is issued and be missed.
  A caller that wants to close this window (currently the users are tests) waits for arming to complete before making changes. For details, see
  [2.5 The arming observation point](#25-the-arming-observation-point).

The only implementation at present is `LocalFileSystem` (`src/infrastructure/local_filesystem.rs`), and its `watch()` creates a
[`DirectoryWatcher`](#2-directorywatcher) and returns it as a `Box<dyn DirectoryWatch>`. In the future, the cloud can
plug in Microsoft Graph delta query / Dropbox longpoll+cursor / the Google Drive changes API as implementations of this trait.

---

## 2. DirectoryWatcher

`src/infrastructure/directory_watcher.rs`. The local implementation of the capability above, a component that watches a single directory.
**The default is non-recursive** (`subtree = false`), and only when following the search result list (#2250) does it watch
the whole subtree (`watch_subtree`).

```rust
pub struct DirectoryWatcher {
    stop_event: isize,            // a manual-reset event that tells the worker thread to stop
    thread: Option<JoinHandle<()>>,
    armed: ArmState,              // rendezvous for arming completion (Mutex<Option<bool>> + Condvar, #1155)
}

pub fn new(
    path: &Path,
    on_change: Box<dyn Fn() + Send + 'static>,
    events: Option<Arc<Mutex<Vec<FsEvent>>>>,
    debounce: Duration,
    subtree: bool,                // true sets bWatchSubtree = TRUE (recursive, #2250)
) -> windows::core::Result<Self>
```

`impl DirectoryWatch for DirectoryWatcher` connects it to the abstraction as a running handle. The UI-side identifier of which pane to refresh
is captured by the `on_change` closure, so the watcher side does not hold it.

### 2.1 Win32 APIs used

| API | Purpose |
| --- | --- |
| `CreateFileW` (`FILE_FLAG_BACKUP_SEMANTICS \| FILE_FLAG_OVERLAPPED`) | Opens the handle of the directory to watch (**on the worker thread side**, #1214) |
| `ReadDirectoryChangesW` | Continuously watches for changes with overlapped asynchronous I/O (`bWatchSubtree` is the `subtree` argument of `new`. The default is `FALSE`) |
| `CreateEventW` | A manual-reset event for stopping / auto-reset events for overlapped completion |
| `WaitForSingleObject` | Leaves the interval between open retries while waiting on the stop event (#1214) |
| `WaitForMultipleObjects` | Waits on the change notification event and the stop event |
| `GetOverlappedResult` | Gets the result and the byte count of the completed watch I/O |
| `CancelIoEx` | Aborts the pending I/O on stop |

### 2.2 Watch filter and events

It watches `FILE_NOTIFY_CHANGE_FILE_NAME` / `DIR_NAME` / `SIZE` / `LAST_WRITE` / `ATTRIBUTES`.
When `events` is passed, the watcher thread parses `FILE_NOTIFY_INFORMATION` and converts it to a sequence of normalized
`FsEvent`s (`src/domain/watcher.rs`) that carry the **base name** directly under the watch root:

```rust
pub enum FsEvent {
    Added(String),
    Removed(String),
    Modified(String),                                  // a change of size / timestamp / attributes
    Renamed { old_name: String, new_name: String },    // pairs OLD/NEW
    Overflow,                                          // buffer overflow → full re-listing
}
```

The OLD/NEW of a rename is paired on the watcher thread side before notification. An OLD for which no NEW arrives within the debounce window is
finalized as a deletion.

The names are data from the watched file system, not trusted paths: over a network share they come from the server (#3224). Each of the three
receivers (the list, the tree and the live search) passes the batch it drains through `contain_events` (`src/domain/watcher.rs`) before it stats or
joins a name. A name that would point outside the watch root (absolute, UNC, drive-relative `C:x`, a `.` / `..` / empty segment, `/` or `:`;
for a non-recursive watch also any `\`) is replaced with `Overflow`, so the folder is listed again instead (#3284).

The receive buffer is 4 KiB for non-recursive and 64 KiB for recursive (`subtree = true`). The recursive one picks up changes of the whole subtree, so it is enlarged
to avoid missed events (`Overflow` → full re-listing), but `ReadDirectoryChangesW` over a network share fails with `ERROR_INVALID_PARAMETER` for a buffer length above
64 KiB, so that upper limit is not exceeded.

### 2.3 Opening the handle and retrying

The handle (`CreateFileW`) of the directory to watch is **opened by the worker thread, not by the thread that called `new()`**.
On a network drive, opening can fail to return for ten-odd to tens of seconds (the same root as the measurement in #1198), and
opening on the calling thread = the UI thread would freeze the UI right after navigation, tab switching or tree expansion.
`new()` returns after only the wide-string conversion, creating the stop event and starting the thread, and does not touch the file system.

When opening is impossible (a path that does not exist or is inaccessible), no error is returned either, and the worker **keeps retrying the open at
a fixed interval (`REOPEN_RETRY_MS` = 2 seconds) while waiting on the stop event**. In the synchronous-open days there was a recovery route:
`Err` → the caller falls back to having no watch → retry at every refresh. With the move to asynchronous, a
failure cannot be observed by the caller, and the guard "do not re-attach for the same path" prevents re-attachment. Recovery from a transient
network outage and the like is the job of this retry. The retry continues even for a path that can never be opened, but the lifetime of the watch
is managed by the caller, and it stops with the `Drop` on navigating away, collapsing, or deleting the pane.

### 2.4 Stopping

`Drop` calls `SetEvent` on the stop event and then **returns immediately on the calling thread without waiting for `join`** (#1214).
A dedicated reaper thread (`nf-dir-watch-reaper`) sees the reclaiming of the thread and the release of the handle through, from `join` to
the `CloseHandle` of the stop event. With a synchronous join, if the worker is blocked in open
(tens of seconds on a network drive) and is `Drop`ped by a re-attachment, the UI stall would merely move from "attaching" to "stopping the old watch".
The stop event is not made to be closed by the worker itself because, after a natural termination (deletion of the watched target, etc.) closes it, a
`Drop` would race to `SetEvent` on a handle value that has been reused. The directory / IO event handles
are still released by the worker itself, as before.

This stop is a "request", not synchronization with the work in progress. When the worker **observes the stop request**, it stops new
watch I/O and aborts and folds up the pending I/O with `CancelIoEx`:

- **A start that races between the request and the observation can occur.** If the worker is blocked inside `CreateFileW` at the time of the stop request,
  or races with the timeout of the retry wait, the completion of the open and the issuing of the watch request
  run before the stop is observed. The stop is also checked right after the open completes to avoid an unnecessary issue, but this is a reduction, not a guarantee,
  and I/O that has already been issued is folded up by the loop's observation of the stop → `CancelIoEx`.
- **`Drop` is not synchronized with an `on_change` callback in progress either.** A callback that has already started running may finish after `Drop`
  returns, and a notification (`AppMessage::FsChanged`, etc.) may arrive (even in the synchronous-join days, notifications already posted and
  not yet processed arrived in the same way). The receiver handles it by checking against the current state — because the presentation layer discards
  the old `events` buffer along with it when it swaps the watcher, a delayed notification harmlessly comes to nothing.
- **When the reaper thread cannot be created (resource exhaustion), the leak of one stop event is tolerated.** The worker has
  already had the stop event fired, so it releases the directory / IO handles by itself and ends. Falling back to a synchronous join here would bring back
  the UI stall above, so the leak is the option chosen.

> [!NOTE]
> When the watched directory itself is deleted / renamed and `GetOverlappedResult` returns an error, the watcher thread leaves
> the loop without reissuing the I/O. Reissuing would complete immediately with an error and starve `stop_event`, falling into a
> tight loop that keeps accumulating `Overflow` (and the `join()` of the reaper thread would also block forever) (#572). The own deletion / rename is
> detected by the [parent directory watch and the existence check timer](#3-lifecycle-and-re-attachment).

### 2.5 The arming observation point

`new()` returns at the point where it has started the worker thread, so a change made right after the return
falls before `ReadDirectoryChangesW` is issued and is missed. What closes this "window until the watch is in place" by waiting is
`wait_until_armed(timeout)`: the worker publishes the success or failure of the first issue exactly once to a `Mutex<Option<bool>>` +
`Condvar` and wakes the waiter (#1155).

- On a successful issue it is `true`. Changes made after that are subject to detection.
- Even on a failure of the **first attempt** to open the handle, a failure to create `io_event`, or a failure to issue, it always publishes `false`.
  This is so that the waiter does not stall until the timeout expires when the watch did not start.
- On a reissue (the second and later iterations of the loop) nothing is done because it has already been settled.
- A settled result is not overturned. After `false` is settled, the watch can still come up through the [open retry](#23-opening-the-handle-and-retrying),
  and from the outside that recovery appears as events starting to arrive.

> [!NOTE]
> The only users at present are the file watch tests (the #572 smoke test in `directory_watcher.rs`, the asynchrony / retry recovery test of #1214,
> and the end-to-end test of the `as_watchable()` route in `local_filesystem/tests.rs`).
> Previously a fixed 200 ms sleep was used to assume that the issue had completed, and under heavy load the #572 smoke test was "green while the verification condition
> did not hold", and the end-to-end test was "red from missing the creation event" (#1155).

---

## 3. Lifecycle and re-attachment

The re-attachment on navigation is done by `DirWatcherController::reattach_watcher()` in `window_state/dir_watcher_controller.rs`
(before the controller split of #889 it lived in `PaneController`):

- It switches the watch to the new path via `fs.as_watchable()` (the old watch is automatically `Drop`ped by assigning `None`)
- **The paths it wants to watch are screened first by [5. Tuning](#5-tuning-pause-debounce-threshold-exclusion).**
  If paused, matching an exclusion pattern, or having an item count at or above the threshold, it falls to `None`, and the watch is released through the same route as a
  non-local display. The screening is done **before** the same-path guard below, so a watch that is already attached also drops the moment the policy
  changes
- Navigation to the same path skips the re-attachment to avoid waste
- For non-local paths (cloud, etc.) and pseudo Physical paths (`onedrive-root://`, etc., `is_absolute()==false`), the
  watch is released. The self-deletion of these is picked up by another route, the
  [self-deletion on file systems without a watch](#411-self-deletion-on-file-systems-without-a-watch-1310)
- The deletion / rename of the displayed folder **itself** cannot be reported by its own watch, so a watch is also attached to the parent directory
  (#552, with `events = None`, a "something changed" notification only). This notification acts as the trigger for an existence check by `handle_self_deletion()`
  (what the differential application drains is only the `events` sequence of the self-watcher, and the parent's notification by itself does not
  cause a full re-listing). For a drive root and the like that has no parent, it falls back to having no parent watch
- When a pane is added / removed, `reattach_all_watchers()` re-maps the watch targets of all panes to their index

> [!NOTE]
> In addition to the single-folder watch of the list view, the tree view attaches a non-recursive watch for each expanded node
> (`reconcile_tree_watchers()` in `tree_controller.rs`). The targets are real local directories that are "on the visible tree and also expanded",
> and watches that become unnecessary through collapsing or moving to another root are stopped with `Drop`.

---

## 4. From change detection to UI update

### 4.1 Notification route

All `WM_APP` notifications are consolidated into a typed `AppMessage` plus the single dispatch `WM_APP_DISPATCH` (#685).
The watch rides this route too.

```text
Watch worker thread (infrastructure)
  Detects a change with ReadDirectoryChangesW
  → normalizes into FsEvent (including rename pairing)
  → pushes onto the events buffer (Arc<Mutex<Vec<FsEvent>>>)
  → when the 150 ms debounce window expires, calls on_change() once

on_change closure (presentation: created in dir_watcher_controller.rs)
  → post_app_message(hwnd, AppMessage::FsChanged { pane_index })
     * HWND is not Send, so it is captured as an isize and restored

UI thread (handle in main_window/app_messages.rs)
  Receives AppMessage::FsChanged { pane_index }
  → DirWatcherController::handle_self_deletion(...)  # checks the disappearance of the displayed folder itself
  → if it has not disappeared, DirWatcherController::apply_fs_events(state, hwnd, pane_index)
     # drains the events and goes as far as handing the names that need a stat to a background thread

Background thread (nf-fs-event-stat)
  → get_item for a whole batch with fs_event_stat::collect()
  → post_app_message(hwnd, AppMessage::FsEventsStatted { ... })

UI thread
  Receives AppMessage::FsEventsStatted
  → DirWatcherController::handle_fs_events_statted(...)  # applies the differences (the decision logic is here)
```

A large number of changes (bulk copy / delete, etc.) are combined into one notification by the debounce (150 ms by default, changeable in the settings, #1375).
The debounce is concentrated only on the watcher thread side.

The tree view's watch posts `AppMessage::TreeFsChanged` by the same mechanism, and `TreeController::handle_tree_fs_change()`
receives it.

Also, when a level above the parent is deleted wholesale, the watch itself does not get the notification, so
`DirWatcherController::check_panes_self_deletion()` is also run periodically from the existence check timer (`WM_TIMER`), and if the displayed folder has disappeared,
it navigates by falling back to the nearest existing ancestor (#552).

What to do about it can be chosen from two by a setting (`watch.on_folder_gone`, #1991). The default is the fallback to the ancestor above, and
`"close-tab"` closes the tab that was showing the folder (delegated to `tab_ops::close_tabs`). **What is chosen is only
the verb, and the decision stays shared**—for details, see [4.1.2](#412-choosing-how-to-wrap-up-1991).

### 4.1.1 Self-deletion on file systems without a watch (#1310)

Cloud (SharePoint / OneDrive / Google Drive / Dropbox / Box), connection file systems (SFTP / FTP / WebDAV / S3 / Seafile) and
archives have no watch, so neither of the two routes above—the parent directory watch and the existence check timer—works.
(The list after a write to a ZIP archive is reflected not by a watch but by re-listing all panes at the completion of the file operation job.)
**The decision and the ancestor search go through the same route (`AppMessage::FolderExistenceProbed`), and only the trigger differs.**

| | Local | File systems without a watch |
| --- | --- | --- |
| Means of decision | `path_presence()` (`GetFileAttributesW`) | `FileSystem::try_exists()` (#2164). `Ok(false)` is "definitely absent", and `Err` is sorted by `presence_from_app_error()` |
| Where it is triggered | `WM_TIMER` with a 1-second period | The completion of the listing (`handle_list_dir_complete`) — on the success of a re-listing (`Replace`), and when the listing of the displayed path fails as "definitely absent" |
| "Definitely absent" | `ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND` / `ERROR_INVALID_NAME` / `ERROR_INVALID_DRIVE` | `Ok(false)` of `try_exists`. For cloud and connection file systems, a mapping of `AppError::PathNotFound` (each FS derives it from an HTTP 404 or `NoSuchFile`. For Google Drive, also a 200 + `trashed: true` in the trash, #2165). For archives, the provider's `exists`; for `search://`, the base folder; for `tag://{id}`, the absence of the tag definition (#2164) |

The trigger is split by FS kind, but **the trigger in the right column (the listing failing as "definitely absent") itself is not gated
by FS**. The local FS now also returns `AppError::PathNotFound` (#1673. Before that,
the comparison of HRESULT was wrong and it fell only to `AppError::Io` = `Unknown`, so this trigger was effectively never
pulled for local paths), so if `handle_self_deletion` above did not fold it up, a local path comes here as well. When the ancestor search
reaches a drive root (`C:\`), `FindFirstFileW` cannot search the root and yields `Unknown`, so it
stops there—and so that the root is not read as `Missing` and passed over, the local FS's `get_item` does not
claim `PathNotFound` if `path.exists()` is true.

The reason it is not put on the periodic timer is that one decision is a round trip to the service. It would hit the API every second for as many
panes as there are, burning through the quota and rate limit. Conversely, triggering at the completion of the listing picks up the completion of a file operation (`refresh_ui_after_op` →
re-listing of all panes) and F5, and ordinary navigation (`Push`/`Back`/`Forward`) adds no round trip.

- **The success of a listing is no proof that "the folder is alive".** The listing of Google Drive is a query of the form `'{id}' in parents`, so
  **even a vanished parent ID returns 200 + an empty list**. A deleted folder lingering as an "empty folder" is the real-machine symptom of Issue #1310, and the decision needs
  the retrieval of the item's own metadata.
- **Places rooted in the shell namespace are not checked.** The Recycle Bin and the like (`shell://`) and the search results based on it (#1586). The existence check of `ShellFileSystem` succeeds only on a thread that has initialized COM, and the check worker does not initialize it. `try_exists` of `search://` delegates to the base, so the check looks as far as the base and excludes at the entrance (`is_rooted_in_shell_namespace`, #2164).
- **Do not act on an undecidable result.** An expired authentication or a communication failure is `PathPresence::Unknown` = on the "present" side. If
  `Unknown` is hit midway while going up the ancestors, it stops there and does nothing (it does not run up the hierarchy because of a transient failure).
- **The ancestor search stops at the root of the service.** The root (`gdrive://root`, etc.) and the section heading (`cloud://`) are determined from
  the config and the device enumeration, so they are made the destination without being checked. Even for flat-ID types (Google Drive / Box),
  the hierarchy is held by the `segments` of `VirtualPath`, so the ancestors can be derived from the path.
- **The archive root is also a ceiling, but it is checked before going there (#2174).** All the ancestors are checked with the single `fs` of the displayed pane,
  so the search cannot go beyond the jurisdiction of that FS. The one place where `VirtualPath::parent()` crosses an FS boundary is the archive root
  (`is_archive_root()`)—its parent is the location of the archive file (a physical folder, or for nesting a
  folder inside the parent archive), and if that is passed to the `try_exists` of the archive FS, the provider looks for it as an internal path inside the archive and answers "definitely absent",
  and the search runs all the way up to the drive root. On the other hand, unlike the root of a service, the archive file itself
  is deleted by file operations, so it is not made a destination without being checked. If the archive root is `Present`, go there; if it is `Missing`,
  there is no way to check above it, so it is put on the same side as `Unknown` and nothing is done. The provider's "the root (empty path) is
  `Ok(true)` without opening" (#1397 / #2127) is a contract of the listing side, not a ground for this never being reached.
- Both the decision and the ancestor search run on a background thread (`nf-folder-exists`), and the UI thread that receives the result
  checks by canonical URL whether the pane moved during the check before falling back.
- **A request that could not be triggered is not dropped.** The claim ticket (`folder_existence`) is keyed only by `pane_index`,
  so if the tab is switched in the same pane during a check, the `Replace` listing of the switch destination (the `refresh_pane` that `switch_tab`
  submits) cannot trigger a check. A local path with a periodic timer can pick it up again in the next second,
  but a file system without a watch has no next chance, and **that place can never be checked again**. A request that was turned away is
  remembered with `mark_pending` and picked up again at the one UI-thread point where the claim ticket becomes free (`handle_existence_probed`).
  When the result of checking the present place arrives, only the mark is cleared, so as not to throw a wasted
  round trip at an already-checked place.

### 4.1.2 Choosing how to wrap up (#1991)

What to do with a pane judged "vanished" is held in one place, `DirWatcherController::apply_fallback()`.
All four routes—local / non-local, with a watch (periodic timer) / without a watch (once after the listing)—enter here, so
adding behavior produces no discrepancy between routes.

| `watch.on_folder_gone` | Behavior |
| --- | --- |
| Unset, `"ancestor"`, or an unknown value (default) | Falls back by navigating to the nearest existing ancestor (the current behavior since #552) |
| `"close-tab"` | Closes the tab that was showing the folder (#1991) |

- **What the setting swaps is only the verb; "when to wrap up" does not change.** Treating only `PathPresence::Missing` as a disappearance,
  not acting while automatic refresh is paused, deferring while a listing is in progress, and doing nothing if all the ancestors are gone—these four
  are shared whichever is chosen.
- **It closes only when an ancestor was found.** It is placed after the "vanished" decision and **after** the ancestor search,
  so on a removable drive being ejected or a mapping being released (#661) the fallback destination vanishes too and it falls to "do nothing".
  This order spares the closing side from rebuilding the line between a transient absence and a permanent deletion.
- **The last remaining tab is not closed.** `close_tabs` refuses with "do nothing if all of them are specified" (the same
  rule as `Pane::remove_tab`), so `false` is returned and it moves to the ancestor as the default does. The landing place is not made to vary with the tab count.
- **The cleanup of closing is delegated to `tab_ops::close_tabs`.** The swap with Home, the re-listing, the re-attachment of watches,
  the Panel notification, the focus restoration and the layout were unified into one there in #1428, and rewriting them here would drop one side.
- The setting is re-read with `ConfigStore::load()` at every wrap-up. This is a rare route that is passed only when it is known "for certain that it has vanished",
  so including a TOML parse is not noticeable (it takes effect from the first time right after changing it in the settings dialog).
- The closing is announced with a toast. The name goes through `display_safe` (#1987).

### 4.2 Applying differences

`apply_fs_events()` (`dir_watcher_controller.rs`) drains the accumulated `FsEvent`s, converts each kind into a `ListDiff`, and applies it to the list model
(the sole holder of the list, #625) and to `roles_updater`:

| FsEvent | Handling |
| --- | --- |
| `Added(name)` | `ListDiff::Insert` from the stat result |
| `Removed(name)` | `ListDiff::Remove` (no stat needed) |
| `Modified(name)` | `ListDiff::Update` from the stat result |
| `Renamed { old, new }` | `ListDiff::Rename` from the stat result of the new name |
| `Overflow` | Information is missing, so it falls back to fully re-listing the folder (no stat needed) |

**The persistent cache of folder sizes (#1415) is also invalidated at the same entrance as this.** `apply_fs_events` invalidates the cache of
the targets of the batch—the watched folder itself and its ancestors, the children the events point to (with everything beneath them; for a rename, both the old name and the new name), and
for `Overflow`, everything beneath the watched folder—right after draining the events, before the stat and before the check against the displayed folder
(even on the route that falls to a full re-listing, because the places that changed are known). The names in the events are relative to the watched folder, so the base is
not the displayed folder but the watched folder (`invalidate_folder_size_cache_for_events` in `dir_watcher_controller.rs`).

A role (icon, etc.) resolution job is submitted for newly visible items. A stat failure, or a mismatch between the watched folder and the active tab, also
falls back to a full re-listing. On a fallback, if the focused item was renamed in that batch,
the new name is passed so that the selection follows it (#546).

If a listing job is in progress (in-flight), the application is deferred **with the events left in the watch buffer, not drained**
(#533). The model during streaming is unsorted, and a differential application that presupposes a sorted model would break the invariant. When the listing completes
(`handle_list_dir_complete`), this function is called again and the held events are reflected without being missed.

### 4.3 Per-item stat on a background thread (#1206)

`FsEvent` carries only the base name, so building a difference requires a `get_item` for each item (for the list, the
size / modification time that become sort keys; for the tree, "is it a directory"). On the local FS this `get_item` is `FindFirstFileW`, and
on a mapped network drive it was measured blocking for **12 to 20 seconds** (normally 0.1 to 0.3 ms). The `std::fs::metadata` called right after it in the same loop takes 1.9 to 2.5 ms, so
this is not specific to an API but the phenomenon that "the first metadata round trip not in the cache takes
tens of seconds, and the API that happens to run first bears the entire cost" (the same root as `Path::exists()` in #1198).

So **the UI thread goes only as far as the drain, and the stat goes out to a background thread** (`window_state/fs_event_stat.rs`).
The decision logic itself stays on the UI thread (it only looks things up in the result table), so the conditions for the fallback do not change.

- **Do not drain while a stat is in progress.** If a later event that arrives during the wait were applied first, the order would be swapped
  (if `Removed(a)` overtakes a wait for the stat of `Added(a)`, a row that should have disappeared remains). The events are
  left in the watch buffer and processed again after the result is applied. There is one mark per pane for the list and one for the tree.
- **That mark (the claim ticket) is carried in the result message and the UI thread drops it after finishing the differential application.** If the worker
  dropped it, in the gap between dropping it and posting, the UI thread could start the stat of the next batch, and if that one
  completed and was posted first, the order would be swapped after all. The claim ticket lowers its mark on `Drop`, so it is not left up
  when the thread could not be started or when the post fails (the window has disappeared).
- **A batch that needs no stat at all** (deletions only, only the tree's `Modified`, etc.) does not touch the file system, so
  it is applied on the spot.
- **The result is checked before it is applied.** For the list, in addition to "is no other listing in progress", "is it the same tab", and "is it showing the same folder
  with the same watch target attached", it checks **whether the model generation at drain time (`Tab::sort_generation`) is unchanged**,
  and if they disagree the result is discarded as a whole. The tree is the same: in addition to the presence of the parent node and whether it is expanded / loaded, it matches
  **the attachment generation of the child nodes**. The tree's generation is held **per parent directory**
  (`TreeViewState::population_generations`), and only the batches of the parent that was replaced are dropped.
  If there were one for the whole tree, the completion of an unrelated node's expansion would take every batch down with it, and events that have been drained and
  are no longer in the watcher would be lost (they would never be reflected unless another notification came).
  The value of the generation is handed out as a **monotonic token** (`population_clock`). The entry of a parent that left the watch is
  dropped by `reconcile_tree_watchers`, so if counting were restarted from 1 for each parent, "fold during the stat → the entry disappears
  → re-expand from 1" would return to the original value, and **the very case we wanted to detect, fold and re-expand,** would be missed.
  The location or the `view_id` alone is not enough: going back and forth `A → B → A` in the same tab, refreshing the same folder, and
  collapsing and re-expanding a tree node—in every one of these the location and the identifier return to the original, yet the result of the listing in between
  is authoritative (it already accounts for files that disappeared after the stat). Applying an old `FileItem` to it
  **resurrects rows and nodes that do not exist, and conversely an old `Removed` deletes an item that is alive** (pointed out in the review of PR#1213).
  The external changes that were discarded are picked up again by the next notification or re-listing. Fabrication / loss does more harm than missing an event.
- **Starting in-place editing of a newly created item** (#884) is not done while waiting for a stat. The differential application collapses inline editing,
  so even starting it at the completion of the listing would be trampled by a difference that arrives late. `handle_fs_events_statted` calls it again **after** the
  differential application.

### 4.4 Following the search result list (#2250)

The list of `search://` has no displayed folder (`as_physical_path` is `None`), so it does not
ride the watch above. Instead it attaches a **recursive watch per origin** (`WatchableFileSystem::watch_subtree`,
`bWatchSubtree=TRUE`), and re-matches only the changed paths against the search condition to add and remove—it does not
re-scan the whole.

| Step | Responsible |
| --- | --- |
| Attach / detach | `DirWatcherController::reattach_search_watcher` (at the end of `reattach_watcher`. The entrance is shared with the list) |
| Origin and re-matching | `FileSystem::as_live_search()` → `LiveSearchFileSystem::{watch_roots, rematch}` (implemented by `SearchFileSystem`) |
| Receiver | `FsChanged` → `apply_fs_events` (shares the in-flight guard and the claim ticket) → `apply_search_fs_events` |
| Re-matching | Background thread `nf-search-rematch` → `AppMessage::SearchEventsRematched` |
| Application | `search_batch_is_current` → `apply_search_changes` (`ListDiff::{UpsertPath, RemovePath}`) |

- **The targets are only searches that follow a local origin by scanning or by an index.** A server-side search (cloud, Recycle Bin origin) is
  excluded because re-matching would be an API round trip. **The empty-folder condition (`empty:folders`) is also excluded**—which ancestor counts as an "outermost
  empty folder" changes with the increase or decrease of a single file, and cannot be built from differences.
  Falling to a re-listing would keep re-scanning on a busy tree, so it is left as F5.
- **The event names of a recursive watch are paths relative to the origin** (`a\b.txt`). A move to a different subfolder arrives not as
  `Renamed` but as `Removed` + `Added` (measured. `RENAMED_OLD/NEW` come only for a rename within the same folder). The receive buffer is 64 KiB
  (4 KiB for non-recursive. Over a network share 64 KiB is the upper limit).
- **Conversion rules** (`rematch`): deletion → remove the rows of that path and beneath it (no stat) / addition, after a rename, update →
  stat, re-match against the condition (name, kind, date and time, tag, `exclude:`, `content:`), and add if it matches, remove if it does not.
  **Only an added folder is scanned beneath**—for a folder brought in from outside, no events for its contents
  arrive. An update (Modified) does not descend (a change beneath also sends Modified to the folder). The location
  (`relative_dir`) is built by the same derivation as the scan (`walk`).
- **Differences are applied by path, not by name.** Rows with the same name line up in search results (`a\x.txt` and `b\x.txt`), so
  using the name-keyed `ListDiff` of #548 as it is would delete a different row. **Whether they are the same is decided by Windows path
  identity (`path_identity::same_path`, case-insensitive)**—rows from the Everything route arrive
  with the on-disk spelling, and watch events with the spelling of the origin the user typed (`in:C:\foo` and the actual `C:\Foo`).
  Scanning all rows with `same_path` would stall the UI thread on a large list, so candidates are narrowed with the path index
  (`path_index` of `FileItemModel`) built when the model is first queried. The index key collapses every character that can
  have a case into a filler, so the same path always gets the same key (the key is not a sequence folded to uppercase because of the policy of `path_identity`:
  a match under an uppercasing API is no guarantee of file-name identity).
- **Removal of everything beneath is drawn in one scan** (`paths_under_any`. The ancestors of a row are looked up in a set).
  Deleting a folder sends a `Removed` for each item beneath it, so scanning all rows one item at a time
  would cost "item count × row count".
- **Overflow, a re-matching failure, and an oversized batch (more than 512 items) re-list the whole** (which re-scans that search).
  Applying differences one at a time costs a fixed amount proportional to the item count on the UI thread, so for a large batch a re-listing that is displayed progressively
  in the background is lighter.
- **Re-matching can be canceled.** `ActiveSearchWatch` sets a cancel mark with `Drop` when it is detached (re-attachment, release, pane deletion). Re-matching holds the
  claim ticket (`StatKey::List`) for the same pane's differential application, so
  without canceling it, the automatic refresh of the destination would stop even if the pane moved to an ordinary folder.
- **A stopped watch is re-attached.** When the origin folder disappears, the watch ends silently (#572). For the displayed folder
  the pane moves to an ancestor, but the origin of a search has no such mechanism, so the re-attachment decision looks at
  `DirectoryWatch::is_alive` (it is re-attached by F5, and retries the open until the origin returns).
- **The policy of #1375**: do not attach while paused. Excluded paths apply to both the origin and the events beneath the origin
  (even if the origin is `C:\`, changes in an excluded noisy place are not sent to re-matching). **The item count threshold is not applied**
  —the load of a recursive watch is decided not by the number of results but by the scale beneath the origin, which cannot be known without scanning
  (the same "attach when unknown" as the tree).
- **Tag attach / detach is not followed** (no FS event comes). The list of a `tag:` condition is fetched again with F5.

---

## 5. Tuning (pause, debounce, threshold, exclusion)

"When to attach a watch" and "how much to combine" are decided in one place before the attachment (#1375). The decision is
used by only two: the list (`DirWatcherController::reattach_watcher`) and the tree
(`TreeController::desired_tree_watch_paths`), and however many **entrances** to attachment there are (navigation,
tab switching, pane addition / removal, expanding / collapsing), the guard stays closed in these two places
—writing it per entrance makes it recur every time an entrance is added (#1274).

| | Held by | Applies to |
| --- | --- | --- |
| Pause | `WatchState` (this session only, not saved) | All watches of the list, parent and tree + the existence check timer |
| Drives being ejected | `removable_drives` (shared by the whole process, #1495) | `WatchState::allows` drops the watches beneath them |
| Debounce window | `WatchTuning` (`[watch] debounce_ms`) | The watcher thread (handed over completely at creation) |
| Item count threshold | `WatchTuning` (`[watch] max_items`) | The list only (does not apply to following search results, 4.4) |
| Exclusion patterns | `WatchTuning` (`[watch] excludes`) | All watches of the list, parent and tree |

- **The resolution of settings is held solely by `application::watch_tuning::WatchTuning`** (default values, clamping,
  regular-expression compilation of the exclusion patterns). What is distributed is not the settings but **the resolver**, so no route arises
  that re-reads the settings every time a watch is attached. For the input and output of the setting values, see
  [configuration.md 1.14](../specs/operations/configuration.md#114-automatic-refresh-watch).
- **A pause also stops the existence check timer (#552 / #1198).** If only the watch were stopped while that check kept running, a pane that you meant to have stopped
  would **move to an ancestor on its own** (the check goes as far as navigating if the folder has disappeared).
  The decision is separated into the pure function `panes_to_probe`—the check goes out to a background thread and can finish instantly,
  so a test that observes afterward "whether the worker woke up" is green only on a fast machine.
- **On resume, the state is taken in again.** Merely re-attaching leaves the list and the tree stale, because for a creation / deletion that occurred during the pause
  no event will ever come. All panes are re-listed, and the children of the same tree nodes as the watch targets are
  fetched again (`TreeController::reload_watched_nodes`).
- **Completions that started running "before" the pause are discarded.** The moment of the pause, the watch and the check stop, but a posted
  `FsChanged` remains in the queue, and an existence check can take tens of seconds on a network drive (the measured
  47.6 s of #1198). If the result that landed were processed as it is, **the pane would move to an ancestor on its own after "Paused" was shown**.
  What blocks it are the two routes that move a pane (`handle_self_deletion` /
  `handle_existence_probed`), and both "discard it and leave it to the resync on resume".
  The differential application (`FsEventsStatted` / `TreeFsEventsStatted`) **falls out through the existing currency check**—
  for the list, `statted_batch_is_current` looks at "whether the same watch target is attached", which is cleared by the pause, and
  for the tree, the child attachment generation is dropped together with the watch, so the generation check rejects it (the fact that this property is relied upon
  is pinned by a test).
- **The item count threshold applies only to the list.** A tree node does not know the item count of that folder
  (the number of subfolders read as children is a different thing), and counting again would need the directory
  scan that the threshold is trying to avoid. `WatchTuning::allows` is passed "unknown" (`None`), and **when unknown it leans toward
  attaching**.
- **The decision is made before the same-path guard.** If it were placed after, a folder that had few items when opened would stay watched even as it keeps
  growing (a hole in which the threshold works only "when reopened in a state above it").
- **A settings change drops all watches and re-attaches them.** The debounce window is handed over completely at creation, and the exclusions and the threshold are looked at only
  at attachment, so the same-path guard would block them from being reflected.
- **Watches beneath a drive being ejected are not attached either (#1495).** `WatchState::allows` looks at
  `removable_drives::is_ejecting_path` right after the pause and drops the watches beneath a drive being ejected—because NextFiler's own
  watch handle makes the ejection refuse (veto). The letter being ejected is
  a single state for the whole process, so `AppMessage::ReapplyWatchPolicy { resync }` is distributed to the windows other than the one that requested it so that they
  re-attach all watches (the disconnection of a network drive, #1378, is released with the same mark). When the ejection fails and the exclusion is
  reverted (`resync = true`), the changes during the time it was dropped have not arrived, so, as with the resumption of automatic refresh,
  they are taken in again by re-listing the list and re-fetching the tree.

---

## 6. Related documents

- [Asynchronous Message Flow](async_message_flow.md) — the consolidation of `AppMessage` and the single dispatch (#685)
- [File Operation Jobs](file_operation_jobs.md)
