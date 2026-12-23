# Progress Dialog Specification

The specification of the modeless dialog shown while a file operation (copy, move, delete, compress, extract) is running.

---

## 1. Types of dialog

Two kinds of dialog are used depending on the number of files.

| Condition | Dialog type | Class name |
| ---- | -------------- | -------- |
| `total_items == 1` | Dialog for a single file | `SingleFileProgressDialog` |
| Otherwise (including 0) | Dialog for multiple files | `MultiFileProgressDialog` |

The switching is done by `DialogService::create_progress_dialog(parent, total_items, job_id, slot)`.
`job_id` is held so as to identify the target job when canceling (button press, the X of the title bar).
`total_items == 0` is the initialization notification of `IFileOperation` and is ignored before a window is created (§4), so a dialog is never actually
created with 0. When the collection of the targets drags on and the window is shown at `ByteProgressScope::Collecting` (§6-1),
`total_items` is "the number found so far", not the final number, so to avoid a window fixed to a single item
it is passed as `total_items.max(2)` to make it choose the dialog for multiple files. The same holds for `CheckingTags` (#3484), where it is the number
of tagged files.

### One per job (#2021)

A progress dialog is opened **one per job**. `FileOperationController` holds "the dialog, the shown flag, the
transfer rate estimator and the cascade slot" per job in `UIState.progress_dialogs: HashMap<JobId, ProgressDialogEntry>`, and progress notifications are
distributed by `JobId` to their own one. A completion notification also closes only its own one.

Formerly there was a single fixed one, and the progress of a `JobId` different from the one being shown was discarded because "the Exclusive lane is serial".
But a job that shows a progress dialog in the Concurrent lane (for example, file verification `HASH_FILES` / duplicate search
`FIND_DUPLICATES` / the scan of folder synchronization `SYNC_SCAN` / applying view settings to a subtree
`APPLY_VIEW_PROPS`. Besides these, the collection of targets for filtered delete `FilteredDeleteScanJob`, list export
`ExportListJob`, copying a directory tree `CopyDirTreeJob`, fetching for diff / edit `DiffFetchJob`,
writing back the edit result `EditWriteBackJob`, text encoding analysis `AnalyzeTextJob`, and verification with a checksum file
`VerifyChecksumJob`. For completeness, the `FileJob`s that return `JobLane::Concurrent` are the authority) runs at the same time as a copy, so the side that came later showed neither progress nor a cancel button at all.
By default (serial), what is open at the same time is "1 Exclusive + the number of Concurrent ones", and when parallel execution (#1475) is
turned on, as many Exclusive windows as are running in parallel are opened.

**Cascade placement.** `DialogHelper::register_and_create_window` always places the window at the center of its parent, so
the 2nd and later would overlap the 1st as they are and the one below could not be seen. The window of the `slot`-th step is shifted to the lower right by
`CASCADE_STEP` (24px × the DPI scale) × `slot` (`cascade` in `file_progress_dialog.rs`).
The step is "the smallest step not used by an open window" (`FileOperationController::next_free_slot`), and a window opened after an earlier-opened window has
closed returns to the free step (the center of the parent). The shift is applied right after `show()` and before `reveal()`, so
there is no flicker.

### Remaining count

When subsequent jobs have piled up in the Exclusive queue, the remaining count
(`progress-remaining-jobs`) is appended to the operation label. **It is attached only to the windows of Exclusive lane jobs**
(`FileOperationController::remaining_for`, #2021)—the remaining count is the number waiting in the Exclusive queue, so if it were attached to the window of a Concurrent verification, it could be read as "N are lined up behind the verification".

The remaining count counts those of the descriptors of `JobManager::list_jobs()` (#2018) with **`lane == Exclusive` and
`status == Queued`** (`FileOperationController::queued_exclusive_count`, #2022).
A job running in parallel in the Concurrent lane (for example file verification, verification with a checksum file, duplicate search,
the scan of folder synchronization, applying view settings to a subtree) shows a progress dialog but is not waiting its turn, so it is not counted.
The "Processing... (N)" of the status bar (`processing_tasks_count`) is a separate count that counts across lanes, and
it is not made a material for the remaining count—using one count with 2 meanings would make a verification started during a copy appear as
"(1 queued)". The reason for not narrowing by `status` alone is that a Concurrent job also looks `Queued` right after being submitted, and
the label update runs synchronously at that moment. For the same reason, **when there is not a single
`Running` in the Exclusive lane, one head `Queued` is subtracted**—an Exclusive job submitted when the lane is free
is still `Queued` at the moment the label is built, but it is not waiting its turn and is merely "about to run"
(without the subtraction, submitting a copy while the verification dialog is shown would attach "(1 queued)" and
it would remain until the next event).

When parallel execution is on, the remaining count is **the number of the whole waiting queue**, not the number lined up behind the job of that window
(jobs waiting for another key are also counted). A non-conflicting job submitted while jobs are running
looks `Queued` only at the moment of submission and enters the count, but at the moment its window opens the labels of all windows are re-derived
(`handle_file_op_progress`), so "(1 queued)" does not keep remaining on a neighboring window.

---

## 2. Layout specification

Common constants (all at a 96 DPI basis. The real values are in [`file_progress_dialog.rs`](../../../../../src/presentation/dialogs/file_progress_dialog.rs), [`dialog_helper.rs`](../../../../../src/presentation/dialogs/dialog_helper.rs) and [`layout_constants.rs`](../../../../../src/presentation/dialogs/layout_constants.rs). `DIALOG_WIDTH` is in `layout_constants.rs`, `BUTTON_WIDTH` / `BUTTON_HEIGHT` / `MARGIN_RIGHT` in `dialog_helper.rs`, and the others in `file_progress_dialog.rs`):

| Constant | Value |
| ---- | -- |
| Dialog width (`DIALOG_WIDTH`) | 400 px |
| Left and right margin (`DIALOG_MARGIN_X` / `MARGIN_RIGHT`) | 12 px each |
| Control width | 376 px (= 400 − 12 − 12) |
| Operation label Y / height (`OPERATION_LABEL_Y` / `_H`) | 15 px / 20 px |
| Item name text Y / height (`ITEM_TEXT_Y` / `_H`) | 43 px / 20 px |
| Progress bar height (`PROGRESS_BAR_H`) | 20 px |
| Height of the rate / remaining time row (`RATE_TEXT_H`) | 20 px |
| Cancel button width / height (`BUTTON_WIDTH` / `BUTTON_HEIGHT`) | 96 px / 30 px |

> The upper row is the **operation label** showing the content of the operation (e.g. "Copying...", `OPERATION_LABEL_Y=15`), and below it the
> **item name text** (shown with an ellipsis, `ITEM_TEXT_Y=43`) lines up, in a 2-row structure.

### 2-1. Dialog for a single file

It has no file count bar and shows only the byte progress bar.

```
┌──────────────────────── 400 px ────────────────────────┐
│  [Operation label                                  ]    │  Y=15
│  [Item name (shown with an ellipsis)               ]    │  Y=43
│  [████████████████████████████ Byte progress bar   ]    │  Y=71
│  [12.3 MB/s  about 1 min 20 sec left               ]    │  Y=99
│  When done: [Do nothing ▼]                              │  Y=127
│                                  [Cancel]               │  Y=175
└─────────────────────────────────────────────────────────┘
 Height: 217 px
```

| Constant | Value |
| ---- | -- |
| Dialog height (`SINGLE_FILE_DIALOG_HEIGHT`) | 217 px |
| Byte progress bar Y (`SINGLE_FILE_BYTES_BAR_Y`) | 71 px |
| Y of the rate / remaining time row (`SINGLE_FILE_RATE_Y`) | 99 px |
| Y of the "When done" row (`SINGLE_FILE_FINISH_Y`) | 127 px |
| Cancel button Y (`SINGLE_FILE_CANCEL_Y`) | 175 px |

The "When done" row (§12, #1460) is placed **outside the button band**. The band is painted with `button_area_bg`, but the ground of a STATIC becomes the window's ground by `WM_CTLCOLORSTATIC`, so if it were placed inside the band only the label would float as a box of a different color (`the_finish_action_row_stays_above_the_button_area` pins it). The row height is 24 px (`FINISH_ROW_H`), the label (id 105) is placed +4 px from the top of the row, and the drop-down list combo (id 106) at the top of the row.

### 2-2. Dialog for multiple files

It shows 2 bars, the file count bar and the byte progress bar.

```
┌──────────────────────── 400 px ────────────────────────┐
│  [Operation label                                  ]    │  Y=15
│  [Item name (shown with an ellipsis)               ]    │  Y=43
│  [████████████████████████████ File count bar      ]    │  Y=71
│  [████████████████████████████ Byte progress bar   ]    │  Y=99
│  [12.3 MB/s                                        ]    │  Y=127
│  When done: [Do nothing ▼]                              │  Y=155
│                                  [Cancel]               │  Y=203
└─────────────────────────────────────────────────────────┘
 Height: 245 px
```

| Constant | Value |
| ---- | -- |
| Dialog height (`MULTI_FILE_DIALOG_HEIGHT`) | 245 px |
| File count bar Y (`MULTI_FILE_COUNT_BAR_Y`) | 71 px |
| Byte progress bar Y (`MULTI_FILE_BYTES_BAR_Y`) | 99 px |
| Y of the rate / remaining time row (`MULTI_FILE_RATE_Y`) | 127 px |
| Y of the "When done" row (`MULTI_FILE_FINISH_Y`) | 155 px |
| Cancel button Y (`MULTI_FILE_CANCEL_Y`) | 203 px |

The way the "When done" row is placed is the same as for a single file (§12).

---

## 3. Control specification

| Control | Win32 class | Style |
| ------------ | ------------ | -------- |
| File name text | `STATIC` | `SS_PATHELLIPSIS` (a long path is shown with an ellipsis) |
| Progress bar | `msctls_progress32` | `PBS_SMOOTH` |
| Rate / remaining time row | `STATIC` | Default (ID = `RATE_TEXT_ID` = 104) |
| Cancel button | `BUTTON` | `BS_PUSHBUTTON`, ID = `IDCANCEL` (2) |
| "When done:" label | `STATIC` | Default (ID = `FINISH_LABEL_ID` = 105, width 72 px) |
| "When done" combo | `COMBOBOX` | `CBS_DROPDOWNLIST`, ID = `FINISH_COMBO_ID` = 106 (width 140 px, height including the drop-down 160 px) |

The range of a progress bar is set with `PBM_SETRANGE32`.

- **Byte progress bar**: the range is normalized to 0–1000, and `processed_bytes / total_bytes * 1000` is set as the position. When `total_bytes == 0`, both the range and the position are 0.
- **File count bar**: the range is set to `0–total_items` and the position to `processed_items`.

---

## 4. Display timing

The dialog is not shown right after the window is created, but `FileOperationController` calls `reveal()` and shows it at **the first progress after the actual processing has started**
(`processed_items > 0`, the file size became known and `total_bytes > 0`, or the collection of the targets or the question about
tagged files dragged on and `ByteProgressScope::Collecting` / `CheckingTags` arrived).

```
handle_file_op_progress()
  └─ first progress → create_progress_dialog + show() (hidden at this point)
  └─ processed_items > 0 || total_bytes > 0 || collecting → dialog.reveal() (only once)
```

This makes it possible not to show the progress dialog while the overwrite confirmation dialog is shown first.
If the operation ends before that, the dialog is destroyed without ever being shown.

There is also a condition on creating the window itself. `total_items == 0` is the initialization notification of `IFileOperation` (before the scan)
and is ignored, and a window is created only when `total_items > 0 || collecting`.

**During collection (`Collecting`, #2577) is an exception, and it is shown even before the overwrite confirmation.** `Collecting` is sent only when the collection of the targets, such as extraction reading the metadata one by one,
exceeds 0.5 seconds. Without it, nothing would be visible with the processed count at 0, and the user would be made to wait with no means of canceling. As a trade-off, a window that has been shown stays shown during the overwrite confirmation that comes after the collection (the same appearance as when a conflict happens midway through a transfer). For an extraction that ends in an instant,
it is not shown before the confirmation as before.

**The question about tagged files (`CheckingTags`, #3484) is treated in the same way.** A copy, a move, a duplicate and a rename (single and
batch, with their Undo and Redo) ask which tagged files below their items are gone ([the tag specification](../tags.md)), before they start and again
after they are done. When one of the two takes longer than 0.5 seconds, the window is shown. `watched` in `job_manager/probe_progress.rs` sends it every
0.25 seconds from a thread of its own, so it arrives also while a single answer is awaited. Canceling before the start carries and renames nothing; the answer that is
awaited has to come first. Nothing is sent after a cancellation, so that "Canceling..." stays.
Canceling after the end stops the question and, for a copy that is verified, the verification that would follow: what was carried or renamed stays. When the question ends, one `Item`
report takes its text away, so that it does not stay behind an overwrite confirmation; that report is exempt from the throttle of
`FileOperationWindowsNotifier`.

---

## 5. Flow of choosing the dialog type

```
FileOperationController::handle_file_op_progress()
  └─ collects ProgressPayload{JobId, info} and distributes to dialogs by JobId
  └─ creates a dialog only on receiving the first progress notification (when total_items > 0 || collecting. total_items == 0 is ignored)
       └─ slot = next_free_slot(steps of the open windows)
       └─ DialogService::create_progress_dialog(window, total_items, job_id, slot)
            │    (total_items when collecting is info.total_items.max(2))
            ├─ total_items == 1 → SingleFileProgressDialog
            └─ otherwise → MultiFileProgressDialog
       └─ dialog.show(title, operation, h_font) (shifted to the lower right if slot > 0)
       └─ progress_dialogs.insert(job_id, ProgressDialogEntry { dialog, shown: false, rate, slot, verifying: false })
  └─ afterwards, progress updates only the one of progress_dialogs[job_id]
```

---

## 6. Progress updates

The progress information is passed in the `ProgressInfo` structure.

```rust
pub struct ProgressInfo {
    pub total_items: usize,
    pub processed_items: usize,
    pub total_bytes: u64,
    pub processed_bytes: u64,
    pub current_item_name: String,
    pub byte_scope: ByteProgressScope,
}
```

Every time `set_progress(&info)` is called, the following are updated.

- The file name text (`current_item_name`)
- The byte progress bar (`processed_bytes / total_bytes`)
- The file count bar (only for multiple files, `processed_items / total_items`)

Separately from this, `set_rate(&text)` is called every time and updates the rate / remaining time row (described later).

---

## 6-1. Transfer rate and remaining time (#904)

`ByteProgressScope` is a declaration of what `total_bytes` / `processed_bytes` represent, and
whether the rate and remaining time can be shown is decided by this.

| Value | Meaning | Rate | Remaining time |
| -- | ---- | ---- | -------- |
| `Job` | The total / processed amount of the whole job | Shown | Shown |
| `Item` | The part of 1 item being processed | Shown | Only when `total_items <= 1` |
| `Ratio` | A substitute scale that is not bytes (the percentage of a Graph server-side copy) | Not shown | Not shown |
| `Calculating` | Calculating the total (the byte values are 0) | Not shown (shows "Calculating size..." instead) | Not shown |
| `Collecting` | In the middle of collecting what to carry (descent, expansion of masks, #2577). The byte values are 0, and `total_items` is the number found so far | Not shown (shows `progress-collecting-items` instead) | Not shown |
| `CheckingTags` | Asking which tagged files are gone (#3484). The byte values are 0, `total_items` is the number of files to ask about, and `processed_items` that of the answers so far (an archive answers all at once, so it stays 0) | Not shown (shows `progress-checking-tags` instead) | Not shown |
| `Verify` | The verification stage after a copy (#1387). The total is the whole job in the verification stage, and since both the source and the destination are read, it is twice the sum of the targets | Shown | Shown (the same as `Job`) |

The estimation is done by [`TransferRateEstimator`](../../../../../src/application/transfer_rate.rs), which calculates the rate as a moving average from the samples that fall within the latest 3-second window
(it gives no value until the observation reaches 500 ms, and the row stays empty).
`processed_bytes` of the `Item` scope returns to 0 for each file, so the cumulative amount is kept on its own by adding up the differences.

The scope for each source of progress is as follows.

| Source | Scope | Notes |
| -------- | -------- | ---- |
| `cross_fs_copy_items` (cloud up/download, inside archives, SFTP/FTP, etc.) | `Item` | Real bytes every 8 KiB |
| Local `IFileOperation` (copy/move) | `Job` / `Calculating` during the scan | See below |
| Graph server-side copy | `Ratio` | A substitute that puts the progress rate on `total_bytes = 100` |
| FSs that notify only the count (WebDAV / the three simple REST kinds / connection file systems) | `Item` (bytes are 0) | Neither rate nor remaining time is shown |
| Local delete (to the Recycle Bin / permanent delete) | `Item` (bytes are 0) | It carries no bytes, so no total is given |

`IFileOperation` for local transfers does not notify byte counts, but the **units of work of `UpdateProgress` are
proportional to bytes** (measurement: 1 unit = 32 KiB + a fixed cost of 2 units per file). So not the units themselves
but the ratio is multiplied back onto the real byte total.

### Calculating the total (#1234)

The denominator is prepared by `ScanGuard` of [`total_bytes.rs`](../../../../../src/infrastructure/local_filesystem/total_bytes.rs).
There are 3 states, and the notifying side (`ProgressSink::bytes_for`) maps them as they are to a
scope.

| State | When | Scope |
| ---- | -------- | -------- |
| `Ready(u64)` | The total byte amount was fixed within the deadline (1 or more) | `Job` |
| `Scanning` | In the middle of the scan | `Calculating` |
| `Unavailable` | Time budget exhausted, aborted, a total of 0 bytes, failure of the top-level `metadata` | `Item` (bytes are 0) |

- **`ScanGuard::start()` does not touch the file system.** All I/O, including the top-level `metadata`,
  is done on a dedicated thread, and `PerformOperations()` starts without waiting for the scan. Even a single stat
  placed on the caller's side would stop it there for tens of seconds when the selection source is SMB/UNC (#1198). The typical route of selecting one folder
  is exactly that case.
- The scan **does not follow reparse points (symbolic links / junctions)**. Following them would
  make the scan never end and count the entity twice. For that reason, a transfer that carries up to the link target gets an underestimated total.
  However, **it does follow the top-level item itself** (it is the evaluation of what the user chose, and
  `IFileOperation` also carries its contents).
- The time allowed for the scan is **30 seconds**. When exceeded, it gives up and falls to `Unavailable` (no rate or remaining time).
  It uses the same disk / line as the transfer itself, so continuing indefinitely would slow down the transfer itself.
  The deadline is kept at the following 3 places.
  - **Right after a call that may block** (`read_dir` / `file_type` / `metadata`). Thinning by the number of entries would make
    "a whole directory unchecked". `Instant::now()` takes tens of nanoseconds, and
    is cheaper by 2 orders of magnitude or more than the syscalls guarded here, so it is checked every time.
  - **At confirmation.** If one call drags on, however finely the intermediate checks are cut it can run through exceeding the budget, so
    a total that comes out after the deadline has passed is not adopted.
  - **The reading side** (`status()`). If the scan thread is blocked on a single I/O it cannot reach a check point and
    the state stays frozen at `Scanning`, so without this the display would end the transfer still at "Calculating".
- When the transfer ends (whether by success, failure or cancellation), the `Drop` of `ScanGuard` tells the scan
  to abort.

At the moment the scan ends and `Calculating` switches to `Job`, what has progressed so far is put on `processed_bytes` at once.
`TransferRateEstimator` accumulates not a single sample during `Calculating`, so
the window of the moving average starts at the moment the denominator becomes known, and the initial speed does not jump.

> **`Calculating` is in practice hardly ever shown on the screen.** `IFileOperation` itself also
> enumerates the tree before the transfer, so by the time the first progress notification arrives the scan on this side has also finished
> (measurement: even when copying 520,000 files over SMB, the first notification came after 2.4 seconds, and at that point the total was
> already fixed). As a display it is insurance, but as a state it is necessary—if "not known yet" were represented by the same value as the 0 of `Item`,
> **a scan in progress and "a transfer whose total cannot be given at all" could not be told apart**, and the UI would have no choice but to
> stay silent.

---

## 6-2. Verification after copy / before move (#1387 / #2621)

The verification stage that reads back the destination and checks after a copy (#1387), and the check done before the deletion in a move (#2621), deliver progress
with `ByteProgressScope::Verify`. The reason for separating it from `Job` is so that the UI knows the switch of stage
—if it arrived looking the same as the values of the copy stage, it would be read as progress whose total suddenly changed.

`FileOperationController::handle_file_op_progress` moves `verifying` of `ProgressDialogEntry` (`window_state/state.rs`) by the following rules.

- **On the first progress of `Verify`** (when `verifying` is false), it sets the mark, appends " (verifying)"
  (`progress-operation-verifying`) to the operation label, and redoes the rate estimation (`TransferRateEstimator`). This is because carrying over the observations of the total and rate of the copy stage
  would throw off the first estimate.
- **When it returns to something other than `Verify`** (when `verifying` is true), it clears the mark, redoes the estimation, and rebuilds the label.
  A move repeats "copy → check → delete" for each group, so the progress goes back and forth as `Job` → `Verify` → `Job` ….
  If " (verifying)" were left, the copy and deletion of the next group could be read as still verifying.
- **The operation label is built in only one place, `compose_operation_label`.** To the operation name at submission, it appends " (verifying)" in the verification stage, and
  "(N queued)" (§1) if there is a queue. It is re-derived every time the number waiting changes, so unless the verifying mark is also attached
  here it would vanish at the next re-derivation.

---

## 7. Cancel

When the cancel button is pressed, the following is done.

1. Send `AppMessage::FileOpCancel { job_id }` to the parent window by `post_app_message` (`PostMessageW`)
2. Change the file name text to the i18n string `progress-dialog-cancelling`. A progress report that arrives later no longer changes this text
3. `FileOperationController::handle_file_op_cancel(JobId)` (`file_operation_controller/operations.rs`) calls `JobManager::request_cancel(JobId)` and sets `true` on the cancel token of that job
4. The background thread checks the token and aborts the processing

**The X of the title bar / Alt+F4 / "Close" of the system menu mean the same** (#2037). These are
folded into `WM_CLOSE` on the Win32 side, and `DialogHandler::on_close` does 1 to 2 above. **The window is not
destroyed here**—only the completion notification of §8 closes it, and until the cancel takes effect a "Canceling..." window
remains (the same meaning as Explorer's progress window. Formerly the default `on_close` merely destroyed the window, and
the transfer ran to completion unseen).

There is one merge point of cancellation (`handle_file_op_cancel`), and "Cancel Job" of the job list (#2019) is also posted
to the same place ([Job Management §3.4](../../operations/jobs.md#34-canceling-from-the-list)).

---

## 8. Closing

When an operation completes (whether by success, failure or cancellation), `FileOperationController::handle_file_op_complete()`
is called, takes out **only that job's one** from `progress_dialogs`, and destroys it with `dialog.close()`.
`close()` calls `DialogHelper::restore_parent_and_close` (`DestroyWindow`) directly and **does not pass `WM_CLOSE`**
—`WM_CLOSE` is the user's entry point of §7, and passing it would post a cancellation at every completion.
For the windows of the other jobs that remain, the number waiting in the Exclusive queue may have decreased, so the operation label is updated
(`refresh_progress_dialog_labels`. At submission, all windows are updated by the same function too).

---

## 9. Message flow

```
UI thread                         Background thread (JobManager)
     │                                         │
     │ ←── AppMessage::FileOpProgress ──────── │ (progress notification)
     │        handle_file_op_progress()        │
     │        create dialog / set_progress()   │
     │                                         │
     │ ←── AppMessage::FileOpProgress ──────── │ (progress update)
     │        set_progress()                   │
     │                                         │
     │ ──── AppMessage::FileOpCancel ────────→ │ (cancel request: button / X / Alt+F4)
     │        handle_file_op_cancel()          │
     │                                         │
     │ ←── AppMessage::FileOpComplete ──────── │ (completion notification)
     │        handle_file_op_complete()        │
     │        dialog.close()                   │
```

---

## 10. i18n strings

The "Japanese (gloss)" column gives an English rendering of the value in `assets/i18n/ja/nextfiler.ftl` (the Japanese text itself is in that catalog).

| Key | Japanese (gloss) | English |
| ---- | ------ | ---- |
| `progress-dialog-title-default` | "File operation" | File Operation |
| `progress-dialog-cancelling` | "Cancel in progress..." | Canceling... |
| `progress-remaining-jobs` | {" "}(remaining {$count}) in full-width parentheses (a half-width space at the head, because it is concatenated to the operation label as it is) | `{" "}({$count} queued)` |
| `progress-speed` | {$size}/sec | {$size}/s |
| `progress-eta` | remaining {$time} | {$time} left |
| `progress-rate-line` | {$speed}&lt;U+3000&gt;{$eta} (the separator is the full-width space U+3000) | {$speed}  {$eta} (the separator is 2 half-width spaces) |
| `duration-hours-minutes` | about {$hours} hours {$minutes} minutes | about {$hours} hr {$minutes} min |
| `duration-minutes` | about {$minutes} minutes | about {$minutes} min |
| `duration-minutes-seconds` | about {$minutes} minutes {$seconds} seconds | about {$minutes} min {$seconds} sec |
| `duration-seconds` | about {$seconds} seconds | about {$seconds} sec |
| `progress-calculating-size` | "Calculating size..." | Calculating size... |
| `progress-collecting-items` | "Collecting the targets…" ({ $found } items) | Collecting items... ({ $found } found) |
| `progress-checking-tags` | "Checking the files with tags…" ({ $done } / { $total } items) | Checking tagged files... ({ $done } of { $total }) |
| `progress-operation-verifying` | { $operation } ("verifying") | { $operation } (verifying) |
| `finish-action-label` | "When done:" | When done: |
| `finish-action-none` | "Do nothing" | Do nothing |
| `finish-action-sleep` | "Sleep" | Sleep |
| `finish-action-hibernate` | "Hibernate" | Hibernate |
| `finish-action-shutdown` | "Shut down" | Shut down |
| `finish-action-countdown-title` | "All jobs have finished" | All jobs finished |
| `finish-action-countdown` | The body of the countdown window (`$seconds` `$action`) | Same as left |
| `finish-action-countdown-paused` | The body while stopped waiting on a modal (`$seconds` `$action`) | Same as left |
| `finish-action-execute-now` | "Run now" | Run now |
| `finish-action-failed` | "Could not run "{ $action }": { $detail }" | Could not run "{ $action }": { $detail } |
| `finish-action-orphaned` | To the effect that the reservation was canceled because a window was closed in the middle of a job | Same as left |
| `finish-action-unavailable` | To the effect that it cannot be reserved because there is an orphan (it comes back on restart) | Same as left |
| `finish-action-cancelled-window-closed` | To the effect that "{ $action }" was canceled because the countdown window was closed | Same as left |

---

## 11. Implementation files

| File | Content |
| -------- | ---- |
| [src/presentation/dialogs/file_progress_dialog.rs](../../../../../src/presentation/dialogs/file_progress_dialog.rs) | The implementation of `SingleFileProgressDialog` / `MultiFileProgressDialog` |
| [src/presentation/dialogs/service.rs](../../../../../src/presentation/dialogs/service.rs) | The `ProgressDialog` trait / `DialogService::create_progress_dialog()` |
| [src/presentation/windows/window_state/file_operation_controller.rs](../../../../../src/presentation/windows/window_state/file_operation_controller.rs) | The progress / completion handlers. The cancel `handle_file_op_cancel` is in [file_operation_controller/operations.rs](../../../../../src/presentation/windows/window_state/file_operation_controller/operations.rs) |
| [src/presentation/windows/window_state/state.rs](../../../../../src/presentation/windows/window_state/state.rs) | The definition of `ProgressDialogEntry` (the dialog, the shown flag, the rate estimator, the step, the verifying mark) |
| [src/domain/file_system.rs](../../../../../src/domain/file_system.rs) | The `ProgressInfo` structure / `ByteProgressScope` |
| [src/application/transfer_rate.rs](../../../../../src/application/transfer_rate.rs) | Estimation of the transfer rate / remaining time (moving average) |
| [src/presentation/utils.rs](../../../../../src/presentation/utils.rs) | Formatting for the display of the rate / remaining time (`format_transfer_rate` / `duration_parts`) |
| [src/infrastructure/local_filesystem/progress_sink.rs](../../../../../src/infrastructure/local_filesystem/progress_sink.rs) | Mapping the `IFileOperation` units of work → real byte amounts |
| [src/infrastructure/local_filesystem/total_bytes.rs](../../../../../src/infrastructure/local_filesystem/total_bytes.rs) | Calculating the total byte amount (the asynchronous scan when folders are included) |
| [src/application/job_manager.rs](../../../../../src/application/job_manager.rs) | The progress callback (`FileOperationNotifier` trait) / `request_cancel()` |
| [src/presentation/windows/main_window/app_message.rs](../../../../../src/presentation/windows/main_window/app_message.rs) | The definition and carrying of `AppMessage::FileOpProgress` / `FileOpComplete` / `FileOpCancel` |
| [src/domain/finish_action.rs](../../../../../src/domain/finish_action.rs) | `FinishAction` (do nothing / sleep / hibernate / shut down) and `FinishAction::ALL` |
| [src/presentation/windows/finish_action.rs](../../../../../src/presentation/windows/finish_action.rs) | Reservation of the finish action, the ledger of "processing" across all windows, syncing the combo, `tick_decision` (#1460) |
| [src/presentation/windows/attention.rs](../../../../../src/presentation/windows/attention.rs) | The judgment `decide` and application of the attention request (taskbar flash, restoring from minimized) (#2669, [Job Management §5](../../operations/jobs.md#5-attention-request)) |
| [src/presentation/dialogs/finish_action_countdown_dialog.rs](../../../../../src/presentation/dialogs/finish_action_countdown_dialog.rs) | The countdown window (`NextFilerFinishActionWindow`) |
| [src/infrastructure/power.rs](../../../../../src/infrastructure/power.rs) | Availability of power operations (`is_available`) and execution (`execute`) |

---

## 12. Finish action (#1460)

A "When done" combo is placed in the progress dialog (both for a single file and for multiple files) as an **independent row outside the button band** above the cancel button (§2-1), and
a power operation to be performed after all jobs have finished can be reserved.

The reservation, the judgment of "all jobs ended", the countdown and the execution are specified in
[Job Management §6](../../operations/jobs.md#6-finish-action). This dialog only hosts the combo.

## 13. Attention request (#2669)

When a job ends, or when a job pauses to wait for the user's response, the main window can flash its
taskbar button and restore itself from minimized. It is not a part of this dialog; see
[Job Management §5](../../operations/jobs.md#5-attention-request).
