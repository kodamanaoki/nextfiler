# Asynchronous Message Flow

Communication between the UI thread (the Win32 window procedure) and background threads goes through
Win32 custom window messages. In **#685** all messages were consolidated into a single
`WM_APP_DISPATCH` plus a typed [`AppMessage`] enum (the old scheme of individual `WM_APP + offset` IDs was removed entirely).

## Overview

```
UI thread
  └── MainWindow::wnd_proc()
        │
        ├─→ JobManager (Exclusive / Concurrent lanes)
        │     Requests: file operations, directory listing (#533), tree expansion, role resolution,
        │               sorting (#540), preview (#795), link resolution (#1054)
        │     Notifications: completion / progress / partial batches
        │
        ├─→ Authentication thread (double nested)
        │     Requests: sign-in
        │     Notifications: success / failure; the dialog closes on cancel or timeout
        │
        ├─→ Token refresh thread
        │     Requests: spawned on every WM_TIMER tick
        │     Notifications: success / failure
        │
        ├─→ Folder watcher thread (#536 / #537)
        │     Requests: attaching a watch to the displayed folder or tree nodes
        │     Notifications: detection of an external change
        │
        └─← IPC receiver thread (#487)
              Notifications: requests from external apps / the command line / a second launch (one-way)
```

Every notification from a background thread to the UI thread is made with `post_app_message()` (internally `PostMessageW()`).  
When the UI thread starts an operation it also returns immediately and receives the result as a message (non-blocking).

---

## Consolidation by AppMessage (#685)

### Transport conventions

- **There is exactly one message ID: `WM_APP_DISPATCH` (= `WM_APP`, `0x8000`).**
  The kind of a notification is expressed by the **variant** of `AppMessage`, not by the message ID.
- `LPARAM` is always the raw pointer from `Box::into_raw(Box<AppMessage>)`; `WPARAM` is unused (`0`).
- There are three sending routes, by purpose:
  - [`post_app_message`] … `PostMessageW` (asynchronous). Notifications in general, from background threads to the UI.
  - [`send_app_message`] … `SendMessageW` (synchronous). Reserved for notifications from a child window to its parent window
    on the UI thread (the destination is always valid). The main senders are the tab control (`CloseTab` / `TabSelected` / `NewTab` /
    `TabReordered` / `TabDragHoverSwitch` / `TabDroppedOnPane` / `TabSplitHover` / `TabDroppedToSplit`),
    the command bar (`ShowCommandOverflow`), the breadcrumb (`BreadcrumbSegmentClicked` /
    `BreadcrumbEditRequested`), and the input field of the destination dialog (`DialogPathCompletion`, from the
    dialog to the main window while the dialog is modal). The main window that receives a tab's context menu also
    sends synchronously to itself, after it has closed the popup and released its borrow
    (`TabMenuCommand` and others, in `main_window_actions.rs`). The callers of
    `send_app_message` are the authoritative list. **The exceptions are the breadcrumb's `BreadcrumbFlyoutRequested` (#825) and
    `BreadcrumbContextMenuRequested` (#1714), which originate in a child window but are posted**—the former because the parent's
    handling rewrites the state of that bar (a synchronous send would borrow the same state mutably a second time inside the
    `&mut BreadcrumbState` that `wnd_proc` is holding), the latter because the parent runs a
    popup menu (a modal loop that does not return until the menu closes; since #853 it is a self-drawn popup).
  - [`send_key_event_via`] … sends a `KeyEvent` synchronously through the `KeyboardStateProvider` abstraction (to make it testable).
    This is also a synchronous delivery of `WM_APP_DISPATCH`, but it does not go through [`send_app_message`] so that it can be swapped for a mock.
- On receipt, `app_messages::handle` takes the ownership back exactly once with [`from_lparam`] and
  branches in a single `match`. The exhaustiveness check of the `match` turns a missed case into a compile error.

Because what is carried is always the single type `Box<AppMessage>`, the self-reclaim on a failed post (to prevent leaks) needs only one
monomorphic path, and the danger of type-erasing casts that the old scheme had is gone.

The constants, the enum and the send/receive helpers are all gathered in
[`src/presentation/windows/main_window/app_message.rs`](../../../src/presentation/windows/main_window/app_message.rs).
Adding a notification kind takes two places: adding a variant to the enum and adding the handling to the `match` of the receiver `app_messages::handle`. If the latter is forgotten, the exhaustiveness check of the `match` reports a compile error, so a missed case cannot happen structurally.

> **Difference from the old structure:** Before #685 the offset constants were in `constants.rs` and the actual values were
> assembled across four files; now they are gathered in the one file above. The old group of offset constants in `constants.rs` has been removed entirely.

### AppMessage variants

The main variants are listed (the definition of `AppMessage` is authoritative for the full set. There are also, for example, failures to
collect virtual entries, requests and results for ejecting / mounting drives and disconnecting network drives, and notifications of update checks,
remote editing, tag cleanup and settings load failures).

| Variant | Payload | Send | Purpose |
|---|---|---|---|
| `FileOpComplete` | `CompletePayload` | Post | File operation completion notification |
| `FileOpProgress` | `ProgressPayload` | Post | File operation progress notification |
| `FileOpCancel` | `{ job_id }` | Post | File operation cancel request |
| `ListDirComplete` | `ListDirCompletion` | Post | Directory listing job completed |
| `ListDirPartial` | `ListDirPartial` | Post | A partial batch of a directory listing (progressive display, #533) |
| `RoleResolved` | `RoleResolvedPayload` | Post | Visible-range role (icons, etc.) resolution job completed |
| `SortDone` | `SortDoneCompletion` | Post | Asynchronous sort completed (#540) |
| `PreviewReady` | `PreviewReadyPayload` | Post | Preview generation for the selected file completed (#795. Adopted only when the generation of `target` matches the current selection) |
| `InfoMetadataReady` | `InfoMetadataPayload` | Post | Metadata reading for the Details tab (#1507) completed (`InfoMetadataJob`; its completion route is Dedicated). Adopted only when `target` matches `info_generation` |
| `InfoLinksReady` | `InfoLinksPayload` | Post | The link and named-stream information for the Details tab (#3373 / #3374) was read (`InfoLinksJob`; Dedicated route). Up to two messages per job: the target, the other names and the streams first, the state of the target when `finished` is true. Adopted only when `target` matches `info_links_generation` |
| `InfoPaneAction` | `InfoPaneAction` | Post | A click in the Details tab (tab switch; moving / removing / adding a tag chip). Posted from `PreviewHost` to the top-level window without going through `WM_COMMAND`. The popup for adding is opened before a `&mut WindowState` is created (#1725) |
| `ShortcutResolved` | `ShortcutResolvedPayload` | Post | Resolution of the target of a link file (`.lnk` / `.url`) completed (#1054 / #1055 / #1062) |
| `TreeExpandComplete` | `TreeExpansionCompletion` | Post | Asynchronous loading of one level of child folders completed. The destination is held by the payload's `ExpansionTarget` (6 kinds), and the receiver dispatches to `TreeNode` (tree expansion), `BreadcrumbFlyout` (the breadcrumb's chevron flyout, #825), `PreviewSibling` (finding the neighboring folder for the preview, #1408), `PathCompletion` (subfolder completion while editing the path in the address bar, #1377), `DialogPathCompletion` (subfolder completion for the input field of the destination dialog, #2317) and `CascadeDestMenu` (the submenu of the cascading destination menu, #1359) |
| `VirtualMoveDelete` | `VirtualMoveDeletePayload` | Post | Deletion after a move of a virtual data object (external drag and drop) |
| `DiskSpaceProbed` | `{ query, value }` | Post | The query for the free disk space in the status bar completed (#1192. `GetDiskFreeSpaceExW` was measured at 5.8 seconds on a cold network drive, so it runs on a background thread, and the result is adopted only when `query` matches the current path at the time of receipt) |
| `FolderExistenceProbed` | `{ pane_index, path, fallback }` | Post | The existence check of the displayed folder completed (#552 / #1198 / #1310. `Path::exists()` was measured blocking for 47.6 seconds on a mapped network drive, so the check runs on a background thread, and the result is adopted only when `path` matches the displayed path at the time of receipt. It is triggered by a 1-second timer for local folders, and once at the completion of the listing for file systems without a watch (cloud, connection)) |
| `FsChanged` | `{ pane_index }` | Post | Detection of an external change in a local folder (list view, #536) |
| `FsEventsStatted` | `ListStatResult` | Post | The per-item stat needed to apply the differences of watch events completed (#1206. `get_item` was measured blocking for 12 to 20 seconds on a mapped network drive, so a batch is fetched together on a background thread, and the result is adopted only when `dir` / `view_id` match the current display). **The in-progress mark (a claim ticket) is carried in the payload and the receiver drops it after it has finished applying the differences** (if the worker dropped it, the next batch would complete first and the event order would be swapped) |
| `TreeFsChanged` | — | Post | Detection of an external change by the recursive tree watch (#537) |
| `TreeFsEventsStatted` | `TreeStatResult` | Post | The per-item stat on the tree side completed (#1206. The tree version of `FsEventsStatted`) |
| `LoginSuccess` | `ServiceType` | Post | Cloud sign-in succeeded (common to all services, #687) |
| `LoginError` | `(ServiceType, AppError)` | Post | Cloud sign-in failed (carries the actual error and is shown with `ErrorPresenter`, #687) |
| `TokenRefreshed` | `ServiceType` | Post | Background token refresh succeeded (common to all services, #687) |
| `TokenRefreshFailed` | `(ServiceType, AppError)` | Post | Background token refresh failed (common to all services, #687) |
| `OnDemandSessionLost` | `ServiceType` | Post | An on-demand token refresh inside a file system failed and dropped the session, or `get_access_token` dropped an expired token that has no refresh token (#3162); posted to **every** window by the `AuthService` session-lost listener (#3151). Each window clears the file system and redraws its own status bar (nothing is relayed), unless the session is live again by then (a stale report) |
| `KeyEvent` | `{ vkey }` | Send | Relay of a key event to the main window. Sent by `KeyEventFilter` itself (Alt bindings, #1037), the global handler and the per-control handlers (list / tree / address bar / filter input / command input) |
| `CloseTab` | `{ pane_index, tab_index }` | Send | Tab close request |
| `TabSelected` | `{ pane_index, tab_index }` | Send | Tab selection event |
| `ShowCommandOverflow` | `{ x, y }` | Send | The "…" button of the command bar was pressed (#677). Building the menu is the responsibility of the parent, which holds i18n and the availability of commands, so the request goes to the parent together with the screen coordinates |
| `BreadcrumbSegmentClicked` | `{ segment_index }` | Send | A breadcrumb segment was clicked (#676). The destination is looked up with `BreadcrumbBarOperation::segment_target` |
| `BreadcrumbEditRequested` | — | Send | The blank area of the breadcrumb was clicked (#676). Switches to edit mode (COMBOBOX) |
| `DialogPathCompletion` | `DialogPathCompletionRequest` | Send | A request for, or cancellation of, subfolder completion from the input field of the destination dialog (`FileOperationDialog`) (#2317). The dialog is modal and does not hold the state of the main window, so it is sent from the section in which the opener holds no borrow (#1940). Listings are submitted through the same route as the address bar's completion (#1377); the result is received via `TreeExpandComplete` and then forwarded to the dialog with `WM_NF_PATH_COMPLETION_LISTING` |
| `BreadcrumbFlyoutRequested` | `{ segment_index, x, y }` | Post | The breadcrumb's chevron (`segment_index = Some(i)`) or "…" (`None`) was pressed (#825). The parent fetches the child folders asynchronously and opens the flyout when `TreeExpandComplete` returns ("…" can be built from the segment list at hand, so it opens immediately without a listing). **It originates in a child window but is a Post** = the parent's handling rewrites the state of the bar, and a synchronous send would borrow `&mut BreadcrumbState` of `wnd_proc` twice |
| `BreadcrumbContextMenuRequested` | `{ segment_index, x, y }` | Post | A breadcrumb segment was right-clicked (#1714). The parent opens a context menu (new tab / other pane) targeting the folder that segment points to. **It originates in a child window but is a Post** = a popup menu is a modal loop that does not return until it closes, and a synchronous send would run it inside the bar's `wnd_proc` while holding the mouse capture |
| `SyncTree` | — | Post | Tree view synchronization / refresh request |
| `ApplyTheme` | — | Post | Theme application |
| `SettingsChanged` | — | Post | Notification to reflect a settings change |
| `AuthDialogClosed` | — | Post | Notification that the authentication dialog was canceled / timed out (does not flow on success or failure) |
| `IpcCommand` | `IpcCommand` | Post | A request from an external app / the command line / a second launch (#487). Besides the IPC receiver thread, the startup arguments of the first instance itself are processed through the same route |
| `MetadataScanned` | `MetadataScanCompletion` | Post | Completion of the full metadata scan (#1385; `MetadataScanJob`; its completion route is Dedicated). Only the one that matches the JobId of `Tab.metadata_scan` is adopted |
| `FolderSizeUpdate` | `FolderSizeUpdate` | Post | Progress, completion or abort of the folder size calculation (#39) (distinguished by `phase`) |
| `HomeContentLoaded` | `{ pane_index, content }` | Post | Collection of the contents of the Home screen (#681) completed. The collection runs on a background thread, and if that pane is not showing Home at the time of receipt, the result is discarded |
| `ReapplyWatchPolicy` | `{ resync }` | Post | Re-attach all watches under the current policy (#1495. When dropping / restoring the watches under a drive being ejected, it is distributed to windows other than the one that requested it). The receiver is `DirWatcherController::reapply_watch_policy` |
| `DrivesChanged` | — | Post | Resynchronize the tree, the drive bar and Home with the addition or removal of drives (#1414. Distributed from the window that created / removed a `subst` to the other windows) |
| `TabSplitHover` | `{ screen_pt }` | Send | A tab is being carried outside the bar (over the list) (#1497). If it is a drop target for splitting into two panes, the parent shows a marker and returns `LRESULT(1)`; otherwise it removes the marker and returns `LRESULT(0)` (answered through the return value) |
| `TabDroppedToSplit` | `{ from_pane, tab_index, screen_pt }` | Send | A tab was released at the right edge of the list (the drop target for splitting into two panes) (#1497). The parent judges the drop target again, creates the second pane and moves the tab there |
| `TabMenuCommand` | `{ pane_index, tab_index, action }` | Send | An operation chosen in the tab's context menu (#1734) that **targets the tab that was clicked**. `WM_COMMAND` can carry only an id, hence this dedicated message. It is sent by the main window itself, after it has closed the popup and released its borrow |
| `ShowPopupMenu` | `PopupMenuKind` | Post | A popup that cannot be opened directly from the command route (which holds `&mut WindowState`) (#1725). It is posted to cut the borrow |
| `ShowModalDialog` | `ModalDialogKind` | Post | A modal dialog requested while `WindowState` is borrowed (#1940). It is posted for the same reason as `ShowPopupMenu` |
| `NotifyUser` | `UserNotification` | Post | A notification that came to be shown while a borrow was held (#1957). Only callers that do not use the return value come here (the notification appears one message later) |
| `RequestAttention` | `AttentionReason` | Post | Calls for attention (#2669). Flashes the taskbar according to the settings and restores the window from minimized. It is posted from transitions on the UI thread and from jobs on worker threads that are waiting for input |
| `CheckFinishAction` | — | Post | The jobs of all windows have settled, so review the reservation of the on-completion action (#1460). The judgment is made once more at the delivery destination |
| `AdvanceCommandSequence` | — | Post | Review the sequence of built-in commands (#1536) and, if the current step has settled, advance to the next. The point at which it is known to have settled is in the middle of other processing, so it is posted rather than called on the spot |
| `RunUserCommandAlias` | `{ alias }` | Post | Runs a user command from a mouse gesture or a double click (#1344 / #1409). It carries the alias resolved at the time of posting (carrying a slot could launch a different external process if the settings are rebuilt) |
| `CascadeDestListing` | `{ key }` | Post | A request to list the child folders for a submenu of the cascading destination menu (#1359). What is posted is the popup's receiving box, and the result returns to the box from `TreeExpandComplete` (`ExpansionTarget::CascadeDestMenu`) |

> Authentication expresses the service kind with the `ServiceType` payload and is consolidated into four variants:
> sign-in success / failure and token refresh success / failure (#687). The receiver dispatches on the service kind and derives
> the file system to clear, and the tree expansion / navigation upon sign-in success. The sign-in to ODB (OneDrive for Business)
> uses the `AuthService` shared with SharePoint in the same tenant, so `LoginSuccess(OneDriveBusiness)` does not flow, and
> `LoginSuccess(SharePoint)` enables both SP and ODB. The token refresh of that shared instance is reported as
> `ServiceType::SharePoint`: one timer refreshes every authentication instance once per tick (#3142, section 4).

### Independent message (outside the consolidation)

`AuthWaitDialog` has its own modal window and receives the completion of authentication with
`WM_APP_AUTHORIZATION_COMPLETE` (= `WM_APP + 99`), which is on a separate line from `WM_APP_DISPATCH`. Because the destination window is
not the main window, it is outside the consolidation. Definition:
[`src/presentation/dialogs/auth_dialog.rs`](../../../src/presentation/dialogs/auth_dialog.rs)

---

## Flow details

### 1. File operations (copy, move, delete, etc.)

```mermaid
sequenceDiagram
    participant UI as UI thread
    participant FS as JobManager<br/>worker thread
    participant Notifier as FileOperationWindowsNotifier

    UI->>FS: request_copy_items() / request_delete_items(), etc.<br/>(Exclusive=channel / Concurrent=spawn)
    loop for each file
        FS->>Notifier: notify_progress(JobId, ProgressInfo)
        Notifier-->>UI: post_app_message(AppMessage::FileOpProgress(ProgressPayload{JobId, info}))
        UI->>UI: FileOperationController::handle_file_op_progress()<br/>→ dispatch the dialog by JobId → set_progress()
    end
    FS->>Notifier: notify_complete(JobId, op_type, result, transfer_undo)
    Notifier-->>UI: post_app_message(AppMessage::FileOpComplete(CompletePayload{JobId, op_type, result, transfer_undo}))
    UI->>UI: FileOperationController::handle_file_op_complete()<br/>→ close the dialog of that job<br/>→ refresh all panes
```

- **Note:** Jobs that carry their result data in a dedicated variant (`ListDirectoryJob` / `TreeExpansionJob` /
  `RoleResolveJob` / `SortJob` / `MetadataScanJob` / `PreviewJob` / `InfoMetadataJob` / `InfoLinksJob` /
  `ShortcutResolveJob` / `DuplicateNameResolveJob` / `FolderSizeJob`) also
  deliver `FileOpComplete`, because `run_job` always calls `notify_complete`, but
  `handle_file_op_complete` looks at `op_type` and returns early. They are put on neither the progress dialog, nor the processing
  count, nor the re-listing of all panes (doing so would make an infinite loop of re-listing → resubmitting read-type jobs → completion →
  re-listing. Even if it did not loop, a background sort would trigger a re-listing of all panes on every completion, and that re-listing would cancel out the intent of #540,
  which took the heavy sort off the UI thread ← #1098).
- **The authority on which treatment applies** is `file_op::CompletionRoute` (three values: `Dedicated` = early return /
  `Generic` = the generic completion route / `GenericNoRefresh` = put on the generic completion route but without the re-listing—
  for jobs that change nothing), which `define_file_ops!` declares from the same input as the `op_type` constants
  ([`src/application/job_manager.rs`](../../../src/application/job_manager.rs)). The receiver only
  looks at `completion_route(op_type)` and holds no enumeration of its own, so forgetting to register a newly added job
  (the hole through which `SORT` fell out in #1098) cannot happen. Even on the same Concurrent lane,
  `ApplyViewPropsJob` / `SyncScanJob` are `Generic` and use the progress dialog and its cancellation.
- **Only `FolderSizeJob` (#39) sends its dedicated variant at times other than completion.**
  `AppMessage::FolderSizeUpdate` carries three phases in the same variant: progress during the scan (`FolderSizePhase::Running`, throttled to 100 ms),
  completion (`Finished`) and abort (`Cancelled`), and the receiver
  (`FolderSizeController::handle_update`) adopts only the one that matches the in-flight `JobId`.
  Because no progress dialog is used, cancellation is caused not by a dialog button but by navigating away or requesting again.

- **Related files:**
  - Dispatch: [`src/presentation/command_handler/file_ops.rs`](../../../src/presentation/command_handler/file_ops.rs)
  - Worker: [`src/application/job_manager.rs`](../../../src/application/job_manager.rs) / job definitions [`src/application/job_manager/jobs.rs`](../../../src/application/job_manager/jobs.rs)
  - Notification: [`src/presentation/windows/file_operation_notifier.rs`](../../../src/presentation/windows/file_operation_notifier.rs)
  - Receipt: [`src/presentation/windows/window_state/file_operation_controller.rs`](../../../src/presentation/windows/window_state/file_operation_controller.rs)

- **Cancel:** When the cancel button of the progress dialog calls `post_app_message` with `AppMessage::FileOpCancel { job_id }`,
  `FileOperationController::handle_file_op_cancel()` → `JobManager::request_cancel(JobId)`
  sets the cancel token of that job, and the running / queued job is aborted.

---

### 2. Asynchronous loading of one level of child folders (tree expansion / breadcrumb flyout)

```mermaid
sequenceDiagram
    participant UI as UI thread
    participant JM as JobManager<br/>Concurrent lane

    UI->>UI: Receive the ILVN_EXPAND_NEEDED notification of ItemListView<br/>or the breadcrumb chevron is pressed (#825)
    UI->>JM: request_tree_expansion(target)<br/>Submit a TreeExpansionJob (an earlier job for the same destination gets request_cancel)
    JM->>JM: Scan the directory with fs.list_directory()
    JM-->>UI: post_app_message(AppMessage::TreeExpandComplete(TreeExpansionCompletion))
    UI->>UI: Dispatch the destination by target → discard a stale completion by matching the JobId<br/>→ TreeNode: TreeController inserts the children → retry with sync_tree_with_current_path() (when needed)<br/>→ BreadcrumbFlyout: OmnibarController opens the flyout<br/>→ PreviewSibling (#1408) / PathCompletion (#1377) / DialogPathCompletion (#2317) / CascadeDestMenu (#1359): each owner consumes the result
```

- **Related files:**
  - Receipt of `ILVN_EXPAND_NEEDED`: [`src/presentation/windows/treeview_notify_handler.rs`](../../../src/presentation/windows/treeview_notify_handler.rs)
  - Dispatch and receipt (tree): [`src/presentation/windows/window_state/tree_controller.rs`](../../../src/presentation/windows/window_state/tree_controller.rs)
  - Dispatch and receipt (breadcrumb): [`src/presentation/windows/window_state/omnibar_controller.rs`](../../../src/presentation/windows/window_state/omnibar_controller.rs)
  - Job submission and job definitions: [`src/application/job_manager.rs`](../../../src/application/job_manager.rs) / [`src/application/job_manager/jobs.rs`](../../../src/application/job_manager/jobs.rs)
  - Notification: [`src/presentation/windows/file_operation_notifier.rs`](../../../src/presentation/windows/file_operation_notifier.rs)

- **Note:** The payload is carried inside an `AppMessage` variant, and the receiver `from_lparam` takes the ownership back.
- **Note:** A `TreeExpansionJob` cannot be stopped during synchronous I/O and sends a
  completion of `OperationCancelled` even after cancellation. The receiver discards a completion that does not match the `JobId` in `in_flight_expansions`
  (if it did not, the children would vanish with an empty Vec). The flyout side also matches by `JobId` and, in addition, checks **whether
  the target path at the time of submission is still on the same segment** (because the user can move elsewhere while the fetch is in progress).
- **Note:** The destination is distinguished by a **type**, `ExpansionTarget` (6 kinds: `TreeNode(isize)` / `BreadcrumbFlyout` / `PreviewSibling` (#1408) /
  `PathCompletion` (#1377) / `DialogPathCompletion` (#2317) / `CascadeDestMenu` (#1359)). If a sentinel value
  (a negative node handle, etc.) were reused for this, the meaning of the value would become an implicit agreement between sender and receiver.

---

### 3. Authentication sign-in (SharePoint / OneDrive / Google Drive / Dropbox / Box)

```mermaid
sequenceDiagram
    participant UI as UI thread
    participant OA as Outer thread<br/>(AuthenticationOrchestrator)
    participant IA as Inner thread<br/>(AuthService::start_login)
    participant DLG as AuthWaitDialog<br/>(own window)

    UI->>OA: std::thread::spawn()<br/>AuthenticationOrchestrator::run_login()
    OA->>DLG: AuthWaitDialog::show() (blocking)
    OA->>IA: std::thread::spawn() inside the callback of show()<br/>AuthService::start_login()
    IA->>IA: OAuth flow (launch the browser, wait for the callback)
    IA-->>DLG: PostMessageW(WM_APP_AUTHORIZATION_COMPLETE)  %% independent message outside the consolidation
    DLG->>DLG: Close the dialog
    alt Dialog completed (success)
        OA->>OA: Receive the result with thread::join()
        OA-->>UI: post_app_message(AppMessage::LoginSuccess(service))
        UI->>UI: Post HeldFsChanged(SignedIn) to the other windows (their cloud status icons, #3141;<br/>for OneDrive / Microsoft 365 also their tree's OneDrive nodes, #3152)<br/>→ Initialize the FS (the background refresh needs no timer here, #3142)<br/>→ LayoutController::restore_active_pane_focus()
    else Dialog completed (failure)
        OA->>OA: Receive the result with thread::join()
        OA-->>UI: post_app_message(AppMessage::LoginError(service, err))
        UI->>UI: notify_user() (delivers AppMessage::NotifyUser)<br/>→ LayoutController::restore_active_pane_focus()
    else Canceled / timed out
        OA-->>UI: post_app_message(AppMessage::AuthDialogClosed)
        UI->>UI: LayoutController::restore_active_pane_focus()
    end
```

- **Note:** `AuthDialogClosed` flows only on cancel / timeout. The focus restoration on success or failure is done directly by
  each sign-in success handler and by `on_login_error`.

- **Related files:**
  - Orchestrator: [`src/presentation/command_handler/auth_orchestrator.rs`](../../../src/presentation/command_handler/auth_orchestrator.rs)
  - Authentication service: [`src/application/auth_service.rs`](../../../src/application/auth_service.rs)
  - Receipt: [`src/presentation/windows/main_window/app_messages.rs`](../../../src/presentation/windows/main_window/app_messages.rs)

---

### 4. Token refresh (periodic background update)

```mermaid
sequenceDiagram
    participant Timer as WM_TIMER
    participant UI as UI thread
    participant T as Refresh thread

    Timer->>UI: WM_TIMER (periodic tick, TOKEN_REFRESH_TIMER_ID)
    UI->>UI: Only the primary window goes on (#798)
    UI->>T: std::thread::spawn() per authentication instance<br/>AuthService::try_background_refresh()
    T->>T: Check the token expiry and refresh
    alt Success
        T-->>UI: post_app_message(AppMessage::TokenRefreshed(service))
        UI->>UI: StatusUiController::update_status_bar()
    else Failure
        T-->>UI: post_app_message(AppMessage::TokenRefreshFailed(service, err))
        UI->>UI: handle_token_refresh_failed()<br/>→ clear_service_fs() (set the FS handle to None)<br/>→ StatusUiController::update_status_bar()<br/>→ Post HeldFsChanged(SessionLost) to the other windows (their cloud status icons, #3141)
    else No refresh needed (or no session held)
        T->>T: (do nothing)
    end
```

One timer serves every service (#3142). Every main window sets it in `WM_CREATE` and keeps it until
`WM_DESTROY`; only the primary window acts on a tick, and it refreshes every authentication
instance (SharePoint and OneDrive for Business share one), whether or not that instance holds a
session — a signed-out one returns `Ok(false)`. Sign-in, sign-out, a failed refresh and a session
restored at startup therefore never start or stop a timer: they change the shared authentication
service, and the next tick of whichever window is primary sees it.

Every refresh of one authentication instance — background, on-demand (`get_access_token`) and forced
(`force_refresh`) — goes through one refresh gate (#3142 review), and reads the token again once it holds
it. A refresh that waited behind another therefore finds the renewed token instead of resending the
refresh token the other one used: with a single-use refresh token (Box) the resent request would get
`invalid_grant` and drop the session. The background refresh does not wait at the gate: while it is taken
(a file operation's refresh, or the refresh of a primary window that closed mid-refresh), the tick returns
`Ok(false)`. The gate is held across the network request, so every request of the token provider has a
timeout (`TOKEN_REQUEST_TIMEOUT`, 60 seconds): a request with no answer ends instead of holding the gate,
and the service's file operations waiting on it, until a restart.

The token is also refreshed **on demand**, inside a file system on a worker thread: `AuthService::get_access_token` when the token is due, and `force_refresh` on a 401. A refused refresh there drops the in-memory token just the same, but the file system cannot reach a window, so `AuthService` tells the session-lost listener that `register_session_lost_listeners` gave it at startup (`main.rs`), once the token lock is released, with the provider's error (the listener logs it). The listener posts `OnDemandSessionLost` to **every** window, and each one clears the file system and redraws its status bar (#3151). The refresh timer is not touched (it is shared by every service, #3142): its next tick finds no token and does nothing until the user signs in again, in any window. Every window rather than one that relays it: a relay could close between the post and its handling, and then no window would ever hear of the loss, since the next `get_access_token` finds no token and announces nothing. The background route does not tell the listener, which would handle the same loss twice.

A token with **no refresh token** (pCloud, or a Microsoft token issued without `offline_access`) is never refreshed, so the 10-minute margin does not apply to it (#3162): `get_access_token` hands it out until it actually expires — as the background refresh keeps it and `is_authenticated` counts it — and the first call after the expiry drops it from memory and tells the same listener, with `error-detail-no-refresh-token`. Whichever route drops it first (this one or the background tick, which reports it through `TokenRefreshFailed`) is the only one that reports it.

Only a refresh the token endpoint **answered** with a refusal (`RefreshError::Rejected` / `Declined`) ends the session (#3173). One that could not reach it (`Unavailable`: no network, a timeout, a 5xx or 429, `temporarily_unavailable`) keeps the token and announces nothing on every route: the background tick returns `Ok(false)` and the next tick tries again, and an on-demand call goes on with the old access token while it has not expired, or fails the operation with `error-detail-token-refresh-unavailable` once it has (an expired token that can still be refreshed counts as signed in, so the windows keep the service). A refresh that waited at the gate while another failed this way for the same token returns the same error without sending its own request, and when the failed request waited for an answer (`SLOW_UNAVAILABLE`, 5 seconds or more — a timeout), so does an on-demand or forced one that starts within `UNAVAILABLE_RETRY_AFTER` (60 seconds) of the failure (#3164): one operation calls the API several times in a row, and behind an endpoint that never answers each call would otherwise wait out `TOKEN_REQUEST_TIMEOUT` again (a Google Drive listing took 2 × 60 seconds). A failure that came back at once (no network, a 5xx, or one forced by the debug flag) is not reused, so the next call tries again. Past the interval the next on-demand call tries the network again; the background refresh is never held back, whichever route failed.

The token can move on while a refresh is on the network, so the results are checked against it. The refreshes do not hold the token lock there (only the refresh gate, which sign-in and sign-out do not take), and whatever they bring back — a new token, or the drop on failure — only replaces the token they refreshed (the same access token; some providers keep the refresh token). So a new sign-in is not overwritten, and a refresh that succeeds after a sign-out does not sign the account back in behind the windows' backs; an on-demand or forced refresh whose token was not adopted also does not hand it to the waiting file operation, which fails with `error-detail-not-signed-in` instead of acting on the account the user left. A failed `force_refresh` announces the loss only if it dropped the token, and a failed background refresh whose token was already replaced returns `Ok(false)` rather than an error, so no `TokenRefreshFailed` is posted over the new session. And each window drops an `OnDemandSessionLost` whose service is signed in again by the time it is handled — tearing it down would clear the file system of a live session.

To check this on a real machine (debug builds only), set `NEXTFILER_DEBUG_FAIL_TOKEN_REFRESH_FLAG` to a file path: while that file exists, the on-demand refresh fails without contacting the provider, so the failure can be switched on after several windows are open. The file's content picks the kind: `unavailable` fails as an unreachable endpoint (the session is kept), `due` does not fail but refreshes through the provider as if the token were due, anything else fails as a refusal. The stored token is not touched, and the background refresh and the session restore at startup ignore the flag. A service whose token has no refresh token (pCloud) is not affected either: there is no refresh to force (#3162). `due` is for the request timeout (#3164): with `NEXTFILER_DEBUG_TOKEN_REFRESH_URL` set to an endpoint that accepts and never answers (every refresh exchange is sent there instead of the token endpoint — on-demand, forced and background, of every signed-in service, since only the flag file is ignored by the background route; only a loopback URL is contacted, and the request carries a dummy refresh token and no client secret; sign-in is not affected, and whatever the endpoint answers — a token, a refusal, or nothing — counts as `Unavailable`, so the stored sign-in is never replaced or cleared), the operation waits `TOKEN_REQUEST_TIMEOUT` (60 seconds), the refresh fails as `Unavailable`, and the operations waiting at the gate meanwhile get the same result without a request of their own.

- **Related files:**
  - Timer handler: [`src/presentation/windows/main_window.rs`](../../../src/presentation/windows/main_window.rs)
  - Receipt: [`src/presentation/windows/main_window/app_messages.rs`](../../../src/presentation/windows/main_window/app_messages.rs)

---

## Message handling structure of the window procedure

`MainWindow::wnd_proc()` calls four handler modules in order.  
Each module returns an `Option<LRESULT>`, and on `Some` the subsequent modules are skipped.
A message that none of them handles is received by the `match` of `wnd_proc` itself.

```
wnd_proc()
  ├── lifecycle::handle()    WM_CREATE, WM_DESTROY, WM_CLOSE, etc.
  ├── input::handle()        mouse operations, WM_CONTEXTMENU, WM_APPCOMMAND
  ├── layout::handle()       WM_SIZE, WM_PAINT, etc.
  ├── app_messages::handle() WM_APP_DISPATCH (reclaim with from_lparam → dispatch every AppMessage in a single match)
  └── the match of wnd_proc  WM_COMMAND (→ CommandHandler::handle), WM_DRAWITEM, etc.
```

**See:** [`src/presentation/windows/main_window/app_messages.rs`](../../../src/presentation/windows/main_window/app_messages.rs)

### Do not send a synchronous message to your own window (#1896)

Every arm above builds a `&mut WindowState` from the raw pointer in `GWLP_USERDATA`. Therefore,
**if the side that is borrowing `WindowState` sends `SendMessageW` to its own window, two
exclusive references to the same object are alive during the send** (undefined behavior in Rust). Because the send is synchronous,
it also lacks what `PostMessageW` has, namely that "the message arrives after the caller's borrow has closed".

Since the caller already holds a `&mut WindowState`, it should **call the receiving body directly**.

| What you want to do | What was sent | What to call instead |
| --- | --- | --- |
| Join the command dispatch | `WM_COMMAND` | `CommandHandler::handle(window, state, WPARAM(id), LPARAM(0))` |
| Redo the layout | `WM_SIZE` | `LayoutController::relayout(state, window)` (the actual size comes from `GetClientRect`) / `LayoutController::apply_size(state, window, w, h)` |

`WM_COMMAND` is handled only by the `match` of `wnd_proc`, and `WM_SIZE` only by one arm of `layout::handle`;
neither falls through to `DefWindowProc`. A direct call and a send are therefore equivalent in what runs and in the order, and
the problem that arises when converting to `PostMessageW`—"execution is delayed and its order swaps with the
`InvalidateRect` or the focus restoration right after it"—does not occur either.

Routes that run from outside a borrow (`popup_host::forward_as_command` after a popup has closed, `toolbar::perform`,
by which a child window notifies its parent, and so on) are different: there is no `&mut WindowState` left to pass there, so
sending `WM_COMMAND` is correct.

> **Gatekeeper**: `tests/self_send_reentrancy_test.rs` pins by scanning that, in the **transitive closure going back up the
> call chain** from the functions that synchronously send `WM_COMMAND` / `WM_SIZE`, there is no function that receives `WindowState` by borrow.
> A one-level check cannot distinguish a form that sends through a helper taking only an `HWND` (the two above are exactly that).
> There are three tests of this family, and the scanner is shared in `tests/common/fn_scan.rs`
> (only how the starting points are built differs; everything beyond that is gathered in `state_borrowers_reaching`):
>
> | Check | What it guards against re-entering |
> | --- | --- |
> | `tests/self_send_reentrancy_test.rs` | A synchronous `SendMessageW` to the own window (#1896) |
> | `tests/popup_state_borrow_test.rs` | The modal loop of a popup (#1725) |
> | `tests/modal_dialog_borrow_test.rs` | The dialog's `DialogHelper::run_modal_loop` (#1940 / #1942) and the OS modal `MessageBoxW` / `IFileDialog::Show` (#1957) |
>
> `MessageBoxW` and `IFileDialog::Show` do not run a loop of their own, but **inside the OS they deliver the already-posted
> `AppMessage`s to the `wnd_proc` of the same thread**, so they belong to the same family (they were excluded in #1940 / #1942 not
> because they are free of danger but because confirmation dialogs exist on almost every route and their number was
> an order of magnitude larger). There are two ways to fix it: for a **notification** (the return value is not used), just
> post `AppMessage::NotifyUser` (`ErrorPresenter::post_notify` / `post_message`), at the price that the notification appears
> one message later. For a **confirmation** (a `bool` drives what follows), as in #1942, leave the gatekeeping and the approval
> decision before the post, and move only the dialog and its cleanup to the delivery destination.
>
> A hole in the scanner itself loosens in the direction of "picking up fewer" and **does not turn red**, so the results of trying it with mutations are
> pinned in each check (resolution of fully qualified paths, the arms of `dispatch_commands!`, thread boundaries, and
> visibility with whitespace, `pub(in a::b)`). **The last one was a real hole found in #1957**: eight functions,
> including the merge point of forwarding `submit_transfer_with_policy` (#1916), had vanished entirely from all three checks.
> For dialogs opened through `DialogService` (`state.services.dialog_service.show_xxx(…)`), the trait object
> prevents following into the implementation, so **the "names of methods that reach a modal loop" are derived mechanically from the implementation side
> (`dialogs/service.rs`)** and used as starting points (#1942). Run it to a fixed point so that methods that only delegate
> (`show_rename_dialog` → `show_input_dialog`) are not missed.
>
> **There are two routes that run a modal loop from a thread other than the UI thread.** The scanner drops the actual arguments of `thread::spawn`, and that is not an oversight but
> **because they are outside this family**—`GetMessageW` pumps only the queue of the thread that called it, so the `wnd_proc` of the UI thread is not re-entered, and
> `WindowState` is not `Send`, so the borrow does not cross threads
> (`the_scanner_stops_at_thread_boundaries` above pins this cut, and the anchor it uses is the first of the two below).
>
> | Route | What it opens | Measurement |
> | --- | --- | --- |
> | `run_login` in `command_handler/auth_orchestrator.rs` | `AuthWaitDialog` | Not measured |
> | [`Win32JobUiDelegate`](../../../src/presentation/windows/job_ui_delegate.rs) | Overwrite confirmation, archive key | Measured in-app in #1958 |
>
> The behavior as a dialog whose owner belongs to another thread (the crossing of `EnableWindow`, the joining of input queues,
> the route in which the owner is destroyed first, two dialogs at once) was measured for the second one in #1958, and it was confirmed that it
> does not differ from a modal on the UI thread. What was measured is placed in the type documentation of `job_ui_delegate.rs`.
> Note that the finding there, "the main window is re-enabled when the inside of a nested modal closes" (#1973), is
> **unrelated to threads** and occurred with a nesting on the UI thread alone as well. In #1973,
> [`dialogs/modal_parent.rs`](../../../src/presentation/dialogs/modal_parent.rs) was changed to hold, for each owner,
> "the set of dialogs currently holding that owner" (what it does not count—the OS
> `MessageBoxW` / `IFileDialog::Show`—is written in its module doc).

---

## Data transfer by pointer

The low-level pattern of transferring heap data through `LPARAM` (`isize`) was consolidated in #685 into the send/receive helpers of
[`app_message.rs`](../../../src/presentation/windows/main_window/app_message.rs).
Callers do not handle raw pointers directly; they only pass an `AppMessage` value.

```rust
// Sender (background thread): boxing and pointer transfer happen inside the helper
post_app_message(hwnd, AppMessage::FileOpProgress(payload));  // PostMessageW (asynchronous)
// send_app_message(hwnd, AppMessage::KeyEvent { vkey });     // SendMessageW (synchronous)

// Inside the helper (sending)
let ptr = Box::into_raw(Box::new(msg));  // give up the ownership
PostMessageW(Some(hwnd), WM_APP_DISPATCH, WPARAM(0), LPARAM(ptr as isize));
// Only when the post fails, reclaim with Box::from_raw by itself to prevent a leak

// Receiver (UI thread, exactly once at the top of app_messages::handle)
let app_msg = unsafe { from_lparam(lparam) };  // take the ownership back with *Box::from_raw
match app_msg { /* dispatch per variant */ }
```

Because `Box::into_raw()` (the send helper) and `Box::from_raw()` (`from_lparam`) always form a pair for each
transported item, memory leaks and double frees are prevented. Because what is carried is always the single type `Box<AppMessage>`,
this reclaim completes in one monomorphic route.

---

## Relaying keyboard events

`SendMessageW` (synchronous) is used to relay key events to the main window.  
Unlike `PostMessageW`, it returns to the caller only after the handler has finished processing.

The starting point of the relay is `KeyEventFilter`, which works not as a low-level keyboard hook but as a **filter inside the message loop**
(`GetMessageW` → `process_keydown()` → `TranslateMessage` / `DispatchMessageW`).
A message for which it returns `true` is consumed without being dispatched.

```
Message loop (run_message_loop in ui_thread.rs, #798)
  └── KeyEventFilter::process_keydown(&MSG)
        ├── handles it itself (intercepting Alt bindings, #1037)
        ├── GlobalKeyHandler::handle()
        └── per-control handlers (ListView / TreeView / AddressBar /
              FilterInput / CommandInput / Preview / PreviewFind. Chosen by determine_active_control)
                    │
                    └── send_key_event_via(provider, hwnd, vkey)
                          └── SendMessageW(hwnd, WM_APP_DISPATCH, …, Box<AppMessage::KeyEvent { vkey }>)
                                └── app_messages::handle() → KeyboardHandler::handle_app_key_event()
```

Only the preview lane (`Preview` / `PreviewFind`, #1362) does not send `KeyEvent` to the main window.
`keyboard/handlers/preview.rs` sends `NFPV_*` messages to the preview host (search within the body, rectangular selection,
chip operations in the Details tab, and so on), and only the copy of the rectangle goes to the main window with `WM_COMMAND`. The search input field
(`PreviewFind`) is a place where text is typed, so it is handled before `GlobalKeyHandler`.

`send_key_event_via` sends through the `KeyboardStateProvider` abstraction, so in tests the mock's
`send_message` can record the send. Synchronous messages that originate in a child window (`CloseTab` / `TabSelected` / `TabSplitHover` /
`ShowCommandOverflow` / `BreadcrumbSegmentClicked` / `BreadcrumbEditRequested` /
`DialogPathCompletion`, and others; see the rows whose send is `Send` in the table above) use
[`send_app_message`] directly (only `BreadcrumbFlyoutRequested` and
`BreadcrumbContextMenuRequested` are posted, as the table above says).

**See:** [`src/presentation/key_event_filter.rs`](../../../src/presentation/key_event_filter.rs) /
[`src/presentation/keyboard/handlers/global.rs`](../../../src/presentation/keyboard/handlers/global.rs) /
[`src/presentation/keyboard/handlers/preview.rs`](../../../src/presentation/keyboard/handlers/preview.rs)

[`AppMessage`]: ../../../src/presentation/windows/main_window/app_message.rs
[`post_app_message`]: ../../../src/presentation/windows/main_window/app_message.rs
[`send_app_message`]: ../../../src/presentation/windows/main_window/app_message.rs
[`send_key_event_via`]: ../../../src/presentation/windows/main_window/app_message.rs
[`from_lparam`]: ../../../src/presentation/windows/main_window/app_message.rs
