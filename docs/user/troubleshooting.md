# Troubleshooting

## A setting I changed has no effect

### "Config unreadable; using defaults" appeared at startup

If `config.toml` is broken as TOML, or has an item whose value has the wrong type (for example, a
string written for a numeric item), NextFiler **starts with every setting at its default** and shows
the notice "Config unreadable; using defaults (click to open)". None of the settings you wrote take
effect. Clicking the notice opens the folder the original file was set aside into.

The notice disappears after a few seconds. If you missed it, open *Tools > Notification History...*
(it lists the 50 most recent notices of this session, newest first).

The original file is set aside as `config.toml.invalid` in the same folder.

1. Quit NextFiler.
2. Open `config.toml.invalid` in a text editor and fix the mistake.
3. Save the fixed file as `config.toml` and start NextFiler again.

Common mistakes:

- **Enclosing a Windows path in `"`.** In `"C:\tools\dict"`, `\t` is read as a tab character and the
  value breaks. Enclose it in `'`, as in `'C:\tools\dict'`.
- **Writing a standalone item such as `language = "ja"` after a heading such as `[window]`.** Items
  without a heading go at the **top** of the file.
- Forgetting to close a quotation mark or a bracket.
- **Enclosing a number or an on/off item in quotation marks.** `width = "1200"` and
  `natural = "true"` are taken as strings, the type does not match, and the whole configuration goes
  back to the defaults. Write `width = 1200` and `natural = true`.

### Only some items have no effect

When you press "OK" in the Settings dialog, many settings, including the key bindings
(Customize > Key bindings), take effect at that moment. When you edit `config.toml` by hand, restart
NextFiler, or open the Settings dialog and press "OK".

If a value you do not remember writing comes back, that item may also be in the Settings dialog and
may have been overwritten by "OK" in the dialog.

### I lost my settings

The contents from just before the first save in that launch (that is, the contents from before the
launch) remain as one generation in `config.toml.bak`. Quit NextFiler, then copy `config.toml.bak`
back to `config.toml`.

> **There is only one `.bak` generation.** If you start and quit repeatedly without noticing, it is
> overwritten too. As soon as you notice you have lost your settings, quit NextFiler first.

As a precaution against losing them, it helps to export the whole set of settings to a file with
*General > Backup* in the Settings dialog
([Moving and restoring settings](configuration.md#moving-and-restoring-settings)).

## Copy or move does not start for a long time

When a copy or move does not start, it may be waiting behind a previous operation. File operations
run one at a time, so an operation queued behind a large transfer does not start until the earlier
one finishes. (The setting that lets operations run at the same time when their source and
destination are on different drives is *Jobs > Parallel execution* in the Settings dialog.
[Explanation](configuration.md#running-operations-between-unrelated-drives-at-the-same-time).)
Open **Tools > Job List...** to see the running jobs and the waiting jobs side by side; you can select
one and press "Cancel Job" to stop it individually.

## I want to review the result or error of a finished operation

The progress dialog closes when the operation ends, and an error message cannot be read again once it
is closed. In the lower part of **Tools > Job List...**, "Completed jobs", the operations that finished
during this launch are listed newest first (the last 100). Select a row whose result is "Failed" or
"Incomplete", and the text of the error and the list of items that were not transferred appear
below it, where you can select the text and copy it. They disappear when you quit NextFiler.

## The window went off screen

If you start NextFiler with an external display disconnected, the previous position can end up off
screen.

NextFiler detects this at startup and **moves the window back to the center of the main display
automatically.** If it does not come back, run `center-window` from the command palette (`:`).

## Cloud storage does not appear on the left

**Cloud services are not shown by default.** In the Settings dialog, under *Network > Services*,
check the services you use. To write it directly in `config.toml`:

```toml
[google_drive]
enabled = true
```

## I cannot sign in to cloud storage

### It fails before the sign-in screen appears

Check the client ID in `config.toml`. If you only removed the leading `#` from the sample values in
`config.toml.example` (the ones that start with `YOUR_...`), that string is sent as it is and the
sign-in fails.

For a service you do not use, **delete the whole line** of its client ID, or turn it back into a
comment with `#`.

### The sign-in screen does not appear for Google Drive / Box

These two require you to register the connection details yourself.
See [Cloud storage and network setup](cloud-setup.md#services-that-need-you-to-register-connection-details).

The client secret goes not in `config.toml` but in the input field of **Network > Google Drive** /
**Network > Box** in the Settings dialog.

### I signed in, but I am asked again at the next launch

The sign-in data is saved under `%APPDATA%\nextfiler\`, encrypted and tied to your Windows account.
A file copied from another PC, or a file created by another user, cannot be decrypted, so you have
to sign in again.

## The viewer does not open with the `V` key

`V` does not start the viewer when any of the following applies, and shows the reason as a notice in
the corner of the screen.

| Reason | What to do |
| --- | --- |
| No viewer is registered | Register one under *External apps > Viewer* in the Settings dialog |
| The target is a folder | Put the cursor on a file |
| The target is an item in the cloud, inside an archive, or in the Recycle Bin | There is no path that can be handed to an external app. Copy it to a local location first |
| There is a per-extension assignment, but no row applies to this file | Add a row that applies, or register the app to use when none applies (`[viewer] command`) |
| The command line is too long | The first part of the registered command is too long (the Windows limit is 32,767 characters). Shorten it |

If it does not start even though you registered one, check how the command is written. **An
executable whose path contains spaces must be enclosed in `"`.**

```toml
[viewer]
command = '"C:\Program Files\Notepad++\notepad++.exe" -multiInst'
```

The path of the file to open is appended to the end automatically at run time, so do not write it in
`command`.

## The app assignment for opening files does not work

If you wrote `[[open_rules]]` ([Open with](configuration.md#open-with-assignment-by-extension)) and files still open with the app they
used to, check the following.

| Common cause | What to do |
| --- | --- |
| `patterns` has no `*` or `?` but items are separated with `;` | `;` works as a separator only when the pattern contains `*` or `?`. Write `*.log;*.txt`, not `log;txt` |
| A row above is matching first | Rows are checked from the top in the order written, and the first row that matches wins. Change the order (you can also move them with the "↑" and "↓" buttons in the Settings dialog) |
| The target is an item in the cloud, inside an archive, in the Recycle Bin, in Control Panel, or the like | There is no Windows path that can be handed to an external app, so the assignment does not apply. Copy it to a local location first |
| You opened an archive with `Enter` or a double-click | Those operations **enter** the archive, so the assignment is not used. To open an archive with an app other than the associated one, use the `X` key |
| You are trying it on a folder | Folders are not subject to the assignment (`Enter` and `X` move into them) |
| `patterns` is empty, or neither `command` nor `commands` names an app | A row missing either one is ignored. **A row with `command` empty and an app only in `commands` is valid** (only a row with no app at all is ignored). The list in the Settings dialog shows "(not set)" |
| You wrote two rows with the same pattern and expected a selection menu | Only the first row matches. Put the apps you want to choose from **in the same row** (list them in `commands`, or make the "Applications to launch" field two or more lines in the Settings dialog) |

If "The command line is too long to launch the app for this file" appears, the first part of the
command line written in `command` is too long (the Windows limit is 32,767 characters). **In this
case NextFiler does not fall back to opening it with the association either**, because then you
could not tell whether the setting is not taking effect or the command line is too long.

If `Ctrl+U` shows "No external command matches the selected items", no registered external command
matches the selected items. A command is offered only when its `patterns` match the name of the item
at the cursor **and** its `when` condition (for example `type:image`) matches every marked item (the
item at the cursor when nothing is marked). Deleting `patterns` alone does not make it appear while
`when` still excludes the items. A `when` that uses photo or song information (`width:`, `taken:`
and the like) does not match an item whose information the list has not read yet. Check both
([Registering external commands](configuration.md#registering-external-commands)).

## A key I assigned does not work

Check in this order.

1. **Did you apply it?** With "OK" in the Settings dialog (Customize > Key bindings), it takes
   effect immediately without a restart. When you edit `config.toml` by hand, restart, or open the
   Settings dialog and press "OK".
2. **Is it a key that cannot be changed?**
   `Shift` + a letter, `/` `:` `S` without `Ctrl`, and `Enter` `Esc` `Tab` `Backspace` and the like
   do not work even if you assign them
   ([list](keyboard.md#keys-that-cannot-be-changed)).
3. **Is the command name correct?** Open the command palette (`:`) and the correct name is shown
   next to each item.
4. **Did you assign only a `Ctrl+Shift` combination?** For example, writing only `"Ctrl+Shift+F7"`
   makes `Ctrl+F7` do nothing (a binding with `Shift` alone does not have this side effect).
5. **Are you pressing arrows, `PageUp` / `PageDown` or `F10` in a different combination from the
   one you wrote?** These three kinds work only when you press exactly the combination you wrote
   (if you write `"Up"` and press `Shift+↑`, nothing happens). Also, a command for the list does not
   work on the folder tree side
   ([explanation](keyboard.md#arrow-keys-page-keys-and-f10-work-only-as-written)).

Even if there is a mistake, startup is not blocked; only that line is ignored and the default stays
in effect.

## Deleting files on cloud storage does not go well

How deletion is handled differs by service.

| Service | `Shift+Delete` (permanently delete) | Undo |
| --- | --- | --- |
| Local | Deleted permanently | Can be undone (when sent to the Recycle Bin) |
| WebDAV / SFTP / FTP / S3 | Deleted permanently | A normal delete (`Delete`) sets the item aside in Virtual Trash, so it can be undone. `Shift+Delete`, and a delete when the retention days is `0`, are permanent and cannot be undone. When you apply a normal delete to an item that exceeds the size limit of Virtual Trash, it **stops with an error without deleting anything** ([Virtual Trash](configuration.md#keeping-items-deleted-where-there-is-no-recycle-bin-virtual-trash)). However, for Nextcloud / ownCloud connected over WebDAV, deletion goes into the server-side trash, so Undo cannot restore it (restore it from the web interface) |
| Network shares (SMB), removable drives | Deleted permanently | As with WebDAV and the others, a normal delete sets the item aside in Virtual Trash, so it can be undone |
| MTP devices (phones, cameras) | Deleted permanently | As with WebDAV and the others, a normal delete sets the item aside in Virtual Trash, so it can be undone |
| Seafile | Goes into the library's trash | **Cannot be undone** (it goes into the library's trash, so restore it from Seafile's web interface) |
| Google Drive | Deleted permanently | Can be undone (for a normal delete) |
| OneDrive (personal) / Box | Goes into the service's trash | Can be undone (for a normal delete) |
| Dropbox | Goes into the service's trash | Files and folders can be undone (but a folder with more than 100 items inside **cannot be undone**) |
| OneDrive (work or school) / SharePoint | Goes into the service's trash | Can be undone (for a normal delete; occasionally it becomes a record that cannot be undone) |
| pCloud | Goes into the service's trash | **Cannot be undone** |
| MEGA | **Deleted permanently** (a normal delete goes into MEGA's trash) | Can be undone (for a normal delete) |

- On OneDrive, SharePoint, Dropbox, Box, pCloud and Seafile, pressing `Shift+Delete` runs a normal delete.
  This is so that an item that can be restored from the service's trash is not described as
  "cannot be restored".
- For deletions that Undo cannot restore (pCloud, a Dropbox folder with more than 100 items inside,
  and, as described below, a OneDrive work or school / SharePoint deletion for which no clue to
  restore it could be obtained), restore them **from the trash in each service's web interface**.
  For Dropbox, if you delete a selection that includes even one folder with more than 100 items
  inside (files and empty folders combined), the whole deletion can no longer be restored by Undo.
  The same applies to a folder whose list of contents could not be obtained.
- A normal delete (`Delete`) on Google Drive, OneDrive (personal), OneDrive (work or school),
  SharePoint, Box, Dropbox (including folders of up to 100 items) and MEGA is sent to the service's
  trash and can be restored by Undo. However, a file cannot be restored if you emptied the service's
  trash (or its retention period passed) before undoing.
- A Dropbox folder takes time to restore because its contents are restored one item at a time (a few
  seconds per item; a few minutes for 100 items). You can also cancel partway. If, at the original
  location, there is a folder with the same name in which you placed a file that did not exist when
  you deleted it, Undo shows "Already exists" and restores nothing (that file is not changed). Files
  added from another device or the like while the deletion was in progress are not included in what
  is restored (they remain in the trash in Dropbox's web interface).
- If a file with the same name exists at the original location, Undo shows "Already exists" and
  stops without restoring (neither one is deleted or renamed). Rename one of them or the like, and
  then undo again.
- On MEGA, when the original folder of the deleted item is also in MEGA's trash, restore that folder
  first and then undo again. It also does not restore when you moved the original folder elsewhere
  after the deletion. Put the folder back in its original place and then undo.
- The same applies to OneDrive (work or school) / SharePoint. If you moved or renamed the original
  folder after the deletion, put it back in its original place and then undo. If the original folder
  is also in the trash, restore that folder first.
- Deleting on OneDrive (work or school) / SharePoint takes a little longer per item because of how
  the service works (about 1 second per item). Also, when the deleted item could not be identified
  in the trash (for example, when items with the same name were deleted at the same time), or when
  the information could not be obtained because the service changed its specification, the deletion
  itself succeeds but is recorded as one that Undo cannot restore. In that case, restore it **from
  the trash in the service's web interface**.
- The operations that cannot be taken back are `Shift+Delete` (permanent deletion) and a delete when
  Virtual Trash does not apply (retention days `0`). `Shift+Delete` on Google Drive is one of them.
- Undoing a **copy** to the cloud sends the items created by the copy to that service's trash.
  The copies that can be undone are copies to the services in the table above whose deletion Undo
  can restore (Google Drive, OneDrive (personal, work or school), SharePoint, Box, Dropbox, MEGA),
  and copies to a local location (wherever the copy source is: cloud, SFTP, inside an archive, and
  so on). Copies to any other service (SFTP / FTP / WebDAV / S3, MTP devices, Seafile, pCloud, and
  so on; even where Virtual Trash applies, it is not used to undo a copy) and copies within the same
  account cannot be undone.

## Japanese file names inside an archive are garbled

Some old ZIP files carry no information about the character encoding of the file names. On first
launch, NextFiler decides the encoding from the Windows settings and records it in `config.toml`.
LZH / LHA is a format that cannot carry encoding information, so it is **read as Shift_JIS**
(regardless of the setting, because most LZH files were made with Japanese tools).

**To fix just that one archive**, select the archive or open it, then choose "Archive File Name
Encoding…" from *View > Archive* or the right-click menu. When you choose again from the
candidates, both the list display and the extracted file names switch on the spot. This is the easy
way when, for example, you open a Chinese or Korean ZIP in a Japanese environment. **LZH / LHA can
be chosen again the same way** (here it applies only to viewing the contents; extracting LZH itself
is not supported).

This choice is discarded when you quit the app. If you want to **always open with the same
encoding**, fix the value in `config.toml` itself (it applies to ZIP).

```toml
zip_filename_encoding = 932     # 932 = Japanese (Shift_JIS), 65001 = UTF-8
```

Both affect both the list display and extraction.

## A password-protected archive cannot be opened or its contents cannot be seen

How a password-protected archive looks depends on **how much of it is encrypted**.

**When you are asked "… is password protected." as you try to open it** (a 7z / RAR whose file names
are also encrypted), enter the password there and the list appears. If it is wrong, you are asked
again with "Incorrect password. Enter the password for … again." If you cancel, it does not open, but
if you open it again, you are asked again.

**When the list appears but the preview stops at "… is password protected. Enter the password from
View › Archive › "Enter Archive Password" to read it"** (a ZIP / 7z / RAR with only the contents encrypted),
open the inside of the archive and choose "Enter Archive Password…" from *View > Archive* or the
right-click menu, and store the password. When you store it, the preview is read again on the spot.
You can also store it by selecting one archive in an ordinary folder and running it (in that case, or
when the preview is collapsed, only "Password for … stored for this session" appears and the screen
does not change).

**To take the contents out**, do the following.

- **ZIP / 7z** can be extracted as they are with `U` (extract). When a password is needed, you are
  asked partway through the extraction (not asked if you have stored it).
- **RAR** does not support extracting the whole archive ("Extraction does not support this archive
  format" appears). Open the inside of the archive, select the items you want to take out, and press
  `U` or copy them. When a password is needed, you are asked there. You are asked again only once; if
  it is still wrong, "Incorrect password" ("Archive error" for the RAR4 described below) is listed
  under "Items Not Copied". Enter it again with "Enter Archive Password", then copy again.

Notes:

- A stored password is **discarded when you quit the app**. It is written neither to `config.toml`
  nor to the log.
- If you store a wrong password, the preview shows "The stored password for … is incorrect". However,
  for an **old-format RAR (RAR4) with only the contents encrypted**, the format cannot tell whether a
  password is right, so the preview shows only "Couldn't generate a preview" and the result of a
  copy shows only "Archive error". In both cases you can overwrite it by entering it again with
  "Enter Archive Password".
- A nested archive is treated as having a separate password for each inner archive. If you run
  "Enter Archive Password" inside an inner archive, it is stored for that inner archive (if the
  inner archive's name is unusual and "Archive name too unusual for a password" appears, take it
  out and then open it).
- tar-family / LZH / CAB / ISO are formats with no encryption. For these, "Enter Archive Password"
  does not appear in the right-click menu, and if you choose it from *View > Archive*, "This format
  does not take a password" appears.

## Romaji search (migemo) does not work

**No dictionary is bundled.** It becomes active only when you prepare a dictionary file separately
and specify its location.

Open *Search > Incremental search* in the Settings dialog and the result of loading the dictionary
(the number of entries, or the reason it failed) is shown. Check there first.

If you specified one but it is not loaded, check how the path is written.

```toml
[migemo]
dict_path = 'C:\tools\migemo\migemo-dict'   # enclose in '. Enclosing in " breaks it
```

The dictionary is loaded in the background after startup. Until loading finishes, matching uses
Latin letters only.

## The file list is slow or the app freezes

- Opening a **network drive or a disconnected share** can make you wait until a response comes back.
  If a network drive that is not connected is assigned, removing it improves things.
- In a folder with a very large number of items, setting `natural = false` in `[sort]` (do not
  compare serial numbers as numbers) makes sorting lighter.
- Thumbnail display involves loading images. Details view (switch with `Ctrl` + mouse wheel) is
  lighter.

## No update notice appears

- It does not ask again until **24 hours** have passed since the last check.
- If you wrote `enabled = false` in `[update_check]`, it does not check.
- When you are offline or the communication fails, it silently skips without showing a warning.

You can always check the latest version on the
[Releases page](https://github.com/kodamanaoki/nextfiler/releases).

## The app closed unexpectedly

NextFiler writes a log to `logs\nextfiler.log` in the folder that contains `nextfiler.exe`. New
lines are added at the end, each with the date and time.

Web addresses are shortened in the log, because a sharing link can be enough to open what it points
to: only the server name is kept (`https://1drv.ms/…`). The address of an ordinary folder or file on
SharePoint, OneDrive or Dropbox keeps its path. If an address contains a space, the part after the
space can remain, so read the lines before you publish them. Lines written by version 0.2.1 or earlier still
contain the whole address.

- **If the app closes because of an internal error** (a panic), the log gets an `[ERROR]` line
  that starts with `panic in thread`. The line contains the error message and where in the
  source code it happened. Attach that line when you report the problem. The call
  stack that follows it lists function names only in a build made from the source code; in a
  downloaded release most of its entries are unnamed.
- **The same line also appears for an internal error the app survived**, such as one that ended
  a single copy job while the window stayed open. Such a line does not mean the app closed.
- **If the `logs` folder cannot be created or written** (for example, because the folder that
  contains `nextfiler.exe` is read-only), the app still starts, but without a log. The reason
  (`logging is disabled: ...`) is not shown in a window; it is sent to the debugger output, which
  a tool such as DebugView can show.

NextFiler does not open a console window, so the log file is the place to look. Only when
`nextfiler.exe` is started by a program that connects its standard output and standard error to
the app (as `cargo run` does) do the log lines and the error report also appear there.

## It is still not solved

Report it with the "Bug report" template in
[Issues](https://github.com/kodamanaoki/nextfiler/issues). The template asks you to write the
following.

- The Windows version
- The NextFiler version (*Help > About* in the menu)
- The kind of location that was open when the problem occurred (local, inside an archive, cloud,
  network, device)
- What you did and what happened
- If the app closed by itself, the matching part of `logs\nextfiler.log`
  ([The app closed unexpectedly](#the-app-closed-unexpectedly)); write it in the "Notes" field

Do not post security problems in a public Issue; report them by the method in
[SECURITY.md](https://github.com/kodamanaoki/nextfiler/blob/main/SECURITY.md).
