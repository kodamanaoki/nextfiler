# Changelog

All notable changes to NextFiler are recorded in this file. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the version numbers follow
[Semantic Versioning](https://semver.org/). The numbers in parentheses are the GitHub Issues.

Changes that only touch the developer documentation, the tests or the development workflow are
not listed.

## [Unreleased]

### Fixed

- The menu bar and the status bar are dark in the dark theme. They stayed light when Windows itself
  used the light mode (#3504).

## [0.2.2] - 2026-12-27

### Added

- Details pane
  - It shows where a symbolic link or a junction points and whether the target exists, the other
    names of a hard link (#3373), and the alternate data streams with their sizes (#3374).
  - When the rows do not all fit, they scroll with the wheel, the scroll bar and the arrow and page
    keys, and the tags stay visible at the bottom of the pane (#3382).
- The tooltip of the drive bar shows the file system (NTFS, exFAT, FAT32 and so on) of a local
  drive (#3378).
- A sparse file is sparse again once it has been copied, moved to another drive or duplicated on the
  PC, instead of taking its full size on the disk for good. The transfer itself still needs free
  space for the full size. If the destination cannot hold sparse files, or a file is in use, it
  arrives as an ordinary file (#3377).
- A file of 4 GiB (4,294,967,296 bytes) or more is refused before anything is written when it comes
  out of a cloud, a connection, a phone or an archive and the destination is FAT32, if its size is
  known beforehand. Until now about 4 GiB were written before an error about missing disk space, and
  the partial file could stay; that can still happen to a file whose size is not known, such as a
  Google document that is converted. The list of what was not carried names this reason for a copy
  on the PC as well (#3375).

### Changed

- The mouse wheel scrolls the file list, the folder tree, Home, long menus and a zoomed image by the
  number of lines set in Windows. With the Windows default of 3 lines nothing changes (#3417).
- "Mark same extension" and "Mark same base name" tell upper and lower case apart in a folder that
  does so itself, such as a WSL folder (#3396).
- Dependencies are updated, among them serde_json 1.0.157 and p521 0.14.1, which fix published
  vulnerabilities. No way was found in which NextFiler was affected by them (#3501).

### Fixed

- Copy and move
  - Two items of one copy or move that have the same name at the destination no longer overwrite
    each other. In unattended mode a move could lose one of them without a report. One is carried,
    or both under "Keep both"; the others stay where they were and are listed, and folders of the
    same name are merged where the service allows it (#3388, #3404).
  - With "Overwrite", a folder that meets a file of the same name, or a file that meets a folder, no
    longer deletes the existing item: both stay, and the item is listed or, in a transfer that some
    services carry out themselves, the operation stops there (#3409, #3423). In a transfer that
    WebDAV, Dropbox, Box, Google Drive or pCloud carries out itself, a folder that meets a folder of
    its name is left and listed as well, because the existing one would be deleted (#3423).
  - Items skipped in a transfer that a service carries out itself, usually within one account, are
    in the list of what was not carried (#3420).
- Folders that tell upper and lower case apart, and names that Windows keeps apart
  - Folder sync and folder comparison no longer take two different items for one, which could
    overwrite or delete the wrong one (#3386, #3391), and a sync between two different folders whose
    names differ only in case is no longer refused as the same place (#3397).
  - Undo and Redo handle both of two items whose names differ only in case (#3387), a retry keeps
    the planned name of an item (#3399), and a delete that needs administrator permission for one of
    them no longer tries the other one, which is in use, a second time (#3400).
  - Batch rename finds the real name conflicts and reports no false ones (#3386, #3394), and split,
    join and checksum verification use the right file (#3395).
  - Copying marks to the other pane no longer marks a file with another name (#3392).
- Tags
  - The tag of a file that was skipped, failed, got another name or is gone from the source, for
    example in the Recycle Bin, no longer goes to another file or to a name without a file when its
    folder is copied, moved, duplicated or renamed, or when that is undone or redone (#3403, #3446,
    #3461, #3465, #3466, #3467, #3468, #3471, #3475, #3476). If asking a slow server about the
    tagged files takes a while, the progress is shown (#3484).
  - The files that did arrive get their tags also when their folder was copied only in part, was
    merged into an existing one by a Redo, or when "Keep both" renamed a file inside it (#3429,
    #3444, #3449, #3451).
  - Two items whose names differ only in case keep their own tags in Undo and Redo (#3401).
  - The window no longer freezes after the Undo or Redo of thousands of tagged items that arrived
    under other names than before (#3497).
- Dates
  - A search or filter date with a year out of range, such as `after:26-12-20`, no longer closes the
    app (#3430), and neither does setting or shifting a timestamp to a time before 1601 UTC, which
    is refused. A time that daylight saving time skips is refused as well, instead of becoming the
    current time (#3453).
  - One item with a date out of range no longer makes the listing of an archive, a disc image or a
    cloud folder fail; it is shown without the date (#3415, #3448). Dates in a tar file are read
    from its extended headers as well (#3415).
  - Local files dated before 1970 show their date (#3460). Setting such a date works on the PC, and
    Google Drive and Box are sent the date itself instead of 1970-01-01. A date that a ZIP file
    cannot hold is refused instead of being stored as 1980-01-01. Until now all of them reported
    success (#3457).
  - The timestamp dialog no longer shows a date almost a year off for the first hours of 1601 UTC in
    time zones behind UTC (#3462).
  - An Everything search result whose item has just been moved or deleted no longer shows a wrong
    date (#3407).
- Cloud services
  - A SharePoint sharing link lists all items of a large folder, not only the first page (#3482).
  - A SharePoint library opens and can be searched after the access token has been refused once: the
    token is refreshed, as it already was for the folders in it (#3488).
  - Canceling a job stops the listing of a large cloud folder at the next page (#3474).
  - On SharePoint, OneDrive and Dropbox, the batch rename preview finds existing items whose names
    contain spaces or characters outside ASCII (#3483).
  - When a transfer or another request to a cloud or to Seafile fails because of the network, the
    message and the operation log no longer contain the address of the request, which for some
    transfers works without signing in. They name the cause instead, such as a timeout or a refused
    connection. MEGA already left the address out and is not changed, and neither are the entries
    already in the operation log (#3486).
- The log (`logs\nextfiler.log`) no longer contains sharing links in full. Of a web address, only
  the server name is written; the address of an ordinary folder or file on SharePoint, OneDrive or
  Dropbox keeps its path, without the query. If an address contains a space, the part after it can
  remain, so read the lines before you publish them. Lines that are already in the log are not
  changed (#3487).
- The Details pane follows a file that another program changes, without moving the cursor (#3384).
- Search results keep their columns, sort order and view when they are sorted or refreshed, as long
  as the tab shows them (#3411).
- Small rotations of a high-resolution wheel or a touchpad are no longer lost in the file list, the
  folder tree, Home, long menus and the image preview (#3385).
- After items of a cloud or an archive are copied to the clipboard, a program that reads the
  clipboard without OLE no longer makes the window wait for the file list or a download (#3370).
- Duplicating a file on a WSL share no longer leaves an extra `Zone.Identifier` file under a
  temporary name, and the duplicate keeps the mark of a file from the Internet (#3389).

## [0.2.1] - 2026-12-05

### Changed

- The Devices section of the folder tree is shown only while a phone, camera or other portable
  device is connected (#3323).
- Dependencies are updated, among them sevenz-rust2 0.27, russh 0.66 and the windows crate 0.101
  (#3353, #3354). TLS and SSH now use aws-lc-rs instead of ring for their cryptography, and SFTP
  offers russh's default algorithms (#3353).
- The README and the README in the zip say that SmartScreen may warn about the unsigned
  executable and that Smart App Control may block it, and the README names the changelog and the
  SBOM in the zip (#3311, #3316). The installation guide and the README in the zip say to check
  the SHA-256 before choosing Run anyway (#3319).

### Fixed

- Phones, cameras and other portable devices (WPD)
  - Devices under Devices in the folder tree, and their folders, can be expanded (#3326).
  - A tab on a phone that re-appears right away, as it does when USB use is switched to File
    transfer, is no longer reported as not connected (#3324).
  - Switching USB use to Charge only and back keeps the tab on the folder it showed (#3341).
  - A listing that waits on a locked phone says why it waits and how it ended, also when it was a
    folder tree expansion (#3330), and a device that stays unreachable after unlocking is reported
    with how to recover: switch USB use away from File transfer and back where the device has that
    setting, or replug the cable (#3331, #3334).
  - Refreshing a folder that was deleted on the device moves the tab to its parent instead of
    showing a raw error (#3345), and that error no longer shows an empty message but names its
    error code (#3348).
  - Copying over a file that was deleted or replaced on the device writes to what is now at that
    path (#3347). Before writing, the folders on the path are checked against the names they
    were recorded under, so a folder that another program on the PC renamed is looked up again
    instead of being written into (#3350).
- Connections and the folder tree
  - After a device or a server connection drops, the next read reconnects instead of failing once
    more on another dead session (#3335).
  - An SFTP, FTP or WebDAV address with a user name no longer signs in as another user saved for
    the same host and port: it opens the connect dialog. Several saved rows for the same server
    and path (possible only by editing the settings file) are reported as not connected (#3337).
  - Pinned SFTP, FTP, WebDAV, S3, Seafile and MEGA folders can be expanded in the folder tree, and
    the tree applies their per-folder hidden-file setting as the list does (#3327).

## [0.2.0] - 2026-11-28

### Added

- Spanish, Brazilian Portuguese and French user interface languages (#3018, #3019, #3020).
- Google Docs, Sheets, Slides and other Google-native files are shown with their own icons, from
  the icons that Google Drive for desktop registers or, without it, from the Drive API (#3066,
  #3067).
- Google Vids files are downloaded as MP4 (#3079).
- The version of a file that a mirror sync overwrites can be restored from the Virtual Trash
  (#3088).
- Each release ships a CycloneDX SBOM (`SBOM.cdx.json`) of the crates linked into the executable
  (#3209).

### Changed

- The menu bar is regrouped into submenus, so that every menu fits on a small screen (#3016).
- When a folder sync leaves items out because of their name, it names them when it finishes
  (#3234), and a drag out or a copy to the clipboard that leaves items out by name says so in a
  notice (#3235).
- FTPS and WebDAV accept a certificate that Windows verifies for the host without the first-use
  prompt; the prompts that remain are for certificates Windows cannot verify and show the
  certificate's subject and issuer (#3223).
- The back / forward history, which was never restored, is no longer written to the settings file
  (#3059).
- Dependencies are updated, among them sevenz-rust2 0.25, russh 0.65, russh-sftp 4.0, suppaftp 13,
  resvg 0.50, url 2.5.9 and heapless 0.9.4 (#3123, #3197, #3207), and `.xz` support moves from
  xz2 to liblzma, which bundles a current xz (#3208). The third-party license notice now carries
  every license text that zstd-sys bundles (#3125).
- The application manifest declares `asInvoker` (#3240).
- The user documentation and `config.toml.example` are corrected where they described behavior
  that differs from the app, and cover features they left out (#3033, #3034, #3036, #3037, #3038,
  #3039, #3040, #3041). The installation guide lists every file of the zip and warns that Smart
  App Control can block the unsigned executable (#3307).

### Fixed

- File operations and the Recycle Bin
  - Paths too long for the Recycle Bin are no longer deleted permanently without a warning
    (#3048).
  - Recycle Bin restore, delete and empty are recorded in the operation log (#3030).
  - Mirror sync deletions can be restored (#3072), and Update sync keeps a newer destination file
    when the sizes differ (#3029).
  - Taking items out of an archive creates a missing destination folder (#3098), and so does
    creating a link (#3097).
  - A relative or root-relative destination is resolved against the dialog's folder or pane
    (#3035, #3099).
  - Extracting a drive row of This PC is refused (#3052).
  - Pasting a clipboard history entry no longer reads the clipboard back (#3053).
  - Archive entry names with `.` segments are read correctly in zip, 7z, rar and tar (#3050,
    #3078, #3193), and a content-only encrypted 7z asks for its key (#3051).
  - Extracting a 7z stops at the first failure and reports that failure (#3123).
  - An archive entry named like `C:x.txt` keeps the folder it is in, and one at the archive root
    keeps its spelling (#3250, #3292).
  - Names such as `CONIN$`, `CONOUT$` and `COM¹` are checked by the same reserved-name rule
    everywhere, and existing items with such a name can be deleted and renamed (#3252).
- Crashes
  - Closing the window while a Recycle Bin confirmation, the security warning of a file being
    opened, a remote edit or the Properties sheet is open no longer crashes or uses freed state
    (#3047, #3073, #3082, #3170), and a second Recycle Bin operation inside its dialog is refused
    (#3092).
  - A saved location nested too deeply no longer crashes the app at every start (#3247).
  - Cancelling the security warning of `E` is not reported as an error (#3077).
- Cloud services and connections
  - A network failure at startup no longer deletes the saved sign-in, and a saved sign-in is
    restored without a token request (#3167, #3174).
  - A network blip while the app runs no longer signs a service out (#3173).
  - Token refresh: a session signed in from any window or restored at startup is refreshed in the
    background (#3142), after a refresh that never answers the later calls no longer wait it out
    again (#3164), a token without a refresh token is used until it expires
    (#3162), a session is dropped when the server refuses a token that cannot be renewed (#3187),
    and a late refresh failure no longer clears a new session (#3161).
  - Every window updates its cloud status icons, tree nodes and tabs on sign-in, sign-out and
    disconnect (#3058, #3141, #3151, #3152).
  - Cloud file operations end on a connection that stops answering (#3184), and transfers with
    WebDAV, S3, Seafile and MEGA are no longer cut off after 30 seconds while data still moves
    (#3185).
  - Signing out on a worker clears the stored token (#3181), and the plain-text `client_secret` is
    kept until an encrypted copy exists (#3107).
  - A remote file passed as a launch argument, or a file passed with `--new-window`, opens its
    parent folder (#3147, #3153).
  - A path on an unreachable host is not looked up as an archive (#3171), and a second launch
    hands the unreachable-host verdict to the running instance (#3055).
- Views, navigation and input
  - The tree is rebuilt when tags are turned on or off (#3031), tags on an unplugged drive are kept
    (#3032), and right-clicking a tree row keeps the pane in place (#3044).
  - The tree shows the registered icon of a sync root that has no `desktop.ini` (#3064).
  - Tabs restored in the background keep their cursor (#3054).
  - Space on a group heading collapses the group (#3122).
  - The breadcrumb shows only the share name below its server (#3060), and a bare server UNC
    passed as a launch argument opens as the share list (#3057).
  - The address bar keeps the typed text when its candidates close (#3045), and a migemo search
    left undecided by the candidate limit tries the next key (#3063).
  - `..` under the cursor is no longer counted as a command target, and the item menu grays out the
    entries that need one (#3049, #3106).
  - Move and copy tab to the other pane appear in the command palette (#3043).
  - Cycling drives skips drives with no media (#3046).
  - The safe-removal toasts name the drive by its display name (#3061).
  - The modified time of a portable device (MTP) is read as the device's local time (#3062).
- Settings and text
  - An unset font size stays unset when the settings are saved (#3028).
  - A count of one is shown in the singular in English, German, Spanish, Brazilian Portuguese and
    French (#3056, #3085).

### Security

- Copying, syncing and extracting keep every name inside the destination folder, including names
  with a drive prefix in archives (#3211, #3212). A drag out or a clipboard copy leaves out a name
  that would point outside the drop folder, also when only files are selected (#3211, #3235).
- Files extracted or copied in from archives and remote file systems carry the Mark of the Web,
  and files dragged or pasted out of them to Explorer are given the zone of their source where the
  transfer allows it (#3213, #3259, #3260). Virtual files pasted in from another application carry
  the zone the sender offers, and files pasted from an Explorer zip folder carry the zip's zone
  (#3263, #3294). The sender offers one zone for the whole paste, so every file of it gets that
  zone; between NextFiler windows it is the zone of the first item, and none when the first item
  has no mark. A file whose name is too long for the mark, a transfer broken off midway,
  receivers other than Explorer for all but the first file, and senders that offer no zone can
  still leave a file unmarked.
- The git overlay no longer runs commands configured by the repository (#3214).
- `;` in a folder or value passed to Windows Terminal is escaped, so that it cannot start another
  command (#3215, #3243).
- DLLs placed next to the executable are not loaded (#3216).
- Importing a configuration shows the programs it runs and the cloud sign-in apps it changes
  before the settings are replaced (#3217, #3246).
- The OAuth sign-in listens on both loopback addresses (#3218), the authorization code flow sends
  and checks `state` (#3220), and the pCloud token is posted to the listener instead of being put
  in a URL (#3219). The client id is URL-encoded in the authorization URL (#3279), and a Microsoft
  tenant id that would change the sign-in URL is refused (#3298).
- The single-instance pipe is used only when it belongs to the same user (#3221).
- The warning for a changed host key or certificate, and the first-use prompt while the trust
  records cannot be read, default to No (#3222, #3277).
- Folder change notifications are bounded to the written buffer, and names that point outside the
  watched folder are refused (#3224, #3284).
- A reply from Everything without a payload is refused as malformed instead of being read through
  a null pointer (#3226), and a search takes only a reply that carries its own request id and
  names Everything's window as the sender (#3283).
- The release executable is built with Control Flow Guard and CET shadow stack compatibility
  (#3204), and carries no paths of the build machine (#3239).

## [0.1.1] - 2026-11-09 [YANKED]

The downloads of this pre-release were withdrawn before the repository was made public; the tag
remains.

### Added

- An Apply button in the Settings dialog (#3003).
- Individual top-level sections of the folder tree can be hidden (#2999).

### Changed

- The Settings dialog has one outer margin and one panel top (#3004).
- An empty removable drive is reported in a toast instead of a modal dialog (#3000).

### Fixed

- The app is built for the GUI subsystem, so no console window opens, and panics are logged
  (#2998).
- The "…" rows of the command bar show the bar's icons (#3001).
- The up-down control of the font size is placed next to its edit box (#3010).
- Cancelled bookmark edits are kept out of the shared list (#3002).

## [0.1.0] - 2026-11-08 [YANKED]

The downloads of this pre-release were withdrawn before the repository was made public; the tag
remains.

### Added

- The first alpha pre-release of NextFiler, a keyboard-driven file manager for Windows. What it
  does is described in the
  [feature overview](https://github.com/kodamanaoki/nextfiler/blob/main/docs/user/features.md).

[Unreleased]: https://github.com/kodamanaoki/nextfiler/compare/v0.2.2...HEAD
[0.2.2]: https://github.com/kodamanaoki/nextfiler/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/kodamanaoki/nextfiler/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/kodamanaoki/nextfiler/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/kodamanaoki/nextfiler/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/kodamanaoki/nextfiler/tree/v0.1.0
