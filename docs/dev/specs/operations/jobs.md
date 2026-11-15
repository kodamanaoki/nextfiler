# Job Management Specification

How a file operation that runs in the background looks to the user from submission to its end, and
the screens and settings that manage it: the progress dialog's place in it, the Job List, the
history of completed jobs, the attention request and the finish action.

This document covers what the user sees and can do. Related documents divide the rest:

| Document | What it covers |
| --- | --- |
| [Progress Dialog](../ui/dialogs/progress.md) | The window of one running job: layout, progress values, remaining time, the cancel button |
| [File Operation Jobs](../../architecture/file_operation_jobs.md) | The internals: `FileJob`, `JobManager`, the job lanes and resource keys, the UI delegation interface |
| [Job Queue Visibility](../../architecture/job_queue_visibility.md) | The decision record behind the Job List and the history: what was adopted, what was deferred, and why |
| [Command Specification](commands.md) | What each file operation does to the items (copy, move, delete, …) |
| [Settings and Configuration](configuration.md) | The full description of every `[file_operations]` key named here |

---

## 1. The life of a job

### 1.1 What counts as a job here

A **job** is one operation submitted to the window's `JobManager`: a copy, a move, a delete, a
compress or extract, a rename, a new folder, a verification, a sync scan, and so on. Each main window
has its own `JobManager` (`main_window_initializer.rs`), so a job belongs to the window it was
submitted from, and its `JobId` is numbered per window.

Jobs whose result is carried by a dedicated message to the controller that waits for it
(the **dedicated route**, `CompletionRoute::Dedicated`) are internal reads that come and go with every
navigation: listing a folder, expanding the tree, resolving roles, sorting, generating a preview.
They use no progress dialog, are not counted as processing, and appear in none of the screens in this
document. Everything else is a **user-visible job** (`job_list::is_user_visible`). The decision is
derived from `completion_route` alone and never from a list of operation kinds, so a new operation is
classified by the same declaration (`define_file_ops!`) that decides how its completion is handled.

### 1.2 States

| State | Meaning | Where it shows |
| --- | --- | --- |
| Queued | Submitted, waiting for its turn in its lane (or, with parallel execution, for a resource key held by another job) | Job List "Queued"; the "(N queued)" suffix of the Exclusive progress dialogs ([progress.md §1](../ui/dialogs/progress.md#remaining-count)) |
| Running | A worker has taken it and is executing it | Job List "Running"; its progress dialog |
| Waiting for input | Running, but stopped on an overwrite confirmation or an archive password that the job asked for | The modal dialog; the attention request (§5) |
| Canceling | Cancel was requested and the job has not ended yet | Job List "Canceling"; the progress dialog's "Canceling..." text |
| Ended | One of four outcomes (§4.2) | The completed jobs section of the Job List; for some outcomes an error dialog, the list of items not transferred, or a toast |

`JobManager` itself knows only *Queued* and *Running* (`JobStatus`). *Canceling* is a separate flag
(`JobDescriptor::cancel_requested`, read from the cancel token) and takes priority in the Job List:
a queued job that is canceled stays `Queued` in the registry until a worker takes it out, so without
the flag a row would keep saying "Queued" for as long as the job ahead of it runs.

A job that ends is removed from the registry **before** its completion notification is sent (#450).
From that moment the only records of it are the ones the UI side keeps: the history of completed jobs
(§4) and, for jobs that change items, the persistent operation log (§7).

### 1.3 Order and parallelism

File operations run one at a time in the Exclusive lane (#445), so a second copy submitted during a
first one waits. With `[file_operations] parallel_transfers = true` (#1475; **Jobs > Parallel
execution** in the settings dialog), operations between
unrelated destinations run at the same time and only conflicting ones wait. Verification, the sync
scan, duplicate search and similar jobs run in the Concurrent lane next to the Exclusive one. The
rules for which jobs wait for which are in
[file_operation_jobs.md](../../architecture/file_operation_jobs.md#execution-lanes-445).

The queue cannot be reordered, paused or resumed; the reasons are recorded in
[job_queue_visibility.md](../../architecture/job_queue_visibility.md#deferred).

### 1.4 Canceling

There are two places to cancel from, and both post `AppMessage::FileOpCancel { job_id }` to the
window, which meets at `FileOperationController::handle_file_op_cancel`:

- the progress dialog's Cancel button, and the title bar's close button, Alt+F4 or the system menu's
  Close on it ([progress.md §7](../ui/dialogs/progress.md#7-cancel));
- **Cancel Job** in the Job List (§3.4).

`handle_file_op_cancel` only raises the job's cancel token (`JobManager::request_cancel`). A running
job stops at its next check of the token; a queued job is never executed — when a worker takes it out
it completes at once as canceled (`run_job` checks the token before `execute`). Either way the job
ends through the same completion notification as any other outcome.

### 1.5 A job that panics

A panic inside the job body is caught in `run_job` and turned into an ordinary failure with the text
`error-detail-job-panicked` ("The job terminated abnormally: …", #2626), so the registry entry, the
processing count and the progress dialog are cleaned up and the lane goes on to the next job. A panic
inside a COM or Win32 callback cannot be caught there and ends the process.

---

## 2. Where a job shows up

| Place | What it shows | Scope |
| --- | --- | --- |
| Progress dialog | One window per running job that reports progress, with its own Cancel button and the finish action combo | The job ([progress.md](../ui/dialogs/progress.md)) |
| Status bar | "Processing... (N)" (`status-processing`) while N jobs of the window are unfinished | The window ([status_bar.md](../ui/status_bar.md)) |
| Job List | The running and queued jobs, and the completed jobs of the session (§3, §4) | The window that opened it; one list per main window (§3.6) |
| Error dialog | The error text of a failed job (not shown for a cancellation, nor when the list of items not transferred or a creation toast already explains the failure) | The job |
| Items not transferred | The list of items a transfer skipped or failed on, with a retry (#1904) | The job |
| Toast | Results of some operations (for example a partial failure of a batch folder creation, the count of an unblock) | The job |
| Notification history | Copies of toasts that have disappeared (#1411) | The window |
| Operation Log | The persistent record of operations that changed items (§7) | All sessions |

The status bar count (`processing_tasks_count`) and the "(N queued)" suffix of the progress dialog
are different counts on purpose: the former counts every unfinished user-visible job of the window
across lanes, the latter only the jobs queued in the Exclusive lane
([progress.md §1](../ui/dialogs/progress.md#remaining-count)).

---

## 3. Job List

The Job List (#2019, `presentation/dialogs/job_list_dialog.rs`) shows the running and queued jobs of
the window and lets the user cancel one of them. Its lower half is the history of completed jobs (§4).

### 3.1 Opening it

- Menu: **Tools > Job List...**.
- Command: `jobs` (aliases `job-list`, `queue`, `tasks`), from the command palette or a key bound
  in `[keybindings]`. There is no default key.

Both post `AppMessage::ShowJobList`, delivered to `open_job_list` in `app_messages.rs`.

### 3.2 One list per main window, modeless

- There is **at most one** Job List per main window. Running the command while that window's list is
  open brings it to the front and refreshes its rows instead of opening another (§3.6 for several
  windows).
- It is **modeless**: the main window stays usable while it is open, and the list keeps updating.
  It must not be made modal; the reason (a `&mut WindowState` alive across a modal loop) is in
  [job_queue_visibility.md](../../architecture/job_queue_visibility.md#make-the-container-modeless).
- It is an owned popup of the window that opened it, so it is destroyed together with that window.
- It follows DPI changes when it is moved to another monitor (fonts, control positions and column
  widths are recomputed from one layout function, `control_layout`).

### 3.3 Running and queued jobs

The upper list has four columns:

| Column | Content |
| --- | --- |
| Operation | The operation label noted at submission ("Copying...", …). A job submitted by a route that noted no label shows the name of its operation kind instead, so that no job disappears from the only place it can be canceled from |
| Target | A summary of the items and the destination ("report.txt and 3 more → D:\backup"). Empty for an operation without one. Names go through `display_safe` (#1987) |
| Submitted | The submission time, `HH:MM:SS` (no date: every row is minutes old at most) |
| Status | **Queued**, **Running** or **Canceling** (§1.2) |

- Rows are in submission order (ascending `JobId`).
- Below the list, a summary line says "N job(s) running or waiting." (`job-list-summary`), or "No jobs
  are running or waiting." (`job-list-empty`) when there is none.
- Selection is single. The selection is remembered by `JobId`, not by row number, and restored after
  each refresh; if the selected job is gone (it ended), the selection becomes empty rather than moving
  to whatever job now occupies that row.

### 3.4 Canceling from the list

**Cancel Job** is enabled only while a row of the upper list is selected. It posts
`FileOpCancel` for the selected `JobId` (§1.4). The row then shows **Canceling** until the job ends and
moves to the completed section as **Canceled**. A queued job ends only when a worker takes it out, so
in the Exclusive lane its row stays **Canceling** until the job ahead of it has finished (measured in
#2837: a queued copy behind an 8 GiB copy showed Canceling within 155 ms of the click and left the
list together with the running copy, about 12 seconds later; nothing was written for it).

### 3.5 Refresh

The list is refreshed by one 400 ms timer (`REFRESH_INTERVAL_MS`). The transition from Queued to
Running happens on a worker thread and is not notified to the UI, so a timer is needed anyway, and it
is the only driver. On each tick the window posts `AppMessage::RefreshJobList` to its owner, which
rebuilds both sections from `JobManager::list_jobs()`, the noted operation labels and the history
(`job_list_snapshot`) and pushes them back. A section whose rows are unchanged is not touched, so the
selection does not jump while nothing happens, and a new completed row does not disturb the selection
among the running ones.

### 3.6 Several main windows

Each main window has its own jobs and its own history (§1.1, §4.1), and `JobId` is numbered from 1 in
each window, so the same number names unrelated jobs in two windows. Each main window therefore gets
**its own Job List** (#2938):

- The list belongs to the window that opened it (its owner) for its whole life. Its rows come only
  from that window, and the refresh timer and Cancel Job are posted only to that window, so Cancel Job
  always reaches the job whose row was selected.
- Running `jobs` from another window opens that window's own list (or brings it to the front if it
  is already open). The lists of other windows are left as they are.
- The open lists are registered per owner in `job_list_dialog::ACTIVE`; rows are pushed with
  `set_rows_for(owner, …)`, which finds only the owner's list, and a list also refuses rows whose
  sender is not its owner.
- Closing a main window destroys only its own list (it is an owned popup of that window).
- The lists of all windows share one title. A list opens centered on its owner and, as an owned popup,
  stays above that window and is minimized with it, which is what tells two lists apart; the title
  does not name the window.

Before #2938 the list was one per process and always read from the window that first opened it: `jobs`
from a second window showed that window's rows for one refresh only, and Cancel Job pressed in that
moment was posted to the first window with the second window's `JobId`.

### 3.7 Keys and closing

- **Close** is the default button: Enter and Esc both close the list, and Tab moves between the
  controls. These come from `IsDialogMessageW`, which the main message loop calls only for messages
  addressed to an open list or its children (`job_list_dialog::pretranslate`), so a list never eats
  the main window's keys.
- Closing the list does not affect any job, and the history stays: it is owned by the window, not by
  the list.

---

## 4. Completed jobs

The lower half of the Job List shows how the jobs of this session ended (#2020,
`presentation/components/job_history.rs`).

### 4.1 What is kept

- Every user-visible job (§1.1) that ends is recorded once, at the merge point of completion
  notifications, `FileOperationController::handle_file_op_complete`.
- The latest **100** entries (`JOB_HISTORY_CAPACITY`); older ones are dropped first.
- **Within the session only**, and **per window** (`UIState::job_history`). Closing and reopening the
  list keeps it; closing the window or the application discards it. The persistent record is the
  Operation Log (§7).

### 4.2 Columns and outcomes

| Column | Content |
| --- | --- |
| Operation | The noun of the operation kind ("Copy", "Delete", …; `FileOperationLogic::get_operation_name`), not the progressive form shown while running. Undo and Redo show the kind of the operation they performed |
| Target | The same summary as in the upper list |
| Finished | The completion time, `YYYY/MM/DD HH:MM:SS` (a session can span days) |
| Outcome | One of the four values below |

| Outcome | When |
| --- | --- |
| Succeeded | The job returned success and reported nothing |
| Incomplete | The job returned success but some items were not transferred (skipped by the conflict policy, failed individually; #1904) |
| Failed | The job returned an error other than cancellation, a panic included. A failure settled on the UI side after the job succeeded takes precedence — for example the save failure of applying view settings to a subtree (#485) |
| Canceled | The job ended because it was canceled, while running or while queued |

The rows are newest first. The heading says "Completed jobs (last N)" (`job-list-completed-header`),
or "No jobs have completed in this session yet." when the history is empty.

### 4.3 Details

Selecting a completed row shows its details in the read-only box below the list. The text can be
selected and copied, and scrolls when it is long.

- The first line is the error text, if the job failed — the same text the error dialog shows.
- Then, if items were not transferred, a heading ("Items not transferred (N):", or the variants for a
  copy or move with verification) and one line per item: `name [location]: reason (detail)`. The
  location is omitted on file systems with flat IDs, and the detail when there is none. At most 200
  items are listed (`MAX_DETAIL_ITEMS`), followed by "… and N more".
- Names and locations go through `display_safe`, so a bidirectional control character in a name cannot
  reverse the rest of the line.
- Retrying is not offered here; that remains the job of the list of items not transferred, which
  appears when the job ends.

The texts are resolved when the entry is recorded and keep that language if the UI language is changed
later; only the Outcome column is translated again on every refresh.

The history and the notification history (#1411) overlap for failed jobs, and both keep them: the
notification history is a copy of toasts and has no target or `JobId`, while this one records how each
operation ended, successes and cancellations included.

---

## 5. Attention request

When a window's work ends, or when a job stops to wait for the user's answer, the window can draw the
user's attention (#2669, `presentation/windows/attention.rs`). It is a permanent setting, off by
default, under **Jobs > Attention** in the settings dialog:

| Key in `[file_operations]` | Effect |
| --- | --- |
| `attention_flash_taskbar` | Flash the taskbar button when the window is not in the foreground, or is minimized |
| `attention_restore_minimized` | Restore the window if it is minimized, without activating it |

### 5.1 Triggers

- **The window settled**: the moment the window goes from "has an unfinished job or a running command
  sequence" (`processing_tasks_count > 0 || command_sequence.is_some()`) to neither. It is judged per
  window, not per job: other windows may still be busy, and between the steps of a built-in command
  sequence (#1536) or among parallel jobs it does not fire; it fires once, when the last one ends.
- **Waiting for input**: right before a job's overwrite confirmation or archive password prompt is
  shown (`Win32JobUiDelegate::ask_overwrite` / `ask_archive_password`, the only routes by which a job
  asks the user). The request is made inside the gate for job-originated modals, after the job has
  passed it: while the job is still waiting at the gate, it has not asked yet.
- Confirmations the UI shows before submitting a job (such as the delete confirmation) are not
  triggers: the user is operating at that moment.

Both post `AppMessage::RequestAttention` and are applied on the UI thread. For the settled trigger the
window is checked again on delivery; if a job was submitted in between (a move into a new folder, the
next step of a sequence), nothing happens and the completion of that job fires it instead.

### 5.2 Behavior

- **Restore**: if the window is minimized and `attention_restore_minimized` is on, it is shown with
  `ShowWindow(SW_SHOWNOACTIVATE)`, which restores it **without activating it**. `SW_RESTORE` activates
  the window and takes the foreground even when the foreground belongs to another process
  (measurement), and since all main windows run on the same UI thread (#798) it takes it from another
  main window too — keys the user was typing elsewhere (Del, Enter) would then hit the selection of the
  restored window. `SW_SHOWNOACTIVATE` does not move the foreground, and a window that was maximized
  before it was minimized comes back maximized (measurement).
  At the completion of a job, however, `restore_parent_and_close`, which closes the progress dialog,
  makes the minimized main window the thread's active window, so the moment it is restored it comes to
  the foreground (measured by the backtrace of `WM_ACTIVATE`). If the foreground moved, it is returned
  to the previous foreground window with `SetForegroundWindow` (this is allowed because the process has
  just become the foreground; the log says `attention: restored window took the foreground;
  returned=…`).
- **Flash**: if `attention_flash_taskbar` is on and the foreground window is not this main window (nor
  one of its owned windows), `FlashWindowEx(FLASHW_TRAY | FLASHW_TIMERNOFG)` flashes the taskbar
  button; the OS stops it when the window comes to the foreground. Restoring from minimized does not
  bring the window to the foreground, so it flashes after a restore too. The condition is
  `flash_enabled && (foreground != ThisWindow || iconic)` (`attention::decide`): **a minimized window
  flashes even if it appears to be the foreground**, because the user cannot see it.
- A window stored in the system tray by resident operation (`[resident]`; `IsWindowVisible` is false; it has no
  taskbar button) gets neither.
- Each decision is logged as `attention: reason=… iconic=… foreground=… restore=… flash=…`.

---

## 6. Finish action

A power operation can be reserved to run after **all** jobs of **all** windows have ended (#1460,
`presentation/windows/finish_action.rs`). Unlike the attention request (§5), it is a one-shot
reservation, not a setting.

### 6.1 Items and reservation

- The **When done** combo sits in every progress dialog, single file and multiple files alike, as a row
  of its own above the button band ([progress.md §12](../ui/dialogs/progress.md#12-finish-action-1460)).
- The items are **Do nothing / Sleep / Hibernate / Shut down**. Operations this machine cannot perform
  are not listed (the items of a combo cannot be disabled one by one, and a listed one could be chosen
  and fail at 0 seconds). Availability is decided by `power::is_available` (`GetPwrCapabilities`):
  sleep needs S1 to S3 or Modern Standby (AoAc), hibernate needs S4 and a hibernation file. The position
  of an item in the combo does not match its position in `FinishAction::ALL`, so the item data holds the
  position in `ALL` and it is read and written through that.
- There is **one reservation per process**. Whichever dialog changes it, `finish_action::set_reservation`
  reflects it to every registered combo with `CB_SETCURSEL`. It is not saved in the settings.
- After it runs or is canceled it returns to Do nothing.

### 6.2 Judging "all jobs ended"

- The judgment covers the whole process (all windows). Each window writes
  `processing_tasks_count > 0 || command_sequence.is_some()` to the ledger (a thread-local in
  `finish_action.rs`), and the moment every window becomes idle is "ended".
- The writing points are the submission merge point `record_job_submission`, the completion merge
  point `handle_file_op_complete`, the start and end of a built-in command sequence (#1536), and the
  window's `WM_DESTROY` (`forget_window`).
- **A window destroyed while still busy is not counted as settled.** Closing a window does not make
  `JobManager` stop a running job, and the completion does not reach the destroyed window, so it cannot
  be counted. Such a window stays in the ledger as an orphan, and in that process the reservation never
  fires (the safe side). When an orphan appears, an existing reservation is removed (every combo returns
  to Do nothing) and the remaining windows are told with a toast (`finish-action-orphaned`). After that,
  choosing a reservation in a combo returns it to Do nothing with a toast saying that it cannot be
  reserved (`finish-action-unavailable`).
- Jobs of the dedicated route (§1.1) are not counted.
- At the moment every window settles, if something is reserved, `AppMessage::CheckFinishAction` is
  **posted**, and the countdown window opens after the destination checks again. The settling point is
  in the middle of completion handling or of a sequence's judgment, and posting keeps the judgment from
  being fixed before the rest of it (the next submission) has run.

### 6.3 Countdown

- A modeless, topmost window (`NextFilerFinishActionWindow`, titled "All jobs finished") counts down 60
  seconds (`COUNTDOWN_SECONDS`).
- Every second, `tick_decision`:
  - The reservation was removed, or a job ran again → close the window and return to waiting (the
    reservation is kept). "Ran" is judged not only by the state but also by the generation of the ledger
    (the number of times a window entered processing): a short job that starts and ends within the
    second (a rename, …) looks settled at the time of the check. If another check arrives while the
    window is open, it counts again from 60 seconds with the operation reserved at that time (a
    reservation changed while it was open is replaced with the new operation).
  - Some main window is disabled by a modal dialog → stop the seconds. While a screen owned by the main
    window waits for the user's decision (an error, the list of items not transferred, a sync preview),
    nothing runs. A modal owned by something other than the main window does not disable the main
    window, so this judgment does not catch it.
  - 0 seconds → run.
- **Run now** runs without waiting, and **Cancel** (the default button; Enter and the close button also
  cancel) cancels together with the reservation. Run now goes through the same conditions as the
  per-second check: if a job ran again or the reservation changed, it closes without running and returns
  to waiting, and if a modal is waiting for a decision it does nothing (pressed without that check, it
  could cut the power during the write of a copy started in another window).
- Esc (`IDCANCEL`) works only in the main window's ordinary message loop; it does not pass through
  `pretranslate` inside a modal loop, and the countdown itself is stopped during that time.
- The countdown window is owned by the main window, so closing the main window destroys it too. Any
  destruction other than closing itself (cancel, run, abort) is treated as a cancellation: the
  reservation is removed and the remaining windows are told with a toast
  (`finish-action-cancelled-window-closed`). Minimizing the main window hides it too (`WS_EX_TOPMOST`
  only changes the Z order), and the countdown goes on while it is hidden.

### 6.4 Execution

- Sleep and hibernate use `SetSuspendState`. Shut down enables `SeShutdownPrivilege` and calls
  `ExitWindowsEx(EWX_SHUTDOWN | EWX_POWEROFF)`. The settings are saved by the existing `WM_ENDSESSION`
  handling (#2194).
- Failures and the withdrawal of the reservation are shown as a toast through
  `AppMessage::FinishActionNotice` (`finish-action-failed`, …).
- A debug build **runs empty by default**: unless the environment variable
  `NEXTFILER_FINISH_ACTION_LIVE` is set, it writes `finish action: would execute <X>` to the log instead
  of running (a release build does not read the variable and always runs). Several sessions verify debug
  builds on the development machine at the same time, so the default is on the safe side, where a
  forgotten flag cannot take the whole machine down.

---

## 7. Relation to the Operation Log

The **Operation Log** (Tools > Operation Log..., command `operation-log`; #1449) is recorded at the same
merge point as the history of completed jobs and from the same record, but differs in what it keeps:

| | Completed jobs (§4) | Operation Log |
| --- | --- | --- |
| Lifetime | The session, per window | Persistent (`operation_log.jsonl` next to the executable) |
| Size | 100 entries | `[file_operations] operation_log_max_entries` (default 1000, `0` disables) |
| What is recorded | Every user-visible job | Only jobs that change items (`FileJob::log_subjects` is `Some`), plus restoring, deleting and emptying in the Recycle Bin, which the shell runs without a job (#3030; recorded where those three merge, not here) |
| Per-item detail | Items not transferred, with reasons | Every source and landing, up to 1000 items per entry |

The design of the log is in
[job_queue_visibility.md](../../architecture/job_queue_visibility.md#persistent-operation-log-1449).

---

## 8. Implementation files

| File | Role |
| --- | --- |
| `src/application/job_manager.rs` | `JobManager`, `JobStatus`, `JobDescriptor`, `list_jobs`, `request_cancel`, `run_job`; `define_file_ops!` and `file_op::completion_route` |
| `src/presentation/components/job_list.rs` | `is_user_visible`, building the rows of the running and queued jobs |
| `src/presentation/components/job_history.rs` | `JobHistory`, `JobOutcome`, `outcome_of`, the rows and details of completed jobs |
| `src/presentation/dialogs/job_list_dialog.rs` | The Job List window |
| `src/presentation/windows/main_window/app_messages.rs` | `open_job_list`, `refresh_job_list`, `job_list_snapshot`, `request_attention` |
| `src/presentation/windows/window_state/file_operation_controller.rs` | `handle_file_op_complete` (the recording point of the history) |
| `src/presentation/windows/window_state/file_operation_controller/operations.rs` | `handle_file_op_cancel` (the cancel merge point) |
| `src/presentation/windows/attention.rs` | The attention request |
| `src/presentation/windows/window_state/op_label.rs` | `OpLabel`, the operation label and the target summary noted at submission |
| `src/presentation/windows/finish_action.rs` / `src/presentation/dialogs/finish_action_countdown_dialog.rs` | The finish action ledger and the countdown |
| `src/domain/finish_action.rs` | `FinishAction` and `FinishAction::ALL` |
| `src/infrastructure/power.rs` | Availability (`is_available`) and execution of the power operations, `NEXTFILER_FINISH_ACTION_LIVE` |

i18n keys: `job-list-*`, `menu-job-list`, `cmd-job-list`, `status-processing`, `progress-remaining-jobs`,
`progress-dialog-cancelling`, `error-detail-job-panicked`, `finish-action-*`, `settings-attention-*`,
`dialog-settings-category-jobs`, `dialog-settings-category-file-operations-attention`.
