# Job queue visibility and splitting the execution model

This records the conclusions of the examination Issue #1354 (the job list UI) and #1475 (automatic
parallelization of the copy queue). The two look like independent features, but the investigation
found that **the premise of one is the other**, so they are put into one document (details in the
section "Conclusion of #1475").

For the current implementation itself, see [file_operation_jobs.md](file_operation_jobs.md). The
specification as the user sees it today is in [Job Management](../specs/operations/jobs.md), and this
document is **a record of examination and decisions**, and #2018 to #2022 and #1475 are implemented
(each section carries "done" or "resolved"). Passages that say "at filing" or "at the time" are
measurements from that point and do not describe today's code. When something is added from here on,
follow the decisions left here (the reasons for deferring, and the invariants to keep).

## Measurements of the current state

The sentence in the Issue body, "jobs waiting in the Exclusive lane's queue are invisible to the UI",
is correct, but the breakdown of what is missing is finer than the body says. The results counted
before starting are kept here.

| Point | Measurement |
| --- | --- |
| Enumerating waiting jobs | **At filing, the state could be obtained but there was no API.** `submit()` puts `Queued` into the registry at submission, and `run_job` changes it to `Running` only when it starts running, so "the set of `JobId`s that are waiting now" **existed** in the registry even then. What was missing were the enumeration API and the descriptive metadata, and **both were added in #2018** (`JobEntry` / `JobManager::list_jobs()`) |
| The **order** of waiting jobs | **It could not be obtained at filing.** The Exclusive lane was a `crossbeam_channel::unbounded()`, the bodies of waiting jobs were inside the channel, and the channel could neither be peeked into nor have elements removed from it (only the count could be had with `Sender::len()`). **This is the reason for deferring reordering**, not a reason why enumeration was impossible. **With #1475 the waiting queue moved to the `queue: VecDeque<Pending>` that the `Dispatcher` holds, and the channel became only the entrance (`Sender<Submission>`)** (`job_manager.rs`). The queue is the Dispatcher thread's private property, so reordering from outside would require adding a control message to the Dispatcher |
| Canceling a waiting job | **Already possible.** `submit()` registers the token at submission, and `run_job` looks at the token before `execute()`, and if it is raised it does not run and sends the completion notification as `Cancelled`. **What is missing is only a UI that names a JobId** |
| The contents of the registry | At filing it was a `HashMap<JobId, JobStatus>` and held only the two values of the state (**it does not hold what job it is or what it targets**). **#2018 widened it to `JobEntry` (state / lane / `op_type` / submission time) and added `list_jobs()`.** That `job_status()` has no production user (the only readers are tests) is as of #450 |
| The material the UI side holds | At filing, `WindowState.ui.pending_op_labels: HashMap<JobId, String>` held **only a generic text**, so two copies side by side could not be told apart. **#2018 split it into `OpLabel { operation, target }`** (`presentation/windows/window_state/op_label.rs`). `target` has the form "`report.txt` and 3 more → `D:\backup`", and the merge point of each verb (transfer / delete / single rename / batch rename / duplicate) builds it at submission |
| Coverage of the labels | At filing there were 18 production places that raise `current_op_label`, and `CreateDir` / `CreateFile` / single `Rename` / `CreateFromTemplate` / `Compress` / **`Extract` of a whole archive** / `Split` / `Join` / `RestoreAllItems` (the empty-the-Recycle-Bin side of #1326) had none, so they became an **empty string** through the `unwrap_or_default()` of `build_operation_label`. **#2018 added a verb to these 9 routes, making 27 places, and `tests/job_bookkeeping_convergence_test.rs` pins it as a set** (adding a new submission route without a label turns it red). Note that restoring selected items (`handle_restore_items`) does not start a job and runs synchronously on the UI thread, so it never appears in the list in the first place |
| Operations whose label is **not shown in the progress dialog** | `RestoreAllItemsJob::execute` never calls `ctx.progress` (the substance is the `undelete` verb of `IContextMenu` for each item, and the shell shows progress in its own window, `OperationStatusWindow`). Without a progress notification `handle_file_op_progress` does not enter `create_progress_dialog`, so **a progress dialog itself does not exist for "Restore All"** (measured 2026-09-09. While a Recycle Bin of 1000 items and 320 MB takes 56.6 seconds, `NextFilerMultiFileProgressDialog` never appears, visible or invisible). `progress-operation-restore-all` is pushed into `pending_op_labels`, so **this text can actually be shown only once the list of #2019 is in**. By the same logic, new folder / new file / template / single rename finish before any progress arrives, so the label cannot be seen by eye in the app |
| History of completed jobs | At filing there was **none.** The registry deletes the entry just before the completion notification (#450; a design decision that it is dedicated to tracking running jobs). The notification history (#1411) keeps only what went through `ToastManager::show()`. **A successful completion shows no toast, so it is not recorded. A failure is recorded as a toast only when its severity is `Notice` / `Recoverable`** (`ErrorPresenter::routes_to_toast`; a failure of split / join, and `AlreadyExists` / `Unsupported`, apply), but it carries no `JobId` and does not tell what the operation targeted. **#2020 put it into `UIState::job_history` (`presentation/components/job_history.rs`)**—see the section "History of completed jobs" below |

### The bookkeeping merge point was three, not one (consolidated in #2018)

The doc comment of `with_job_manager_history` said "**every file operation job goes through here**",
but measurement showed this was false. Counting `processing_tasks_count += 1` (= the line that counts
a submission) found 3 places.

| Place | Operations that pass | `pending_parent_reloads` |
| --- | --- | --- |
| `FileOperationController::with_job_manager_history` | File operations in general | Pushes |
| `FileOperationController::start_apply_view_props` | Applying view properties to a subtree (#485) | **Does not push** |
| `UndoController::finish_submit` | Running Undo / Redo (#541) | **Does not push** |

The latter two had copied out the same cleanup (the count, the label, the status bar update, and
rebuilding the labels of the dialog) by themselves. **If the job list could not receive material from
all three places, it would lose entries during Undo and during applying view properties only**, so
this was folded into one before the descriptor was added. This is the shape that #1306 stepped on once
(a submission route written on its own quietly drops things) coming back, and only a doc comment was
keeping "the merge point is one".

**The current merge point is the single `FileOperationController::record_job_submission`**, and all
three routes call it. The registrations specific to a route (parent reload / history context / the
collection target of a subtree application / Undo's pending) are left with the caller—the latter two
do not push, and that is the correct behavior, so they must not be moved into the common part.

**That it is the only one is guarded by a check, not by a doc.** `tests/job_bookkeeping_convergence_test.rs`
counts the additions to `processing_tasks_count` and `pending_op_labels.insert` with the `syn` AST, and
turns red if they appear anywhere other than `record_job_submission`. So that it does not stay green
when the scan falls entirely to "out of scope", it places a sample listing the ways of writing it (a
positive control) and a lower bound on the number collected from the real tree, as a pair.

### "N remaining" was counted across lanes (fixed in #2022)

The `progress-remaining-jobs` ("(N queued)") attached to the operation label of the progress dialog
was at first `processing_tasks_count - 1`, and the doc explained it as "the number of remaining jobs
piled in the Exclusive queue". But what `processing_tasks_count` counts is all the jobs whose
`CompletionRoute` is `Generic` / `GenericNoRefresh`, and **the Concurrent lane's `APPLY_VIEW_PROPS` /
`SYNC_SCAN` / `HASH_FILES` / `FIND_DUPLICATES` get mixed in**. These are not waiting but already
running, so they do not match what the word "remaining" points to. It was split off into a derived
Issue as an existing small defect, and #2022 changed it to count, from the descriptors of
`list_jobs()`, those with **`lane == Exclusive` and `status == Queued`**
(`FileOperationController::queued_exclusive_count`). `processing_tasks_count` is kept as it is for the
status bar.

Narrowing by `status` alone recurs in another form. `submit()` also puts a Concurrent job into the
registry as `Queued`, and the spawned thread makes it `Running` after entering `run_job`, but the
update of the label (`record_job_submission` → `refresh_progress_dialog_labels`) runs synchronously
with that `submit()`. A Concurrent job at the moment of submission first looks `Queued`, and the label
is not updated until the next submission or completion, so "(1 queued)" keeps showing until the end of
the verification.

The same gap exists at the head of Exclusive (pointed out in the review of PR #2048). An Exclusive job
submitted while the lane is free is also still `Queued` at the moment the label is built, and the
worker takes it and writes `Running` only after that. Counted as it is, "(1 queued)" gets attached to
the dialog of the verification (Concurrent). Without adding a notification route that updates the label
on the `Running` transition, it was solved while keeping the pure function by **subtracting the head
one when there is no `Running` in Exclusive**—if nothing is running, the dispatcher always wakes the
head, so the head is not waiting (at the time of #2022 the same could be said because the worker was a
single thread). With parallel execution (`parallel_transfers` enabled, #1475) there are also jobs
running at the same time in Exclusive, so a non-conflicting job submitted while some job is running is
also about to run, yet is counted as `Queued`. The keys are known only to the dispatcher and this pure
function cannot tell them apart—that portion disappears by redrawing the labels of all windows at the
moment a window opens (`handle_file_op_progress`) (the doc of `queued_exclusive_count` in
`file_operation_controller.rs`).

## Conclusion of #1354: add a list UI (do not close it as considered)

Option 3 of the Issue (close it if "the current progress dialog is enough") is not taken. There are
two reasons.

1. **The cancellation mechanism already reaches waiting jobs, and only its entrance is missing.** A
   state in which most of the implementation is done and only the UI is lacking cannot be called
   "enough".
2. **As long as the Exclusive lane is serial, a waiting queue necessarily forms.** All file operations
   are made serial on the grounds that even `CreateDir` and `Rename` can become slow on cloud / remote
   FSs (#445). The very design that chose serialization demands making the waiting queue visible.

Requirements have been gathered widely in the survey Issues (PPx `*job` #1331 / TC BTM #1333 / Dyna #1334
/ OC Taskmaster #1335 / DOpus Jobs Bar #1338 / Files #1341), so adoption or deferral is stated
explicitly.

### Adopted

- **A list display of running jobs and waiting jobs** (kind, target, submission time, state)
- **Individual cancel from the list** (both running and waiting. The mechanism already exists)
- **An in-session history of completed jobs** (to look back at results and errors; the source of the
  requirement is Dyna's message screen). Rather than putting the completed state back into the
  registry, it is kept as **a separate ring buffer** like the notification history (#1411)—this avoids
  breaking #450's "the registry is dedicated to tracking running jobs", and there is already a
  precedent for managing the maximum count

### Deferred

| Requirement | Source | Reason for deferring |
| --- | --- | --- |
| Reordering the queue | TC BTM | The reason at filing was "it cannot be realized as long as the waiting queue is a `crossbeam_channel`". With #1475 the waiting queue moved to the `Dispatcher`'s `VecDeque<Pending>`, so **this reason no longer holds**. Reordering is still not implemented, and no re-examination under the new premise has been done yet. When re-examining, look at whether swapping the order is consistent with the no-overtaking rule of "solving it by reserving keys" below |
| Pause / resume | TC BTM / DOpus Jobs Bar | `IFileOperation` has no suspension mechanism. Only the streaming route (`cross_fs_copy_items`) can be stopped, so it splits in a way that **the same "pause" button does not work for local-to-local but works across clouds**. An operation whose meaning changes by route is not put in the UI |
| Adding manual entries (`sleep:` and the like) | TC BTM | NextFiler has no vocabulary for assembling jobs from outside, and the foundation is too large for the use |
| Specifying the conflict resolution in advance, before the job starts | OC Taskmaster | A separate feature, and a receptacle already exists (#2017 "specify the conflict policy per transfer", split off from the examination of #1352). It is not handled here |

**Permanent routes** such as the resident bar (DOpus Jobs Bar) and the status center (Files) are
reasonable as requirements but involve a layout overhaul ([layout.md](../specs/ui/layout.md)), so the
list itself is built first and they are decided separately. The first route is the "Tools" menu and the
command palette, placed next to the notification history (#1411).

## Make the container modeless

**The job list is built as a modeless window.** It must not be made modal (`DialogHelper::run_modal_loop`).

The reason is borrowing. While it is open, the list must keep reflecting the progress and completion of
jobs, which means it keeps processing `AppMessage`, and that means re-entering `wnd_proc` from inside a
modal loop. This is exactly the family that #1940 / #1942 / #1957 have just closed, "a `&mut WindowState`
across a modal loop": the `wnd_proc` that is re-entered while the `&mut WindowState` passed by
`dispatch_commands!` is still alive makes another `&mut` from `GWLP_USERDATA`. Copying the rows into
owned values does not close it, because the outer mutable reference stays alive.

There are already precedents.

- **The progress dialog is modeless** (`WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_BORDER`, not passing
  through `run_modal_loop`). The UI thread updates it by calling `set_progress` /
  `set_operation_label` directly. The job list can follow this container as it is
- **The notification history is modal** (`run_modal_loop`). That one holds up only because it merely
  shows a snapshot as of the time it was opened and needs no live update. **Building the list in the
  same form would not hold up**

What was decided in the implementation (#2019):

- **The update is driven by a single timer.** The `Queued → Running` transition happens on the worker
  thread (`set_status` of `JobManager::run_job`) and **is not notified to the UI**. Even if hooks were
  added to submission and completion, this transition alone could not be picked up and a timer would
  still be needed, so instead of increasing the drivers to two there is only a 400 ms timer. If the
  contents are the same as last time the ListView is not touched at all, so the selection does not jump
  while nothing is happening
- **Internal read jobs are not shown in the list.** `list_jobs()` returns all unfinished jobs, so it
  includes even `LIST_DIR` / `TREE_EXPAND` / `ROLE_RESOLVE` / `SORT` / `PREVIEW`. The narrowing is
  decided only by `completion_route(op_type) != Dedicated`, and **the op kinds are not enumerated**—
  enumerating would silently drop the op added next, which falls into neither classification
- **The state column has 3 values.** In addition to "Queued / Running", it shows "Canceling".
  `request_cancel` only raises the token and does not change the registry, and **a waiting job stays
  `Queued` until the worker takes it**, so drawing by `JobStatus` alone would leave the row unchanged
  even when cancel is pressed—if a one-hour transfer is running at the head, it stays that way for one
  hour, and it looks like **a button that does nothing when pressed** (the same way of breaking as
  #1183; it actually looked that way in the in-app verification of 2026-09-09). The flag is
  `JobDescriptor::cancel_requested` (`list_jobs()` reads it from the token)
- **A modeless window cannot receive dialog key handling by itself.** Both the cycling of `Tab` and the
  cancel of `Esc` are behaviors that `IsDialogMessageW` makes, and the message loop of the main window
  does not call it (that is why neither works in the progress dialog). The message loop is
  `run_message_loop` in `ui_thread.rs` (#798; not `MainWindow::run`), and from there it calls a
  pre-processing step that "passes to `IsDialogMessageW` only when the destination is the list or its
  children" (`job_list_dialog::pretranslate`; `finish_action_countdown_dialog::pretranslate` of the
  countdown window of the completion action #1460 has the same form). What actually calls
  `IsDialogMessageW` is that function in each dialog module and the modal `DialogHelper::run_modal_loop`,
  and the loop body does not call it

## Where to put the descriptor

One row shown in the list is made of two kinds of material. The places are separated.

**This section is implemented in #2018.** The decision on the places is as follows, and it is in as is.

| Material | Owner | Reason |
| --- | --- | --- |
| `JobId` / `JobStatus` / `JobLane` / `op_type` / submission time | **`JobManager`** (the registry value was widened to `JobEntry` and `list_jobs()` added) | **Only the JobManager knows whether a job is waiting or running.** The UI side's `processing_tasks_count` distinguishes neither the lane nor the state |
| Display text ("Copying: `report.txt` and 3 more → `D:\backup`") | **UI side** (`OpLabel { operation, target }`; `op_label.rs`) | i18n (`fl!`) is not brought into the application layer. The summary of the target is material known only at submission, and has the same nature as `current_op_label` |

The idea of having the `JobManager` side hold the display strings was not adopted. `op_type` is already
declared by `define_file_ops!` as a single source (the same input as `CompletionRoute`), and the UI can
look up the text from `op_type`. Conversely, the idea of completing it on the UI side alone is not
adopted either—it cannot tell waiting from running, so the main purpose of the list is not met.

**The summary of the target is built at the merge point of each verb.** At the 5 places
`submit_confirmed_transfer` / `submit_delete` / `submit_single_rename` / `submit_batch_rename` /
`submit_duplicate`, `target` is added afterwards to the label that has already been raised (the same
merge point that the tag follow-up #1319 uses). It is not distributed to each of the 27 places that
raise a verb because it is the merge point that holds `(sources, dest)`. Names always go through
`display_safe` (#1987; `fl!` is `set_use_isolating(false)`, so a `U+202E` left in a name reverses even
the order of the destination path that follows).

**`target` is not shown in the progress dialog.** The operation label is a single-line STATIC with a
height of 20 px (`OPERATION_LABEL_H` in `file_progress_dialog.rs`), and a long summary would be cut off
if it were run. `build_operation_label` builds only `operation` + the remaining count. What reads
`target` is the list of #2019.

## History of completed jobs (#2020)

The lower part of the list has a "Completed jobs" section. The material is `UIState::job_history` (the
`JobHistory` of `presentation/components/job_history.rs`), and **the completed state is not put back
into the registry**—#450's "the registry is dedicated to tracking running jobs" stays as it is. Four
things were decided.

| Point | What was decided | Reason |
| --- | --- | --- |
| Recording point | A single place, `FileOperationController::handle_file_op_complete`. **After** the early return for `Dedicated`, using as it is the `OpLabel` that `pending_op_labels.remove(&job_id)` returns | This is the single production delivery destination of the completion notification (the `FileOpComplete` arm of `app_messages.rs`). `notify_complete` is also called from only 2 lines of `run_job`. The narrowing becomes the same set as the list (`job_list::is_user_visible`), so only what appeared in the list goes into the history |
| Limit and persistence | The latest **100 entries**, within the session only | Against the notification history's 50, a new folder / single rename also goes in one by one, hence double. An entry is a few hundred bytes, so raising the limit costs nothing. A persistent log was kept separately in #1449 (the section "Persistent operation log (#1449)" below). This history stays for looking back on screen |
| Values of the outcome | **4 values: Succeeded / Incomplete / Failed / Cancelled** (`JobOutcome`). `Ok` with a `transfer_report` that is `Some` is "Incomplete" | "A transfer that has items skipped according to the policy" gets mixed into `Ok` (#1904). Lining it up with the same look as a success would again leave no way to learn afterward that something was skipped |
| Handling of `TransferReport` | **Kept in summary** in the details (one line each of `name [source]: reason (detail)`, cut off at 200 and followed by "and N more"). Retrying remains the job of the existing transfer report dialog | The report dialog is modal and disappears when closed. This list is exactly what one wants to look back at, so the body is kept, but holding even the `TransferSource` needed for a retry would turn the history into a container of the transfer. **The source is not dropped**—several leaves with the same name can line up, so with names alone two lines of `report.txt: Failed` appear and one cannot tell which is which (the same reason the report dialog has a "Source" column; pointed out in the self-review). For flat-id types it is empty, following the convention of `location_of` |

**The relation to the notification history is "keep it in both."** A failed job also goes into the
notification history depending on its severity, but that one is "a copy of toasts that have
disappeared" and holds neither the `JobId` nor the target, whereas this one is a record of "how the
operation on what target ended", and successes and cancellations go in as well. The purposes differ, so
neither is folded into the other.

**`submitted_at` is not recorded.** The registry deletes the entry before `notify_complete`, so the
submission time cannot be looked up at the time of the completion notification. What the history needs
is "when it ended", so it holds the completion time (`Local::now()`).

**The kind is the noun of `op_type`, and the target comes from the label.** The running list shows the
label at submission (`progress-operation-copy` = "Copying...") as it is for the kind, but attaching a
progressive form to a finished row makes it read "Copying... | Succeeded" (it actually looked like that
in the in-app verification). The kind of the history is looked up with
`FileOperationLogic::get_operation_name(op_type)` ("Copy", "Duplicate", "Delete"), and only the summary
of the target is carried over from the label. The `progress-operation-*` (progressive forms) that
`get_operation_name` had been returning for verify, sync, duplicate search and applying view properties
were also replaced with noun keys (`file-verify-title` / `sync-preview-title` /
`op-find-duplicates-title` / `op-apply-viewprops-title`)—that function is a place for nouns that is
also used for the titles of errors, and progressive forms are held separately by `OpLabel`. Undo / Redo
have the same op kind as the original operation, so they do not show up as "Undo"—the idea of keeping
the progressive form of the label could protect that, but the progressive form attached to every row
stands out more, so it was not adopted.

**A failure settled on the UI side takes precedence over the job's result.** In applying view
properties to a subtree (#485), the saving on the UI thread can fail even when the scanning job is
`Ok`. Looking at `result` alone would make an operation for which not a single item was saved and a
failure dialog appeared into a "Succeeded" in the history, so the saving failure is passed as the
effective result (that is why `outcome_of` takes a `Result<(), &AppError>`).

**The names and sources of the items that were not carried go through `display_safe`** (#1987).
`UnfinishedItem::name` is an unprocessed display name, and if it contains `U+202E` the reason that
follows appears reversed too inside the EDIT, and spoofing holds on the screen meant for checking
errors.

**The reason for an item that failed because it was in use becomes a translatable text with the
holder** (#1348). A failure of a local transfer shows the OS text as it is (`FailureDetail::Raw`), but
only the row for which the Restart Manager could look up the holder is carried as
`FailureDetail::Localized` (`transfer-report-detail-in-use`; the OS text + "app name (PID n)").

**The text freezes at the locale of the recording time.** The kind, target and error text are all
resolved strings (the error text is the same as `ErrorPresenter::localize`, which the modal shows).
Only the 4 values of the outcome are kept as a `JobOutcome` and are resolved with `fl!` each time the
list is built (the same treatment as `ToastKind` of the notification history).

**The details are a read-only EDIT.** With a STATIC one could not select and copy the error text, nor
scroll even when dozens of items were not carried. `WM_NOTIFY` also arrives for things other than a
change of selection, so it does not `WM_SETTEXT` when the text is the same as what is shown—rewriting
every time erases the range that was selected in the EDIT.

## Persistent operation log (#1449)

It keeps "when, what, to where, and how it ended" even after the application is closed. The material
is the same `CompletedJob` as the completed job history (#2020), with the subjects and origin (normal /
undo / redo) that the job declared added. The screen is "Tools > Operation Log..." and the command
`operation-log` (aliases `file-log` / `operation-history`).

| Point | What was decided | Reason |
| --- | --- | --- |
| Recording point | For jobs, a single place, `FileOperationController::handle_file_op_complete` (it calls `components::operation_log::record_completed_job`, and only inside it is `record_configured`, the writing port, called. `record_with`, which passes the count directly, is private). It is the same place as `job_history.push` of the in-session history, and the origin (`components::operation_log::origin_of`) is read **before** `UndoController::handle_completion` consumes the Undo context. `tests/operation_log_record_point_test.rs` binds the number of calls, and `the_completion_records_one_entry_with_the_undo_origin` binds the contents (a completion caused by Undo is one entry with the origin "Undo"). **The second and last place** is `FileOperationController::run_recycle_bin_shell_op` (#3030): restoring and deleting the selection in the Recycle Bin and emptying it run synchronously through the shell, without a job, and all three merge there (#3047). It builds the entry with `components::operation_log::shell_op_entry` from the results (`changed`) and the error — success, incomplete (changed with an error, or not every item confirmed changed) or failure (an error with no change); no change and no error (a cancel at the shell's confirmation, nothing to empty) is not recorded. The origin is always normal (they are `Opaque` in the Undo history), the items are the selection under its display names (emptying has none, like "Restore all"), and it is posted **before** the window state is borrowed again, so it is kept even when the window was closed inside the shell's dialog. The test binds both places | The production delivery destination of the completion notification is this single place, and `notify_complete` is also called from only 2 places in `run_job` (the route of canceling while waiting and the normal completion). After the Undo context has been consumed, "whether it came from a redo" can no longer be known |
| How the subjects are taken | Taken not from the label but from the **job itself**. `FileJob::log_subjects()` is a required method with no default implementation: a job that can change entities returns `Some(OperationSubjects)`, and a job that only reads returns `None`. `run_job` takes it once, before the cancel decision, and carries it from `notify_complete(…, subjects)` into `CompletePayload.subjects` (it is carried even when canceled while waiting). With `None`, nothing is recorded. **After execution it is checked again against the results** (`FileJob::land_subjects`. The default is "if the left of a result matches the item's path, take the right of the result as the destination"; the create-type jobs replace it with what they made). The types are in `application/operation_log.rs` (the items carried in one entry go up to `MAX_SUBJECT_ITEMS = 1000`, and beyond that only the count) | What the merge point of the label (`OpLabel`) holds is only a summary and not the path of each item, and the submissions of Undo / Redo do not pass through the merge point of the label. It was made a required method so that the judgment of "whether to record" cannot be skipped when a new job is added (placing a default implementation would make forgetting to write it silently "do not record"). The declaration is a planned value before running, and the landing differs from the plan in rename conflict avoidance (`b (2).txt`, #2353), numbering of new creation, and the alternative-name landing of a copy—left as the planned value, "the whereabouts of a vanished file" would point to **another existing file** (self-review high) |
| Storage format and limit | Appended **one line per entry** to `operation_log.jsonl` next to the exe (`infrastructure/operation_log_repository.rs`). A line that cannot be interpreted is skipped on reading, and that line disappears on rewriting. When appending after a half-written line, a newline is supplemented. When the count exceeds `max + max(max/10, 10)`, it is rewritten to the newest `max` entries. The retained count is `[file_operations] operation_log_max_entries` (default 1000, `0` disables, maximum 100000). It is passed to the writing port by `set_max_entries` at startup (`main_window_initializer`) and when the settings are applied (`app_messages.rs`). The initial value until it is passed is 0 | With one-line-per-entry appending, the rest can be read just by skipping the lines that cannot be interpreted. The margin (`max/10`, at least 10) is there so that the whole is not rewritten every time the limit is exceeded. The initial value is 0 so that tests that run the completion handling without creating a main window do not write to the real log. It is not included in the settings export (`settings_archive::ARCHIVED_FILES`)—it is a history, not a setting |
| Writing thread | It only posts to a dedicated thread (`OperationLogWriter::global()`), and the UI thread does no I/O. **Reading is on the same thread**, and the screen opens by posting `ModalDialogKind::OperationLog { entries }` after `snapshot_with` has finished reading. Only at exit, `main` waits with `flush` until the queue has been written out | Both the completion notification and the operation of opening the screen are processed on the UI thread, so file I/O is not done there and stopped (it can stall for tens of seconds when the exe is on SMB; the self-review pointed out that the route that opens the screen waited synchronously). Reading lines up behind the queue, so the mismatch where the immediately preceding operation does not appear on the screen cannot happen either. A detached thread disappears with its queue when the process ends, so it waits only once after all windows have closed |
| What is not recorded | Operations that do not go through `JobManager` other than the three Recycle Bin operations above (the verbs of the shell's right-click menu, operations of other applications), jobs that only read (`log_subjects` is `None`), and jobs of the `Dedicated` route (those that carry the completion notification itself in a dedicated message) | The recording point is the merge point of the completion notification, so anything that does not pass through it is structurally not recorded. Adding them would need a separate recording point per entry point, and the guarantee of a fixed set of places would break. The Recycle Bin operations were the exception because they already had one merge point of their own, so they cost one more place, not one per entry point (#3030) |
| Known limits | On flat-id FSs (Google Drive / Box) the path column becomes the id (the name is the display name the job holds). `SyncApplyJob` has no root of the sync destination, so the destination column is empty (each item holds a full path, and a copy holds the place it writes to in `to`. A sync produces no results, so this is a planned value. The destination of the ID scheme is not known until the child's id is written, so it takes the form "display path of the destination folder/name of the child (canonical URL of the destination folder)"). The right of the result of `CreateDirsJob` is not the landing place but the owner's top-level folder, so it is not re-checked. `RenameJob` does not hold the display name before the rename, so the name is the new name (the destination is from the result). The shell-run Recycle Bin operations (#3030) record the selection as their items: a restore keeps no destination (the shell does not say where each item went back to). Emptying has no items to check one by one, so when the Recycle Bin could be measured neither before nor after the run, the shell's return value (`S_OK` even on a cancel) decides it, and a cancel is then recorded as a success — the same assertive side the Undo history takes there (#1764). Races in which several processes rewrite at the same time are not prevented | Information the job does not hold cannot be made at the recording point (adding I/O to make it would delay the completion notification). Races are limited to the case where several processes hit the count overflow at the same time, so this Issue puts in no exclusion |

The screen (`presentation/dialogs/operation_log_dialog.rs`, modal) posts `ModalDialogKind::OperationLog`,
and `open_operation_log` in `app_messages.rs` opens it. The search applies to the columns and the full
text of the details (case-insensitive, whitespace-separated terms are ANDed). The details are the
destination, the full path (for a rename "before → after"; "name — path" when the path does not end in
the item's name, such as a Recycle Bin `$R…` path or a flat-id cloud, #3030) and the error text, and the names displayed
go through `display_safe`. Export writes the rows being displayed into UTF-8 (with BOM) text, and the
save dialog shares `export_list_dialog::choose_save_path` with the list export.

## Conclusion of #1475: leave the execution model alone for now, and decide the order and the keys

**#1475 is implemented** (the PR refers to the Issue). What follows is the record from the time of
examination; for the implementation see "Resource keys and parallelization" in
[file_operation_jobs.md](file_operation_jobs.md). Premise 3 was resolved by moving the exclusion to the
gate of `Win32JobUiDelegate`.

Issue #1475 is a proposal to "split the queue by the physical device or share of the destination/source and
parallelize unrelated operations". The investigation found that **the proposal itself is reasonable,
but 3 premises were not met** (at the time of examination). The three are independent of one another,
and fixing any one leaves the others. Now **all three are resolved**—premise 1 by #2021, premise 3 by
the change of #1475 (the exclusion moved to `modal_gate`, pinned by `tests/job_ui_modal_premise_test.rs`), and premise
2 (a new key looked up from the path) by the resource key (`ResourceKey`) of #1475.

### Premise 1: only one progress dialog can appear (**resolved in #2021**)

At filing, `handle_file_op_progress` **discarded** progress of a `JobId` different from
`state.ui.progress_dialog_job`. The comment said "this does not normally occur because the Exclusive
lane runs serially; a safety measure for routing", an early return that presupposed seriality.

That is, **if parallelized as it is, the second and later transfers would show no progress at all.**
Neither the progress nor the remaining time appears, and no cancel button appears either, so there is no
means to stop them. This is the substance of #1475's body saying "examine together with the progress UI
(the job list of #1354)", and the order that **#1354 is the premise of #1475** was settled.

Note that this premise was **already broken** without waiting for parallelization. When a job that shows
a progress dialog in the Concurrent lane (`HASH_FILES` / `FIND_DUPLICATES` / `SYNC_SCAN` /
`APPLY_VIEW_PROPS`) ran at the same time as a copy, the progress of the later one was discarded by the
early return, and the window never appeared.

What #2021 adopted is **showing several progress dialogs** (the idea of giving the rows of the list
progress bars was not adopted, because the second one would not be visible unless the job list is open,
and even the route to cancel would depend on the list). The container is
`UIState.progress_dialogs: HashMap<JobId, ProgressDialogEntry>`, which holds, per job, the shown flag,
the speed estimator (#904) and the cascade level. Overlap is solved with a cascade that shifts to the
lower right by 24 px × level (the level is the smallest free one; for details see
[progress.md](../specs/ui/dialogs/progress.md)). "(N queued)" is the number waiting in the Exclusive
queue, so it is attached **only to the windows of Exclusive jobs** (`remaining_for`)—attaching it to the
window of a Concurrent verification would bring back the misreading that #2022 removed.

### Premise 2: the identity of the FS cannot distinguish physical devices

`is_same_filesystem` decides by instance identity (`Arc::ptr_eq`). And **only one `LocalFileSystem` is
created in the whole application** (it is generated once in `main.rs` and shared by all panes and tabs
as the `local_fs` of `FileSystemRouter`).

As a result, `C:` and `D:`, and even `L:` assigned to a network drive, are **all "the same FS"**. DOpus's
conditions ("the destination is the same physical drive", "the source/destination is the same network
share") cannot be expressed with the identity of the FS.

Therefore, deciding whether parallelization is allowed needs **a new key looked up from the path**. The
design is as follows (how the key is used cannot be expressed by "put them in the same queue"; the next
section deals with that).

**The order in which the key is obtained is fixed.** Whether it is a network path is looked at first—as
described later, a network drive assigned to a drive letter fails if put through the local procedure.

1. **Is it a network path?** (`infrastructure::network_path::is_network_path`. For a drive letter,
   whether `GetDriveTypeW` returns `DRIVE_REMOTE`; for UNC, the shape of the spelling. Neither involves
   real I/O)
2. If it is a network path, take `\\server\share` **after normalizing to UNC**
3. If it is not a network path, resolve it as a local volume

| Target | Key |
| --- | --- |
| UNC (`\\server\share\...`) | `\\server\share` (the server name alone cannot distinguish the bandwidth per share, and the full path splits the same share) |
| **Network drive assigned to a drive letter** (`L:` → `\\server\share`) | Take `\\server\share` **after turning it into UNC with `WNetGetUniversalNameW` (or else `WNetGetConnectionW`)**. **It must not be put through the local procedure**—`GetVolumeNameForVolumeMountPointW` does not support SMB volume management, and the volume GUID cannot be obtained for `L:\dir`. Leaving this to a fallback on the implementation side makes `L:\dir` and `\\server\share\dir` **different keys although they are the same share** and run at the same time, or leaves only the network drive always globally serial |
| A local real path | The volume (after moving to the mount point with `GetVolumePathNameW`, the volume GUID of `GetVolumeNameForVolumeMountPointW`). **A drive letter is not used as a substitute**—with `subst`, mount points and junctions, the same entity appears under a different letter |
| Cloud / connection FS | The FS instance (= the account). The existing `is_same_filesystem` can be used here as it is |
| Inside an archive | The key of the archive file itself (= the volume that archive sits on). Simultaneous writes to the same archive must be serial |

**Keys expressed as strings are compared without distinguishing case.** `\\SERVER\Share` and
`\\server\share` are the same share. `WNetGetUniversalNameW` returns a UNC form, but **there is no
contract that normalizes even the case of the spelling**, so matching against a directly entered UNC
produces keys that differ only in spelling. Comparing with a plain `String` equality makes
`\\SERVER\Share\a` and `\\server\share\b` different keys, and **operations on the same share run at the
same time**—the very purpose of having a key is lost. The comparison is entrusted to `same_wide`
(`CompareStringOrdinal(.., TRUE)`) of `infrastructure::path_identity`. Volume GUIDs are compared by the
same rule (so as not to depend on the spelling the API returns).

**On top of that, do not use it as a `HashMap` key.** `CompareStringOrdinal` only answers equality and
gives no hash, so using it as a key of a hash table would require defining separately a "case-folded
canonical form", and a new thing to verify—*whether that canonical form matches `CompareStringOrdinal`*—
would be added (the way of folding does not in general match ASCII upper-casing). **The keys held at
any moment number only as many as the concurrently running jobs**, so keeping them in a `Vec` and
comparing linearly with `same_wide` is enough. The decision of equality can be kept to one.

The checks must always include **aliases that differ only in case** (`\\SERVER\Share` and
`\\server\share`, `C:\X` and `c:\x`). If this rule is forgotten, no symptom appears in ordinary cases at
all, and only when spellings are mixed does it quietly become simultaneous execution.

**If resolution fails, err on the safe side.** A path for which the key could not be decided is given a
special key that "conflicts with every other key" (= while that job is running no other job runs). An
empty key or the path string itself must not be substituted—if it falls to the side of **mistaking the
same entity for a different key**, simultaneous writes to the same device occur. Parallelization is an
optimization, and what should be given up when it fails is the speed.

Note that at the time of examination `WNetGetUniversalNameW` / `WNetGetConnectionW` were not used
anywhere in the codebase (`is_network_path` decides with `GetDriveTypeW` alone), but they were
**introduced in #1475**—`WNetGetUniversalNameW` is in the UNC conversion of
`local_filesystem/resource_key.rs`, and `WNetGetConnectionW` is in `network_drive.rs` (the UNC
conversion of `local_filesystem::resource_key` uses it as well).

### It cannot be expressed by "put them in the same queue"—solve it by reserving keys

The key is obtained for **both the source and the destination**. Here one is tempted to write "put jobs
of which either side matches into the same queue", but **that definition does not hold. The conflict
relation is not transitive.**

Consider A (`C:`→`D:`), B (`D:`→`E:`) and C (`E:`→`F:`). A and B conflict, and B and C also conflict,
but **A and C can run at the same time**. Putting B in A's queue breaks the seriality of B and C, and
putting the connected component into one queue serializes even A and C needlessly and loses the very
purpose of parallelization. **It cannot be expressed in the form of assigning a job to one queue.**

The correct form is **reserving keys**.

- Each job declares the set of keys it touches (source and destination; one if they are the same)
- A job can start running only when **all the keys of that set are free**. Once it starts, it holds
  them until completion
- Keep only one waiting queue in submission order, and from the head wake "the first job whose keys are
  all free"

Starvation is prevented by the **key reservation of the head**. When the head job cannot start, its
keys are held as reserved, and **later jobs are forbidden from overtaking and taking those keys**.
Without this, an unrelated small job could keep overtaking at the side of a large transfer waiting for
a congested key. Even with the reservation, **jobs whose keys do not overlap can pass**, so the intended
parallelization is not lost.

With this form the example above works naturally—A and C share no key and so run at the same time, and
B waits until both `D:` and `E:` are free.

### Premise 3: the exclusion of job-originated modals depends on "there being a single lane" (**resolved in #1475**)

`Win32JobUiDelegate` (`presentation/windows/job_ui_delegate.rs`) is an **intentional exception that
runs a modal loop on a worker thread** (#1958), and its module doc gives 4 grounds for its safety. One
of them is this.

> **Two job-originated modals never appear at the same time.** The only ones that call `JobContext::ui`
> are `CopyJob` / `MoveJob` / `ExtractJob` / `SyncApplyJob`, and none of them implements `lane()` = the
> default `JobLane::Exclusive` (serial execution on a single worker)

That is, **the Exclusive lane being a single one is itself the exclusion between the overwrite
confirmation dialog and the archive password dialog.** Splitting the lane removes this ground.

Measurement at the time of examination (before starting #1475) (`grep -rn "ctx\.ui" src/` gives 4 hits,
all in `jobs.rs`. **The line numbers are those of the time** and do not match the present code. The
present users are the 4 types in the table below plus the 2 types of "Later additions", 6 types in all =
`DOCUMENTED_USERS` of `tests/job_ui_modal_premise_test.rs`):

| Line | Enclosing `impl` | `lane()` |
| --- | --- | --- |
| `jobs.rs:1002` | `impl FileJob for CopyJob` | Not implemented (default = Exclusive) |
| `jobs.rs:1152` | `impl FileJob for MoveJob` | Not implemented |
| `jobs.rs:1588` | `impl FileJob for ExtractJob` | Not implemented |
| `jobs.rs:2612` | **`impl SyncApplyJob` (an inherent impl)** | Not implemented |

At that time `jobs.rs` had 13 places with `fn lane`: 12 types that return `JobLane::Concurrent` and one
default of the trait (`jobs.rs:483` at the time). None of the 4 types above writes it.

**What happens when parallelized has not been measured.** It becomes a state in which two modals can
appear at once from separate worker threads over the same parent (the main window), but the "set of
dialogs held per parent" that `presentation/dialogs/modal_parent.rs` of #1973 holds is for counting
**nesting** (the defect of re-enabling the parent when the inner one closes), and **the case in which
two separate threads hold the same parent at the same time has not been measured**. What the doc of
`Win32JobUiDelegate` measured in the app in #1958 is also only up to "**one** dialog whose parent is
owned by another thread".

Therefore splitting the lane must come as a set with **separating the exclusion of job-originated modals
from the lane**. And **the PR that introduces the lane split must rewrite the module doc of
`Win32JobUiDelegate`**—if the rewrite is forgotten, only the justification of the exception of running a
modal loop on a worker thread stays out of date.

**This premise is pinned by a check** (with `syn`, pin the set of types that refer to `ctx.ui` and that
each of those types does not implement `lane()`. The same kind as `tests/transfer_convergence_test.rs`).
The specification was written into the body of #1475 as a requirement—because **it is meaningless unless
it is in before the lane split** (the purpose is to turn red the moment the split breaks the premise, so
adding it in the same PR as the split is too late).

**When writing it, beware of (the then) `jobs.rs:2612`**—this is an inherent `impl SyncApplyJob`
**outside** `impl FileJob for SyncApplyJob`, so a scanner that looks only at `impl FileJob` blocks
misses this one of the 4 (the same shape as #1940's "the range bound by a check is only the range the
scanner can see").

**How it was resolved**: the exclusion moved to `modal_gate` (a `Mutex<()>`), and
`tests/job_ui_modal_premise_test.rs` became a form that pins only the set of types that call `ctx.ui`
(the claim that `lane()` is not implemented was retired).

**Later additions**: the `CreateLinksJob` of #1342 (link creation; it handles a same-name conflict at
the destination with the same `ConflictResolver` as copy) became the fifth `ctx.ui` user. The gate is
one per instance and covers every route, so the ground of the exclusion does not change even when types
increase—what changes is only the pinned set, and the module doc of `Win32JobUiDelegate`, this section
and `DOCUMENTED_USERS` of the check are aligned at the same time. The `DiffFetchJob` of #1382 (fetching
the files to hand to the diff tool; it asks for the key of an encrypted archive) is the sixth. It is a
job of the Concurrent lane, but as above `lane()` has nothing to do with the ground of the exclusion,
and it passes through the same gate.

### No automatic detection

The reason DOpus serializes is head-seek contention, that is, it **presupposes HDDs**. On SSD / NVMe
parallel is faster, and serializing is a loss.

The seek penalty itself can be obtained by passing `StorageDeviceSeekPenaltyProperty` to
`IOCTL_STORAGE_QUERY_PROPERTY` of `DeviceIoControl`. But on a NAS, virtual drives and externals via USB
the value is unreliable, and **"could not be obtained" cannot be distinguished from "no penalty"**.
Falling to the side of not being obtainable would parallelize transfers over the network
unconditionally.

Therefore **no automatic detection of the medium is done**. The default is serial, as now, and a setting
lets the user choose "run unrelated destinations in parallel". It is made an option only users in an
environment known to be fast can take.

### Constraint on Undo

`UndoController` holds a single history stack and pushes records **in the order the completion
notifications were received** (#541). With parallelization, the completion order no longer matches the
submission order, and the meaning that `Z` undoes "what was done just before" collapses. When
introducing parallelization, one must first decide what the history calls "just before". This is dealt
with in the implementation Issue of #1475 itself (whether to split the history per key, or to restack in
submission order).

Decision: keep the completion order (the reason is in "Parallel execution and the definition of 'just
before'" of [undo_redo.md](undo_redo.md)).

### Splitting compress / extract into a separate lane fits the same frame as a special case

"A big archive job occupies the queue for a long time and stops all other file operations" raised in a
comment of #1354 (the same problem as the reason One Commander recommends the external 7-Zip over the
built-in 7zip) is not an independent point but a special case of the key split above. The key of
`CompressJob` / `ExtractJob` is "the volume the archive file sits on", so they naturally fall into a
different queue from a copy to an unrelated volume. **There is no need to newly introduce the concept of
a separate lane.**

## Derived Issues

The following were filed from this examination. The order is that of dependencies.

| Issue | Content | Premise |
| --- | --- | --- |
| #2018 | The job descriptor and `list_jobs()` (the foundation on the `JobManager` side) + folding the 3 bookkeeping places into one (**done**) | — |
| #2019 | The job list UI (modeless, display of running/waiting, individual cancel) (**done**) | #2018 |
| #2020 | An in-session history of completed jobs (to look back at results and errors) (**done**) | #2019 |
| #2021 | A container for several simultaneous progress displays (resolving the fixing to one progress dialog) (**done**) | #2019 |
| #2022 | The matter of "N remaining" being counted across lanes (an existing small defect) (**done**) | #2018 |

**A lane split by destination key (including separating compress / extract) has not been filed anew.**
Issue #1475 itself is rescoped from an examination Issue to an implementation Issue and used as it is—this
document has settled the design of the keys and the decision to defer (no automatic detection of the
medium), so what remains in #1475 is only the implementation.

The premises are #2021 (done) and **premise 3 (separating the exclusion of job-originated modals from
the lane)**. Both are resolved.
