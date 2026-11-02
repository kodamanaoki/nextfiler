# Writing to locations that require administrator permission (UAC elevation)

The specification of the behavior when a non-elevated NextFiler writes to a location that **only
administrators can write to**, such as `C:\Program Files` (#1450). NextFiler does not elevate itself.
The only operations that can be elevated are those handed over to the Windows shell
(`IFileOperation`), and the shell shows the elevation prompt and UAC. This document describes what
those prompts look like and when they appear; which route each local operation takes, and the flags
it passes, are in [Local File System Operations](../filesystem/local.md).

Every behavior in this document is based on measurements (2026-09-30, Windows 11 / an administrator with
a split token / `ConsentPromptBehaviorAdmin=5`). The measurements can be reproduced with
`src/infrastructure/local_filesystem/elevation_probe.rs` (`#[ignore]`). It does not use
`C:\Program Files` directly; it measures in a sandbox: a temporary folder whose DACL is narrowed to
`Administrators:F / SYSTEM:F / Users:RX`. With a split token `Administrators` is deny-only, so this has
the same "writable once elevated" relation as `Program Files`.

---

## 1. Behavior by route

| Operation | Route | Result when not elevated | Elevation offered |
|---|---|---|---|
| Copy / move (including paste and drag & drop) | Shell | The shell shows "You need permission to perform this action — You'll need to provide administrator permission to copy to this folder [Continue] [Skip] [Cancel]" and "Do this for all current items" | Yes (§2) |
| Rename | Shell | The same prompt ("You'll need to provide administrator permission to rename this file") | Yes |
| Duplicate | Shell + rename | The same prompt | Yes (UAC twice; §3) |
| Delete (Recycle Bin / permanently delete) | Shell (2 passes) | The 1st pass silently leaves the items, and only for the items that remain does the 2nd pass show "You'll need to provide administrator permission to delete this file" | Yes (§4) |
| Copy / move in unattended mode | Shell | No prompt is shown; the items that could not be transferred appear in the list at completion | No (§5) |
| New folder / new file | Direct API → shell only on access denied | The shell shows "You need permission to perform this action [Continue] [Skip] [Cancel]" | Yes (§7) |
| Attributes / timestamps / links / create new from a template (including batch file creation, #2678) / batch encoding conversion (#1369) / creating a checksum file (#1391) / the output of compress and extract / transfers from the cloud and the like | Direct API | "Access to ⟨path⟩ was denied. In locations that require administrator permission, NextFiler cannot perform this operation elevated. Use another way that can run with administrator permission." | No (§6) |

## 2. One prompt per operation

- **Elevation happens once per shell operation (`PerformOperations`)**. If you copy 3 items, check "apply
  to all" and press "Continue", UAC appears only once and all 3 items are carried over.
- **The next operation shows the prompt and UAC again**. The elevation of the previous operation is not
  carried over.
- Copy / move / delete / a single rename / [batch rename](commands.md#batch-rename) are one shell operation per job, so it is "once per job".
  - Batch rename **stacks the renames of all items into one shell operation** (#2346). When the
    operation was split per item, 3 items showed 3 prompts (with no parent window), and UAC appeared each
    time you continued (measured). Once they are combined, there is one prompt (attached to the main
    window) with "Do this for all current items (2)", and continuing renames all 3 items with one UAC
    (measured). Undo / Redo is likewise one operation.
  - Items whose names the shell cannot address (a trailing period / space, reserved device names;
    [path handling §4.8](../filesystem/path_handling.md#only-abnormal-names-use-an-entry-point-that-points-to-the-name-itself-issue-1706))
    are renamed without going through the shell, so no
    elevation prompt appears (in a protected location it stops at access denied). The same applies to
    Undo (the rename back to the abnormal name): if the location comes to require administrator
    permission after the rename, it fails with access denied (#2377. Measured:
    `elevation_probe::probe_restore_abnormal_name_after_acl_change`). The record of the Undo operation
    stays in the history, and Undo can be tried again once the permission is back (the general rule for a
    failed Undo. [Undo/Redo design](../../architecture/undo_redo.md)).
  - An item for which you chose "Skip" in the prompt of a rename (single or batch) is not renamed and does
    not enter the history. The shell returns the whole operation as a success in this case, so whether
    the rename happened is decided by the outcome of each item (the earlier single rename looked only at
    the return value, and an item that had not been renamed was recorded in the history as a success.
    Measured).
- **A job that splits the shell operation per item is proportional to the number of items** (read from the
  code; the counts were not measured): [duplicate](commands.md#duplicate)
  is one copy per item (plus the rename of §3), so up to 2N times for N items.
- An item carried over after elevation also has its real destination captured by the shell's progress
  notification, so it enters the history and can be undone (the Undo operation is itself a write to a
  protected location, so the prompt and UAC appear again).
- The up-front prompt ("You'll need to provide administrator permission") is kept, as in Explorer. Adding
  `FOFX_REQUIREELEVATION` would let us skip the prompt and go straight to UAC, but we do not add it — the
  prompt has "Skip" and "Apply to all", and the user may be operating without knowing it is a protected
  location, so it is better to show the reason before UAC. The 2nd one of §3 does not get it either.

## 3. Duplicate

Duplicate has the shell copy to a **temporary name** and then renames to the real name ([command
specification: Duplicate](commands.md#duplicate)). In a protected
location, the elevated shell copy succeeds up to the temporary name, but the following rename
(`MoveFileExW`) is refused with NextFiler's permission. **Only when the rename is access denied, it is
redone with the shell's rename**, so the prompt and UAC appear **twice**, once for the copy and once for
the rename.

- Whether the 2nd one also needs elevation is decided by the shell (`FOFX_REQUIREELEVATION` is not added).
  An access denied on a rename is not limited to a lack of permission; it also happens when renaming a
  folder whose contents are open by another process (a search indexer, antivirus), so a UAC with no
  reason is not shown in a location that is not protected.
- If the 2nd one is declined, the access denied of the rename is passed on as it is as an I/O error. The
  finished duplicate stays under the temporary name (`name.nfdup-…`) and enters the history, so it can be
  removed with Undo.

## 4. Delete

- Delete automatically skips items in use and names the holder (#1348), so it runs without the shell's
  error UI (`FOF_NOERRORUI`). With this setting **the shell does not offer elevation** (even adding
  `FOFX_REQUIREELEVATION` shows no UAC. Measured).
- So **only the top-level items that remained because of access denied
  (`COPYENGINE_E_ACCESS_DENIED_SRC`)** in the 1st pass are deleted again in a 2nd pass that allows the
  error UI. The shell shows "You'll need to provide administrator permission [Continue]", and continuing
  deletes them with one UAC. Items in use (a sharing violation) are not sent to the 2nd pass.
- If you choose "Cancel" or "Skip" in the 2nd pass or refuse UAC, the item remains, and after completion
  the app shows "These items were not deleted … Access was denied. In locations that require
  administrator permission, choose Continue in the Windows prompt to delete them." (it used to say "They
  may be in use" and mistook the cause). The cause is not necessarily a lack of elevation (some ACLs deny
  administrators too), so it does not assert it. Items that were deleted in the 1st pass are simply gone.
- If you press the app's "Stop" in the middle of the 2nd pass, it is treated as a stop (no wording about
  permission is shown).
- The 2nd pass is rebuilt per top-level item, so **when an item in use and an access-denied item are mixed
  under the same folder, the shell's "in use" prompt appears in the 2nd pass for the item in use** (the
  automatic skip of the 1st pass and the naming of the holder work only for folders that do not contain
  an access denied).

## 5. Unattended mode

Unattended mode has the contract "do not stop at a prompt", so it does not show the shell's error UI
(`FOF_NOERRORUI`. #1904). The elevation prompt is a kind of error UI, and **does not appear**. Items
headed for a protected location appear in the list at completion as items that could not be transferred.
If elevation is needed, turn off unattended mode and redo the operation.

## 6. Operations that do not go through the shell

Changing attributes / writing timestamps back / adjusting ACLs / creating links / creating new from a
template (including batch file creation, #2678) / batch encoding conversion (#1369) / creating a checksum
file (#1391) / the output of compress and extract / transfers from the cloud or an archive to local call
the API directly from NextFiler, so **they cannot be elevated**. New folder / new file are also created
with the direct API, but only on access denied can they be recreated with the shell and elevated (§7). A
creation outside the conditions of §7 (for example, creating the destination folder in the middle of a
transfer) is handled as described here.

When it stops at access denied (Win32 `5` / `0x80070005`), it is reported not as an I/O error but with a
dedicated message (`error-write-access-denied`: the location that was denied, and that NextFiler cannot
elevate in a location that requires administrator permission so another way should be used) (#2343). The
remedy does not name a specific app because editing timestamps, creating hard links and junctions, and
operating on a name the shell cannot address cannot be done in Explorer either.

- **The cause is not asserted**. An ACL that denies administrators too, or a read-only attribute, gives
  the same code, so the solid fact (access was denied) and the remedy for the case where it was a
  location requiring administrator permission are stated separately.
- **Only write sites are mapped** (`local_filesystem::write_denied::admin_required_or`). A denial of
  listing, reading, hashing and other reads becomes the same `Io(5)`, so mapping uniformly on the error
  display side (`message_key` or the completion notification) would show the elevation guidance for a
  denied read too. Creating new from a template also does not map the read of the template. Compress and
  extract map only the places that create the archive's output and the creation of the extract
  destination; a denied read of the compression source or the archive stays an I/O error.
- **Network locations (UNC, network drives) are not mapped**. Elevation would not fix them, so they stay
  the conventional I/O error.
- In addition to the operations above, the targets are renaming / deleting an abnormal name without the
  shell (§2), creating a shortcut, removing the block, exporting a list, and the output of split / join.
  A failure to adjust ACLs is reported with a different message (the permissions could not be adjusted)
  because the transfer itself is already done.
- Batch encoding conversion (#1369) and creating a checksum file (#1391) allocate the `.bak` or the output
  file locally with `create_file` (no owner window = no elevation), and write with `open_write` /
  `open_overwrite_existing`. All three of these entry points go through `admin_required_or`
  (`LocalFileSystem::create_file` / `open_write` / `open_overwrite_existing`).
- Batch file creation (#2678) creates the destination exclusively and anew for each item with
  `shell_new::create_from_template`, so it is mapped the same way as creating new from a template. **It is
  outside the elevation of §7** — it is not recreated with the shell's `NewItem`, and an access denied
  stops with the message above as it is.
- Writing to a ZIP archive (#1477) rebuilds the archive into a temporary file in the same folder and swaps
  it in with `ReplaceFileW`. The denial of creating the temporary file (a protected location) and the
  denial of the swap (an archive with the read-only attribute) are reported with the message above
  (#2710). When it cannot be swapped because it is in use (a sharing violation), it stays the
  conventional "another program may be using it". A denied read of the archive is not mapped. It cannot be
  elevated. `tempfile` wraps the os error when creating the temporary file, so
  `write_denied::temp_file_denied_or` decides by kind.
- Exporting a list (#1366) also writes its output to a temporary file in the same folder as the
  destination and then swaps it in, so creating the temporary file is mapped with `temp_file_denied_or`
  likewise and the swap (`persist`) with `admin_required_or` (#2725). In a protected location that refuses
  creating files, the message above appears at the moment of creation.

When creating a link "overwrites" an existing item, the existing one is set aside under a temporary name
(`{name}.replaced`) before the link is created. This setting aside, and the restoring when the creation
fails, are also **not elevated** (#2347). If the set-aside were done with the shell's rename, in a
protected location the prompt and UAC would appear twice, for the set-aside and for the restore, and the
creation of the link would still be refused, so nothing would happen even though the user approved. With
a rename that is not elevated, it is access denied at the set-aside, and the existing item stays under its
original name (measured: `elevation_probe::probe_link_replace_backup_does_not_prompt`).

The delete that removes the set-aside item after the link is created, and the delete that removes the
created link on the rollback when that fails, are also **not elevated** (#2368). An ordinary permanent
deletion retries the items left by access denied with an elevation prompt (the 2nd pass of §4. #1450),
but here that retry is not done and it fails with the access denied as it is. The 1st pass (via the shell)
is the same, so deleting only the link itself and naming the holder of an item in use (#1348) do not
change.

- The removal of the link on the rollback was actually showing an elevation prompt in a location whose
  parent has an ACL of "can create but cannot delete" (measured: B / C / E of
  `elevation_probe::probe_link_replace_both_deletes_fail`). Now it fails with access denied without
  showing a window (`probe_link_replace_deletes_do_not_prompt`).
- The delete of the set-aside item can be done with the same right (DELETE) as the rename that set it
  aside, so on its own it never reaches the elevation prompt. An existing item that is read-only and
  whose attributes cannot be rewritten can be set aside but not deleted; since the shell's failure code is
  not access denied, it is not sent to the retry, and even the old route showed no window (measured: F / H
  of the same probe). Even so it is aligned as a delete of the same procedure (it can be reached by a race
  in which the ACL changes after the set-aside).

## 7. New folder / new file

New folder (`K`) and new file (`N`) are first created with the direct API (`std::fs`). Because
`IFileOperation::NewItem` breaks on long paths, creation has been taken out of the shell ([path handling
§4.8](../filesystem/path_handling.md)). Then **only when it stops at access denied**, it is recreated
with the shell's `NewItem` (#2344). The shell shows "You need permission to perform this action
[Continue] [Skip] [Cancel]" attached to the main window, and continuing creates it with **one UAC**
(measured: `elevation_probe::probe_new_item_elevated`). Undo / Redo also go through the same prompt and
UAC.

It is recreated only when all of the following hold; otherwise it stops with the message of §6.

- **A creation the user triggered** (`K` / `N` and their redo). Creating the destination folder in the
  middle of a transfer is not elevated — the following file write cannot be elevated because it uses the
  direct API, so even if approved it would stop midway (the same reasoning as the set-aside of the link in
  §6).
- The whole path is shorter than `MAX_PATH` (260 characters) and does not contain a name the shell cannot
  address (§2).
- It is not a network location.
- Only the last single level is created. Creating intermediate levels too by including a separator in
  the name (`2024\Q1`) is out of scope.

The prompt and what follows:

- [Cancel] [Skip], or [No] in UAC → nothing is created and nothing is reported (treated as a cancel).
  The shell returns the operation as a success even on [Skip], so whether it was created is decided by the
  outcome of each item (the same as the rename of §2).
- An existing name is returned as "already exists" at the direct API stage even in a protected location,
  so no prompt appears. However, if another process creates the same name while the prompt is shown, the
  shell silently creates `name (2)` (measured). In that case the **name actually created** is opened,
  selected and made the target of Undo (so that an existing folder the user did not create is not
  deleted).
- A new file is created without opening an existing file (it used to be created in a way that opened and
  truncated an existing one, and in a protected location a name collision turned into an access denied).

## 8. No administrator mode

Directory Opus has an "Administrator Mode" that elevates per window for a limited time from the toolbar,
but NextFiler does not provide one.

- A running process cannot be elevated afterward, so achieving it requires a mechanism that delegates the
  operations to a separate elevated process (a resident helper). It would mean building an
  inter-process interface for each kind of operation, and an elevated interface is also an attack
  surface.
- The needed scenarios (copy / move / rename / delete / duplicate / create new into a protected location)
  are already satisfied by the shell with one elevation per operation, as in §2 and §7.

Running the whole of NextFiler "as administrator" is not prevented (an OS feature). In that case every
write goes through, but drag & drop from other non-elevated apps (Explorer and so on) is blocked by
Windows (UIPI. An OS specification that this Issue did not measure). Using it elevated all the time is
not recommended.
