# Unimplemented features

This file lists only what NextFiler does **not** do yet. Implemented features are described in the
[feature list](../specs/features.md) and the [user feature guide](../../user/features.md), and are
not repeated here. When an item is implemented, delete its row instead of checking it off.

Each row names what already exists (so the gap is not mistaken for the whole feature) and what is
missing.

The list is about whole features. A deferral inside one feature's design stays in that feature's
document (for example the job queue in
[job_queue_visibility.md](../architecture/job_queue_visibility.md#deferred)), so a row missing
here does not mean nothing was deferred there.

## Not implemented

| Feature | What exists today | What is missing |
| --- | --- | --- |
| **Two-way synchronization** | Folder synchronization is one-way, with the active pane as the source of truth ("Update" / "Mirror", #940). The direction of a single row can be reversed by hand in the preview (#1383) | A two-way mode that decides the direction of every row by itself and propagates deletions. Telling "deleted on one side" from "created on the other" needs a record of the previous state, which `folder_sync.rs` does not keep |
| **Pinned tabs** | Tab locking (#1395) makes a tab unclosable, diverts a move made in place to a new tab, and is saved with the session and with tab sets | A tab that is always there. A lock comes back only when startup restores the previous session (`startup_location`; starting at a fixed folder or the Home view opens a single tab), and only for local tabs — cloud, Shell and SMB tabs are not saved with the session |
| **Color themes** | Light / dark / follow the system; the accent color follows the OS setting (#671). Individual colors — alternating rows, per-extension colors, tag colors — can be set one by one | An accent color, or a whole palette, chosen by the user. `[theme]` has no key for it |
| **Background image** | Nothing. The window background is either the theme color or the system backdrop (Mica, #822) | Setting an image as the window background, with opacity adjustment and the like |
| **Automatic color by path** | A tab color and a custom name are chosen by the user per location and saved in `tab_decorations` (#1437). An entry applies to exactly that location | Rules that color the tab or the background by a path condition — everything under a folder, or a pattern — without picking each location by hand (production environments, system folders and so on) |
| **Pane layout presets** | Tab sets (#1396) save and restore by name the tabs of each pane, the locks, the active tab and pane, and whether the window has one pane or two | Saving the rest of the layout under a name and switching to it at once: whether the tree is shown, the splitter positions, and the Preview Pane / information pane |
| **Switching tabs with the right button + wheel** | The wheel over the tab bar scrolls an overflowing row of tabs sideways (#1257). Mouse gestures (#1436) are sequences of directions and have no wheel vocabulary | Switching to the previous / next tab by turning the wheel while the right button is held down |

## Deferred by decision

These were looked at and deliberately put off. Read the reason before proposing one again.

| Feature | What exists today | Reason for deferring |
| --- | --- | --- |
| **Pause and resume of copy / move jobs** | A job can be canceled, and waiting jobs are listed | `IFileOperation` has no way to suspend. Only the streaming route could be stopped, so the same "pause" button would work across clouds and not for local-to-local ([job_queue_visibility.md](../architecture/job_queue_visibility.md#deferred)) |
| **Scripting and macro recording** | User-defined commands launch external programs with argument macros (#867) and can chain built-in commands with `steps` (#1536) | A scripting language and the recording of operations are far larger than the uses seen so far justify |
| **NFS** | — | Little demand for an NFS client on Windows |
| **Azure Blob Storage** | — | A developer-oriented store; S3 and S3-compatible storage (#407) covers the object-storage use |
| **iCloud Drive** | The synced folder of iCloud for Windows is browsed as a local folder | There is no public API for third parties (#408, closed after the study) |
| **Proton Drive** | — | There is no official public API for third parties |
