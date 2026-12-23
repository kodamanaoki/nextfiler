menu-file = File(&F)
menu-register-folder = Add to Bookmarks(&B)
menu-unregister-folder = Remove from Bookmarks(&B)
menu-pin-add = Add to Pinned(&P)
menu-pin-remove = Remove Pin(&P)
menu-show-registered-folders = Bookmarks(&L)
menu-tags-submenu = Tags(&G)
menu-tags-clear = Remove All Tags(&C)
menu-tags-new-temporary = Group into New Temporary Tag(&T)
menu-tags-manage = Manage Tags(&M)...
menu-tags-rules = Auto-Tagging Rules(&R)...
menu-tags-sweep = Sweep Missing Assignments(&W)...
menu-tags-empty = No tags
tags-menu-truncated = { $count } more not shown
# Keep toasts short enough to read through (at #652 they were single-line with end ellipsis and the point got cut off; they wrap since #2772).
toast-tags-disabled = File tags are turned off (Settings > View > File tags)
toast-tags-recycle-bin = Items in the Recycle Bin cannot be tagged
toast-tags-no-target = Nothing to tag
toast-tags-save-failed = Could not save tags; the change will be lost.
toast-tags-sweep-none = No assignments to sweep
toast-tags-sweep-done = Swept { $count } assignment(s)
toast-tag-temporary-created = Grouped { $count } item(s) into temporary tag "{ $name }" (discarded on exit)
toast-folder-registered = Added to bookmarks
toast-folder-unregistered = Removed from bookmarks
toast-pinned-added = Added to Pinned
toast-pinned-removed = Pin removed
toast-pinned-removed-count = Removed { $count } pins
toast-no-registered-folders = No bookmarks
toast-readonly-location = This location is read-only
toast-synthetic-view-not-writable = Cannot create or duplicate items in search results or tag views
toast-duplicate-parent-unknown = Cannot duplicate: the parent folder of some items could not be determined
toast-duplicate-invalid-count = Cannot read the number of copies: "{$count}" (enter a whole number from 1 to {$max})
toast-transfer-masked-into-self = A folder with the held filter applied cannot be transferred into itself or its subfolders
toast-transfer-excluded-into-self = A folder cannot be copied or moved with exclusions into itself or its subfolders
toast-rename-pinned = Pinned items cannot be renamed
toast-rename-synced-root = Synced folders can't be renamed from here
toast-synced-root-not-movable = Synced folders can't be moved from here
toast-rename-scattered = Items on different services or connections cannot be renamed together
toast-move-into-new-folder-failed = Could not move the selected items
toast-compress-unsupported = Compression is not supported in this location
toast-virtual-trash-not-created = The virtual trash has not been used yet. Deleting from a location without a Recycle Bin moves items here.
toast-compress-no-parent = A root cannot be compressed: there is no parent folder to put the archive in
toast-compress-scattered = Items in different folders cannot be compressed together
toast-compress-dest-is-source = Cannot use the name of an item being compressed
toast-compress-password-unsupported = {$format} does not support passwords; clear the password or choose a format that does
toast-extract-unsupported = Extraction is not supported in this location
toast-split-unsupported = Splitting is not supported in this location
toast-split-needs-single-file = Select a single file to split
toast-split-invalid-size = Cannot read the part size: {$size}
toast-join-unsupported = Joining is not supported in this location
toast-join-needs-single-file = Select a single part to join
toast-join-not-a-part = Not a numbered part (.001, .002, ...): {$name}
toast-attr-unsupported = Attribute change is not supported in this location
# Unblock (Zone.Identifier removal, #1373)
toast-unblock-unsupported = Unblock is not supported in this location
toast-unblock-done = Unblocked {$count} item(s)
toast-properties-unsupported = Showing properties is not supported in this location
toast-timestamp-unsupported = Timestamp change is not supported in this location
toast-timestamp-shift-skipped = {$count} item(s) could not be shifted (the original timestamp is unknown, or the result falls outside the supported range)
toast-undo-nothing = Nothing left to undo
toast-redo-nothing = Nothing left to redo
toast-undo-not-reversible = The last operation cannot be undone
toast-redo-not-reversible = This operation cannot be redone
toast-undo-links-overwritten = Kept { $count } link(s) that overwrote items
toast-undo-target-missing = Target not found; removed this operation from history
toast-redo-target-missing = Target not found; removed this operation from history
toast-undo-selective-changed = The history changed, so the selected operations were not undone
toast-undo-selective-busy = Another undo or redo is still running, so the selected operations were not undone
toast-undo-selective-done = Undid { $count } operation(s)
toast-undo-selective-stopped = Stopped after undoing { $done } of { $total } operation(s)
# A second Recycle Bin operation that arrived while the shell's dialog of another one was open (#3092)
toast-recycle-bin-shell-op-busy = Not run: another Recycle Bin operation is waiting for its dialog. Close that dialog and try again
toast-clipboard-cut-local-only = Only local files can be cut to the clipboard
toast-clipboard-copy-unsupported = These items cannot be copied to the clipboard
toast-clipboard-failed = Failed to set the clipboard
toast-virtual-entries-failed = Failed to list the items to transfer
# Items a drag or clipboard copy to another app leaves out because their name cannot be used in the folder the other app writes to (#3235). $name is the first of them, by its place within the dragged items (such as "folder\..\x.bat").
toast-virtual-entries-omitted = { $count ->
    [one] "{$name}" was not passed on: its name cannot be used in the destination folder
   *[other] {$count} items, such as "{$name}", were not passed on: their names cannot be used in the destination folder
}
# Bulk folder creation (#1365)
toast-create-dirs-done = Created {$created} folder(s)
toast-create-dirs-done-skipped = Created {$created} folder(s) ({$skipped} skipped)
toast-create-dirs-partial = Created {$created}, skipped {$skipped}, failed {$failed}: {$first} ({$reason})
toast-create-dirs-invalid = Invalid folder name: {$item}
toast-create-dirs-empty = No folder name to create
toast-create-dirs-move-needs-single = Moving the selection is only available when creating a single folder
toast-path-copied = Copied to the clipboard ({$count})
toast-path-copied-short-fallback = { $fallback ->
    [one] Copied to the clipboard ({$count}). {$fallback} could not be converted to the 8.3 form and was copied as-is
   *[other] Copied to the clipboard ({$count}). {$fallback} could not be converted to the 8.3 form and were copied as-is
}
toast-dir-tree-copied = Copied the folder structure ({$count})
toast-dir-tree-copied-partial = Copied the folder structure ({$count}). {$unreadable} folder(s) could not be read and are not included
toast-dir-tree-empty = There are no folders to copy
toast-clipboard-paste-failed = Cannot paste into this location
toast-clipboard-paste-fetch-failed = Failed to fetch the data to paste
toast-paste-into-folder-unavailable = Select a single folder in the list to paste into
toast-shortcut-local-only = Shortcuts can only be created in local folders
toast-link-local-only = Links can only be created between local folders
toast-new-local-only = Templates can only be used in local folders
toast-smart-paste-local-only = Files can be created from text or images only in local folders
toast-smart-paste-unsupported-image = This image format cannot be pasted
toast-bulk-create-local-only = Multiple files can only be created in local folders
toast-bulk-create-done = Created {$created} file(s)
toast-bulk-create-partial = Created {$created}, failed {$failed}: {$first} ({$reason})
bulk-create-title = Create Multiple Files
bulk-create-kind-label = Type:
bulk-create-kind-empty = Empty file
# The name given to a new empty file, by New File and by Create in Bulk. It must be a valid file name (no \ / : * ? " < > |, no trailing space or dot).
new-file-default-name = New File
bulk-create-prefix-label = Prefix:
bulk-create-suffix-label = Suffix:
bulk-create-start-label = Start:
bulk-create-width-label = Digits:
bulk-create-count-label = Count:
bulk-create-ext-label = Extension:
bulk-create-col-name = Name
bulk-create-col-status = Status
bulk-create-status-create = Create
bulk-create-status-exists = Already exists
bulk-create-status-invalid = Invalid name
bulk-create-summary-ok = {$count} file(s) will be created
bulk-create-summary-blocked = Cannot create ({$exists} already exist, {$invalid} invalid)
bulk-create-error-start = Enter a number for Start
bulk-create-error-start-too-large = Start is too large (numbers would overflow)
bulk-create-error-width = Enter 0–{$max} for Digits
bulk-create-error-count = Enter 1–{$max} for Count
toast-terminal-local-only = A terminal can only be opened in local folders
toast-explorer-local-only = File Explorer can only be opened for local folders
toast-eject-done = { $drive } can now be safely removed
toast-eject-in-use = { $drive } is in use and cannot be removed
toast-eject-in-use-by = { $drive } is in use and cannot be removed ({ $name })
toast-eject-not-removable = { $drive } is not a removable drive
toast-eject-rejected = Windows refused to remove { $drive }
toast-eject-failed = Could not remove { $drive }
toast-eject-busy = { $drive } is already being removed
toast-eject-no-drive = The current location is not on a local drive
toast-mount-done = Mounted { $path } as { $drive }
toast-mount-in-use = { $drive } is already in use
toast-mount-failed = Could not mount as { $drive }
toast-mount-not-local = Only a local folder can be mounted as a drive
toast-unmount-done = Unmounted { $drive }
toast-unmount-not-mounted = { $drive } is not mounted
toast-unmount-not-subst = { $drive } was not created by mounting a folder and cannot be unmounted here
toast-unmount-failed = Could not unmount { $drive }
toast-unmount-no-drive = The current location is not on a drive letter
toast-map-network-drive-done = Connected { $drive } to { $path }
toast-map-network-drive-done-letter = Mapped a network drive to { $drive }
toast-map-network-drive-failed = Could not map the network drive: { $reason }
toast-disconnect-network-drive-done = Disconnected { $drive } ({ $path })
toast-disconnect-network-drive-not-connected = The network drive is already disconnected
toast-disconnect-network-drive-in-use = The network drive is in use and cannot be disconnected
toast-disconnect-network-drive-busy = { $drive } is already being disconnected
toast-disconnect-network-drive-changed = { $drive } now points to a different share, so it was not disconnected
toast-disconnect-network-drive-failed = Could not disconnect { $drive } (error { $code })
toast-disconnect-not-network = { $drive } is not a network drive
toast-disconnect-no-drive = The current location is not on a drive letter
confirm-force-disconnect-title = Disconnect Network Drive
confirm-force-disconnect-body = { $drive } ({ $path }) has open files. Disconnecting by force may discard unsaved changes. Disconnect anyway?
mount-letter-menu-empty = No free drive letters
toast-viewer-not-configured = No viewer application is registered
toast-viewer-file-only = Only files can be opened in the viewer
toast-viewer-local-only = Only local files can be opened in the viewer
toast-viewer-no-rule-matched = No viewer is registered for this file
toast-viewer-command-too-long = The command line is too long to launch the viewer
toast-open-rule-command-too-long = The command line is too long to launch the app for this file
toast-edit-file-only = Only files can be opened for editing
toast-edit-local-only = Only local files can be opened for editing
toast-edit-too-long = Too many to open at once. Select fewer files.
toast-edit-remote-multiple = Edit remote files one at a time
toast-edit-not-writable = Files that can't be uploaded back can't be edited
toast-remote-edit-started = Editing "{ $name }". You'll be asked to upload each save
toast-remote-open-read-only = Opened a read-only copy of "{ $name }". To edit and save it back, use Edit (E).
toast-remote-open-read-only-no-write-back = Opened a read-only copy of "{ $name }". Changes can't be saved back to this location.
toast-remote-edit-kept = Kept edits that weren't uploaded: { $path }
toast-diff-not-configured = No diff tool set (Settings > Diff tool)
toast-diff-too-many = Mark at most two items to compare
toast-diff-other-too-many = Mark at most one item in the other pane
toast-diff-needs-two = Pick two items to compare
toast-diff-kind-mismatch = A file and a folder cannot be compared
toast-diff-remote-folder = Only local folders can be compared
toast-diff-too-long = The command line is too long
toast-diff-not-fetchable = Items here cannot go to the diff tool
toast-user-command-not-configured = No external command is registered
toast-user-command-none-for-target = No external command matches the selected items
toast-user-command-local-only = Only local items can be passed to external commands
toast-user-command-missing-value = No target available for { $macro_name }
toast-user-command-failed = Failed to start the external command
toast-user-command-multi-valued-workdir = { $macro_name } in the working directory points to more than one item
toast-user-command-unknown-alias = The user command bound to this key no longer exists
# Built-in command sequences (#1536). Toasts wrap (up to 8 lines), but keep these short enough to read through
toast-command-sequence-stopped = Stopped the running steps
toast-command-sequence-failed = Stopped: { $step } failed
toast-command-sequence-cancelled = Stopped: { $step } was canceled
toast-command-sequence-after-dialog = Stopped after the { $step } dialog
toast-command-sequence-disabled = { $step } is not available now
user-commands-truncated = { $count } more not shown
user-command-input-title = Input for { $name }
open-with-truncated = { $count } more not shown
# Pattern mark presets (#1487)
mark-preset-truncated = { $count } more not shown
# Instant-filter presets (#1356). Row labels; dates are appended as absolute dates at the time of choosing.
filter-preset-today = Modified today
filter-preset-this-week = Modified this week (from Monday)
filter-preset-this-month = Modified this month
filter-preset-min-1mb = 1 MB or larger
filter-preset-min-10mb = 10 MB or larger
filter-preset-min-100mb = 100 MB or larger
# Saved filters (#1451)
saved-filter-menu-empty = No saved filters (add one in Settings > Filter > Presets)
# Tab decoration (#1437)
tab-rename-title = Tab name (leave empty to use the folder name)
# Tab sets (#1396)
tab-set-menu-empty = No saved tab sets
tab-set-save-title = Save Tab Set
tab-set-overwrite-confirm = Overwrite "{ $name }"?
tab-set-delete-confirm = Delete tab set "{ $name }"?
toast-tab-set-saved = Saved tab set "{ $name }"
toast-tab-set-saved-excluded = Skipped { $count } tab(s), saved "{ $name }"
toast-tab-set-nothing-to-save = No tabs can be saved (cloud and search-result tabs aren't saved)
toast-tab-set-deleted = Deleted tab set "{ $name }"
toast-tab-set-save-failed = Couldn't save the tab set
toast-tab-set-limit = You can save up to { $count } tab sets. Delete one you no longer need, or save over an existing name
toast-preview-encoding-unavailable = A text encoding can only be picked while text is shown
toast-preview-load-full-unavailable = There is more to load only while the preview shows text that was cut short
toast-preview-load-full-limit = This file is too large to show any further in the preview
toast-preview-load-excluded-unavailable = Loading is only available while the preview shows a file held back by an exclusion pattern
toast-preview-window-open-failed = Couldn't open the preview in a separate window
toast-preview-image-unavailable = Rotating, flipping and zooming only work while an image is shown
toast-preview-copy-image-failed = Could not copy the image to the clipboard
toast-preview-image-copied = Image copied
toast-preview-copy-text-unavailable = Text can only be copied while the preview shows text
toast-preview-copy-text-no-selection = Nothing is selected. Drag to select text, or hold Alt while dragging for a block
toast-preview-copy-text-failed = Could not copy the text to the clipboard
toast-preview-advance-no-more = No more files in this folder
toast-preview-advance-unavailable = Show the preview pane first
toast-preview-slideshow-started = { $seconds ->
    [one] Slideshow started (every { $seconds } second)
   *[other] Slideshow started (every { $seconds } seconds)
}
toast-preview-slideshow-stopped = Slideshow stopped
toast-preview-slideshow-ended = Slideshow ended
toast-archive-encoding-no-target = Select one archive, or run this inside an archive
toast-archive-encoding-unsupported = This format stores the encoding of its file names
toast-archive-encoding-applied = Archive file names now read as { $encoding }
toast-archive-password-no-target = Select one archive, or run this inside an archive
toast-archive-password-unsupported = This format does not take a password
toast-archive-password-not-keyable = Archive name too unusual for a password
toast-archive-password-stored = Password for "{ $name }" stored for this session
toast-pane-sync-needs-dual = Pane sync requires the dual-pane view
toast-nav-sync-on = Navigation sync on
toast-nav-sync-off = Navigation sync off
toast-nav-sync-needs-dual = Navigation sync requires dual-pane view
toast-nav-sync-unreachable = Other pane did not follow: no matching location
toast-nav-sync-missing = Other pane did not follow: folder not found
toast-nav-sync-locked = Other pane did not follow: its tab is locked
toast-device-wait = Waiting for {$name}. A locked device cannot be read. If it is locked, unlock it
toast-tree-lock-on = Tree locked (Enter opens the folder)
toast-tree-lock-off = Tree unlocked
toast-pane-swap-needs-dual = Swapping panes requires the dual-pane view
toast-pane-focus-needs-dual = Switching panes requires the dual-pane view
toast-compare-needs-dual = Folder comparison requires the dual-pane view
toast-compare-synthetic-view = Only real folders can be compared
toast-compare-marked = Marked {$count} matching item(s)
toast-compare-unreadable = Could not read {$count} file(s) to compare contents
toast-compare-view-changed = The view changed during the comparison, so nothing was marked
toast-compare-cancelled = Content comparison was canceled, so nothing was marked
menu-file-new-window = New Window(&N)
menu-file-exit = Exit(&X)
menu-file-open = Open(&O)
menu-open-in-new-tab = Open in New Tab(&N)
menu-open-in-other-pane = Open in Other Pane(&H)
menu-tab-new = New Tab(&T)
menu-tab-duplicate = Duplicate Tab(&D)
menu-tab-move-to-other-pane = Move Tab to Other Pane(&M)
menu-tab-copy-to-other-pane = Copy Tab to Other Pane(&Y)
menu-tab-toggle-lock = Lock Tab(&K)
menu-tab-rename = Rename Tab…(&N)
menu-tab-color = Tab Color(&V)
menu-tab-color-none = None(&N)
menu-tab-close = Close Tab(&C)
menu-tab-close-others = Close Other Tabs(&O)
menu-tab-close-left = Close Tabs to the Left(&L)
menu-tab-close-right = Close Tabs to the Right(&R)
menu-tab-reopen-closed = Reopen Closed Tab(&U)
menu-tab-set-save = Save Tab Set…(&S)
menu-tab-set-open = Open Tab Set…(&P)
menu-file-properties = Change Attributes(&A)
menu-create-shortcut = Create Shortcut(&S)
menu-create-link = Create Link(&L)
menu-bulk-create = Create Multiple Files(&B)...
menu-shell-more = More(&W)
menu-dir = Directory(&D)
menu-dir-new = New(&N)
menu-dir-new-with-selection = Move Selection to New Folder(&M)
menu-new-submenu = New(&N)
menu-new-folder-item = Folder(&F)
menu-new-file-item = Empty File(&E)
menu-edit = Edit(&E)
menu-edit-copy = Copy(&C)
menu-edit-move = Move(&M)
menu-edit-delete = Delete(&D)
menu-edit-delete-permanent = Delete Permanently(&E)
menu-edit-rename = Rename(&R)
menu-batch-rename = Batch Rename(&A)...
menu-clipboard-copy = Copy to Clipboard(&K)
menu-clipboard-cut = Cut to Clipboard(&T)
menu-copy-path-submenu = Copy Path(&P)
# Submenu headings of the menu bar (#3016). Since then an access key only has to be unique within
# its own menu or submenu; the notes in this catalog that call a letter "free in the View / Tools
# menu" record the state when that key was chosen, before the items moved into submenus.
menu-mark-submenu = Select and Mark(&S)
menu-recycle-bin-submenu = Recycle Bin(&N)
menu-layout-submenu = Layout(&L)
menu-preview-submenu = Preview and Details(&P)
menu-icon-size-submenu = Icon Size(&Z)
menu-filter-submenu = Filter(&F)
menu-archive-submenu = Archive(&C)
menu-analysis-submenu = Folder Analysis(&F)
menu-verify-submenu = Verification(&V)
menu-modify-files-submenu = Modify Files(&M)
menu-drives-submenu = Drives(&D)
menu-copy-path = Copy Full Path(&P)
menu-copy-name = Copy Name(&N)
menu-copy-parent-path = Copy Folder Path(&F)
menu-copy-path-quoted = Copy Quoted Full Path(&Q)
menu-copy-path-forward-slash = Copy with Forward Slashes(&S)
menu-copy-path-double-backslash = Copy with Double Backslashes(&B)
menu-copy-path-extended = Copy Long Path Form(&L)
menu-copy-path-short = Copy 8.3 Short Form(&8)
menu-copy-dir-tree = Copy Folder Structure (Relative)(&D)
menu-clipboard-paste = Paste from Clipboard(&V)
menu-paste-into-folder = Paste into Selected Folder(&J)
menu-clipboard-paste-history = Paste from Clipboard History(&9)...
menu-lift-contents = Lift Folder Contents(&L)
menu-edit-restore = Restore(&U)
menu-edit-restore-all = Restore All(&L)
menu-edit-empty-recycle-bin = Empty Recycle Bin(&S)
menu-go-recycle-bin = Open Recycle Bin(&T)
menu-go-virtual-trash = Open Virtual Trash(&V)...
menu-edit-undo = Undo(&Z)
menu-edit-redo = Redo(&Y)
menu-edit-undo-history = Undo History(&8)...
menu-edit-select-all = Select All(&A)
menu-mark-pattern = Mark by Pattern(&G)...
menu-mark-pattern-preset = Mark by Preset(&Q)...
menu-mark-pattern-toggle = Toggle Last Pattern Mark(&O)
menu-mark-invert = Invert Marks(&I)
menu-mark-restore = Restore Marks(&X)
menu-mark-to-end = Mark from Cursor to End(&1)
menu-mark-to-start = Mark from Start to Cursor(&2)
menu-mark-range-from-last = Mark Range from Last Mark(&3)
menu-mark-same-extension = Mark Same Extension(&4)
menu-mark-same-basename = Mark Same Base Name(&5)
menu-mark-copy-to-other = Copy Marks to Other Pane(&6)
menu-mark-copy-from-other = Copy Marks from Other Pane(&7)
menu-compare-mark = Mark by Folder Comparison(&W)...
menu-folder-sync = Synchronize Folders(&H)...
menu-view = View(&V)
menu-view-refresh = Refresh(&R)
# Checked only while paused. Not saved, so auto update is back on at the next start (#1375).
menu-view-auto-update = Pause Auto Update(&A)
menu-view-nav-sync = Navigation Sync(&2)
# Pane split (#1496). An exclusive pair of radio items; only the current one is checked.
# The wording matches the settings dialog (`settings-display-dual-pane`) and the palette
# (`cmd-view-*-pane`): the same command under different names is not recognisable as the one
# the reader is looking for.
menu-view-single-pane = Single Pane(&I)
menu-view-dual-pane = Dual Pane(&E)
menu-view-tree = Folder Tree(&T)
# Items of the tree blank (background) context menu (#1752). Not listed in the menu bar.
menu-tree-reveal-current = Expand to Current Folder(&E)
menu-tree-collapse-all = Collapse All(&C)
menu-tree-collapse-others = Collapse All But Current Folder(&O)
menu-tree-filter = Filter Tree(&F)
menu-tree-lock = Lock Tree(&5)
# Access keys must not repeat within the View menu (#1666). T / S / B are already taken, so
# these use the letters left in "toolbar" and "status Bar" (#1505).
menu-view-toolbar = Toolbar(&O)
menu-view-status-bar = Status Bar(&B)
# Every letter in the View menu is taken, so this uses the free digit 6 (#1431).
menu-view-folder-bar = Folder Bar(&6)
menu-view-grid = Grid View(&G)
menu-view-icon-size-medium = Medium Icons(&M)
menu-view-icon-size-large = Large Icons(&L)
menu-view-icon-size-extra-large = Extra Large Icons(&X)
menu-view-sort-menu = Sort By(&V)...
menu-view-group-menu = Group By(&U)...
menu-view-show-hidden = Show Hidden Files(&H)
# Flatten-subfolders toggle (#1424). Merges every item under the current folder into one flat listing.
menu-view-flatten-subfolders = Include Subfolders(&J)
# Checked only while suspended. Not saved, so the patterns are back in effect on the next launch (#1457).
menu-view-suspend-global-hide = Suspend Always-Hidden Patterns(&N)
# Built-in presets for the instant filter (#1356). Picking one appends its token to the filter box.
menu-filter-preset = Filter by Preset(&Q)...
# Toggle holding the current instant-filter query so it survives folder changes (#1347).
menu-toggle-held-filter = Hold Filter(&K)
# Toggle whether the held filter query also scopes copy/move and folder size to matching files
# (#2229). Default off. Accelerator &F is the only unused letter in the View menu (&O is taken
# by menu-view-toolbar).
menu-toggle-held-filter-scope = Apply Held Filter to Operations(&F)
# Column width autofit on the header context menu (#1499)
menu-view-col-autofit = Size This Column to Fit(&F)
menu-view-col-autofit-all = Size All Columns to Fit(&A)
menu-view-preview = Preview Pane(&P)
menu-view-info-pane = Details Pane(&1)
menu-view-preview-window = Show Preview in Separate Window(&3)
menu-view-preview-window-topmost = Keep Preview Window on Top(&4)
menu-preview-encoding = Reopen with Encoding(&C)…
menu-preview-load-full = Load the Whole Text(&W)
menu-preview-load-excluded = Load This File(&L)
menu-preview-rotate-left = Rotate Left 90°(&L)
menu-preview-rotate-right = Rotate Right 90°(&R)
menu-preview-flip-horizontal = Flip Horizontal(&H)
menu-preview-flip-vertical = Flip Vertical(&V)
menu-preview-zoom-actual = Actual Size(&A)
menu-preview-zoom-fit = Fit to Window(&F)
menu-preview-copy-image = Copy Image(&C)
menu-preview-copy-text = Copy Selection(&Y)
menu-preview-prev = Previous File(&P)
menu-preview-next = Next File(&N)
menu-preview-slideshow = Slideshow(&S)
menu-archive-encoding = Archive File Name Encoding(&Z)…
menu-archive-password = Enter Archive Password(&Y)…
menu-view-refresh-context = Refresh(&E)
menu-tools = Tools(&T)
menu-find-empty-folders = Find Empty Folders(&E)
menu-folder-size = Calculate Folder Size(&Z)
# Disk usage (#1481). O is the free mnemonic in the Tools menu (U is User Commands).
menu-folder-size-on-disk = Calculate Usage on Disk(&O)
# File type summary (#1467). Y is the free mnemonic in the Tools menu.
menu-file-type-summary = File Type Summary(&Y)...
menu-export-list = Export File List(&L)...
menu-file-verify = Verify Files(&V)...
# Checksum files (#1391). H and F are free mnemonics in the Tools menu.
menu-create-checksum = Create Checksum File(&H)...
menu-verify-checksum = Verify with Checksum File(&F)...
menu-convert-text = Convert Text Encoding / Line Endings(&P)...
menu-rotate-image-left = Rotate Image File Left(&5)
menu-rotate-image-right = Rotate Image File Right(&6)
# Sort into similar folders (#1368). Q is free in the Tools menu.
menu-sort-similar = Sort into Similar Folders(&1)...
menu-compare-files = Compare with Diff Tool(&C)
menu-find-duplicates = Find Duplicate Files(&D)...
menu-open-terminal = Open Terminal Here(&T)
menu-open-terminal-admin = Open Terminal Here as Administrator(&A)
menu-open-in-explorer = Open in File Explorer(&X)
# Safe removal (#1495). R is the free mnemonic in the Tools menu.
menu-eject-drive = Safely Remove Drive(&R)
menu-mount-as-drive = Mount as Drive Letter(&M)...
menu-mount-as-drive-submenu = Mount as Drive Letter(&Y)
menu-unmount-drive = Unmount Drive(&W)
# Network drives (#1378). K and G are free in the Tools menu.
menu-map-network-drive = Map Network Drive(&K)...
menu-disconnect-network-drive = Disconnect Network Drive(&G)
menu-file-extract = Extract(&U)...
menu-file-split = Split File(&S)...
menu-file-join = Join Files(&J)...
menu-file-unblock = Unblock(&I)
menu-user-commands = User Commands(&U)...
# Notification history (#1411). N is the mnemonic still free in the Tools menu.
menu-notifications = Notification History(&N)...
# Job list (#2019). B is the mnemonic still free in the Tools menu.
menu-job-list = Job List(&B)...
menu-operation-log = Operation Log(&Q)...
menu-settings = Settings(&S)
menu-settings-open = Open Settings(&O)...
menu-settings-export = Export Settings(&E)...
menu-settings-import = Import Settings(&I)...
menu-help = Help(&H)
menu-help-shortcuts = Keyboard Shortcuts(&K)
menu-help-about = About(&A)

status-processing = Processing... ({$count})
status-key-prefix-pending = { $keys } — waiting for the next key (Esc to cancel)
status-preparing = Preparing...
status-items = { $count ->
    [one] {$count} item
   *[other] {$count} items
}
# Shown only while auto update is paused (#1375): the one persistent hint that the list is frozen.
status-auto-update-paused = Auto update paused
status-nav-sync = Synced
status-tree-locked = Tree locked
status-items-filtered = { $total ->
    [one] {$visible} / {$total} item
   *[other] {$visible} / {$total} items
}
# Shown only while the instant filter is held (#1347): the query stays applied across folders.
status-held-filter = Held: {$query}
status-held-filter-scoped = Held: {$query} (applies to operations)
status-selection = {$count} selected ({$size})
status-selection-simple = {$count} selected
# Folder size calculation (#39). This is "the result of the last calculation", not "the size of
# the current selection", so it survives selection changes. -partial marks a total that excludes
# branches we could not read or links we did not follow.
status-folder-size = Folder size {$size}
status-folder-size-partial = Folder size {$size} (partly unreadable)
status-folder-size-computing = Folder size calculating... {$size}
# Held filter (#1347) mask applied to the scan (#2229). The subtree total only counts files
# matching the held query.
status-folder-size-masked = Folder size {$size} (mask {$mask})
status-folder-size-masked-partial = Folder size {$size} (mask {$mask}, partly unreadable)
status-folder-size-masked-computing = Folder size calculating... {$size} (mask {$mask})
# Disk usage calculation (#1481). Replaces {$size} in the messages above with the logical size
# plus the allocated size; the dedup variant is used when hard-link duplicates were excluded.
folder-size-with-allocated = {$size} ({$allocated} on disk)
folder-size-with-allocated-dedup = { $links ->
    [one] {$size} ({$allocated} on disk, {$links} duplicate hard link excluded)
   *[other] {$size} ({$allocated} on disk, {$links} duplicate hard links excluded)
}
# Shared by the status bar and the drive bar (dropdown items / tooltip) (#680, #881).
status-disk = Free {$free} / {$total}
# Drive bar tooltip (#881). $capacity is the already-formatted status-disk text.
drive-bar-tooltip = {$drive}  —  {$capacity}
# The same tooltip for a local drive (#3378). $fs is the file system name (NTFS, exFAT, ...).
drive-bar-tooltip-fs = {$drive}  —  {$fs}  —  {$capacity}
omnibar-filter-placeholder = Filter (e.g. *.jpg size:>1MB m/…/)
omnibar-tree-filter-placeholder = Filter tree (e.g. proj *.d m/…/)
omnibar-command-placeholder = Command
omnibar-search-placeholder = Search
omnibar-mark-placeholder = Pattern to mark (*.txt, -D, m/…/, size:>1MB work too)
# Tab list popup (#1392): row prefixes for the dual-pane case and for closed-tab entries.
omnibar-tabs-placeholder = Tab
omnibar-tabs-pane-left = Left
omnibar-tabs-pane-right = Right
omnibar-tabs-closed = Closed
# Go to place (#1425): placeholder and the prefixes that tell where a row came from.
omnibar-go-placeholder = Go to place (bookmarks, pinned, drives, standard folders, history)
omnibar-go-group-registered = Bookmarks
omnibar-go-group-pinned = Pinned
omnibar-go-group-drive = Drive
omnibar-go-group-builtin = Folder
omnibar-go-group-history = History
# Scheme assist in path editing (#1493): description shown as `sftp://  —  description` in the dropdown.
address-scheme-sftp = SSH file transfer
address-scheme-ftp = FTP (plain)
address-scheme-ftps = FTP over TLS
address-scheme-webdav = WebDAV (plain HTTP)
address-scheme-davs = WebDAV (HTTPS)
address-scheme-s3 = Amazon S3 / S3-compatible (HTTPS)
address-scheme-s3http = S3-compatible (plain HTTP)
address-scheme-seafile = Seafile (HTTPS)
address-scheme-seafilehttp = Seafile (plain HTTP)
address-scheme-mega = MEGA
# Pattern mark syntax errors (#1487)
toast-mark-pattern-missing = No pattern was given to mark with
toast-mark-preset-none = No presets are registered
toast-mark-restore-none = No marks to restore
toast-mark-range-no-anchor = Range start mark not found
# Similar mark (#1459 M2). No cursor row, or the cursor is on `..`.
toast-mark-similar-no-cursor = No item under the cursor
# Incremental search ops (#2293): mark-all / marked-only toggle refusals.
toast-isearch-mark-none = No matching items
toast-isearch-no-marks = No marked items
# The second stroke of a two-stroke key sequence is not assigned (#1351)
toast-key-sequence-undefined = { $keys } is not assigned to anything
# Copying marks to/from the other pane (#1459 M3)
toast-mark-copy-needs-dual = Mark copy requires the dual-pane view
toast-mark-copy-synthetic-view = Only real folders can share marks
toast-mark-copy-none = No marks to copy
toast-mark-copy-marked = Marked { $count } item(s)
# Pattern mark condition tokens (#1459). Refused instead of silently dropping to no condition,
# which would mark everything.
toast-mark-pattern-unreadable-token = Cannot read the value of: { $tokens }
toast-mark-pattern-unsupported-token = Cannot be used to mark: { $tokens }
toast-mark-pattern-awaiting-metadata = Reading metadata before marking…
# Name pattern (m/…/) syntax errors (#1444). One reading, so marking (G) and searching (S) say
# the same thing about the same typo.
toast-name-pattern-unterminated-regex = Close the regular expression with m/…/
toast-name-pattern-empty-regex = The regular expression is empty
toast-name-pattern-invalid-regex = Bad regular expression: {$reason}
# The flyout opened from a breadcrumb chevron (#825). Both are disabled entries, there so that
# "opened but nothing in it" and "cut off at the cap" are never silent.
breadcrumb-flyout-empty = No subfolders
breadcrumb-flyout-truncated = {$count} more not shown
cascade-dest-here = This Folder
cascade-dest-loading = Loading…
cascade-dest-error = Could not read subfolders
nav-history-truncated = {$count} more not shown
clipboard-history-items = { $others ->
    [0] {$name}
   *[other] {$name} and {$others} more
}
clipboard-history-kind-copy = Copy
clipboard-history-kind-cut = Cut
clipboard-history-row = {$time}  {$items} ({$kind})
clipboard-history-empty = No clipboard history
search-result-name = Search: {$term}
flatten-result-name = With subfolders: {$name}
# Tab / breadcrumb name for a tag aggregate view (tag://{id}, #1318).
tag-view-name = Tag: {$name}
# Auto-generated name for a new temporary tag (#1769), n is a session-local counter.
tag-temporary-default-name = Work set { $n }
# Label for a temporary tag where it is shown as a location/choice (tree, tab, breadcrumb; #1769).
tag-temporary-label = { $name } (temporary)
error-transfer-into-view = Cannot copy or move items into search results or tag views
# A destination typed as `\foo` while the location the dialog started from is not on a drive (cloud, PC, network, search results and the like; #3035).
error-dest-root-relative-no-drive = A destination that starts with \ is placed on the drive of the folder this dialog started from, but that folder is not on a drive. Type the full path, such as C:\folder.
# A destination typed as a plain name (`foo`, `..\foo`) while the location the dialog started from is not a folder on a drive (cloud, PC, network, inside an archive and the like; #3099).
error-dest-relative-no-folder = A destination typed as a name is placed in the folder this dialog started from, but that place is not a folder on a drive. Type the full path, such as C:\folder.
# A destination typed as `D:foo`, a drive letter with no \ after the colon (#3099).
error-dest-drive-relative = A destination such as D:folder, with no \ after the drive letter, is not supported. Type D:\folder instead.
error-root-not-transferable = Drives and cloud service roots cannot be copied or moved
error-root-not-deletable = Drives and cloud service roots cannot be deleted
error-synced-root-not-deletable = Synced folders can't be deleted from here. To delete the folder itself, open it from its real location.
error-synced-root-not-movable = Synced folders can't be moved from here (copying works). To move the folder itself, open it from its real location.
error-source-fs-unavailable = Could not open the source location. Check the connection or sign-in state
error-source-rows-unresolvable = Could not open the location of "{$name}" ({$count} unresolvable item(s)). Check the connection or sign-in state
# When a selection in a Shell listing (shell:Desktop etc.) or the Recycle Bin cannot be a transfer source (#2408)
error-source-recycle-bin-items = Recycle Bin items cannot be used for this operation. Restore them first
error-source-rows-not-filesystem = "{$name}" is not a file system location and cannot be used ({$count} item(s))
# Copy As / Move As (#1473) take exactly one item. Wildcard renaming of several items is a later stage.
error-transfer-as-single-only = Copy As / Move As work on exactly one selected item
error-filtered-transfer-no-match = No selected item matches the saved filter
error-filtered-transfer-unreadable-token = This saved filter has a condition whose value cannot be read: { $tokens }. Fix it in Settings > Filter > Presets and try again
error-filtered-transfer-no-condition = This saved filter has no condition to narrow the target
error-filtered-transfer-unsupported-token = This saved filter uses { $tokens }, which cannot be used to narrow this operation. Remove it from the condition and try again
# Copy/Move excluding patterns (#1406).
error-exclude-pattern-path = This pattern cannot include a path separator (use a name only): { $pattern }
error-excluded-transfer-all-excluded = All selected items match the exclude pattern, so nothing was transferred
# Filtered delete (#2240). Recycle Bin listings and the pinned list are not writable file locations.
error-filtered-delete-unsupported-location = Filtered delete isn't available in the Recycle Bin or the pinned list
# Lift Folder Contents (#1439) only accepts folders.
error-lift-folders-only = Lift Folder Contents works only on folders
error-lift-scattered = Items from different folders can't be lifted together

# Confirmation shown before a copy / move runs (#1484). Off by default; only appears when turned on.
confirm-transfer-copy-title = Confirm copy
confirm-transfer-move-title = Confirm move
confirm-transfer-copy-one = Copy "{ $name }" to "{ $dest }"?
confirm-transfer-move-one = Move "{ $name }" to "{ $dest }"?
confirm-transfer-copy = Copy { $count } item(s) to "{ $dest }"?
confirm-transfer-move = Move { $count } item(s) to "{ $dest }"?

confirm-transfer-mask-note = Inside folders, only files matching the mask "{$mask}" are included. Non-matching files and folders without matching files are not transferred.

# Confirmation shown before lifting folder contents (#1439). Always shown regardless of settings
# (destructive operation).
confirm-lift-title = Confirm Lift
confirm-lift-one = Move the contents of "{ $name }" into "{ $dest }" and delete the emptied folder?
confirm-lift = { $count ->
    [one] Move the contents of { $count } folder into "{ $dest }" and delete the emptied folder?
   *[other] Move the contents of { $count } folders into "{ $dest }" and delete the emptied folders?
}

# Confirmation shown before a duplicate runs (#1924). Gated by the copy toggle (before_copy).
# No destination is shown - it is always the same folder. Not shown for a single item, where
# the name input dialog already asks.
confirm-duplicate-title = Confirm duplicate
confirm-duplicate = Duplicate { $count } item(s)?

# Command palette (#42) command display names
cmd-file-open = Open
cmd-file-properties = Change Attributes
cmd-file-new-window = New window
cmd-file-exit = Exit
cmd-edit-copy = Copy
cmd-edit-move = Move
cmd-edit-copy-keep-folders = Copy Keeping Folders
cmd-edit-move-keep-folders = Move Keeping Folders
cmd-edit-copy-flatten = Copy Flattening Folders
cmd-edit-move-flatten = Move Flattening Folders
cmd-edit-copy-as = Copy As
cmd-edit-move-as = Move As
cmd-edit-copy-filtered = Copy Filtered
cmd-edit-move-filtered = Move Filtered
cmd-edit-copy-excluding = Copy excluding patterns
cmd-edit-move-excluding = Move excluding patterns
cmd-edit-delete-filtered = Delete with Saved Filter
cmd-edit-lift-contents = Lift Folder Contents
cmd-clipboard-copy = Copy to Clipboard
cmd-clipboard-cut = Cut to Clipboard
cmd-copy-path = Copy Full Path
cmd-copy-name = Copy Name
cmd-copy-parent-path = Copy Folder Path
cmd-copy-path-quoted = Copy Quoted Full Path
cmd-copy-path-forward-slash = Copy with Forward Slashes
cmd-copy-path-double-backslash = Copy with Double Backslashes
cmd-copy-path-extended = Copy Long Path Form
cmd-copy-path-short = Copy 8.3 Short Form
cmd-copy-dir-tree = Copy Folder Structure (Relative Paths)
cmd-clipboard-paste = Paste from Clipboard
cmd-paste-into-folder = Paste into Selected Folder
cmd-clipboard-paste-history = Paste from Clipboard History
cmd-edit-delete = Delete
cmd-edit-delete-permanent = Delete Permanently
cmd-edit-rename = Rename
cmd-batch-rename = Batch Rename
cmd-create-shortcut = Create Shortcut
cmd-bulk-create = Create Multiple Files
cmd-create-link = Create Link
cmd-edit-restore = Restore
cmd-edit-restore-all = Restore All
cmd-edit-empty-recycle-bin = Empty Recycle Bin
cmd-go-recycle-bin = Open Recycle Bin
cmd-go-virtual-trash = Open Virtual Trash
cmd-edit-undo = Undo
cmd-edit-redo = Redo
cmd-edit-undo-history = Undo history
cmd-dir-new = New Folder
cmd-dir-new-with-selection = Move Selection to New Folder
cmd-register-folder = Toggle Bookmark
cmd-show-registered-folders = Bookmarks
cmd-file-new = New File
cmd-file-edit = Edit
cmd-file-info = Properties
cmd-file-duplicate = Duplicate
cmd-file-execute = Execute
cmd-file-view = Open in Viewer
cmd-file-compress = Compress
cmd-file-extract = Extract
cmd-file-split = Split File
cmd-file-join = Join Files
cmd-file-timestamp = Change Timestamp
cmd-file-unblock = Unblock
cmd-pin-folder = Toggle Pinned Folder
cmd-transfer-registered-copy = Copy to Bookmarked Folder
cmd-transfer-registered-move = Move to Bookmarked Folder
cmd-transfer-cascade-copy = Copy to Folder under a Bookmark
cmd-transfer-cascade-move = Move to Folder under a Bookmark
cmd-view-refresh = Refresh
cmd-view-auto-update = Pause auto update
cmd-view-nav-sync = Navigation sync (panes follow each other)
cmd-view-tree = Toggle Tree View
cmd-tree-reveal-current = Expand Tree to Current Folder
cmd-tree-collapse-all = Collapse All Tree Nodes
cmd-tree-collapse-others = Collapse Tree Except Current Folder
cmd-tree-filter = Filter Tree
cmd-tree-lock = Lock tree (selecting does not open the folder)
cmd-view-toolbar = Toggle Toolbar
cmd-view-status-bar = Toggle Status Bar
cmd-view-folder-bar = Toggle Folder Bar
cmd-view-grid = Toggle Grid/Details View
cmd-view-icon-size-medium = Medium Icons (96px)
cmd-view-icon-size-large = Large Icons (144px)
cmd-view-icon-size-extra-large = Extra Large Icons (192px)
cmd-view-sort-name = Sort by Name
cmd-view-sort-size = Sort by Size
cmd-view-sort-modified = Sort by Date Modified
cmd-view-sort-created = Sort by Date Created
cmd-view-sort-type = Sort by Type
cmd-view-sort-date-taken = Sort by Date Taken
cmd-view-sort-dimensions = Sort by Dimensions
cmd-view-sort-title = Sort by Title
cmd-view-sort-artist = Sort by Artist
cmd-view-sort-album = Sort by Album
cmd-view-sort-pages = Sort by Page Count
cmd-view-sort-ascending = Sort Ascending
cmd-view-sort-descending = Sort Descending
cmd-view-sort-next-role = Next Sort Key
cmd-view-sort-prev-role = Previous Sort Key
cmd-view-sort-menu = Choose Sort Order
cmd-view-group-menu = Choose Grouping
cmd-view-sort-then-name = Then Sort by Name
cmd-view-sort-then-size = Then Sort by Size
cmd-view-sort-then-modified = Then Sort by Date Modified
cmd-view-sort-then-created = Then Sort by Date Created
cmd-view-sort-then-type = Then Sort by Type
cmd-view-sort-then-date-taken = Then Sort by Date Taken
cmd-view-sort-then-dimensions = Then Sort by Dimensions
cmd-view-sort-then-title = Then Sort by Title
cmd-view-sort-then-artist = Then Sort by Artist
cmd-view-sort-then-album = Then Sort by Album
cmd-view-sort-then-pages = Then Sort by Page Count
cmd-view-sort-clear-secondary = Clear Secondary Sort Keys
sort-menu-then = Then Sort By
sort-menu-metadata = Metadata
cmd-view-group-none = No Grouping
cmd-view-group-name = Group by Name
cmd-view-group-type = Group by Type
cmd-view-group-modified = Group by Date Modified
cmd-view-group-created = Group by Date Created
cmd-view-group-size = Group by Size
cmd-view-group-date-taken = Group by Date Taken
cmd-view-group-dimensions = Group by Dimensions
cmd-view-group-title = Group by Title
cmd-view-group-artist = Group by Artist
cmd-view-group-album = Group by Album
cmd-view-group-pages = Group by Pages
cmd-view-show-hidden = Toggle Hidden Files
cmd-view-flatten-subfolders = Include Subfolders
cmd-view-suspend-global-hide = Suspend always-hidden patterns
cmd-filter-preset = Filter by preset
cmd-toggle-held-filter = Toggle held filter
cmd-toggle-held-filter-scope = Toggle applying the held filter to operations
cmd-view-preview = Toggle Preview Pane
cmd-view-info-pane = Toggle Details Pane
cmd-view-preview-window = Toggle Preview in Separate Window
cmd-view-preview-window-topmost = Toggle Preview Window Always on Top
cmd-view-switch-side-pane-tab = Switch Side Pane Tab (Details / Preview)
cmd-preview-encoding = Pick Preview Text Encoding
cmd-preview-load-full = Load the Whole Preview Text
cmd-preview-load-excluded = Load the Excluded File into the Preview
cmd-preview-rotate-left = Rotate the Preview Image Left
cmd-preview-rotate-right = Rotate the Preview Image Right
cmd-preview-flip-horizontal = Flip the Preview Image Horizontally
cmd-preview-flip-vertical = Flip the Preview Image Vertically
cmd-preview-zoom-actual = Show the Preview Image at Actual Size
cmd-preview-zoom-fit = Fit the Preview Image to the Pane
cmd-preview-copy-image = Copy the Preview Image
cmd-preview-copy-text = Copy the Preview Selection
cmd-preview-next = Preview the Next File
cmd-preview-prev = Preview the Previous File
cmd-preview-slideshow = Start or Stop the Slideshow
cmd-archive-encoding = Pick Archive File Name Encoding
cmd-archive-password = Enter Archive Password
cmd-view-reset-props = Reset View Settings for This Folder
# Placeholders inside the view (#897)
placeholder-loading = Loading…
placeholder-empty-folder = This folder is empty
placeholder-no-filter-match = No items match the filter
placeholder-filter-awaiting-metadata = Reading metadata…
placeholder-no-search-results = No items match your search
placeholder-no-device-storage = No storage found on the device. If the device is locked, unlock it; if it asks what to use USB for, choose "File transfer". Then reload with "Refresh" (F5 by default)
placeholder-no-network-hosts = No computers found on the network. Network discovery may be turned off. Type \\servername in the address bar to open a server directly
placeholder-listing-error = Couldn't list this folder: { $reason }
# Preview pane (#795)
preview-loading = Loading…
preview-excluded = This file matches an exclusion pattern, so it is not loaded automatically. Right-click and choose "Load This File" to show it.
preview-truncated = …(truncated — right-click and choose “Load the Whole Text” to see the rest)
preview-truncated-full = …(truncated — this file is too large to show any further in the preview; open it in the viewer (V) for the whole text)
preview-meta-unsupported = This format can't be previewed
preview-meta-too-large = File too large to preview
preview-meta-failed = Couldn't generate a preview
preview-meta-handler-unresponsive = The program that previews this file type stopped responding, so the preview was abandoned
preview-meta-archive-password-required = "{$name}" is password protected. Enter the password from View › Archive › "Enter Archive Password" to read it
preview-meta-archive-password-incorrect = The stored password for "{$name}" is incorrect. Enter it again from View › Archive › "Enter Archive Password"
# Find in the preview text (#1362)
preview-find-placeholder = Find in text
preview-find-no-matches = No matches
# Preview details, multiple selection and folders (#796)
preview-details-type = Type
preview-details-size = Size
preview-details-modified = Modified
preview-details-attributes = Attributes
# Encoding display and manual override (#1361)
preview-details-encoding = Encoding
preview-encoding-auto = Auto-detect ({ $encoding })
# Archive file name encoding override (#1502)
archive-encoding-target = File names in { $name }
archive-encoding-default = Default ({ $code_page })
archive-encoding-default-short = Default
preview-attr-readonly = Read-only
preview-attr-hidden = Hidden
preview-attr-system = System
preview-attr-none = —
preview-multi = {$count} items selected · {$size} total
preview-folder-items = { $count ->
    [one] {$count} item
   *[other] {$count} items
}
# Details pane: tab strip and rows (#1507)
info-tab-details = Details
info-tab-preview = Preview
info-title-multi = {$count} items selected
info-row-location = Location
info-row-created = Created
info-row-count = Items
info-row-total-size = Total size
info-row-tags = Tags
info-row-link-type = Link type
info-row-link-target = Link target
info-row-link-state = Link status
info-row-hard-links = Hard links
info-row-other-names = Other names
info-link-symbolic = Symbolic link
info-link-junction = Junction
info-link-target-missing = Target not found
info-link-target-unchecked = Target could not be checked
info-row-streams = Alternate streams
info-stream-value = {$name} ({$size})
info-other-names-more = { $count ->
    [one] {$count} more
   *[other] {$count} more
}
info-tags-none = No tags
info-tag-add = +
cmd-search = Search
cmd-settings-open = Settings
cmd-settings-export = Export Settings
cmd-settings-import = Import Settings
cmd-window-center = Center Window
cmd-notifications = Notification History
cmd-job-list = Job List
cmd-operation-log = Operation Log
cmd-smb-connect = SMB Connect
cmd-smb-connections = SMB Connections
cmd-sftp-connect = SFTP Connect
cmd-ftp-connect = FTP Connect
cmd-webdav-connect = WebDAV Connect
cmd-s3-connect = S3 Connect
cmd-seafile-connect = Seafile Connect
cmd-mega-connect = MEGA Connect
cmd-m365-login = Sign in to Microsoft 365
cmd-m365-logout = Sign out of Microsoft 365
cmd-onedrive-login = Sign in to OneDrive
cmd-onedrive-logout = Sign out of OneDrive
cmd-google-drive-login = Sign in to Google Drive
cmd-google-drive-logout = Sign out of Google Drive
cmd-dropbox-login = Sign in to Dropbox
cmd-dropbox-logout = Sign out of Dropbox
cmd-box-login = Sign in to Box
cmd-box-logout = Sign out of Box
cmd-pcloud-login = Sign in to pCloud
cmd-pcloud-logout = Sign out of pCloud
cmd-cloud-manage = Manage Cloud Connections
cmd-connection-manage = Manage Connections
cmd-nav-up = Up
cmd-nav-back = Back
cmd-nav-forward = Forward
cmd-nav-history-list = History list
cmd-nav-go-to-place = Go to place
cmd-nav-prev-drive = Previous Drive
cmd-nav-next-drive = Next Drive
cmd-edit-select-all = Select All
cmd-mark-pattern = Mark by pattern
cmd-mark-pattern-preset = Mark by preset
cmd-mark-pattern-toggle = Toggle last pattern mark
cmd-mark-invert = Invert marks
cmd-mark-restore = Restore marks
cmd-mark-to-end = Mark from cursor to end
cmd-mark-to-start = Mark from start to cursor
cmd-cursor-first = Move cursor to first item
cmd-cursor-last = Move cursor to last item
cmd-extend-to-first = Extend selection to first item
cmd-extend-to-last = Extend selection to last item
cmd-mark-range-from-last = Mark range from last mark
cmd-mark-same-extension = Mark same extension
cmd-mark-same-basename = Mark same base name
cmd-mark-copy-to-other = Copy marks to other pane
cmd-mark-copy-from-other = Copy marks from other pane
cmd-compare-mark = Mark by folder comparison
cmd-folder-sync = Synchronize folders
cmd-find-empty-folders = Find empty folders
cmd-search-saved-filter = Search with Saved Filter
cmd-folder-size = Calculate folder size (sum of contents)
cmd-folder-size-on-disk = Calculate disk usage (allocated size, hard links counted once)
cmd-file-type-summary = File type summary (count and size by extension)
cmd-export-list = Export file list (CSV / TSV)
cmd-file-verify = Verify files (hashes and digital signatures)
cmd-create-checksum = Create a checksum file (.sha256 / .sha1 / .md5 / .sfv)
cmd-verify-checksum = Verify files with a checksum file
cmd-convert-text = Batch-convert text file encoding and line endings (with .bak backup)
cmd-rotate-image-left = Rotate image file left
cmd-rotate-image-right = Rotate image file right
cmd-sort-similar = Sort selected items into similarly named subfolders (copy / move)
cmd-compare-files = Compare with diff tool
cmd-find-duplicates = Find duplicate files (matched by content)
cmd-open-terminal = Open terminal here
cmd-open-terminal-admin = Open terminal here as administrator
cmd-open-in-explorer = Open in File Explorer
cmd-eject-drive = Safely remove current drive
cmd-mount-as-drive = Mount current folder as a drive letter
cmd-unmount-drive = Unmount current drive
cmd-map-network-drive = Map a network drive
cmd-disconnect-network-drive = Disconnect current network drive
cmd-user-commands = User commands
cmd-tag-items = Tag items (pick with number keys)
cmd-clear-tags = Remove all tags
cmd-new-temporary-tag = Group into new temporary tag
cmd-pane-sync-to-other = Sync Other Pane to This One
cmd-pane-sync-from-other = Sync This Pane to the Other One
cmd-pane-swap = Swap Pane Contents
# Pane split and sending a folder to the other pane (#1496). Listed in the View menu and the palette.
cmd-view-single-pane = Single pane view
cmd-view-dual-pane = Dual pane view
cmd-pane-open-in-other = Open in the Other Pane
cmd-pane-focus-other = Focus Other Pane
cmd-pane-focus-left = Focus Left Pane
cmd-pane-focus-right = Focus Right Pane
cmd-shortcuts-help = Keyboard shortcuts

# Display names for keyboard-only commands (#906). They are not shown in the menu bar or the
# command palette, but the shortcut cheat sheet needs them to say what each key does.
cmd-edit-rename-inline = Rename (edit in place)
cmd-select-toggle = Toggle selection (move to next item)
cmd-select-all-toggle = Mark all / clear all
cmd-nav-goto = Go to location
cmd-nav-root = Go to the drive root
cmd-omnibar-edit = Focus the address bar
cmd-tab-new = New tab
cmd-tab-close = Close tab
cmd-tab-prev = Previous tab
cmd-tab-next = Next tab
cmd-tab-open-in-new-tab = Open in new tab
cmd-tab-duplicate = Duplicate tab
cmd-tab-move-to-other-pane = Move tab to other pane
cmd-tab-copy-to-other-pane = Copy tab to other pane
cmd-tab-toggle-lock = Toggle Tab Lock
cmd-tab-rename = Rename tab
cmd-tab-close-others = Close other tabs
cmd-tab-close-left = Close tabs to the left
cmd-tab-close-right = Close tabs to the right
cmd-tab-reopen-closed = Reopen closed tab
cmd-tab-set-save = Save tab set…
cmd-tab-set-open = Open tab set (replace)…
cmd-tab-set-append = Append tab set…
cmd-tab-set-delete = Delete tab set…
cmd-tab-list = Tab list
cmd-tab-move-left = Move tab left
cmd-tab-move-right = Move tab right
cmd-tab-select-1 = Select 1st tab
cmd-tab-select-2 = Select 2nd tab
cmd-tab-select-3 = Select 3rd tab
cmd-tab-select-4 = Select 4th tab
cmd-tab-select-5 = Select 5th tab
cmd-tab-select-6 = Select 6th tab
cmd-tab-select-7 = Select 7th tab
cmd-tab-select-8 = Select 8th tab
cmd-tab-select-last = Select last tab
cmd-tree-info = Folder information
cmd-tree-attributes = Change folder attributes
cmd-tree-timestamp = Change folder timestamps

# Command bar (#677)
cmd-overflow = More commands

# Folder bar (registered folders, #1431)
folder-bar-overflow = More bookmarks
# Text beside the cursor while dragging files (folder bar #1431; tab bar, list and tree #2745).
# %1 is replaced by the folder name (the tag name for a tag) by the shell (not a Fluent variable).
drop-desc-move = Move to %1
drop-desc-copy = Copy to %1
drop-desc-link = Create shortcut in %1
# Dropping onto a tag node in the tree (#1770): assigns the tag, not a transfer.
drop-desc-tag = Add tag "%1"
# Reordering a pin inside the pinned section (#1899): not a transfer, so never say "Move".
drop-desc-reorder = Reorder here
# Do not name a key here: register-folder can be rebound in [keybindings].
folder-bar-empty-hint = No bookmarks. Bookmarked folders appear here.

# Shortcut cheat sheet dialog (#906).
# The rows themselves are generated from the binding table and the command registry, so what
# lives here is the "frame" (headings, column names, focus notes) plus the descriptions of the
# special keys that the binding table does not carry.
shortcut-help-title = Keyboard Shortcuts
shortcut-help-column-keys = Key
shortcut-help-column-action = Action
shortcut-help-hint = Key bindings can be changed in the [keybindings] section of config.toml.
# How the action column joins the description with the focus note. Punctuation differs per
# language, so the brackets belong here rather than in the code.
shortcut-entry-note = {$description} ({$note})
# A row where [keybindings] named a user command (#1344). The display name would require
# reading the config, so the alias — also shown in the palette — identifies it.
shortcut-user-command = User command: {$alias}
shortcut-category-navigation = Navigation
shortcut-category-file-ops = File operations
shortcut-category-selection = Selection and marking
shortcut-category-view = View
shortcut-category-tab = Tabs
shortcut-category-misc = Other
shortcut-scope-list = when the list has focus
shortcut-scope-tree = when the tree has focus
shortcut-scope-address-bar = while typing in the address bar
shortcut-scope-list-group = while the list is grouped
shortcut-scope-preview = when the preview has focus
shortcut-scope-preview-find = while typing in the preview's find bar
shortcut-scope-preview-image = while the preview shows an image
shortcut-special-group-collapse = Collapse the group (focus moves to its header)
shortcut-special-group-expand = Expand the group (focus moves to its first item)
shortcut-special-open = Open (enter folders, run files)
shortcut-special-parent = Go to the parent folder
shortcut-special-cycle-focus = Cycle focus
shortcut-special-tree-move = Move to the node above or below
shortcut-special-tree-expand = Expand the folder / move to a child folder
shortcut-special-tree-collapse = Collapse the folder / move to the parent folder
shortcut-special-preview-find = Find in the preview text
shortcut-special-preview-find-step = Go to the next / previous match
shortcut-special-preview-rotate = Rotate the image left / right by 90°
shortcut-special-filter = Instant filter (narrow down the current listing; filters the tree when the tree has focus)
shortcut-special-filter-hold = Hold the quick filter across folders (Shift+Enter while typing)
shortcut-special-search = Search mode (go to the search:// results)
shortcut-special-palette = Command palette
shortcut-special-incremental-search = Incremental search (same letter jumps to the next match)
shortcut-special-incremental-search-back = Incremental search backwards
shortcut-special-isearch-move = Previous / next match
shortcut-special-isearch-mark-all = Mark all matching items
shortcut-special-isearch-match-mode = Toggle prefix / substring match
shortcut-special-isearch-marked-only = Toggle searching marked items only
shortcut-scope-isearch = during incremental search
shortcut-special-exit-confirm = Show the exit confirmation dialog
shortcut-special-word-delete = Delete the previous path segment

# About dialog (#1183). The product name "NextFiler" is a proper noun and is not in the catalog.
# $profile (Debug / Release) is a cargo profile name and $arch (x86_64 / aarch64) is a target
# name, so both are inserted verbatim rather than translated. $license is the `license` field
# of Cargo.toml (an SPDX id), which is also a name and is not translated (#1838).
about-title = About
about-version = Version {$version}
about-build = {$profile} build ({$arch})
about-repository = Repository: {$url}
about-license = License: {$license}
about-open-repository = Open Repository

status-m365-connected = Microsoft 365: {$user}
status-m365-connected-anonymous = Microsoft 365: Connected
status-reauth-required = Re-authentication required
file-type-dir = File folder
file-type-file = {$ext} File
file-type-file-generic = File
file-date-unknown = ----

# Group headers for grouped list view (#880)
group-header-count = ({$count})
group-name-digits = 0-9
group-name-symbols = Symbols
group-name-other = Other
group-date-today = Today
group-date-yesterday = Yesterday
group-date-this-week = This week
group-date-last-week = Last week
group-date-this-month = This month
group-date-this-year = This year
group-date-older = Older
group-date-unknown = Unknown date
group-size-empty = 0 bytes
group-size-small = Small (under 1 MB)
group-size-medium = Medium (under 128 MB)
group-size-large = Large (under 1 GB)
group-size-huge = Huge (1 GB and over)
group-metadata-none = No value
group-dimensions-small = Small (up to VGA)
group-dimensions-medium = Medium (up to Full HD)
group-dimensions-large = Large (up to 4K)
group-dimensions-huge = Huge (over 4K)
group-pages-one = 1 page
group-pages-few = 2–10 pages
group-pages-many = 11–100 pages
group-pages-lots = 101+ pages

op-duplicate-title = Duplicate
op-duplicate-count-label = Copies
# Operation nouns (error titles and the job history's kind column, #2020). The progressive forms live in progress-operation-*.
op-apply-viewprops-title = Apply View Settings
op-find-duplicates-title = Find Duplicates
op-filtered-delete-scan-title = Checking files for filtered delete
op-copy-title = Copy to...
op-move-title = Move to...
op-compare-content-title = Comparing contents
op-fetch-for-diff-title = Fetching files for the diff tool
op-fetch-for-edit-title = Fetching a file for editing
op-fetch-for-open-title = Fetching a file to open
op-edit-write-back-title = Uploading an edited file
op-resolve-shortcut-title = Open shortcut

dialog-property-title = Change Attributes: {$filename}
dialog-property-readonly = Read-only
dialog-property-hidden = Hidden
dialog-property-system = System
dialog-property-archive = Archive
dialog-property-not-indexed = Not content indexed
dialog-property-compressed = Compressed
dialog-property-encrypted = Encrypted
common-ok = OK
common-cancel = Cancel
common-close = Close

dialog-compare-title = Mark by Folder Comparison
dialog-compare-other-pane = Other pane: {$path}
dialog-compare-missing = Items missing in the other pane
dialog-compare-newer = Items newer than the other pane
dialog-compare-size-differs = Items with a different size
dialog-compare-exists = Items that also exist in the other pane
dialog-compare-same-name-size = Files with the same name and size
dialog-compare-content-equal = Files with identical contents (reads files)

dialog-timestamp-title = Change Timestamp
dialog-timestamp-created = Change created
dialog-timestamp-modified = Change modified
dialog-timestamp-accessed = Change accessed
dialog-timestamp-mode-absolute = Set to
dialog-timestamp-mode-relative = Shift by
dialog-timestamp-shift-hint = Y:M:D H:M:S, or H:M:S for time only. Each group takes its own sign. Example: -0:0:1 -1:0:0 = 1 day and 1 hour earlier
dialog-timestamp-shift-invalid = The shift amount is not in a readable form. Write Y:M:D H:M:S, with three numbers separated by : in each group.
dialog-timestamp-unrepresentable = This date and time cannot be set. It is earlier than 1601-01-01 00:00 UTC, or it does not exist in this time zone because of a daylight saving time change.
dialog-attr-target-multiple = {$count} items

# File tags (#641 / #1317)
dialog-tags-title = Manage Tags
dialog-tags-label-name = Name
dialog-tags-label-color = Color
dialog-tags-temporary = Temporary (discarded on exit)
dialog-tags-btn-add = Add
dialog-tags-btn-update = Update
dialog-tags-btn-delete = Delete
dialog-tags-btn-close = Close
dialog-tags-delete-confirm-title = Delete Tag
dialog-tags-delete-confirm = Delete the tag "{ $name }". It will be removed from { $count } item(s). Continue?
dialog-tags-confirm-demote-title = Make Tag Temporary
dialog-tags-confirm-demote = { $count ->
    [one] Making "{ $name }" temporary stops saving it and its { $count } assignment; they will be discarded when the app exits. Continue?
   *[other] Making "{ $name }" temporary stops saving it and its { $count } assignments; they will be discarded when the app exits. Continue?
}
dialog-tags-sweep-confirm-title = Sweep Missing Assignments
dialog-tags-sweep-confirm = { $count } assignment(s) point at items that no longer exist. Their tags will be dropped. Continue?
dialog-tag-rules-title = Auto-Tagging Rules
dialog-tag-rules-label-tag = Tag to apply
dialog-tag-rules-label-condition = Condition (e.g. *.bak size:>1MB)
dialog-tag-rules-label-under = Location (this folder and below)
dialog-tag-rules-check-enabled = Enable this rule
dialog-tag-rules-hint = Use m/…/ for a regular expression; with * or ? the name must match in full (use ; for several); otherwise a substring. content: / empty: / tag: cannot be used.
dialog-tag-rules-btn-add = Add
dialog-tag-rules-btn-update = Update
dialog-tag-rules-btn-delete = Delete
dialog-tag-rules-btn-close = Close
dialog-tag-rules-list-item = { $tag } <- { $condition }
dialog-tag-rules-list-item-disabled = { $rule } (disabled)
dialog-tag-rules-under-suffix = @{ $under }
dialog-tag-rules-need-a-tag = Create a tag first (Manage Tags...).
dialog-tag-rules-needs-a-condition = Neither a condition nor a location is set. As it stands, this rule would match every item.
dialog-tag-rules-dropped-tokens = These conditions cannot be used in an auto-tagging rule and will be removed: { $tokens }. (Conditions that need to read file contents or walk subfolders, conditions that refer to tags themselves, and conditions that set the search scope (in: / exclude:) are not available.)
tag-color-red = Red
tag-color-orange = Orange
tag-color-yellow = Yellow
tag-color-green = Green
tag-color-blue = Blue
tag-color-purple = Purple
tag-color-gray = Gray

dialog-registered-folders-title = Bookmarks
dialog-registered-folders-btn-go = Go
dialog-registered-folders-btn-move = Move
dialog-registered-folders-btn-copy = Copy
dialog-registered-folders-btn-delete = Delete
dialog-registered-folders-btn-up = ↑
dialog-registered-folders-btn-down = ↓
dialog-registered-folders-btn-close = Close
dialog-registered-folders-btn-cascade = Browse Tree…

toolbar-up = Up
toolbar-copy = Copy
toolbar-move = Move
toolbar-delete = Delete
toolbar-rename = Rename
toolbar-mkdir = New Folder
toolbar-unpack = Extract

op-run-title = Run
op-compress-title = Compress
op-compress-format-label = Format
op-compress-level-label = Level
# Compression level names (#1454), weakest first. "Store" appears only for ZIP and 7z
# (leaving a tar untouched is what the TAR format itself does, so it is not offered there).
op-compress-level-store = Store (no compression)
op-compress-level-fastest = Fastest
op-compress-level-fast = Fast
op-compress-level-normal = Normal
op-compress-level-good = Good
op-compress-level-best = Best
op-compress-password-label = Password
op-compress-separate = Create a separate archive for each selected item (named after each item)
op-extract-title = Extract
# Checkbox in the new folder dialog (#1412). Shown only when something is selected.
op-create-dir-move-selection = Move the selected items into it
# Checkbox in the new folder dialog (#1483). Always shown, selection or not.
op-create-dir-enter-created = Open the new folder after creating it
# Checkbox in the extract destination dialog (#1364). Shown for whole-archive extraction only.
op-extract-skip-single-root = Skip the top folder if the archive contains only one

# Conflict-policy row in the copy / move destination dialog (#2017). Applies to that one transfer only.
op-transfer-conflict-label = Conflict
op-transfer-conflict-ask = Ask
op-transfer-conflict-overwrite = Overwrite
op-transfer-conflict-skip = Skip
op-transfer-conflict-keep-both = Keep both
op-transfer-conflict-newer = Keep the newer one
op-transfer-verify = &Verify after copying
op-transfer-verify-move = &Verify before deleting the source
# "Name" row in the destination dialog opened by Copy As / Move As (#1473).
op-transfer-as-name-label = Name

# Rows in the create-link destination dialog (#1342)
op-link-mode-label = Type
op-link-mode-symbolic = Symbolic link
op-link-mode-hard = Hard link / Junction
op-link-relative = Store the target as a relative path (symbolic links only)

# Single-item rename helpers (#2676)
op-rename-assist-button = &Assist...
op-rename-assist-date = Insert today's date
op-rename-assist-datetime = Insert the current date and time
op-rename-assist-paste-whole = Paste original name (whole)
op-rename-assist-paste-stem = Paste original name (without extension)
op-rename-assist-paste-ext = Paste original name (extension only)
op-rename-assist-strip-copy = Remove "Copy" / (2) suffixes
op-rename-assist-strip-leading-digits = Remove leading digits
op-rename-assist-strip-trailing-digits = Remove trailing digits

# Password prompt for encrypted archives (#1397)
archive-password-title = Enter Password
archive-password-prompt = "{$name}" is password protected.
archive-password-retry-prompt = Incorrect password. Enter the password for "{$name}" again.
archive-password-entry-prompt = Enter the password for "{$name}".
archive-password-label = Password

# Exclude pattern dialog for Copy/Move excluding patterns (#1406)
dialog-exclude-title-copy = Copy excluding patterns
dialog-exclude-title-move = Move excluding patterns
dialog-exclude-label = Exclude patterns
dialog-exclude-hint = Separate multiple patterns with ;. Patterns match against the name with wildcards; add a trailing / to match folders only (example: *.tmp;node_modules/).

op-split-title = Split File
op-split-size-label = Part size
# Notes shown in parentheses after a preset part size (e.g. "1440 KB (Floppy disk)").
# The parser ignores everything from "(" onward, so translating these cannot change the value.
split-size-note-floppy = Floppy disk
split-size-note-mail = Email attachment
split-size-note-cd = CD-R
split-size-note-fat32 = FAT32 limit
op-join-title = Join Files
op-restore-title = Restore
op-discard-virtual-trash-title = Permanently delete from virtual trash
op-create-file = Create File
op-create-from-template = Create from Template
op-create-files-from-template = Create Files from Template
shellnew-generic-type = {$ext} File
shellnew-item-name = New {$kind}
op-change-attributes = Change Attributes
op-update-timestamps = Change Timestamps
op-unblock = Unblock

error-io = I/O error occurred: {$message}
error-io-title = I/O error
error-permission-denied = Permission denied: {$message}
error-permission-denied-title = Permission denied
error-path-not-found = Path not found: {$message}
error-path-not-found-title = Path not found
error-already-exists = Already exists: {$message}
error-already-exists-title = Already exists
error-server-renamed = {$requested}: the name was taken just now, so the server named the item {$actual}. It remains on the server under that name.
error-server-renamed-title = Named differently by the server
error-invalid-path = Invalid path: {$message}
error-invalid-path-title = Invalid path
error-unsupported-scheme = This scheme is not supported: {$scheme}
error-unsupported-url = This URL cannot be opened: {$url}
error-sharing-link-not-in-account = This shared link points to an item that is not in your Dropbox. Only links you created can be opened: {$url}
error-sharing-link-no-children = Items under a sharing link cannot be addressed by name. Open the sharing link first, then pick the item from the listing: {$name}
error-volume-label-not-found = No drive with the volume label "{$label}" was found.
error-volume-label-ambiguous = Several drives have the volume label "{$label}" ({$roots}).
error-alias-subpath-unsupported = The target of the alias "{$alias}" cannot take a sub path.
error-location-alias-not-found = No folder alias named "{$alias}" was found.
error-location-alias-not-found-root-hint = No folder alias named "{$alias}" was found. To point at the root of the drive, start the path with "\".
error-operation-cancelled = Operation canceled.
error-authentication = Authentication error: {$message}
error-authentication-cancelled = Authentication canceled.
# The token is invalid or expired (#1652). This used to reuse error-authentication with the
# literal "Unauthorized" substituted in, which leaked English into the Japanese catalogue.
error-unauthorized = Your sign-in is no longer valid. Please sign in again.
error-scope-insufficient = Insufficient permissions (scopes) for {$service}. Please sign out and sign in again, granting all requested permissions.
error-filesystem-retired = {$endpoint} has been disconnected or removed. Reconnect to continue.
error-credentials-not-configured = {$service} credentials (client_id / client_secret) are not registered. Please register them under "{$service}" in the Settings dialog.
error-credentials-not-configured-dropbox = No Dropbox App key (client_id) is registered. Set the App key of an app you created in the Dropbox App Console as dropbox.client_id under "Advanced › All Settings" in the Settings dialog (or as [dropbox] client_id in config.toml), then restart NextFiler.
error-device-not-connected = The device {$name} is not connected. Connect it with a USB cable and choose "File transfer" on the device.
error-no-media-in-drive = There is no disk in drive {$name}. Insert a disk and try again.
error-device-busy = The device {$name} is busy with another transfer and cannot be read right now. Try again after the transfer finishes.
error-device-unresponsive = The device {$name} is not responding. If another app has it open, close that app and try again. If it still cannot be opened, unlock the device and, if it has a USB use setting, switch it from "File transfer" to another option and back. If it has none or that does not help, reconnect the USB cable.
error-device-storage-unavailable = The storage of the device {$name} is not visible. Unlock the device and, if it asks what to use USB for, choose "File transfer".
error-connection-not-registered = You are not connected to {$endpoint} yet (the connection or its credentials may not be saved). Connect to it from the Network menu.
error-connection-ambiguous = {$count} connections are saved for {$endpoint}. Include the user name (the access key ID for S3) in the address to choose one.
cloud-google-drive-credentials-title = Google Drive Credentials
cloud-box-credentials-title = Box Credentials
cloud-dropbox-credentials-title = Dropbox Credentials
auth-dialog-title = Sign in to {$service}
auth-dialog-message = Please complete the authentication in your browser
auth-dialog-description = A {$service} sign-in page will open in your default browser. Please do not close this window until the authentication is complete.
# The OAuth callback page returned to the browser (#1658, #1659). Values are **plain text** — the
# markup lives only in infrastructure/auth/oauth_callback_page.rs, which escapes these before
# inserting them. The title is shared by <title> and the heading so one page cannot mix locales.
# There is one page per outcome: the callback also lands here when the user declines consent or
# when the request cannot be read, and every one of those must answer the browser (#1659).
auth-callback-success-title = Authentication complete
auth-callback-success-message = You can return to NextFiler.
# Consent declined by the user. Not a failure — the wording stays neutral and does not suggest
# a retry, because declining is what they chose to do.
auth-callback-denied-title = Authentication canceled
auth-callback-denied-message = You are not signed in. You can return to NextFiler.
# The callback arrived but carried no authorization code (a provider-side error, or a request we
# could not read).
auth-callback-failed-title = Authentication could not be completed
auth-callback-failed-message = You are not signed in. Return to NextFiler and try again.
# Shared by every outcome, so the key is not named after any one of them.
auth-callback-close-hint = It is safe to close this tab manually.
menu-network = Network(&N)
menu-microsoft365-login = Sign in to Microsoft 365(&M)
menu-microsoft365-logout = Sign out of Microsoft 365(&M)
menu-onedrive-personal-login = Sign in to OneDrive (Personal)(&P)
menu-onedrive-personal-logout = Sign out of OneDrive (Personal)(&P)
menu-google-drive-login = Sign in to Google Drive(&G)
menu-google-drive-logout = Sign out of Google Drive(&G)
menu-dropbox-login = Sign in to Dropbox(&D)
menu-dropbox-logout = Sign out of Dropbox(&D)
menu-box-login = Sign in to Box(&B)
menu-box-logout = Sign out of Box(&B)
menu-pcloud-login = Sign in to pCloud(&L)
menu-pcloud-logout = Sign out of pCloud(&L)
error-archive = Archive error: {$message}
archive-nested-too-large = The nested archive is too large to open (limit {$limit} MB): {$name}
error-archive-entry-too-large = The archive entry exceeds the read limit: {$name}
error-archive-format-unsupported = Extraction does not support this archive format: {$name}. Open the archive to browse it and copy the contents out.
error-archive-password-required = This archive is password protected: {$name}
error-archive-password-incorrect = Incorrect password: {$name}
error-archive-integrity-failed = The archive contents could not be restored; it may be damaged: {$name}
error-archive-password-unsupported-format = This format does not support passwords: {$format}
error-split-too-many-parts = The part size {$size} would create too many files. Specify a larger size (for example 10MB).
error-split-parts-missing = A part of the sequence is missing: {$name}
error-split-parts-ambiguous = More than one part shares this name, so it is unclear which to read: {$name}
error-config = Configuration error: {$message}
error-sharepoint = SharePoint error occurred: {$message}
error-onedrive = OneDrive error occurred: {$message}
error-google-drive = Google Drive error occurred: {$message}
error-google-drive-not-downloadable = This item has no binary content to download. Formats Drive cannot export, such as Google Forms and Sites, exist only inside Drive and cannot be taken out of it. Open the item in your browser instead.
error-google-drive-not-downloadable-named = "{$name}" has no binary content to download. Formats Drive cannot export, such as Google Forms and Sites, exist only inside Drive and cannot be taken out of it. Open the item in your browser instead.
error-google-drive-export-too-large = This item is too large to export. Drive limits exports of Google Docs editor files to 10 MB. Open the item in your browser and download it instead.
error-google-drive-export-too-large-named = "{$name}" is too large to export. Drive limits exports of Google Docs editor files to 10 MB. Open the item in your browser and download it instead.
error-dropbox = Dropbox error occurred: {$message}
error-box = Box error occurred: {$message}
error-pcloud = pCloud error occurred: {$message}
error-mega = MEGA error occurred: {$message}
error-unknown = Unknown error: {$message}
error-internal = Internal error: {$message}
error-invalid-file-name = Invalid file name: {$name}
# Abnormal names (trailing dot/space, bare reserved device names) cannot go to the recycle
# bin (#1706). Permanent delete still works, so point at the next move. Shown as a modal —
# the toast was then a single 320-logical-px line and cut the hint off mid-word on real hardware
# (toasts wrap since #2772).
error-untrashable-name = These items cannot be moved to the recycle bin: {$names}
    Use Shift+Delete to delete them permanently (this cannot be undone).
# Deleting would exceed the virtual trash size limit (#1434). Nothing was deleted.
error-virtual-trash-too-large = These items exceed the virtual trash limit ({$limit}) and were not deleted: {$names}
    Use Shift+Delete to delete them permanently (this cannot be undone).
# Items that survived a delete request (#1706). The cause is not one thing, so only state
# that they were not deleted.
error-items-not-deleted = These items were not deleted: {$names}
    They may already be gone, or another app may be using them.
# Items left after an access-denied delete that the Windows elevation prompt (#1450) did not remove
# either. The cause is not necessarily missing elevation (an ACL can deny administrators too, as in
# #1348), so state the fact (access was denied) apart from the remedy for admin-only locations.
error-items-not-deleted-access-denied = These items were not deleted: {$names}
    Access was denied. In locations that require administrator permission, choose Continue in the Windows prompt to delete them.
# A write that bypasses the shell (so it cannot be elevated) was denied access in a local location
# (#2343). The cause is not necessarily missing elevation (an ACL can deny administrators too), so
# state the fact apart from the remedy for admin-only locations. It covers creation, attributes,
# timestamps, links and deleting unusual names alike, so it does not say "write", and the remedy
# names no specific app (File Explorer cannot edit timestamps, make hard links or address such names).
error-write-access-denied = Access to {$path} was denied.
    In locations that require administrator permission, NextFiler cannot perform this operation elevated. Use another way that can run with administrator permission.
# Items that were not deleted, naming the apps Restart Manager found holding them open (#1348).
# Restart Manager reports who has the file open, not necessarily the reason it could not be
# deleted (access denied can also be an ACL issue), so the wording does not assert the cause.
error-items-not-deleted-in-use = These items were not deleted: {$names}
    They are open in:
    {$apps}
    Closing the app may let you delete them.
# The non-shell Win32 path (deleting/renaming an abnormal name, creating for an overwrite) failed
# with a sharing-violation code and Restart Manager could name who holds it (#1348). Access
# denied is excluded — it can also be an ACL issue, so the cause cannot be asserted
# (`restart_manager::is_sharing_code`. #1348 self-review M2).
error-file-in-use = {$name} is in use by: {$apps}
    Close the app and try again.
# Items a copy/move/duplicate could not transfer (#1720). The body does not name the verb —
# the title already carries it, and all three entry points return this one error.
error-items-not-transferred = These items were not transferred: {$names}
    Removing a trailing dot or space, or avoiding reserved device names (CON and friends), makes them workable. They may also be gone already.
# Partial failure of an attribute change (#2668). Several causes are possible, so only the first failure's cause is attached.
error-attributes-not-changed = The attributes of these items were not changed: {$names}. Cause: {$cause}
error-attributes-not-changed-mixed = The attributes of these items were not changed: {$names}. Cause of the first failure: {$cause}
# Partial failure of a timestamp change (#2672). Several causes are possible, so only the first failure's cause is attached.
error-timestamps-not-changed = The timestamps of these items were not changed: {$names}. Cause: {$cause}
error-timestamps-not-changed-mixed = The timestamps of these items were not changed: {$names}. Cause of the first failure: {$cause}
# Items a folder sync left out because their source name cannot be placed at the destination (#3234). The names are relative to the sync roots; only the first one's reason is attached.
error-items-not-synced = These items were not synchronized: {$names}. Cause: {$cause}
error-items-not-synced-mixed = These items were not synchronized: {$names}. Cause of the first failure: {$cause}
error-text-undecodable = Contains bytes that cannot be read as {$encoding}. Specify the source encoding again
error-text-unmappable = Contains a character that cannot be represented in {$target}: "{$ch}"
error-text-file-too-large = Files larger than {$limit_mib} MiB cannot be converted
error-image-rotate-failed = {$name} could not be rotated. The file may be damaged or in use by another program
error-image-rotate-link = {$name} is a link and cannot be rotated. The link was left as it is
error-text-not-converted = These files were not converted: {$names}. Cause: {$cause}
error-text-not-converted-mixed = These files were not converted: {$names}. Cause of the first failure: {$cause}
error-image-not-rotated = These images were not rotated: {$names}. Cause: {$cause}
error-image-not-rotated-mixed = These images were not rotated: {$names}. Cause of the first failure: {$cause}
# Decryption failed with access denied (#2668). An ACL denial arrives with the same code, so the cause is not asserted.
error-decrypt-key-unavailable = Cannot remove the encryption (compressing an encrypted item also requires removing it first). This account may not have the certificate (EFS key) of the user who encrypted the item, or write access is denied. Without the key, running as administrator does not help.
# The transfer finished but the access-control adjustment did not (#1583). The opposite of the
# message above (the items are there, only the permissions differ), so it is a separate message —
# reusing that one would send the user to transfer what is already transferred.
error-acl-not-adjusted = Could not adjust access control on these items: {$names}
    The items themselves were transferred. Their permissions are what Windows would have given them, so check the properties in Explorer if that matters here.
# When the destination is the cause (#1720). What needs renaming is the folder, not the items,
# so this is a separate message — the other one would send the user after the wrong name.
error-unaddressable-destination = Cannot transfer into this folder: {$name}
    Remove the trailing dot or space from the folder name, or avoid reserved device names (CON and friends).
error-title-default = Error
error-unsupported = Unsupported operation.
# Why a search:// location cannot run (#652). The presentation layer picks the reason and the
# chosen sentence is substituted as-is (an AppError variant can only carry one key).
# Toasts wrap at 320 logical px (up to 8 lines); keep these short enough to read through.
error-search-unsupported = {$message}
search-unsupported-cloud-content = Content search is unavailable here
# The Recycle Bin is listed one level deep through the shell, which reports neither file
# contents nor timestamps (#1586). Content, date and empty-folder conditions cannot be answered.
search-unsupported-recycle-condition = Cannot use this condition in the Recycle Bin
search-everything-no-reply = Everything did not respond. The search was not completed; try again, or turn off Everything under Settings > Search > Index.
search-unsupported-base = Cannot search from this location
# Locations that do not support multi-folder search bases (`in:`, #1400): cloud and the Recycle Bin.
search-unsupported-in-location = Search folders (in:) cannot be specified for this location
# An `in:` element was a URL (cloud, etc.) (`resolve_local_roots`'s `RootError::NotLocal`).
search-unsupported-in-not-local = Only local folders can be specified as search folders (in:): { $root }
# Exclude (`exclude:`) combined with content search in the cloud (#1400).
search-unsupported-cloud-exclude-content = Exclude patterns (exclude:) cannot be combined with content search in the cloud
error-overwrite-unsupported = Cannot overwrite { $name } because the destination does not support overwriting. Copy or move it under a different name, or delete the destination item first.
# #3375: a file of 4 GB or more on a FAT / FAT32 destination.
error-file-too-large-for-fs = "{$name}" is 4 GB or larger and cannot be placed on a {$fs} destination
# A shell namespace item that does not support enumeration (#1572). Toasts wrap and end-ellipsize past
# 8 lines, so the item name goes last — the reason must stay readable when the text is truncated.
error-shell-enum-unsupported = Cannot display the contents of: {$name}
# Tried to open an item in the Recycle Bin (#1672). No item name: what arrives here is the
# internal `$R02NTE6` form, and not showing that is the point.
error-recycle-bin-item-not-openable = Recycle Bin items cannot be opened. Restore it first.
error-restore-failed = Some items could not be restored from the Recycle Bin ({$count}). Their original locations may no longer exist.
error-recycle-bin-delete-failed = Some items were not found in the Recycle Bin ({$count}). Another app may have deleted them first.
error-external-open = Could not open with an external app ({$scheme}). Check that the corresponding app is installed.
error-elevation-failed = Could not launch as administrator ({$message}).
error-elevation-untrusted = No terminal could be launched as administrator. The executables that were found sit in locations that non-administrators can replace, so they are not used for elevation.
error-external-open-unavailable = Could not determine a URL to open this file with.
# No extension is included: the next step (set up the association) is the same whatever the
# extension is, and the target is always the single item under the cursor (#1886).
error-edit-action-unavailable = No application is associated with editing this file.
error-shortcut-target-not-found = The shortcut target could not be found: {$path}
error-symlink-target-not-found = The target of the symbolic link "{$name}" could not be found.
error-symlink-target-unreadable = The target of the symbolic link "{$name}" could not be checked.
error-link-privilege-required = Creating a symbolic link requires Developer Mode or running as administrator.
error-hardlink-across-volumes = A hard link can only be created on the same volume as the original.
error-link-replaces-source = The link would replace its own target: {$name}
error-link-replace-kept-aside = The existing "{$name}" could not be put back under its original name after the link replacement failed. It was kept as "{$kept_as}". Cause: {$cause}
error-link-replace-kept-aside-link-left = The existing "{$name}" could not be put back under its original name after the link replacement failed. It was kept as "{$kept_as}". The created link is left under the original name "{$name}" (it could not be removed: {$link_cause}). Undo removes this link. Cause of the failed replacement: {$cause}
error-link-replace-kept-aside-link-left-no-undo = The existing "{$name}" could not be put back under its original name after the link replacement failed. It was kept as "{$kept_as}". The created link is left under the original name "{$name}" (it could not be removed: {$link_cause}). Cause of the failed replacement: {$cause}
error-link-replace-kept-aside-link-maybe-left = The existing "{$name}" could not be put back under its original name after the link replacement failed. It was kept as "{$kept_as}". The created link may be left under the original name "{$name}" (it could not be removed: {$link_cause}; whether it is still there could not be checked). If it is still there, Undo removes it. Cause of the failed replacement: {$cause}
error-link-replace-kept-aside-link-maybe-left-no-undo = The existing "{$name}" could not be put back under its original name after the link replacement failed. It was kept as "{$kept_as}". The created link may be left under the original name "{$name}" (it could not be removed: {$link_cause}; whether it is still there could not be checked). Cause of the failed replacement: {$cause}
error-link-undo-replaced = Undo did not delete these links because they had been replaced by another item: {$replaced}
error-link-undo-held = Undo left these links in place because it could not check whether they are still there. Run Undo again after the connection is back to delete them: {$held}
error-link-undo-replaced-and-held = Undo did not delete these links because they had been replaced by another item: {$replaced}. Undo left these links in place because it could not check whether they are still there. Run Undo again after the connection is back to delete them: {$held}
error-smb-connection = SMB connection error: {$message}
error-smb-connection-title = SMB Connection Error
error-smb-auth = Authentication failed: {$server}
error-smb-auth-title = SMB Authentication Error
error-smb-timeout = Connection timed out: {$server}
error-smb-timeout-title = SMB Timeout
error-network-unreachable = Cannot reach server { $server } (no response). Check the network connection and that the server is running.

# Detail sentences substituted into an AppError payload such as `{$message}` (#1652).
#
# A payload is inserted verbatim (`error-authentication = Authentication error: {$message}`, and
# `error-search-unsupported = {$message}` is nothing but the payload), so a developer-authored
# sentence written straight into the code shows up in every locale. Going through these keys
# leaves only untranslatable text from the OS or a remote API in the payload.
# Enforced by `tests/error_message_i18n_test.rs`.
error-detail-migemo-loader-start-failed = Could not start loading the dictionary
error-detail-not-signed-in = Not signed in
error-detail-token-refresh-failed = Failed to refresh the token. Please sign in again.
error-detail-token-refresh-unavailable = Could not reach the sign-in service to refresh the token. Check the network connection and try again. ({$message})
error-detail-no-refresh-token = No refresh token is available
error-detail-background-refresh-failed = Background token refresh failed: {$message}
error-detail-browser-launch-failed = Failed to launch the browser
error-detail-auth-timeout = Timed out
error-detail-nested-archive-name = Cannot determine the nested archive name: {$path}
error-detail-temp-dir-create-failed = Failed to create a temporary directory: {$message}
error-detail-temp-file-create-failed = Failed to create a temporary file: {$message}
error-detail-nested-archive-extract-failed = Failed to extract the nested archive: {$message}
error-detail-no-folder-name = The folder name is missing
error-detail-archive-write-encrypted = Writing into an archive that contains encrypted entries is not supported
error-detail-archive-write-zip64 = Writing into archives larger than 4 GiB or with 65,535 or more entries (ZIP64) is not supported
error-detail-archive-write-layout = This archive layout (self-extracting or split) cannot be written
error-detail-archive-write-replace-failed = The archive could not be replaced; another program may be using it
error-detail-archive-write-corrupt = The archive appears to be damaged and cannot be written: {$message}
error-detail-archive-write-batch-ended = The write to the archive was not completed because the operation ended first
error-detail-archive-move-into-itself = An archive (or a folder containing it) cannot be moved into that archive
error-detail-move-onto-itself = The source and destination of the move are the same
error-detail-exe-path-unavailable = Cannot determine the executable path: {$message}
error-detail-jump-list-update-failed = Failed to update the jump list: {$message}
error-detail-job-panicked = The job terminated abnormally: {$message}
error-detail-git-status-failed = Cannot run git status
error-detail-shortcut-create-failed = Failed to create the shortcut: {$message}
error-detail-smb-access-denied = Access denied: {$path}
error-detail-smb-server-unreachable = Cannot connect to the server: {$path}
error-detail-smb-session-disconnected = The session was disconnected: {$path}
error-detail-smb-share-not-found = The share name was not found: {$path}
error-detail-smb-network-unreachable = The network is unreachable: {$path}
error-detail-smb-not-authenticated = The share was not found or the connection is not authenticated: {$path}
error-detail-smb-gen-failure = Could not connect. Connections to a server that just failed may be refused for a while (specify credentials, or wait about a minute and try again): {$path}
error-detail-smb-other = SMB error (Win32={$code}): {$path}
error-detail-unexpected-state = An unexpected internal state occurred ({$detail})
error-detail-location-mismatch = This location cannot be handled here ({$detail})
error-detail-fs-no-write = This location does not support writing
error-detail-fs-no-read = This location does not support reading
error-detail-fs-no-compress = This location does not support compression
error-detail-fs-no-extract = This location does not support extraction
error-detail-fs-no-links = This location does not support creating links
error-detail-fs-no-link-over-folder = This location cannot replace a folder with a link
error-detail-fs-no-permanent-delete = This location does not support permanent deletion
error-detail-fs-no-trash-restore = This location does not support restoring from the trash
error-detail-tags-unavailable = Tags are not available: {$path}
error-detail-service-not-signed-in = {$service} is not configured or not signed in
error-detail-archive-provider-missing = No provider can open this archive: {$path}
error-detail-archive-entry-not-found = Not found in the archive: {$path}
error-detail-archive-invalid-cab = Not a valid CAB file
error-detail-archive-name-collision = Cannot read {$name}: names in the archive collide after conversion
error-detail-archive-unsupported-extension = Unsupported extension: {$ext}
error-detail-archive-unknown-extension = The extension of this archive is not recognized
error-detail-archive-damaged = The archive is damaged or cannot be read ({$detail})
error-detail-archive-source-changed = {$path} changed while it was being archived
error-detail-source-replaced-during-retry = The file was replaced by another one during the retry
error-detail-write-incomplete = The data could not be written completely ({$detail})
error-detail-refuse-overwrite = The existing file was left alone because it could not be read or preserved: {$path}
error-detail-path-no-parent = The path has no parent folder
error-detail-path-no-name = The path has no file name
error-detail-reparse-not-removed = This link is not removed here because its target may not be empty
error-detail-junction-network = A junction cannot point at a network path
error-detail-compress-encrypt-exclusive = Compression and encryption cannot be set at the same time
error-detail-recycle-bin-failed = The Recycle Bin operation failed: {$message}
error-detail-shell-failed = The Windows shell operation failed ({$detail})
error-detail-replace-failed = The file could not be replaced ({$detail})
error-detail-watch-failed = The folder could not be watched: {$path} ({$message})
error-detail-name-empty = The name is empty
error-detail-name-forbidden-chars = The name contains characters that cannot be used: {$name}
error-detail-name-control-chars = The name contains control characters: {$name}
error-detail-name-trailing = The name cannot end with a space or a period: {$name}
error-detail-name-reserved = This name is reserved by Windows: {$name}
error-detail-folder-path-empty = The folder path is empty
error-detail-folder-path-control-chars = The folder path contains control characters: {$path}
error-detail-folder-path-slash = The folder path cannot contain a forward slash (/): {$path}
error-detail-folder-path-component = Invalid part {$part} in the path: {$reason}
error-detail-migemo-no-entries = The Migemo dictionary has no entries: {$path}
error-detail-migemo-too-large = The Migemo dictionary is too large to load (over {$limit} MB): {$path}
error-detail-remote-edit-snapshot-unreadable = The copy to write back could not be read again
error-detail-upload-cancelled = The upload was cancelled
error-detail-upload-interrupted = The upload ended unexpectedly ({$detail})
error-detail-client-start-failed = The connection could not be prepared ({$detail})
error-detail-server-response-invalid = The server returned a response that could not be understood ({$detail})
error-detail-server-operation-failed = The server reported a failure ({$detail})
error-detail-connection-failed = The connection failed ({$detail})
error-detail-credentials-rejected = The server rejected the sign-in information. Check what was entered for this connection ({$detail})
error-detail-proxy-auth-required = The proxy between this computer and the server requires authentication ({$detail})
error-detail-credentials-unusable = This connection has no sign-in information it can use. Edit the connection and enter it
error-detail-username-required = The user name is required. Enter it in the settings of this connection
error-detail-connect-timeout = The connection to {$host} timed out. Check the host name, the port and the network
error-detail-server-timeout = The server did not respond in time
error-detail-host-not-resolved = The host name could not be resolved: {$host}. Check the settings of this connection
error-detail-tls-failed = The secure connection failed. The server certificate may not be trusted ({$detail})
error-detail-private-key-load-failed = The private key could not be loaded. Check the file and its passphrase: {$message}
error-detail-ssh-agent-unavailable = No SSH agent is available. Start Pageant or another SSH agent ({$detail})
error-detail-ssh-agent-list-failed = The keys could not be read from the SSH agent: {$message}
error-detail-ssh-agent-empty = The SSH agent holds no keys. Add one with ssh-add
error-detail-ssh-agent-sign-failed = The SSH agent could not sign with the key {$name}: {$message}
error-detail-ssh-agent-keys-rejected = The server rejected every key of the SSH agent (tried: {$count})
error-detail-ssh-agent-timeout = The SSH agent did not respond. Check that it is running and unlocked
error-detail-host-key-unknown = The host key of this server is not trusted yet: {$fingerprint}
error-detail-host-key-mismatch = The host key of this server has changed, so someone may be intercepting the connection. Stored: {$stored}. Presented: {$presented}
error-detail-timestamp-out-of-range = The server cannot store this date and time
error-detail-fs-no-set-time = This location does not allow the modification time to be changed
error-detail-existence-unconfirmed = Could not confirm whether {$path} exists because part of {$parent} could not be read
error-detail-copy-onto-itself = {$path} cannot be copied or moved onto itself
error-detail-copy-into-itself = {$path} cannot be copied or moved into itself
error-detail-not-a-file = This location is not a file, so it cannot be read
error-detail-folder-not-empty = The folder is not empty: {$path}
error-detail-s3-clock-skew = The server rejected the request because the clock of this computer is off. Correct the clock ({$detail})
error-detail-s3-wrong-region = The server rejected the region of this connection. Check the region ({$detail})
error-detail-s3-bucket-elsewhere = The bucket is in another region. Check the endpoint and the region of this connection ({$detail})
error-detail-s3-object-and-prefix = {$path} is both an object and a folder in S3. Rename one of them before copying, moving or deleting it
error-detail-s3-no-bucket-ops = Buckets cannot be created, deleted, renamed, moved or written to as items here. Use the AWS console or CLI to manage them
error-detail-seafile-no-library-ops = Libraries cannot be created, deleted, renamed or moved here. Manage them in the Seafile web interface
error-detail-seafile-colon-name = Names containing a colon (:) cannot be copied or moved on Seafile
error-detail-seafile-quota = The Seafile storage quota is exceeded ({$detail})
error-detail-landed-remains-delete = The existing item could not be deleted, so the transferred item remains on the server as {$name}: {$cause}
error-detail-landed-remains-rename = The item could not be given the requested name, so it remains on the server as {$name}: {$cause}
error-detail-webdav-redirected = The server redirected the request. Check the trailing slash of folders, or the base URL and scheme of this connection ({$detail})
error-detail-device-failed = The device did not complete the operation ({$detail})
error-detail-device-item-unreadable = An item on the device could not be read. Check that the device is unlocked ({$detail})
error-detail-running-instance-unreachable = Could not contact the NextFiler window that is already running
error-detail-update-check-failed = The update check failed ({$detail})
error-detail-upload-failed = The upload failed ({$detail})
error-detail-download-failed = The download failed ({$detail})
error-detail-invalid-timestamp = This date and time cannot be set at this location
error-detail-cloud-no-web-url = This item has no web address
error-detail-cloud-not-web-url = This is not a web address: {$url}
error-detail-restore-parent-not-restored = Cannot restore {$name}: restore its parent folder first
error-detail-restore-parent-moved = Cannot restore {$name}: its original folder has been moved
error-detail-restore-failed = Cannot restore {$name} ({$detail})
error-detail-restore-in-progress = The restore is still in progress; check again later: {$path}
error-detail-graph-name-has-slash = {$service} cannot handle an item whose name contains a slash (/): {$name}
error-detail-graph-cross-drive = Copying or moving between drives is not supported
error-detail-graph-no-write-at-root = A file cannot be written at the root of the drive
error-detail-graph-search-needs-term = Enter a search term or content to look for
error-detail-graph-drive-not-found = The drive was not found: {$name}
error-detail-token-file-unreadable = The saved sign-in information could not be read. Please sign in again. ({$message})
error-detail-credential-encrypt-failed = The credentials could not be encrypted: {$message}
error-detail-credential-decrypt-failed = The saved credentials could not be decrypted: {$message}
error-detail-mega-credentials-rejected = MEGA rejected the email address, the password, or the two-factor code
error-detail-mega-storage-quota = The MEGA storage quota is exceeded. Free up space or change your plan. ({$detail})
error-detail-mega-transfer-quota = The MEGA transfer quota is exceeded ({$detail})
# "second(s)", not a selector: $seconds arrives as text (ErrorDetail), which never matches [one].
error-detail-mega-transfer-quota-wait =The MEGA transfer quota is exceeded. Try again in {$seconds} second(s). ({$detail})
error-detail-mega-blocked = The resource or account is blocked by MEGA ({$detail})
error-detail-mega-integrity = The data failed the integrity check ({$detail})
error-detail-mega-proof-of-work = The proof of work MEGA asks for could not be completed. Try again later.
error-detail-mega-node-undecryptable = This item could not be decrypted (node {$node})
error-detail-mega-no-rubbish-bin = This account has no rubbish bin
error-detail-mega-landed-rename-failed = The transferred item remains on the server (node {$node}), but renaming it failed: {$cause}
error-detail-mega-landed-trash-failed = The transferred item is on the server, but the existing file (node {$node}) could not be moved to the rubbish bin: {$cause}
error-detail-path-not-folder = This is not a folder: {$path}
error-detail-fs-no-set-attributes = This location does not allow file attributes to be changed
error-detail-name-dots = {$name} cannot be used as a name
error-detail-sign-in-failed = Sign-in failed ({$detail})
error-detail-tenant-id-invalid = The Microsoft tenant ID in {$key} is not valid. Set the tenant ID (a GUID), a domain name, or common / organizations / consumers.
error-detail-not-a-file-write = This location is not a file, so it cannot be written
error-detail-mega-session-invalid = The saved MEGA session cannot be used. Please sign in again. ({$detail})

# Dialogs
confirmation-title = Confirmation
exit-confirmation-message = Are you sure you want to exit?
confirmation-delete-single = Are you sure you want to delete "{$name}"?
confirmation-delete-multiple = Are you sure you want to delete the following {$count} items?
# Permanent delete (#862). Bypasses the Recycle Bin, so state that it cannot be undone.
confirmation-title-delete-permanent = Delete Permanently
confirmation-delete-permanent-single = "{$name}" will be deleted permanently without going to the Recycle Bin. This cannot be undone.
confirmation-delete-permanent-multiple = The following {$count} items will be deleted permanently without going to the Recycle Bin. This cannot be undone.
# Filtered delete (#2240). Always asked, regardless of the delete confirmation setting.
confirmation-delete-filtered = { $count } file(s) matching the saved filter "{ $name }" ({ $query }) will be moved to the Recycle Bin. Folders themselves are not deleted.{ $skipped ->
    [0] {""}
   *[other] { " " }{ $skipped } unreadable folder(s) or link(s) are not included.
}
# Listbox overflow (#2240). Appended as the last row when the target list is capped.
confirmation-delete-more = …and {$count} more
confirmation-overwrite-title = Confirm Overwrite
confirmation-overwrite-message =
    "{$name}" already exists at the destination.
    Choose which one to keep.
confirmation-overwrite-source = Source
confirmation-overwrite-dest = Destination (existing)
confirmation-overwrite-section-named = {$label}: {$name}
confirmation-overwrite-size = Size: {$value}
confirmation-overwrite-modified = Modified: {$value}
confirmation-overwrite-marker-newer = newer
confirmation-overwrite-marker-larger = larger
confirmation-overwrite-marked = {$text} ({$marker})
confirmation-overwrite-apply-to-all = Apply to all remaining files
confirmation-overwrite-overwrite = &Overwrite
confirmation-overwrite-skip = &Skip
confirmation-overwrite-keep-both = Keep &both
label-overwrite-button = Overwrite button
label-skip-button = Skip button

progress-dialog-title-default = File Operation
progress-dialog-cancelling = Canceling...
# Transfer speed / time remaining in the progress dialog (#904). Speed is shown only for
# transfers whose byte totals are known.
progress-speed = {$size}/s
progress-eta = {$time} left
progress-rate-line = {$speed}  {$eta}
duration-hours-minutes = about {$hours} hr {$minutes} min
duration-minutes = about {$minutes} min
duration-minutes-seconds = about {$minutes} min {$seconds} sec
duration-seconds = about {$seconds} sec
# Shown instead of the speed while the byte total is still being scanned (#1234).
progress-calculating-size = Calculating size...
# Shown instead of the speed while a filtered transfer is still collecting its items (#2577).
progress-collecting-items = Collecting items... ({ $found } found)
# Shown instead of the speed while the job asks which tagged files are gone (#3484).
progress-checking-tags = Checking tagged files... ({ $done } of { $total })
progress-operation-copy = Copying...
progress-operation-move = Moving...
progress-operation-masked = {$operation} (mask {$mask})
progress-operation-lift = Lifting...
progress-operation-delete = Deleting...
progress-operation-delete-permanent = Deleting permanently...
progress-operation-filtered-delete-scan = Checking files to delete...
progress-operation-shortcut = Creating shortcut...
progress-operation-link = Creating link...
progress-operation-unblock = Unblocking...
# Default shortcut filename suffix (Explorer-style: "<name> - Shortcut.lnk").
shortcut-name-suffix = {" "}- Shortcut
# Right-button drag drop menu (#590, Explorer-style).
drag-menu-copy = Copy Here
drag-menu-move = Move Here
drag-menu-shortcut = Create Shortcuts Here
drag-menu-cancel = Cancel
progress-operation-undo = Undoing...
progress-operation-redo = Redoing...
progress-operation-batch-rename = Renaming files...
progress-operation-create-dir = Creating folder...
progress-operation-bulk-create = Creating files...
progress-operation-create-file = Creating file...
progress-operation-create-from-template = Creating from template...
progress-operation-paste-as-file = Creating a file from the clipboard...
progress-operation-rename = Renaming...
progress-operation-compress = Compressing...
progress-operation-extract = Extracting...
progress-operation-split = Splitting...
progress-operation-join = Joining...
progress-operation-restore-all = Restoring all...
# Target summary read by the job list (#2019, #2018). Not shown in the progress dialog.
op-target-many = { $name } and { $count } more
op-target-to-dest = { $target } → { $dest }

# Batch rename dialog (#935, parent #43)
batch-rename-title = Batch Rename
batch-rename-preset-label = Preset:
batch-rename-preset-save = Save
batch-rename-preset-delete = Delete
batch-rename-preset-overwrite-confirm = A preset named "{ $name }" already exists. Overwrite it?
batch-rename-preset-delete-confirm = Delete the preset "{ $name }"?
# Composition model: name template, replace, pad and case are applied together in a fixed order (#1386)
batch-rename-name-label = Name:
batch-rename-search-label = Find:
batch-rename-replace-label = Replace with:
# Counter (#937 / #1386). Defaults for the {counter} token
batch-rename-counter-label = Counter:
batch-rename-seq-start = Start:
batch-rename-seq-step = Step:
batch-rename-seq-width = Digits:
# Re-padding existing numbers (#937 / #1386)
batch-rename-pad-label = Pad:
batch-rename-pad-enable = Pad numbers
batch-rename-pad-auto = Auto (match longest)
batch-rename-pad-target = Target:
batch-rename-pad-target-all = All
batch-rename-pad-target-first = First
batch-rename-pad-target-last = Last
batch-rename-pad-target-nth = Nth
# Case conversion (#938). Each label is written in the case it produces, so the
# result is obvious without further explanation.
batch-rename-case-label = Convert:
batch-rename-case-none = Unchanged
batch-rename-case-upper = UPPERCASE
batch-rename-case-lower = lowercase
batch-rename-case-title = Title Case
batch-rename-include-extension = Include file extension
# Shown when the name template does not use the original name (e.g. counter only), so the extension is dropped (#937 / #1386).
batch-rename-replace-extension = Replace file extension too
# Search mode (#936)
batch-rename-mode-label = Mode:
# Mnemonics use the inline `&` convention, matching `&Rename` in this dialog.
# `&Regex` would clash with the `&Rename` button, hence `Rege&x`.
# Keep these labels short: they share one row of fixed-width slots (MODE_RADIOS).
batch-rename-mode-fixed = &Plain text
batch-rename-mode-wildcard = &Wildcard
batch-rename-mode-regex = Rege&x
batch-rename-ignore-case = Ignore case
batch-rename-invalid-pattern = Invalid search pattern: {$detail}
batch-rename-col-old = Current Name
batch-rename-col-new = New Name
batch-rename-col-status = Status
batch-rename-status-ok = Rename
batch-rename-status-unchanged = No change
batch-rename-status-duplicate = Duplicate name
batch-rename-status-exists = Already exists
batch-rename-status-invalid = Invalid name
batch-rename-status-pending = Loading...
batch-rename-status-missing = No value (skipped)
batch-rename-summary = { $conflicts ->
    [one] {$changed} to rename, {$conflicts} conflict
   *[other] {$changed} to rename, {$conflicts} conflicts
}
batch-rename-summary-with-skipped = { $conflicts ->
    [one] {$changed} to rename, {$skipped} skipped, {$conflicts} conflict
   *[other] {$changed} to rename, {$skipped} skipped, {$conflicts} conflicts
}
batch-rename-summary-loading = Loading...
batch-rename-invalid-date-format = Invalid date format: {$format}
batch-rename-invalid-token = Invalid token: {$token}
batch-rename-insert-metadata = Macros(&M)...
# Button on the Name row. Uses a different access key from the Replace row's (&M).
batch-rename-insert-metadata-name = Macros(&N)...
batch-rename-token-name = Original name
batch-rename-token-name-part = Part of original name (chars 1-8)
batch-rename-token-ext = Extension
batch-rename-token-counter = Counter
batch-rename-token-counter-hex = Counter (hex)
batch-rename-token-taken = Date taken
batch-rename-token-taken-ymdhm = Date taken (Y-M-D_HHMM)
batch-rename-token-width = Width
batch-rename-token-height = Height
batch-rename-token-title = Title
batch-rename-token-artist = Artist
batch-rename-token-album = Album
batch-rename-token-pages = Pages
batch-rename-token-created = Date created
batch-rename-token-created-ymd = Date created (Y-M-D)
batch-rename-token-modified = Date modified
batch-rename-token-modified-ymd = Date modified (Y-M-D)
batch-rename-token-parent = Parent folder name
batch-rename-token-grandparent = Grandparent folder name
batch-rename-execute = &Rename
batch-rename-cancel = Cancel
progress-remaining-jobs = {" "}({$count} queued)
progress-operation-verifying = { $operation } (verifying)
# Apply view settings recursively to a subtree (#485, Dolphin ApplyViewPropsJob equivalent)
progress-operation-apply-viewprops = Applying view settings...
apply-viewprops-progress = { $count ->
    [one] Processing {$count} folder...
   *[other] Processing {$count} folders...
}
# Progress while collecting the targets of an unblock (Zone.Identifier removal) job (#1373).
unblock-progress-collecting = Collecting targets... ({$count})
menu-view-apply-viewprops = Apply view settings to all subfolders(&S)
confirm-apply-viewprops-title = Apply view settings to subtree
confirm-apply-viewprops-message = Apply the current view settings (view mode, sorting, columns, hidden files) to every subfolder below this folder? Each subfolder's individual settings will be overwritten.
# Unblock confirmation, shown only when the selection contains folders (#1373)
confirm-unblock-title = Unblock
confirm-unblock-message = Remove the Mark of the Web (Zone.Identifier) from {$count} selected item(s)? Folders are processed recursively: every file and subfolder inside them will be unblocked too (junctions and symbolic links are not followed).
confirm-edit-many-title = Edit multiple files
confirm-edit-many-message = { $count ->
    [one] Open { $count } file in the editor?
   *[other] Open { $count } files in the editor?
}
confirm-remote-edit-upload-title = Upload changes
confirm-remote-edit-upload-message = Upload the changes to "{ $name }" to { $location }, overwriting it?
confirm-remote-edit-upload-message-here = Upload the changes to "{ $name }" to its original location, overwriting it?
confirm-user-command-many-title = Run the command repeatedly
confirm-user-command-many-message = { $count ->
    [one] Start { $count } process?
   *[other] Start { $count } processes?
}

# Discard this folder's own view settings and fall back to the defaults (#1492, the inverse of the bulk apply)
menu-view-reset-props = Reset view settings for this folder(&D)
toast-view-props-reset = View settings for this folder were reset to the defaults
toast-view-props-none = This folder has no view settings of its own
toast-view-props-reset-failed = Could not reset the view settings (the configuration could not be saved)

# Errors and generic labels
error-title-with-op = {$opname} - Error
op-unknown = Operation({$op_type})
error-dialog-show-failed = Failed to show dialog: {$message}
error-property-change-title = Property Change Error
error-failed-to-create = Failed to create {$name}: {$message}
error-get-module-handle-failed = GetModuleHandleW failed: {$message}
error-load-cursor-failed = LoadCursorW failed: {$message}
error-load-icon-failed = LoadIconW failed: {$message}
error-create-window-failed = CreateWindowExW failed: {$message}
label-ok-button = OK button
label-cancel-button = Cancel button
label-edit-control = Edit control
label-datetime-picker = DateTimePicker
label-checkbox = Checkbox

# Status bar search
status-search = Search: {$query}
# Search-only operations (#2293): match mode toggle / marked-only toggle change the status
# text while the search continues.
status-search-tagged = Search [{$tags}]: {$query}
status-search-tag-substring = substring
status-search-tag-marked = marked only
# Joins the tags above. The quoted literal keeps the trailing space (Fluent trims bare values).
status-search-tag-separator = {", "}

# File size display for directories
file-size-dir = <DIR>

# List View Columns
label-col-name = Name
label-col-size = Size
label-col-type = Type
label-col-modified = Modified
label-col-created = Created
label-col-status = Status
label-col-zone = Zone
label-col-tags = Tags
label-col-date-taken = Date taken
label-col-dimensions = Dimensions
label-col-title = Title
label-col-artist = Artist
label-col-album = Album
label-col-pages = Pages
label-col-location = Location

# Cloud sync status values (System.StorageProviderState)
sync-status-online-only = Available when online
sync-status-available = Available on this device
sync-status-always-available = Always available on this device
sync-status-pending = Sync pending
sync-status-excluded = Excluded (not syncing)

# Zone.Identifier (Mark of the Web) security zones (#1373)
zone-local-machine = Local computer
zone-intranet = Local intranet
zone-trusted = Trusted sites
zone-internet = Internet
zone-restricted = Restricted sites
zone-unknown = Unknown zone

# Mouse gesture trail tip (#1436). Label for the assigned command, and the value when nothing is assigned.
gesture-tip-command = Command
gesture-tip-unassigned = (Not assigned)

# Item state overlays (#479). Info-tip heading and the meaning of one badge.
overlay-tip-label = State
overlay-state-modified = Modified
overlay-state-added = Added
overlay-state-removed = Removed
overlay-state-conflict = Conflict
overlay-state-untracked = Untracked

# New internal errors
error-serialize-failed = Failed to serialize data.
error-mutex-poison-history = History shared data (Mutex) is poisoned.
error-mutex-poison-registered = Bookmark shared data (Mutex) is poisoned.

# Single-instance IPC forward failure dialog (#487)
ipc-forward-failed-title = NextFiler
ipc-forward-failed-message = Could not send the request to the running NextFiler instance.

# #3418: window title when the user data folder is overridden (shows the folder).
window-title-separate-user-data = { $app } — user data: { $path }
# #3418: a second launch of the same executable folder on another user data folder stops.
exe-folder-in-use-message = Another NextFiler started from this folder is already running with a different user data folder. Close it first, or start this one from a copy of NextFiler in another folder.

# SharePoint login error dialogs
error-sp-login-title = SharePoint Sign-in Error

# OneDrive login error dialogs
error-odp-login-title = OneDrive Personal Sign-in Error

# OneDrive Personal status bar
status-odp-connected = OneDrive (Personal): {$user}
status-odp-connected-anonymous = OneDrive (Personal): Connected

# Google Drive login error dialogs
error-gd-login-title = Google Drive Sign-in Error

# Google Drive status bar
status-gd-connected = Google Drive: {$user}
status-gd-connected-anonymous = Google Drive: Connected

# Dropbox login error dialogs
error-dropbox-login-title = Dropbox Sign-in Error

# Dropbox status bar
status-dropbox-connected = Dropbox: {$user}
status-dropbox-connected-anonymous = Dropbox: Connected

# Box login error dialogs
error-box-login-title = Box Sign-in Error
error-pcloud-login-title = pCloud Sign-in Error

# Box status bar
status-box-connected = Box: {$user}
status-box-connected-anonymous = Box: Connected

# pCloud status bar
status-pcloud-connected = pCloud: {$user}
status-pcloud-connected-anonymous = pCloud: Connected

# SMB Connect Dialog
menu-smb-connect = Connect to SMB Share(&S)...
smb-connect-dialog-title = Connect to SMB Share
smb-connect-dialog-server = Server:
smb-connect-dialog-share = Share:
smb-connect-dialog-use-credentials = Specify credentials
smb-connect-dialog-username = Username:
smb-connect-dialog-password = Password:
smb-connect-dialog-domain = Domain:
smb-connect-dialog-save-credentials = Save credentials
smb-connect-dialog-connect = Connect
smb-connect-dialog-error-empty-server = Please enter a server name
smb-connect-dialog-error-empty-share = Please enter a share name
smb-connect-dialog-error-empty-username = Please enter a username
smb-connect-dialog-error-empty-password = Please enter a password
smb-connect-dialog-error-connect-failed = Failed to connect: { $message }

# SFTP Connect Dialog
sftp-connect-dialog-title = Connect to SFTP Server
sftp-connect-dialog-host = Host:
sftp-connect-dialog-port = Port:
sftp-connect-dialog-user = Username:
sftp-connect-dialog-auth-method = Authentication:
sftp-connect-dialog-auth-password = Password
sftp-connect-dialog-auth-key = Private key file
sftp-connect-dialog-auth-agent = SSH agent
sftp-connect-dialog-password = Password:
sftp-connect-dialog-key-file = Private key:
sftp-connect-dialog-passphrase = Passphrase:
sftp-connect-dialog-save-credentials = Save credentials
sftp-connect-dialog-connect = Connect
sftp-connect-dialog-error-empty-host = Please enter a host name
sftp-connect-dialog-error-invalid-port = Please enter a valid port number (1-65535)
sftp-connect-dialog-error-empty-user = Please enter a username
sftp-connect-dialog-error-empty-password = Please enter a password
sftp-connect-dialog-error-empty-key = Please select a private key file
menu-sftp-connect = Connect to SFTP Server(&F)...
sftp-tofu-title = Verify SFTP Host Key
sftp-tofu-unknown-host = The authenticity of host '{ $host }' cannot be established.
    Key fingerprint: { $fingerprint }
    Are you sure you want to continue connecting?
sftp-tofu-mismatch = WARNING: The host key for '{ $host }' has changed!
    This could indicate a man-in-the-middle attack.
    Stored:    { $stored }
    Presented: { $fingerprint }
    Do you want to trust the new key and continue?
# Appended to an "unknown host / certificate" prompt (SFTP, FTPS, WebDAV) while the saved trust
# records could not be read, or a set-aside copy of unreadable records still exists (#2875).
tofu-trust-store-preserved = Note: saved trust records could not be read and were set aside. A server recorded only there is treated as new, so if you trusted this server before, a changed key cannot be detected.
    Set-aside file: { $path }
    This note stays until that file is deleted.
tofu-trust-store-not-writable = Note: the saved trust records could not be read, so every server is treated as new in this session. If you trusted this server before, a changed key cannot be detected.
    The file was left untouched, and trusting this server will not be saved this session.
tofu-host-key-not-saved = The host key could not be saved: { $message }

    It is trusted for this session only. After NextFiler restarts, you will be asked to verify it again.
tofu-cert-not-saved = The certificate could not be saved: { $message }

    It is trusted for this session only. After NextFiler restarts, you will be asked to verify it again.
tofu-cert-accepted-by-windows-not-saved = The certificate could not be recorded: { $message }

    Windows verifies this certificate, so you can still connect without a record. This fingerprint is kept for this session only and is not used for comparison after NextFiler restarts.
tofu-cert-self-signed = self-signed
tofu-cert-name-unknown = (unknown)
sftp-connect-error-title = SFTP Connection Error
sftp-connect-error-failed = Failed to connect: { $message }

# WebDAV Connect Dialog
webdav-connect-dialog-title = Connect to WebDAV Server
webdav-connect-dialog-host = Host:
webdav-connect-dialog-port = Port:
webdav-connect-dialog-path = Base path:
webdav-connect-dialog-user = Username:
webdav-connect-dialog-password = Password:
webdav-connect-dialog-anonymous = Connect without credentials
webdav-connect-dialog-use-tls = Use HTTPS (recommended)
webdav-connect-dialog-plain-warning = ⚠ Plain HTTP is not encrypted
webdav-connect-dialog-save-credentials = Save credentials
webdav-connect-dialog-connect = Connect
webdav-connect-dialog-error-empty-host = Please enter a host name
webdav-connect-dialog-error-invalid-port = Please enter a valid port number (1-65535)
webdav-connect-dialog-error-empty-user = Please enter a username (or connect without credentials)
webdav-connect-dialog-error-empty-password = Please enter a password
menu-webdav-connect = Connect to WebDAV Server(&W)...
webdav-tofu-title = Verify WebDAV Server Certificate
webdav-tofu-unknown-cert = Windows cannot verify the certificate for server '{ $host }' for this host name, and it is not yet trusted.
    Subject: { $subject }
    Issuer: { $issuer }
    Certificate fingerprint: { $fingerprint }
    Do you want to trust this certificate and continue connecting?
webdav-tofu-mismatch = WARNING: The certificate for server '{ $host }' has changed!
    This could indicate a man-in-the-middle attack. Windows cannot verify the new certificate for this host name.
    Subject: { $subject }
    Issuer: { $issuer }
    Stored:    { $stored }
    Presented: { $fingerprint }
    Do you want to trust the new certificate and continue?
webdav-connect-error-title = WebDAV Connection Error
webdav-connect-error-failed = Failed to connect: { $message }

# FTP / FTPS Connect Dialog
ftp-connect-dialog-title = Connect to FTP Server
ftp-connect-dialog-host = Host:
ftp-connect-dialog-port = Port:
ftp-connect-dialog-user = Username:
ftp-connect-dialog-password = Password:
ftp-connect-dialog-anonymous = Anonymous connection
ftp-connect-dialog-use-tls = Use FTPS (TLS) (recommended)
ftp-connect-dialog-plain-warning = ⚠ Plain FTP is not encrypted
ftp-connect-dialog-save-credentials = Save credentials
ftp-connect-dialog-connect = Connect
ftp-connect-dialog-error-empty-host = Please enter a host name
ftp-connect-dialog-error-invalid-port = Please enter a valid port number (1-65535)
ftp-connect-dialog-error-empty-user = Please enter a username (or select anonymous connection)
ftp-connect-dialog-error-empty-password = Please enter a password
menu-ftp-connect = Connect to FTP Server(&T)...
ftp-tofu-title = Verify FTPS Server Certificate
ftp-tofu-unknown-cert = Windows cannot verify the certificate for server '{ $host }' for this host name, and it is not yet trusted.
    Subject: { $subject }
    Issuer: { $issuer }
    Certificate fingerprint: { $fingerprint }
    Do you want to trust this certificate and continue connecting?
ftp-tofu-mismatch = WARNING: The certificate for server '{ $host }' has changed!
    This could indicate a man-in-the-middle attack. Windows cannot verify the new certificate for this host name.
    Subject: { $subject }
    Issuer: { $issuer }
    Stored:    { $stored }
    Presented: { $fingerprint }
    Do you want to trust the new certificate and continue?
ftp-connect-error-title = FTP Connection Error
ftp-connect-error-failed = Failed to connect: { $message }

# SMB Connections Management Dialog
menu-smb-connections = Manage SMB Connections(&A)...
smb-connections-dialog-title = Manage SMB Shares
smb-connections-dialog-col-server = Server
smb-connections-dialog-col-share = Share
smb-connections-dialog-col-status = Status
smb-connections-dialog-status-connected = Connected
smb-connections-dialog-status-disconnected = Disconnected
smb-connections-dialog-btn-new = New Connection...
smb-connections-dialog-btn-reconnect = Reconnect
smb-connections-dialog-btn-remove = Disconnect && Remove
smb-connections-dialog-error-reconnect-failed = Reconnect failed: { $message }
smb-connections-dialog-error-remove-failed = Failed to remove: { $message }
unc-path-missing-share-title = Invalid Path
unc-path-missing-share = Please include a share name (e.g. \\server\share)
unc-connect-failed = SMB connection failed: { $message }

# Settings Dialog
dialog-settings-title = Settings
settings-apply = Apply
settings-apply-failed = Could not save the settings: {$message}
dialog-settings-category-general = General
dialog-settings-category-language = Language
dialog-settings-category-view = View
dialog-settings-category-filter = Filter
dialog-settings-category-find = Search
dialog-settings-category-movement = Navigation
dialog-settings-category-mark = Marks
dialog-settings-category-jobs = Jobs
dialog-settings-category-external-apps = External apps
dialog-settings-category-customize = Customize
dialog-settings-category-layout = Layout
dialog-settings-category-list = File list
dialog-settings-category-appearance = Appearance
dialog-settings-category-theme = Theme
dialog-settings-category-font = Font
dialog-settings-category-bookmarks = Bookmarks
dialog-settings-category-google-drive = Google Drive
settings-google-drive-description = Register the client_id / client_secret of a Desktop-app OAuth client issued in your own Google Cloud project.
settings-google-drive-client-id-label = client_id
settings-google-drive-client-secret-label = client_secret
settings-google-drive-export-description = Google Docs and friends exist only on Drive, so copying them elsewhere converts them to the format you pick here. CSV / TSV export the first sheet only.
settings-google-drive-export-document-label = Documents
settings-google-drive-export-spreadsheet-label = Spreadsheets
settings-google-drive-export-presentation-label = Presentations
settings-google-drive-export-drawing-label = Drawings
dialog-settings-category-box = Box
settings-box-description = Register the client_id / client_secret of an OAuth 2.0 app created in your own Box Developer Console. Add http://localhost:48485 as a redirect URI (the port must match exactly).
settings-box-client-id-label = client_id
settings-box-client-secret-label = client_secret
dialog-settings-category-cloud = Network
dialog-settings-category-cloud-general = Services
settings-cloud-description = Enable or disable each cloud service. Disabled services are hidden from the tree in the left pane.
settings-language-label = Language
# The name of this catalog's language in that language, listed by the Language panel. Keep it on one
# line: `i18n::self_name` reads the line without parsing the catalog.
language-self-name = English
settings-display-dual-pane = Dual Pane
settings-display-tree-view = Tree View
settings-display-tree-sections = Sections shown in the folder tree
settings-display-toolbar = Show the toolbar
settings-display-status-bar = Show the status bar
settings-display-dim-inactive-pane = Dim the inactive pane
settings-display-alternating-rows = Shade every other row in the details view
settings-display-natural-sort = Compare numbers in file names numerically (natural order)
settings-display-filter-clear-on-go-up = Go Up clears the quick filter first
settings-display-auto-fit-columns = Always size all columns in Details view to fit their contents
settings-display-auto-hide-columns = Hide lower-priority columns automatically when the pane is too narrow
settings-display-preview-advance-across-folders = Continue the preview into the next folder
settings-display-preview-slideshow-interval = Slideshow interval in seconds (default { $default }; blank uses the default)
dialog-settings-category-preview = Preview
settings-preview-excludes-desc = Patterns for files that are not loaded automatically when selected (one per line). "\\*" is everything on the network, "L:\*" a whole drive, "*.pdf" every file with that extension. A pattern with a separator or ":" matches a location; otherwise it matches a name.
dialog-settings-category-editor = Editor
settings-editor-description = Choose the editor that the E key opens files with. Leave it empty to follow the Windows file association (the edit verb). You can add arguments after the executable path (the path of the file to open is appended automatically).
settings-editor-command-label = Editor
settings-editor-browse = Browse...
settings-editor-browse-title = Select an editor
settings-editor-multiple-label = What to do when several items are checked (passing them together requires an explicit editor)
settings-editor-multiple-focused = Open only the item under the cursor
settings-editor-multiple-together = Open everything checked in one launch
settings-editor-multiple-separate = Open everything checked, one launch each
settings-editor-threshold-label = Ask for confirmation from this many files (default { $default }; 0 never asks)
dialog-settings-category-open = Open with
settings-open-description = Choose the application used when you open a file with Enter, a double-click, or the X key, per file name pattern. Windows file associations are left untouched: a rule here only applies when it matches. Arguments may follow the executable path (the path of the file to open is appended automatically).
settings-open-rules-label = Per-name rules (checked from the top; the first matching row wins, a row with two or more applications asks which one to use, and anything unmatched opens with the Windows file association)
dialog-settings-category-viewer = Viewer
settings-viewer-description = Register the view-only application that the V key opens the selected file with. Arguments may follow the executable path (the path of the file to open is appended automatically).
settings-viewer-rules-label = Per-extension rules (checked from the top; the first matching row wins, and a row with two or more applications asks which one to use)
settings-viewer-rules-unset = (not set)
settings-viewer-command-label = Viewer application when nothing matches
settings-viewer-browse = Browse...
settings-viewer-browse-title = Select a viewer application
dialog-settings-category-diff = Diff tool
settings-diff-description = Choose the external tool that "Compare with diff tool" passes two files (or folders) to. You can add arguments after the executable path (the two paths to compare are appended automatically, left then right).
settings-diff-command = Diff tool command
settings-diff-browse = Browse...
settings-diff-browse-title = Select a diff tool
settings-diff-hint = When empty, WinMerge is detected automatically.
settings-diff-detected = Detected: { $path }
settings-diff-not-detected = Detected: not found
settings-executable-browse-filter-exe = Executables
settings-executable-browse-filter-all = All files
dialog-settings-category-user-commands = User commands
settings-user-commands-description = Register external commands listed by the user command launcher. The order here is the order in the launcher. They can also appear on right-click menus.
settings-user-commands-threshold-label = Ask for confirmation from this many launches (default { $default }; 0 never asks)
settings-user-commands-btn-add = Add...
settings-user-commands-btn-edit = Edit...
settings-user-commands-unnamed = (unnamed)
dialog-settings-category-keybindings = Key bindings
dialog-settings-category-advanced = Advanced
dialog-settings-category-config-list = All Settings
settings-keybindings-filter = Filter:
settings-keybindings-col-command = Command
settings-keybindings-col-keys = Keys
settings-keybindings-col-default = Default
settings-keybindings-keys-of = Keys for "{ $name }"
settings-keybindings-btn-add = Add...
settings-keybindings-btn-remove = Remove
settings-keybindings-btn-reset = Reset
settings-keybindings-btn-reset-all = Reset all
settings-keybindings-note = Changes take effect as soon as you click OK. No restart needed.
settings-keybindings-scope-list = (list only)
settings-keybindings-scope-tree = (tree only)
dialog-settings-category-command-bar = Command bar
settings-command-bar-filter = Search:
settings-command-bar-btn-add-primary = Add to bar
settings-command-bar-btn-add-overflow = Add to "…" menu
settings-command-bar-layout = Order (below the divider: "…" menu):
settings-command-bar-btn-up = Move up
settings-command-bar-btn-down = Move down
settings-command-bar-btn-remove = Remove
settings-command-bar-btn-separator = Insert separator
settings-command-bar-btn-reset = Reset to default
settings-command-bar-note = Changes take effect as soon as you click OK. No restart needed.
settings-command-bar-boundary-row = ▼ Below this: "…" menu ▼
settings-command-bar-separator-row = ──── Separator ────
settings-config-list-filter = Filter:
settings-config-list-col-key = Key
settings-config-list-col-value = Value
settings-config-list-col-state = State
settings-config-list-btn-apply = Set
settings-config-list-btn-reset = Reset to default
settings-config-list-btn-open = Open panel
settings-config-list-state-default = Default
settings-config-list-state-set = Set
settings-config-list-state-edited = Edited
settings-config-list-default = (default: { $value })
settings-config-list-unset = (not set)
settings-config-list-count = { $count ->
    [one] { $count } item
   *[other] { $count } items
}
settings-config-list-kind-bool = Type: boolean (true / false)
settings-config-list-kind-int = Type: integer ({ $min } to { $max })
settings-config-list-kind-str = Type: string
settings-config-list-kind-enum = Choices: { $values }
settings-config-list-kind-literal = Type: TOML value (e.g. ["a", "b"])
settings-config-list-kind-table = Type: array of tables
settings-config-list-hint-owner = This key is edited in the "{ $category }" panel.
settings-config-list-hint-table = This key is edited on its own screen.
settings-config-list-reject-number = Enter a whole number.
settings-config-list-reject-range = Enter a value from { $min } to { $max }.
settings-config-list-reject-candidate = Not one of the choices.
settings-config-list-reject-read-only = This key cannot be edited here.
settings-config-list-reject-literal = Not a valid TOML value: { $reason }
settings-config-list-reject-invalid = This value was not accepted: { $reason }
settings-config-list-reject-dropped = The value was discarded while the settings were read back.
settings-config-list-reject-ignored = This value is not valid and falls back to the default behavior.
keybinding-edit-title = Assign a key
keybinding-edit-command = Command: { $name }
keybinding-edit-first = First key:
keybinding-edit-second = Second key (optional):
keybinding-edit-clear = Clear
keybinding-edit-scope = Applies in:
keybinding-scope-both = Both the list and the tree
keybinding-scope-list-only = The list only
keybinding-scope-tree-only = The tree only
keybinding-scope-list-intrinsic = The list (list-only command)
keybinding-scope-tree-intrinsic = The tree (tree-only command)
keybinding-edit-prompt = Press the key to assign. Add a second key to make it a two-key sequence.
keybinding-edit-reserved = This key cannot be assigned. It is reserved for incremental search, input modes, or window commands.
keybinding-edit-escape-second = Esc cannot be the second key. It cancels a two-key sequence.
keybinding-edit-unsupported = This key cannot be assigned.
keybinding-edit-replaces = Currently assigned to { $names }. Click OK to replace it.
keybinding-edit-replaces-item = { $name } ({ $keys })
keybinding-edit-replaces-separator = { ", " }
keybinding-edit-already = This key is already assigned to this command.
keybinding-edit-free = This key is free. Click OK to assign it.
launch-rule-edit-title-add = Add rule
launch-rule-edit-title-edit = Edit rule
launch-rule-edit-label-patterns = File names to match
launch-rule-edit-label-command = Applications to launch (one per line)
launch-rule-edit-browse-title = Select the application for this rule
launch-rule-edit-error-required = Both the file names and the application are required
launch-rule-edit-hint-example = Example: *.log;*.txt
launch-rule-edit-hint-mask = Patterns containing * or ? are masks matched against the whole file name, and semicolons separate several of them.
launch-rule-edit-hint-substring = Without them, patterns match anywhere, semicolons included; m/…/ is a regular expression, same as the quick filter.
launch-rule-edit-hint-multiple = Write one application per line. With two or more, a menu asks which one to open the file with.
user-command-edit-title-add = Add user command
user-command-edit-title-edit = Edit user command
user-command-edit-label-name = Display name
user-command-edit-label-alias = Alias (optional; the English word used in the command palette and key bindings)
user-command-edit-label-program = Executable
user-command-edit-label-steps = Steps (built-in command names, space-separated; instead of a program)
user-command-edit-label-args = Arguments (macros available)
user-command-edit-label-workdir = Working directory (optional)
user-command-edit-label-patterns = Show only for these file names (optional, e.g. *.png;*.jpg)
user-command-edit-label-when = Show only when the items match (optional, e.g. type:image size:<10MB)
user-command-edit-dropped-tokens = These conditions cannot be used to show or hide an external command and will be ignored: { $tokens }. (Conditions that need to read file contents or walk subfolders, conditions that refer to tags, and conditions that set the search scope (in: / exclude:) are not available.) Save anyway?
user-command-edit-unreadable-tokens = The display condition has a value that cannot be read: { $tokens }. Please fix it (e.g. size:<10MB / after:2026-01-01 / type:image)
user-command-edit-label-per-item = Run once per checked item
user-command-edit-label-context-menus = Show on right-click menus (optional)
user-command-scope-item = On an item
user-command-scope-background = On empty space
user-command-scope-tree = On the folder tree
user-command-scope-tab = On a tab
user-command-edit-browse-title = Select an executable
user-command-edit-error-required = Display name is required
user-command-edit-error-program-or-steps = Enter either a program or steps, not both
user-command-edit-error-steps-with-launch-options = Steps cannot be combined with arguments, a working directory or per-item runs
user-command-alias-malformed = Use lowercase letters, digits and hyphens for an alias (e.g. win-merge)
user-command-alias-builtin = That alias is already used by a built-in command
user-command-alias-duplicate = That alias is already used by another user command
user-command-alias-out-of-band = Too many registrations to give this one an alias
user-command-step-unknown = Step "{ $name }" is not a built-in command
user-command-step-not-runnable = Step "{ $name }" cannot be run by name
user-command-edit-macro-legend = Available macros (quoting is automatic):
user-command-macro-full-path = Full path of the focused item
user-command-macro-name = Name of the focused item
user-command-macro-dir = Current folder
user-command-macro-marked = All checked items
user-command-macro-other-pane = Folder in the other pane
user-command-macro-other-full-path = Other pane item (full path)
user-command-macro-other-name = Other pane item name
user-command-macro-other-stem = Other pane item name without extension
user-command-macro-other-marked = All checked items in the other pane
user-command-macro-input = Text entered when run
user-command-macro-app-dir = NextFiler's folder
user-command-edit-macro-legend-env = %NAME% — Environment variable
dialog-settings-category-watch = Auto Update
settings-watch-description = The folder you are viewing is watched, so files created, deleted or renamed by other programs show up on their own. Blank fields keep the defaults. To stop updates for a while, use Pause Auto Update on the View menu (not saved).
settings-watch-debounce-label = Batch changes for (milliseconds; blank for default, { $min }-{ $max })
settings-watch-max-items-label = Stop auto update in folders with at least this many items (blank or 0 for no limit)
settings-watch-excludes-label = Folders to leave unwatched (one per line; * and ? are allowed; a folder and everything under it)
settings-watch-close-tab-label = Close the tab when the folder it shows is gone (off: move to the nearest existing parent folder)
toast-tab-closed-folder-gone = Closed the tab because { $name } is gone
toast-tab-locked = This tab is locked and can't be closed.
toast-tab-move-last = Cannot move the last tab of a pane

dialog-settings-category-navigation = Cursor
settings-navigation-wrap-cursor = Up / Down at either end of the list wraps to the other end
settings-navigation-side-arrow-go-up = Left in the left pane / Right in the right pane goes to the parent folder
settings-navigation-root-backspace-drives = Backspace at a location with no parent opens the drive list
settings-navigation-blank-dblclick-go-up = Double-click blank space in the list to go to the parent folder
dialog-settings-category-tab = Tabs
settings-tab-new-tab-label = New tabs open at
settings-tab-new-tab-current = Current folder
settings-tab-new-tab-home = Home
settings-tab-new-tab-find-existing = Switch to the existing tab instead of opening a duplicate
settings-tab-new-tab-position-label = New tabs are added
settings-tab-new-tab-position-end = At the end (default)
settings-tab-new-tab-position-adjacent = Next to the active tab
settings-tab-close-focus-label = Tab to activate after closing a tab
settings-tab-close-focus-right = The tab on the right (default)
settings-tab-close-focus-left = The tab on the left
settings-tab-close-focus-first = The first tab
settings-tab-close-focus-last = The last tab
settings-tab-close-focus-recent = The most recently active tab
settings-tab-remember-drive-dirs = When switching drives, return to the folder last open on that drive

dialog-settings-category-startup = Startup
settings-startup-label = Where to open on startup
settings-startup-restore = Restore the previous session
settings-startup-folder = Open a fixed folder
settings-startup-home = Open Home
settings-startup-browse = Browse...
settings-startup-register-check = Start NextFiler when I sign in to Windows
settings-startup-tray-check = Close and minimize to the taskbar tray (shows a tray icon)
settings-startup-hotkey-label = Global hotkey to bring NextFiler to the front
settings-startup-hotkey-note = Combine with Ctrl or Alt (Shift alone cannot be registered). Press Backspace to clear. The incremental search modifier + letter (Ctrl+Shift+letter by default) is reserved.
settings-startup-hotkey-invalid-modifier = Ctrl or Alt is required (Shift alone would steal typing from other apps). This will not be registered.
settings-startup-hotkey-invalid-reserved = This combination is reserved (incremental search modifier + letter, Alt+F4, ...). This will not be registered.
settings-startup-hotkey-invalid-key = This key cannot be written to the settings (numpad, symbol keys, ...). This will not be registered.
settings-startup-register-failed = Could not change the startup registration: {$message}
dialog-settings-category-explorer-integration = Explorer integration
settings-explorer-integration-description = Adds "Open with NextFiler" to the menu you get by right-clicking a folder, a drive or the empty area of a folder in File Explorer. Choosing it opens that place in a new NextFiler tab, starting NextFiler if it is not running. It is registered for your user account only and needs no administrator rights. On Windows 11 it is listed under "Show more options". If you move the NextFiler executable, press OK here again to register the new location.
settings-explorer-integration-enabled = Add to the File Explorer context menu
settings-explorer-integration-failed = Could not change the File Explorer context menu registration: {$message}
shell-context-menu-verb = Open with NextFiler

dialog-settings-category-file-operations = File operations
dialog-settings-category-file-operations-acl = Permissions
dialog-settings-category-file-operations-timestamps = Timestamps
dialog-settings-category-file-operations-parallel = Parallel execution
dialog-settings-category-file-operations-verify = Verification
dialog-settings-category-file-operations-attention = Attention
dialog-settings-category-file-operations-virtual-trash = Virtual Trash
settings-file-operations-description = Choose how copying and moving treat access control (NTFS permissions). Both defaults match Windows. Changing a setting rewrites the permissions of the transferred items once the transfer is done. This applies on local drives only (within one drive or between two) — cloud and network locations ignore it. A move to another drive takes the destination folder's permissions unless you choose to keep the source's.
settings-file-operations-copy-acl-label = Permissions on copies and duplicates
settings-file-operations-copy-acl-inherit = Inherit from the destination folder (same as Windows)
settings-file-operations-copy-acl-preserve = Keep the source's permissions
settings-file-operations-move-acl-label = Permissions after a move
settings-file-operations-move-acl-keep = Keep their permissions on the same drive (same as Windows)
settings-file-operations-move-acl-reinherit = Inherit from the destination folder again
settings-file-operations-move-acl-preserve = Keep the source's permissions, also on a move to another drive
settings-file-operations-preserve-dir-timestamps = Keep folder modified dates when copying and moving
settings-file-operations-preserve-dir-timestamps-description = Sets the modified date of each transferred folder back to the source folder's. When off, it becomes the time the contents were written. If you merge into a folder that already exists, that folder's own modified date takes the source's date too. Cloud and remote locations follow this only where they support changing dates.
settings-timestamps-tolerance-label = Modified date tolerance (seconds)
settings-timestamps-tolerance-description = Treats two modified dates as the same when they differ by no more than this many seconds. Leave it blank for 2 seconds; enter 0 to compare exactly. USB sticks (FAT / exFAT) and archives store dates in 2-second steps, and a cloud round trip rounds off the sub-second part, so identical files keep showing up as "newer" without this. It applies to Mark by Folder Comparison, Synchronize Folders, and the "newer" marker in the overwrite prompt — not to the unattended "keep the newer copy" policy.
settings-parallel-check = Run operations on unrelated drives at the same time
settings-parallel-description = When enabled, copies, moves, duplicates, compressions, and extractions whose source and destination are on completely different drives (or different network shares or cloud accounts) run at the same time. Operations that touch the same drive still run one after another, as before. This can be faster between SSDs or over a network, but on a hard disk drive it can be slower because the read/write head has to seek more, so it is off by default. The drive type is never detected automatically.
settings-verify-check = Verify copies after they finish (default)
settings-verify-move-check = Verify moves before deleting the source (default)
settings-verify-description = After a copy finishes, the source and the copy are read back and compared with SHA-256. Any item that does not match appears in the list shown when the operation completes. You can switch this on or off for a single copy in the destination dialog. It takes roughly as long again as reading the files back, so it is off by default. Whether a move is verified is decided by the second check: for a move across drives or clouds, the item is copied, compared, and the source is deleted only for items that match. A move within the same drive does not rewrite the contents, so it is not verified.
settings-attention-flash-check = Flash the taskbar button when the window is not in the foreground
settings-attention-restore-check = Restore the window if it is minimized
settings-attention-description = Draws your attention to the window when all file operations have finished, or when an operation stops partway to wait for your answer, such as an overwrite confirmation or an archive password. The flashing stops when you bring the window to the front. Each window is judged on its own, and a built-in command sequence notifies you once, when its last step has finished. Both options are off by default.
settings-virtual-trash-description = Keeps items you delete from locations without a Recycle Bin (network shares, removable drives, SFTP/FTP, WebDAV, S3 and so on) aside for a while, so that Undo can bring them back. A change applies to deletions from then on.
settings-virtual-trash-days-label = Days to keep
settings-virtual-trash-days-description = Leave empty for the default of { $default } days. 0 turns the virtual trash off, so deleting from a location without a Recycle Bin is permanent as before. The maximum is { $max } days. Items past their time are removed the next time something is set aside.
settings-virtual-trash-max-label = Size limit per deletion (MB)
settings-virtual-trash-max-description = Leave empty for the default of { $default } MB (1 to { $max } MB). A deletion whose total exceeds this stops without deleting anything and points you to Shift+Delete (permanent delete).
dialog-settings-category-confirm-automation = Confirmations
dialog-settings-category-confirm-before = Before acting
dialog-settings-category-unmarked = When unmarked
dialog-settings-category-confirm-unattended = Unattended
settings-confirm-before-description = Chooses which kinds of operation stop and ask before they start.
settings-confirm-before-copy = Ask before a copy starts
settings-confirm-before-move = Ask before a move starts
settings-confirm-before-delete = Ask before deleting to the Recycle Bin
settings-confirm-before-delete-permanent = Ask before deleting permanently (no Recycle Bin)
settings-confirm-before-ask-destination = Ask where to copy or move to (opposite pane preset)
settings-confirm-before-checks-description = The two delete options are on by default; turning one off makes that delete run without asking. Copy and move also ask for drag and drop and for paste, never for undo's restore transfer. Duplicating several items asks only when copy is on.
settings-confirm-before-unmarked-label = When an operation key is pressed with nothing marked
settings-confirm-before-unmarked-operate = Act on the item under the cursor (default)
settings-confirm-before-unmarked-mark = Mark the item under the cursor (do not act)
settings-confirm-before-unmarked-nothing = Do nothing
settings-confirm-before-unmarked-description = Applies to operations that act on the marked items: copy, move, delete, compress, extract. With "Mark the item under the cursor", the first press marks it and a second press runs the operation. Commands that look only at the item under the cursor, and those that act on a tree node, are unchanged.
settings-confirm-automation-description = Chooses whether to ask when an item with the same name is met. The default is the current behaviour: it asks every time.
settings-confirm-automation-unattended-label = Unattended mode (what to do when an item has the same name)
settings-confirm-automation-unattended-off = Ask (default)
settings-confirm-automation-unattended-overwrite = Overwrite without asking
settings-confirm-automation-unattended-skip = Skip without asking
settings-confirm-automation-unattended-keep-both = Keep both without asking
settings-confirm-automation-unattended-newer = Keep the newer one without asking
settings-confirm-automation-unattended-description = Anything other than "Ask" runs copies and moves straight through with the action you picked, without the overwrite confirmation. A folder that already exists at the destination is merged into, so the choice applies to each same-named file. Undo's restore transfer always asks, whatever this is set to. With "Keep both", Windows decides the new name for transfers within this PC, while cloud and remote locations get a "~1" suffix. With "Keep the newer one", items whose modified date is unknown are skipped.
dialog-settings-category-icons = Icons
settings-icons-description = Choose how icons are looked up. Simple icons come from the name's extension and the file attributes alone, so nothing is read from the file itself and network paths never make you wait. In exchange, overlays such as the shortcut arrow are not drawn, and executables show a shared icon instead of the one built into them.
settings-icons-mode-label = Look up icons
settings-icons-mode-normal = Normally (read each item)
settings-icons-mode-network-simple = Simple for network paths only
settings-icons-mode-simple = Always simple
settings-icons-timeout-label = When one lookup takes longer than this, use simple icons for that drive or share from then on (milliseconds; blank or 0 to disable, { $min }-{ $max })
settings-icons-extensions-label = Extensions that always use simple icons (one per line; exe or .exe)
dialog-settings-category-migemo = Incremental search
settings-isearch-match-substring = Match anywhere in the file name (substring match)
settings-migemo-description = Lets incremental search find Japanese file names typed in romaji (kessan finds 決算資料.xlsx). No dictionary is bundled, so point this at a file you obtained separately. Until you do, search matches ASCII letters only.
settings-migemo-enabled = Use migemo
settings-migemo-dict-label = Dictionary file
settings-migemo-browse = Browse...
settings-migemo-browse-title = Select a migemo dictionary file
settings-migemo-browse-filter-all = All files
settings-migemo-status-disabled = Status: no dictionary configured (matching ASCII letters only)
settings-migemo-status-loading = Status: loading the dictionary...
settings-migemo-status-ready = Status: dictionary loaded ({ $count } readings)
settings-migemo-status-failed = Status: could not load the dictionary ({ $reason })
dialog-settings-category-search = Index
settings-search-everything-check = Use Everything for searching local folders
settings-search-everything-status-running = Status: Everything { $version } is running
settings-search-everything-status-missing = Status: Everything is not running. Searches scan folders as before.
settings-search-everything-description = When voidtools Everything is running, searches under a local folder are answered from its index instead of scanning the folder tree, which is much faster on large drives. Results are the same; folders Everything does not index (network drives, excluded folders) and conditions it cannot express (content:, empty:folders, wildcards containing `;` or `[`, m/…/ regular expressions) fall back to scanning automatically.
settings-theme-label = Theme
settings-theme-system = System
settings-theme-light = Light
settings-theme-dark = Dark
# Manual control of render effects (#1421)
settings-theme-effects-label = Render Effects
settings-theme-effects-backdrop = Use translucent backgrounds (Mica and Acrylic)
settings-theme-effects-animations = Use animations
settings-theme-effects-description = Clearing a box paints backgrounds opaque and stops hover fades and the tab spinner. Use it where drawing glitches, or over Remote Desktop. Checked still honours High Contrast and the Windows animation setting.
settings-font-family-label = Font Family
settings-font-size-label = Font Size
settings-bookmarks-btn-add = Add
settings-bookmarks-cascade = Expand as cascading menu
settings-bookmarks-alias = Alias:
settings-bookmarks-alias-title = Alias
settings-bookmarks-alias-invalid = Spaces and \ / : are not allowed, and an alias cannot start with $ or ~ (up to 64 characters). Type /name in the address bar to open it.
settings-bookmarks-alias-duplicate = Another bookmark already uses this alias (case is ignored).
settings-bookmark-show-folder-bar = Show folder bar

# Pattern mark presets (#1487)
dialog-settings-category-mark-presets = Presets
settings-mark-presets-name-label = Name
settings-mark-presets-pattern-label = Pattern
settings-mark-presets-btn-save = Save
settings-mark-presets-hint = Patterns registered here can be recalled from Mark by Preset. Type a name and press Save to add one; an existing name is replaced. The order here is the order in the menu.
settings-mark-presets-syntax = The format is [switches] pattern. -D folders only / -F files only / -U clear marks / -! invert marks / -- end of switches. Write m/…/ for a regular expression (case is ignored; use (?-i) to make it matter).

# Saved filter presets (#1451)
dialog-settings-category-saved-filters = Presets
settings-saved-filters-name-label = Name
settings-saved-filters-query-label = Condition
settings-saved-filters-hint = Conditions registered here can be recalled from Filter by Preset, Search with Saved Filter, and Copy/Move/Delete Filtered. Type a name and press Save to add one; an existing name is replaced. The order here is the order in the list.
settings-saved-filters-syntax = The condition uses the same syntax as instant filter / search (e.g. *.jpg size:>=1MB after:2026-01-01). Whether the format is valid is judged when it is used.

# Always-hidden patterns (#1457)
dialog-settings-category-global-hide = Always Hidden
settings-global-hide-description = Files and folders whose names match these patterns are left out of the list and the tree in every folder. Only whole-name matches count (desktop.ini does not hide xdesktop.ini.bak). To see everything for a while, use "Suspend Always-Hidden Patterns" in the View menu (not saved).
settings-global-hide-patterns-label = Names to always hide (one per line; * and ? are allowed; case is ignored)

# Settings export / import (#1504)
dialog-settings-category-settings-transfer = Backup
settings-transfer-description = Collect your settings (config.toml, file tags and tab sets) into a single zip to carry to another machine or to restore later. Key bindings are part of config.toml. Cloud and connection credentials are not included, because they can only be decrypted on this machine. What gets exported is the saved settings (press OK first to save changes made in this dialog).
settings-transfer-export-button = Export...
settings-transfer-import-button = Import...
settings-transfer-location-label = Settings file location
settings-transfer-export-title = Export Settings
settings-transfer-import-title = Import Settings
settings-transfer-filter-archive = Settings archive (*.zip)
settings-transfer-export-done = Settings exported.
    { $path }
settings-transfer-import-confirm = Your current settings will be replaced with the contents of the selected archive.

    Included: { $files }
    Exported: { $exported } (NextFiler { $version })

    One generation of the previous contents is kept next to them with a .preimport suffix. Continue?
settings-transfer-import-runnable-header = The archive also sets these programs and locations. NextFiler runs or opens them on its own, so import only if you trust where the archive came from:
settings-transfer-runnable-open-rule = Open with
settings-transfer-runnable-viewer = Viewer
settings-transfer-runnable-editor = Editor
settings-transfer-runnable-diff = Diff tool
settings-transfer-runnable-user-command = User command
settings-transfer-runnable-migemo-dictionary = Migemo dictionary (read at startup)
settings-transfer-runnable-network-location = Network location (opened at startup)
settings-transfer-import-runnable-more = …and { $count } more
settings-transfer-import-sign-in-header = The archive also changes the app that cloud sign-in goes to. Signing in afterwards gives that app access to your storage. A Google Drive or Box app listed below signs that service out as soon as the import finishes; the other services switch at the next start and may need you to sign in again. Import only if you trust where the archive came from:
settings-transfer-import-done = Settings imported. They take effect right away, without restarting NextFiler.
settings-transfer-error-title = Export / Import Settings
settings-transfer-error-nothing-to-export = No settings files were found to export.
settings-transfer-error-destination-is-settings = The export destination is a settings file itself. Choose another name (exporting there would overwrite the very settings you are backing up).
    { $path }
settings-transfer-error-unreadable-content = { $file } inside the archive could not be read. Your settings were not changed.
settings-transfer-error-not-archive = The selected file cannot be read as a NextFiler settings archive. Choose a zip produced by Export.
settings-transfer-error-unsupported-format = This archive was exported by a newer version of NextFiler. Update NextFiler to import it.
settings-transfer-error-backup-failed = Import was aborted because the current settings could not be preserved. Nothing was changed.
    { $path }
settings-transfer-error-io = Failed to read or write a file.
    { $path }

# Go to location dialog title
op-goto-title = Go to Location

# Shell virtual folder fallback display names
shell-network = Network
shell-recycle-bin = Recycle Bin

# Tree view node labels
tree-home = Home
tree-section-pinned = Pinned
tree-section-tags = Tags
tree-section-drives = Drives
tree-section-cloud = Cloud Drives
tree-section-synced = Synced folders
tree-section-wsl = WSL
tree-section-devices = Devices
tree-sharepoint = SharePoint
tree-onedrive = OneDrive
tree-google-drive = Google Drive
tree-dropbox = Dropbox
tree-box = Box
tree-pcloud = pCloud
tree-onedrive-personal = OneDrive Personal
tree-onedrive-business = OneDrive Business

# Home page (home://, #681). The Drives / Pinned headings reuse the tree-section-* keys.
home-section-recent = Recent Files
# Shown centred once loading finished and there is not a single card (no pins, empty Recent).
# While still collecting we show placeholder-loading instead (otherwise this lies for seconds).
home-empty = Nothing to show here

# Cloud login confirmation dialog
login-confirm-title = Sign-in Required
login-confirm-message = You are not signed in to { $service }. Would you like to sign in now?

# SharePoint site registration dialog
sharepoint-site-dialog-title = Add SharePoint Site
sharepoint-site-url-label = Site URL:
sharepoint-site-name-label = Name (optional):
sharepoint-site-dialog-error-empty-url = Please enter the SharePoint site URL.

# Cloud connections management dialog
menu-cloud-manage = Manage Cloud Connections(&C)...
cloud-connections-dialog-title = Manage Cloud Storage Connections
cloud-connections-col-service = Service
cloud-connections-col-label = Name
cloud-connections-col-path = Path / URL
cloud-connections-btn-add = Add
cloud-connections-btn-edit = Edit
cloud-connections-btn-delete = Delete
cloud-connection-edit-title-add = Add Connection
cloud-connection-edit-title-edit = Edit Connection
cloud-connection-edit-label-url = URL:
cloud-connection-edit-label-name = Display Name (optional):
cloud-connections-service-sharepoint = SharePoint
cloud-connections-service-onedrive = OneDrive
cloud-connections-service-google-drive = Google Drive
cloud-connections-service-dropbox = Dropbox
cloud-connections-service-box = Box
cloud-connections-service-other = Other
cloud-connection-edit-error-invalid-url = The URL is not recognized as a cloud storage location. Enter a SharePoint, OneDrive or Dropbox URL, or a gdrive://, box:// or pcloud:// path. A folder you can open in NextFiler can also be added with Toggle Bookmark.
cloud-connection-edit-error-empty-url = Please enter a URL.
cloud-connection-edit-error-duplicate = This location is already a bookmark.

# Connections management dialog (SFTP / FTP / WebDAV / S3, #1329)
menu-connection-manage = Manage Connections(&N)...
connections-dialog-title = Manage Connections
connections-col-protocol = Protocol
connections-col-endpoint = Endpoint
connections-col-status = Status
connections-status-connected = Connected
connections-status-disconnected = Not connected
connections-btn-new = New
connections-btn-edit = Edit
connections-btn-disconnect = Disconnect
connections-btn-forget = Delete
connections-new-sftp = SFTP...
connections-new-ftp = FTP / FTPS...
connections-new-webdav = WebDAV...
connections-new-s3 = S3 / S3-compatible...
connections-new-seafile = Seafile...
connections-new-mega = MEGA...
connections-forget-confirm-title = Delete Saved Connection
connections-forget-confirm-message = Delete "{$endpoint}". Its connection settings, saved credentials, and trusted host key / server certificate record will all be removed. This cannot be undone. Delete it?
connections-error-forget-failed = Could not delete the saved connection: {$message}

# Folder synchronization (#940)
progress-operation-sync-scan = Scanning for differences...
progress-operation-sync-apply = Synchronizing folders...
sync-scan-progress = Found {$count} difference(s)...
toast-sync-needs-dual = Folder sync requires the dual-pane view
toast-sync-synthetic-view = Only real folders can be synchronized
toast-sync-shell-location = Shell locations can't be synchronized
toast-sync-target-not-writable = Can't synchronize because the target can't be written to
toast-sync-no-differences = No differences found
toast-sync-overlapping = The source and target are the same folder, or one is inside the other
sync-preview-title = Synchronize Folders
sync-preview-paths = {$source}  →  {$target}
sync-preview-mode = Mode:
sync-preview-mode-update = Update (new and missing only)
sync-preview-mode-mirror = Mirror (make right match left)
sync-preview-col-action = Action
sync-preview-col-path = Path
sync-preview-col-size = Size
sync-preview-col-reason = Reason
sync-preview-op-copy = → Copy
sync-preview-op-overwrite = → Overwrite
sync-preview-op-copy-back = ← Copy
sync-preview-op-overwrite-back = ← Overwrite
sync-preview-op-delete = Delete
sync-preview-op-none = (nothing)
# A row whose right item a mirror would delete (right-only, #3072) or overwrite (#3088), but which cannot go to the Recycle Bin (a path of 260+ characters, a name the shell cannot address); it is kept instead.
sync-preview-op-keep-untrashable = Keep (no Recycle Bin)
# Mark for rows whose action was changed from the default per row (#1383).
sync-preview-manual-mark = {" "}*
sync-preview-reason-source-only = Left only
sync-preview-reason-target-only = Right only
sync-preview-reason-content = Content differs
sync-preview-reason-size = Size differs
sync-preview-reason-source-newer = Left is newer
sync-preview-reason-target-newer = Right is newer
sync-preview-reason-same = Same
sync-preview-options = Compare:
sync-preview-opt-ignore-date = &Ignore dates
sync-preview-opt-content = Compare &content (rescans)
sync-preview-row-forward = → &To right
sync-preview-row-reverse = ← To &left
sync-preview-row-skip = E&xclude
sync-preview-row-default = &Default
sync-preview-folder = Folder
sync-preview-summary = {$copies} to copy / {$deletes} to delete
sync-preview-summary-back = {" "}/ {$count} right-to-left
sync-preview-skipped-links = {" "}({$count} link(s) skipped)
sync-preview-unreadable = {" "}/ {$count} folder(s) could not be read and were not scanned
sync-preview-unreadable-files = {" "}/ {$count} file(s) could not be read; content not compared
sync-preview-untrashable = {" "}/ {$count} kept: can't go to the Recycle Bin
# Appended to the summary when a mirror will overwrite files without copying the old versions into the virtual trash, because the virtual trash is off (#3088).
sync-preview-overwrite-no-copy = { $count ->
    [one] {" "}/ { $count } file overwritten without a copy: the virtual trash is off
   *[other] {" "}/ { $count } files overwritten without a copy: the virtual trash is off
}
sync-preview-execute = &Run

# Folder size calculation (#39)
toast-folder-size-no-target = No items selected to measure

# File type summary (#1467). Nothing to count means no dialog: an empty table would only
# ask the user to close it again.
toast-file-type-summary-none = There is nothing to summarize
toast-export-list-none = There is nothing to export
toast-export-list-done = { $count ->
    [one] Exported { $count } item to { $file }
   *[other] Exported { $count } items to { $file }
}
toast-export-list-partial = { $count ->
    [one] Exported { $count } item
   *[other] Exported { $count } items
} to { $file } ({ $unreadable ->
    [one] { $unreadable } folder could not be read; its contents are not included
   *[other] { $unreadable } folders could not be read; their contents are not included
})

# File verification (#643; signatures in #1240)
progress-operation-hash-files = Verifying files...
progress-operation-fetch-for-diff = Fetching files for the diff tool...
progress-operation-fetch-for-edit = Fetching a file for editing...
progress-operation-fetch-for-open = Fetching the file to open...
progress-operation-write-back = Uploading the edited file...
toast-file-verify-no-files = No files selected to verify (folders are not supported)
file-verify-title = Verify Files
op-create-checksum-title = Create checksum file
op-verify-checksum-title = Verify with checksum file
op-analyze-text-title = Detect text encoding
op-convert-text-title = Convert text encoding
op-rotate-images-title = Rotate Images
file-verify-col-file = File
# The list mixes hash values and digital signatures, so the columns get neutral headings.
file-verify-col-item = Item
file-verify-col-value = Value
# The mark shown in the item column for a file that could not be read. Punctuation differs by
# language, so it lives in the catalog rather than in code (same reason as acc-detail-separator).
file-verify-no-algorithm = {"—"}
file-verify-error = Could not compute: {$message}
file-verify-summary = Computed hashes for {$files} file(s)
file-verify-summary-failed = {" "}/ {$count} could not be read
# Signature tally (#1240). "Needs review" also covers signatures that could not be judged.
file-verify-summary-signature-trusted = {" "}/ {$count} signature(s) valid
file-verify-summary-signature-problem = {" "}/ {$count} signature(s) need review
file-verify-summary-signature-unsigned = {" "}/ {$count} unsigned
# Shown when signatures were not checked at all -- silence would read as "no signature".
file-verify-summary-signature-skipped = {" "}/ Signatures are only checked for local files
# List item labels (#1240)
file-verify-item-signature = Digital signature
file-verify-item-signature-kind = Signature type
file-verify-item-signer = Signed by
file-verify-item-issuer = Issued by
file-verify-item-timestamp = Timestamp
# Trust verdicts (#1240). Not collapsed into valid/invalid -- each calls for a different response.
file-verify-signature-trusted = ✓ Valid
file-verify-signature-none = Not signed
file-verify-signature-not-applicable = This format cannot carry a signature
file-verify-signature-malformed = ✗ The signature cannot be read
file-verify-signature-bad-digest = ✗ The file was modified after it was signed
file-verify-signature-untrusted-root = ✗ The root certificate is not trusted
file-verify-signature-distrusted = ✗ Explicitly set as not trusted
file-verify-signature-expired = ✗ The certificate has expired
file-verify-signature-revoked = ✗ The certificate has been revoked
file-verify-signature-revocation-unknown = ✗ Could not determine whether the certificate was revoked
file-verify-signature-not-trusted = ✗ Not trusted
file-verify-signature-unknown = ✗ Could not verify ({$code})
file-verify-signature-error = Could not verify: {$message}
# A catalog signature does not travel with the file: copy it elsewhere and it becomes unsigned.
file-verify-signature-catalog = Catalog signature (not embedded in the file itself)
# The file was replaced while it was being checked, so the hash and the signature may describe
# different content. Neither result is reported.
file-verify-changed-during-check = The file changed while it was being checked, so the result is inconclusive
# The identity itself could not be read. Treated the same way, but for a different reason -- the
# file did not necessarily change; we simply could not confirm that it did not.
file-verify-identity-unknown = Could not confirm that the file stayed unchanged while it was being checked
file-verify-expected-label = Expected value:
# Verdict for the pasted value. "Not recognized" and "does not match" mean different things --
# the first is a bad paste, the second is different content. Conflating them would make a
# truncated paste look like tampering.
file-verify-verdict-match = ✓ Matches the {$algorithm} of {$name}
file-verify-verdict-match-multiple = ✓ Matches the {$algorithm} of {$count} selected files
file-verify-verdict-mismatch = ✗ Does not match the {$algorithm} of any selected file
# Shown when some targets could not be checked (unreadable, or the pasted algorithm was not
# computed). Claiming "does not match" would rule out an unverified file being the real match.
file-verify-verdict-mismatch-partial = ✗ Does not match the {$algorithm} of any file that could be checked ({$count} unverified)
file-verify-verdict-unverifiable = No file could be checked ({$count} unverified)
file-verify-verdict-unrecognized = Not a recognizable hash value (MD5 is 32, SHA-1 is 40, SHA-256 is 64 hex digits)
file-verify-copy = &Copy
file-verify-copy-all = Copy &All
# Checksum files (#1391)
progress-operation-create-checksum = Creating checksum file...
progress-operation-verify-checksum = Verifying with checksum file...
progress-operation-analyze-text = Detecting text encoding...
progress-operation-convert-text = Converting text encoding...
progress-operation-rotate-images = Rotating images...
checksum-create-title = Create Checksum File
checksum-create-targets = {$count} file(s)
checksum-create-format-label = Format:
checksum-create-mode-label = Output:
checksum-create-mode-combined = One file for all(&O)
checksum-create-mode-per-file = One file per file(&E)
checksum-create-name-label = File name(&N):
toast-checksum-no-files = No files selected (folders are not included)
toast-checksum-create-unsupported = Checksums can't be created in this folder
toast-checksum-create-link = Links can't be included: {$name}
toast-checksum-verify-unsupported = Cannot verify with a checksum file in this location
toast-checksum-created = Created {$count} checksum file(s)
toast-checksum-sfv-unrepresentable = SFV cannot store names starting with ";"
toast-checksum-sfv-backslash-newline = SFV cannot store names containing "\" or line breaks
toast-checksum-sfv-trailing-space = SFV cannot store names ending with a space
# No format can escape "/"; it is read back as a path separator (#2644).
toast-checksum-slash = Checksum files cannot store names containing "/"
toast-checksum-per-file-unplaceable = Files whose names contain ":" or "\" cannot get one checksum file each
toast-checksum-combined-name-invalid = This output name cannot be used (e.g. "/", "\" or ":")
checksum-verify-title = Verify with Checksum File
checksum-verify-col-status = Result
checksum-verify-col-source = Checksum file
checksum-verify-col-file = File
checksum-verify-col-algorithm = Algorithm
checksum-verify-status-match = ✓ OK
checksum-verify-status-mismatch = ✗ Mismatch
checksum-verify-status-missing = Missing
checksum-verify-status-unreadable = Unreadable: {$message}
checksum-verify-status-unreadable-plain = Unreadable
checksum-verify-status-unresolvable = Cannot resolve location
checksum-verify-status-ambiguous = Several items share this name
checksum-verify-source-read-failed = Cannot read the checksum file: {$message}
checksum-verify-source-too-large = Too large to be a checksum file
checksum-verify-source-no-entries = No readable lines (SHA-256 / SHA-1 / MD5 / SFV are supported)
checksum-verify-summary = OK {$matched}, mismatch {$mismatch}, missing {$missing}, unreadable {$unreadable}
checksum-verify-summary-unresolvable = {", "}unresolved {$count}
checksum-verify-summary-unreadable-lines = {" / "}unreadable lines {$count}
checksum-verify-copy = Copy Results(&C)
text-convert-title = Convert Text Encoding / Line Endings
text-convert-col-name = File
text-convert-col-encoding = Encoding
text-convert-col-eol = Line endings
text-convert-col-sample = Beginning
text-convert-col-status = Status
text-convert-source-label = Source for selected rows(&S):
text-convert-source-detected = As detected
text-convert-target-label = Convert to(&T):
text-convert-eol-label = Line endings(&L):
text-convert-eol-keep = Keep as is
text-convert-eol-none = None
text-convert-eol-mixed = Mixed
text-convert-keep-backup = Keep the original file as .bak(&B)
text-convert-status-convert = Convert
text-convert-status-unchanged = Unchanged
text-convert-status-binary = Skipped (binary)
text-convert-status-undetectable = Skipped (cannot detect)
text-convert-status-too-large = Skipped (too large)
text-convert-status-unreadable = Skipped (cannot read: {$reason})
text-convert-summary = Convert {$convert} - Unchanged {$unchanged} - Skipped {$excluded}
toast-text-convert-unsupported = Cannot convert in this folder
toast-text-convert-no-files = No files to convert
toast-text-converted = { $count ->
    [one] Converted {$count} file
   *[other] Converted {$count} files
}
toast-image-rotate-no-images = No rotatable images (JPEG, PNG, BMP) are selected
toast-image-rotate-unsupported = Images can be rotated only in local folders
toast-image-rotate-link = Links cannot be rotated: {$name}
toast-image-rotated = Rotated {$count} image(s)
toast-image-rotated-reencoded = Re-encoded and rotated {$count} image(s)
toast-image-rotate-skipped-format = {$count} file(s) skipped: unsupported format
confirm-image-reencode-title = Rotate Images
confirm-image-reencode-message = {$count} JPEG image(s) cannot be rotated losslessly because of their dimensions.{"\u000A"}Re-encode and rotate them? The quality drops slightly and this cannot be undone.
toast-text-convert-nothing = No files need conversion
toast-text-convert-backup-kept = Write failed; kept {$name}{ $others ->
    [0] {""}
   *[other] { " " }and {$others} more
}

# Sort into similarly named folders (#1368)
similar-sort-title = Sort into Similarly Named Folders
similar-sort-target-label = Candidates:
similar-sort-target-current = Subfolders of this folder ({$count}): {$place}
similar-sort-target-opposite = Subfolders in the other pane ({$count}): {$place}
similar-sort-op-label = Operation:
similar-sort-op-move = Move
similar-sort-op-copy = Copy
similar-sort-col-name = Name
similar-sort-col-dest = Destination
similar-sort-col-score = Match
similar-sort-no-candidate = (no match)
similar-sort-summary = Sort {$count} item(s) into {$folders} folder(s) ({$none} without a match)
similar-sort-run = Run
toast-similar-sort-tree = Select items in the file list first
toast-similar-sort-unsupported = Cannot sort in this location
toast-similar-sort-no-folders = There are no folders to sort into
toast-similar-sort-no-candidates = No similarly named folders were found

# Duplicate file search (#879)
progress-operation-find-duplicates = Looking for duplicate files...
duplicate-scan-progress = Examined {$count} file(s)...
toast-duplicates-none = No duplicate files were found
# Filtered copy / move and held-filter transfers that ended with nothing to carry (#2577).
toast-transfer-nothing-matched = No files matched the condition
# Filtered delete (#2240). Shown instead of a confirmation when nothing matched.
toast-filtered-delete-none = No files matched the saved filter{ $skipped ->
    [0] {""}
   *[other] { " " }({ $skipped } unreadable folder(s) or link(s) were not checked)
}
duplicate-title = Duplicate Files
duplicate-root = Searched: {$path}
duplicate-root-reference = Copies of {$count} reference file(s) searched in: {$path}
duplicate-reference-marker = (reference){" "}
duplicate-col-group = Set
duplicate-col-name = Name
duplicate-col-location = Location
duplicate-col-size = Size
duplicate-summary = {$groups} set(s) / {$files} duplicate file(s) (keeping one per set frees {$size})
duplicate-summary-reference = {$groups} set(s) / {$files} matching file(s) (deleting the copies and keeping the reference files frees {$size})
# Never hide files that could not be read or were excluded; otherwise the list reads as
# "every duplicate below this folder is here" (same reasoning as sync-preview-unreadable).
duplicate-summary-unreadable-files = {" "}/ {$count} file(s) could not be read
duplicate-summary-unreadable-dirs = {" "}/ {$count} folder(s) could not be read and were not searched
duplicate-summary-skipped-links = {" "}({$count} link(s) excluded)
duplicate-selection-none = Select the files to delete
duplicate-selection = {$count} selected ({$size})
duplicate-select-extras = Select All But &First in Each Set
duplicate-select-non-reference = Select All But &Reference Files
duplicate-clear-selection = Clear Selectio&n
duplicate-delete = &Delete
# Options dialog shown before the search starts (#1466).
duplicate-options-title = Find Duplicate Files
duplicate-options-roots = Search in: {$places}
duplicate-options-reference = Reference: {$names} ({$count})
duplicate-options-search-in = Search in: {$path}
duplicate-options-mode-all = Find &all duplicates
duplicate-options-mode-reference = Find copies of the &selected files
duplicate-options-filter-label = &Filter:
duplicate-options-filter-hint = e.g. *.jpg;*.png size:>1MB after:2024-01-01 - leave empty to include every file
duplicate-options-error-dropped-tokens = These conditions cannot be used to narrow a duplicate search: {$tokens}. (Conditions that need to read file contents or walk subfolders, conditions that refer to tags, and conditions that set the search scope (in: / exclude:) are not available.)
duplicate-options-error-unreadable-tokens = A condition has a value that cannot be read: {$tokens}. Fix it to narrow the duplicate search (e.g. size:<10MB / after:2026-01-01 / type:image)

# Update check (#803)
toast-update-available = Update available: {$version} (click to open)

# Config load failure (#1290)
# Keep this short: toasts are fixed-width and wrap, and past 8 lines the end is ellipsized.
# The failure details (missing field ... etc.) stay in the warn log.
toast-config-load-failed = Config unreadable; using defaults (click to open)

# Taskbar jump list (#799)
jump-list-pinned = Pinned
jump-list-recent = Recent

# Resident mode (#1441): tray menu and hotkey notifications
tray-menu-open = Open
tray-menu-new-window = New Window
tray-menu-exit = Exit
# Keep toasts short (fixed width, wrapped). Details stay in the warn log.
toast-hotkey-register-failed = Cannot register hotkey {$chord} (in use by another app)
toast-hotkey-invalid = Hotkey "{$value}" in settings cannot be used
toast-tray-icon-failed = Tray icon could not be shown (minimize-to-tray stays off)

# Accessible names read by screen readers (#802). None of these are ever drawn on screen; they
# exist only so assistive technology can say which control has focus. The custom-drawn bars and
# views carry them as window text (never painted), and the address bar carries one as a dynamic
# annotation because its window text is the visible path.
acc-name-file-list = File list
acc-name-folder-tree = Folder tree
acc-name-command-bar = Command bar
acc-name-drive-bar = Drives
acc-name-folder-bar = Bookmarks
acc-name-tab-bar = Tabs
# Names of the tab bar's horizontal scroll chevrons (#1257). They only exist while the tabs do
# not fit the bar even at their minimum width.
acc-name-tab-scroll-left = Scroll tabs left
acc-name-tab-scroll-right = Scroll tabs right
# Names of the details pane's tag chip buttons (#2612). The chip itself is named after the tag.
acc-name-info-tag-add = Add tag
acc-name-info-tag-remove = Remove tag {$name}
acc-name-breadcrumb = Path
acc-name-address-bar = Address
acc-name-preview-pane = Preview
# The side pane is named after the tab it shows (#2618); this is the name while Details is shown.
acc-name-info-pane = Details Pane
# Name of the column header band exposed by the UI Automation provider (#1223). The individual
# headings reuse the column labels (label-col-*); this names the band that groups them.
acc-name-column-header = Column headers
# Name of the custom-drawn popup menu itself (#853). Replacing the standard menu drops the name
# the OS used to supply, so it is provided here as the window title.
acc-name-menu = Menu
# Default action reported for a row (Enter / double click).
acc-action-open = Open
# Default actions reported for items on the custom-drawn bars (#1222). Assistive technology reads
# these to say what an item can do, and they double as the entry point for performing it.
acc-action-press = Press
acc-action-switch = Switch
acc-action-navigate = Go to
acc-action-expand = Expand
# Default action for a group header (#1292) that is currently expanded.
acc-action-collapse = Collapse
# The breadcrumb chevrons (#825). Pressing one opens a flyout with that level's subfolders. The
# name carries the segment so it is clear whose subfolders are listed.
acc-name-breadcrumb-chevron = Subfolders of {$name}
# Joins a row's supporting details (type, size, modified) into one spoken phrase. Punctuation
# differs per language, so the separator belongs here rather than in the code.
acc-detail-separator = {","}{" "}
# S3 / S3-compatible storage (#407)
s3-connect-dialog-title = Connect to S3 Storage
s3-connect-dialog-endpoint = Endpoint:
s3-connect-dialog-port = Port:
s3-connect-dialog-region = Region:
s3-connect-dialog-path = Bucket / path:
s3-connect-dialog-access-key = Access key ID:
s3-connect-dialog-secret-key = Secret access key:
s3-connect-dialog-use-tls = Use HTTPS (recommended)
s3-connect-dialog-plain-warning = ⚠ Plain HTTP is not encrypted
s3-connect-dialog-save-credentials = Save credentials
s3-connect-dialog-connect = Connect
s3-connect-dialog-error-empty-endpoint = Please enter an endpoint (for example s3.ap-northeast-1.amazonaws.com)
s3-connect-dialog-error-invalid-port = Please enter a valid port number (1-65535)
s3-connect-dialog-error-empty-access-key = Please enter an access key ID
s3-connect-dialog-error-empty-secret-key = Please enter a secret access key
menu-s3-connect = Connect to S3 Storage(&3)...
s3-connect-error-title = S3 Connection Error
s3-connect-error-failed = Failed to connect: { $message }
# Seafile（#2537）
seafile-connect-dialog-title = Connect to Seafile
seafile-connect-dialog-server = Server:
seafile-connect-dialog-port = Port:
seafile-connect-dialog-username = Username (email):
seafile-connect-dialog-password = Password:
seafile-connect-dialog-otp = 2FA code (optional):
seafile-connect-dialog-use-tls = Use HTTPS (recommended)
seafile-connect-dialog-plain-warning = ⚠ Plain HTTP is not encrypted
seafile-connect-dialog-save-credentials = Save credentials
seafile-connect-dialog-connect = Connect
seafile-connect-dialog-error-empty-server = Please enter a server (for example seafile.example.com)
seafile-connect-dialog-error-invalid-port = Please enter a valid port number (1-65535)
seafile-connect-dialog-error-empty-username = Please enter a username (email address)
seafile-connect-dialog-error-empty-password = Please enter a password
menu-seafile-connect = Connect to Seafile(&E)...
seafile-connect-error-title = Seafile Connection Error
seafile-connect-error-failed = Failed to connect: { $message }
seafile-connect-error-otp-required = This account uses two-factor authentication. Enter the 2FA code and connect again.
mega-connect-dialog-title = Connect to MEGA
mega-connect-dialog-email = Email:
mega-connect-dialog-password = Password:
mega-connect-dialog-otp = 2FA code (optional):
mega-connect-dialog-save-credentials = Stay signed in (save the session)
mega-connect-dialog-connect = Connect
mega-connect-dialog-error-empty-email = Please enter the email address of your MEGA account
mega-connect-dialog-error-empty-password = Please enter a password
menu-mega-connect = Connect to MEGA(&K)...
mega-connect-error-title = MEGA Connection Error
mega-connect-error-failed = Failed to connect: { $message }
mega-connect-error-otp-required = This account uses two-factor authentication. Enter the 2FA code and connect again.
mega-connect-error-rejected = The email address, the password, or the two-factor code is incorrect.
seafile-error-encrypted-library = The encrypted library "{ $name }" cannot be opened (unlocking is not supported)
# List of items a transfer did not deliver (#1904). Copy and move get separate titles
# because for a move "not delivered" also implies the item is still at the source.
transfer-report-title-copy = Items Not Copied
transfer-report-title-copy-verify = Items with copy or verification problems
transfer-report-title-move-verify = Items with move or verification problems
transfer-report-title-move = Items Not Moved
transfer-report-col-name = Name
# The location column shows the parent folder. The list can include descendants, not just
# top-level items, so the name alone does not tell two same-named entries apart.
transfer-report-col-location = Location
transfer-report-col-reason = Reason
transfer-report-reason-skipped = Skipped
transfer-report-reason-failed = Failed
# "We cannot tell whether it was delivered." Kept separate from Skipped, which is definite.
transfer-report-reason-unknown = Unknown
# Stopped by another item's failure in the same folder before this one was tried (#2632).
transfer-report-reason-not-attempted = Not attempted
transfer-report-reason-verify-mismatch = Verification mismatch
transfer-report-reason-verify-unreadable = Could not verify
transfer-report-reason-not-verified = Not verified (server-side copy)
transfer-report-reason-verify-mismatch-move = Verification mismatch (source kept)
transfer-report-reason-verify-unreadable-move = Could not verify (source kept)
transfer-report-reason-not-verified-move = Not verified (source kept)
transfer-report-summary = { $count } item(s) were not transferred. Check the ones you want to retry.
transfer-report-summary-verify = { $count } item(s) had problems. Check the ones you want to retry.
transfer-report-summary-verify-move = { $count } item(s) had problems. Their sources were kept (a problem in one file inside a folder keeps the whole folder). Check the ones you want to retry.
transfer-report-retry = &Retry
# Reason for items dropped before, or rejected when, handing them to the shell.
transfer-report-detail-not-queued = Could not start the transfer
transfer-report-detail-same-name = Another item in the same transfer has the same name
transfer-report-detail-other-kind = An item of the other kind (a file or a folder) with this name is at the destination
# #3375: the copy engine reported COPYENGINE_E_FILE_TOO_LARGE.
transfer-report-detail-too-large = The file is too large for the destination's file system
# An in-use failure for which Restart Manager could name who holds it (#1348).
transfer-report-detail-in-use = {$reason} (open in: {$apps})

# CSV/TSV export of the listing (#1366).
op-export-list-title = Export File List
progress-operation-export-list = Export file list
op-copy-dir-tree-title = Copy Folder Structure
progress-operation-copy-dir-tree = Copy folder structure
export-list-progress-collecting = Collecting... ({$count})
export-list-col-name = Name
export-list-col-path = Path
export-list-col-extension = Extension
export-list-col-size = Size
export-list-col-modified = Modified
export-list-col-created = Created
export-list-col-attributes = Attributes
export-list-title = Export File List
export-list-target-checked = { $count ->
    [one] Target: { $count } checked item
   *[other] Target: { $count } checked items
}
export-list-target-all = { $count ->
    [one] Target: { $count } item in the list
   *[other] Target: { $count } items in the list
}
export-list-format-label = Format:
export-list-bom = Add a UTF-8 BOM (for opening in Excel)
export-list-columns-label = Columns:
export-list-recursive = Include the contents of subfolders
export-list-recursive-unavailable = Some items in this list cannot be descended into
export-list-recursive-search = Search results cannot include subfolder contents (they would duplicate the matches)
export-list-save-title = Save File List As
export-list-filter-csv = CSV files
export-list-filter-tsv = TSV files

# File type summary (#1467). The breakdown of the current listing (or the checked items).
file-type-summary-title = File Type Summary
file-type-summary-col-kind = Type
file-type-summary-col-group = Group
file-type-summary-col-count = Count
file-type-summary-col-size = Size
file-type-summary-col-share = Share
file-type-summary-kind-folder = Folders
file-type-summary-kind-no-extension = No extension
file-type-summary-selection-only = &Selected items only
file-type-summary-total = { $count } item(s) / { $size } total
# Always note the caveat when folders are present; otherwise the total reads as if their
# contents were counted.
file-type-summary-total-with-folders =
    { $count } item(s) / { $size } total ({ $folders } folder(s) not counted below themselves)
# File type groups (`FileTypeGroup`), shown in the Group column.
file-type-group-executable = Executable
file-type-group-image = Image
file-type-group-audio = Audio
file-type-group-video = Video
file-type-group-document = Document
file-type-group-archive = Archive
file-type-group-folder = Folder

# Notification history (#1411). Look back at the last 50 toasts of this session.
notification-history-title = Notification History
notification-history-col-time = Time
notification-history-col-kind = Kind
notification-history-col-message = Message
notification-history-summary = Showing the { $count } most recent notification(s), newest first.
# An empty history gets its own wording rather than a count of zero, which would not tell
# "nothing has been shown yet" apart from "something is broken".
notification-history-empty = No notifications have been shown yet.

# Operation log (#1449). A record of file operations that survives restarts; search and export it.
operation-log-title = Operation Log
operation-log-search-label = &Search:
operation-log-col-time = Time
operation-log-col-operation = Operation
operation-log-col-origin = Origin
operation-log-col-outcome = Result
operation-log-col-target = Target
operation-log-origin-forward = Normal
operation-log-origin-undo = Undo
operation-log-origin-redo = Redo
# The target of an operation without a summary (deletion and so on): the first item and how many more.
operation-log-target-many = { $first } and { $count } more
operation-log-detail-destination = Destination: { $path }
operation-log-detail-items = Items ({ $count }):
operation-log-detail-truncated = { $count } more item(s) were not recorded (only the first { $limit } items of one operation are kept).
operation-log-summary = Showing { $count } operation(s), newest first.
operation-log-summary-filtered = { $shown } of { $total } operation(s) match.
# An empty log gets its own wording rather than a count of zero (same reason as the notification history).
operation-log-empty = No operations have been recorded yet.
operation-log-no-match = No operations match.
operation-log-export = &Export...
operation-log-export-title = Export Operation Log
operation-log-export-filter = Text files
operation-log-export-done = Exported { $count } operation(s) to { $path }.
operation-log-export-failed = Could not export: { $error }

# Undo history list (#1463). Pick operations in the middle of the history and undo them.
undo-history-title = Undo History
undo-history-col-time = Time
undo-history-col-operation = Operation
undo-history-col-target = Target
undo-history-col-location = Location
undo-history-col-status = Status
undo-history-status-ready = Can undo
undo-history-status-not-reversible = Cannot undo
undo-history-status-blocked = Overlaps a newer operation
# $count is the total, including the first name, unlike op-target-many, where it is the rest (#2980).
undo-history-more = { $first } ({ $count } total)
undo-history-empty = No operations to undo
undo-history-summary-none = Select operations to undo (multiple selection allowed)
undo-history-summary-ready = Undo the { $count } selected operation(s), newest first
undo-history-summary-not-reversible = "{ $operation }" cannot be undone
undo-history-summary-blocked = To undo "{ $operation }", also select the newer operation "{ $by }" that changed the same items
undo-history-summary-blocked-irreversible = "{ $operation }" cannot be undone because the newer operation "{ $by }" cannot be undone
undo-history-button-undo = Undo
# Virtual trash restore window (#2714).
virtual-trash-title = Virtual Trash
virtual-trash-col-time = Deleted
virtual-trash-col-name = Name
virtual-trash-col-location = Original location
virtual-trash-col-status = Status
virtual-trash-status-ready = Restorable
virtual-trash-status-partial = Partly deleted
virtual-trash-status-unresolvable = Location unknown
virtual-trash-status-unreadable = Record unreadable
virtual-trash-empty = The virtual trash is empty
virtual-trash-summary-none = Select items (multiple selection allowed)
virtual-trash-summary-ready = { $count ->
    [one] Restore the { $count } selected item to its original location
   *[other] Restore the { $count } selected items to their original location
}
virtual-trash-summary-partial = { $count ->
    [one] Restore the { $count } selected item.
   *[other] Restore the { $count } selected items.
} Partly deleted folders are merged into the folder left at the original location, and the trash copy is kept
virtual-trash-summary-unrestorable = { $count } of the selected items cannot be restored because their original location is unknown (they can still be permanently deleted)
virtual-trash-button-restore = Restore
virtual-trash-button-discard = Delete
virtual-trash-button-empty = Empty all
virtual-trash-button-open-folder = Open folder
virtual-trash-error-restore-title = Could not restore from the virtual trash: { $names }

# Toast kinds (`ToastKind`), shown in the Kind column.
notification-kind-info = Info
notification-kind-success = Success
notification-kind-warning = Warning
notification-kind-error = Error

# Finish action (#1460). Chosen in the progress dialog; runs once after every file operation job
# in every window has finished, after a countdown that can be canceled.
finish-action-label = When done:
finish-action-none = Do nothing
finish-action-sleep = Sleep
finish-action-hibernate = Hibernate
finish-action-shutdown = Shut down
finish-action-countdown-title = All jobs finished
# "second(s)", not a selector, in both countdown messages: their fit test measures one text
# (ftl_message), which a select expression does not have.
finish-action-countdown =
    All jobs have finished. "{ $action }" will run in { $seconds } second(s).
    Click Cancel to keep using the computer.
finish-action-countdown-paused =
    Paused while a window is waiting for your answer.
    "{ $action }" will run { $seconds } second(s) after it is closed.
finish-action-execute-now = Run now
finish-action-failed = Could not run "{ $action }": { $detail }
finish-action-orphaned = A window was closed while its jobs were still running, so the finish action was canceled (NextFiler can no longer tell when those jobs end).
finish-action-unavailable = The finish action cannot be set because a window was closed while its jobs were still running. Restart NextFiler to use it again.
finish-action-cancelled-window-closed = The window showing the countdown was closed, so "{ $action }" was canceled.

# Job list (#2019). Lists running and queued file operation jobs in submission order and
# cancels the selected one. It is modeless, so it keeps updating while it stays open.
job-list-title = Job List
job-list-col-operation = Operation
job-list-col-target = Target
job-list-col-submitted = Submitted
job-list-col-status = Status
# Finished jobs are removed from the registry (#450) and never appear here. "Canceling" is a
# separate axis from the two states: a canceled job stays queued until the worker picks it up,
# so without it the cancel button would look like it did nothing (#2019).
job-list-status-queued = Queued
job-list-status-running = Running
job-list-status-cancelling = Canceling
job-list-summary = { $count } job(s) running or waiting.
# An empty list gets its own wording rather than a count of zero (same call as the history).
job-list-empty = No jobs are running or waiting.
job-list-cancel-selected = Cancel Job
# The completed section (#2020).
job-list-col-finished = Finished
job-list-col-outcome = Outcome
job-list-completed-header = Completed jobs (last { $count })
job-list-completed-empty = No jobs have completed in this session yet.
job-list-outcome-succeeded = Succeeded
job-list-outcome-incomplete = Incomplete
job-list-outcome-failed = Failed
job-list-outcome-cancelled = Canceled
job-list-detail-unfinished = Items not transferred ({ $count }):
job-list-detail-unfinished-verify = Items with copy or verification problems ({ $count }):
job-list-detail-unfinished-verify-move = Items with move or verification problems ({ $count }):
job-list-detail-more = … and { $count } more
