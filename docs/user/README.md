# NextFiler User Guide

NextFiler is a Windows file manager built around keyboard operation.

## What is NextFiler

It is a file manager that aims to let you finish moving, copying and organizing files without
reaching for the mouse. It centers on "dual pane" operation, where two folders sit side by side and
you carry files from one to the other, and combines it with tabs, a folder tree and a preview.

Not only local drives but also the contents of archives, cloud storage and shares on the network
open on the same screen with the same key operations.

## Main features

- **Keyboard-centered operation** — Most operations can be completed with the arrow keys and
  shortcuts alone. The key bindings can be changed freely.
- **Dual pane** — Place two folders side by side to compare, copy and move intuitively.
- **Tabs** — Keep several folders in tabs and switch between them quickly.
- **File operations that do not keep you waiting** — Copy, move and delete proceed in the
  background, and the window stays usable meanwhile.
- **Many places, the same operations** — Local drives, the contents of archives, cloud storage
  (SharePoint / OneDrive / Google Drive / Dropbox / Box / pCloud), network locations (SMB / SFTP /
  FTP / WebDAV / S3 / Seafile / MEGA), and phones and cameras connected over USB (MTP / PTP; *Devices*
  in the tree). You can walk through computers and shared folders from *Network* in the tree, and
  typing `\\servername` in the address bar opens the list of shares on that server.
- **[Search and filter](features.md#finding-things)** — An instant filter that narrows the current
  list in place, a search whose results open like a folder, and a command palette that runs
  commands by name.
- **Drag and drop / clipboard** — Drag and drop in both directions with Explorer, and copy, cut and
  paste.
- **Undo / Redo** — File operations can be undone many steps back.
- **Customizable display** — Details view and grid / icon views, a preview (which can also be shown
  in a separate window), and toggles for hidden files and columns. The settings are remembered for
  each folder.
- **[File organizing tools](features.md#organizing-files)** — Batch rename, folder compare / sync,
  duplicate file search, file split / join, and checksum calculation.
- **[Tags](features.md#tags)** — Tag files and open all files with a tag together as one list.
- **[History and safety nets](features.md#history-and-safety-nets)** — Operation log, Undo history,
  clipboard history, and Virtual Trash.
- **[Resident mode, mouse gestures and command bar](features.md#ways-to-call-nextfiler)** — Choose
  how to call NextFiler to suit the way you work.
- **Settings dialog** — Change the display, operation, key bindings and more on screen.
- **Japanese / English / Simplified Chinese / Korean / German / Spanish / Brazilian Portuguese / French** — The display language can be switched.

## Contents

| Document | Contents |
| --- | --- |
| [Installation and launch](installation.md) | Getting it, placing it, system requirements, checking for updates, uninstalling |
| [Keyboard shortcuts](keyboard.md) | The default key bindings and how to change them |
| [Feature guide](features.md) | What each feature does and how to call it: search, batch rename, folder sync, duplicates, checksums, tags, history, resident mode, user commands |
| [Settings](configuration.md) | The Settings dialog and the items of the configuration file |
| [Cloud storage setup](cloud-setup.md) | Steps to get each service ready to use |
| [Troubleshooting](troubleshooting.md) | Common problems and what to do about them |

## What to learn first

| Key | What it does |
| :--- | :--- |
| `F1` | Opens the list of shortcuts inside the app (close it with `Esc`) |
| `:` | Command palette. Runs operations by name, even when you do not remember the key |
| `/` | Narrows the current list in place |
| `2` | Switches to dual-pane display (`1` returns to a single pane) |

The `F1` list shows the key bindings the app is actually using, as they are, so it is the accurate
one even after you change a key.

---

Material about NextFiler's internal design and development procedures is in the repository's
[developer documentation](https://github.com/kodamanaoki/nextfiler/tree/main/docs/dev).
