//! A helper that draws Segoe Fluent Icons glyphs into an HICON.
//!
//! UI icons are drawn as font glyphs as a rule. The text color can be applied as it is, so they
//! follow theme switching ([`ColorTokens`](crate::presentation::theme::ColorTokens)) and the DPI
//! scale. All glyphs are monospaced and centered, so centering them inside a button is also easy.
//!
//! The `"Segoe Fluent Icons"` that ships with Windows 11 is preferred, and on environments that
//! lack it (Windows 10) it falls back to the code-point-compatible `"Segoe MDL2 Assets"`.
//!
//! GDI text drawing does not write the alpha channel, so a white glyph is drawn on a black
//! background in grayscale (`ANTIALIASED_QUALITY`, not ClearType), and a 32bpp icon is composed by
//! taking the coverage of each pixel as the alpha and replacing the RGB with the specified color.
//!
//! # Custom icons (#2607)
//!
//! Pictures that the font does not have are held as SVG, and the code points of a free band of
//! the font ([`CUSTOM_RANGE`]) are used as name tags and passed around as the same `u16`. Only the
//! place that produces the grayscale drawing result (the coverage), `draw_glyph_dib`, dispatches
//! to SVG, so the tinting, the disabled color, the high-contrast colors and the canvas size
//! according to the DPI follow the same formulas as the font glyphs. A caller that draws a glyph
//! directly with `DrawTextW` must dispatch with [`is_custom`] (drawing it with the font gives a
//! blank).

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_NORMAL, GetDC, GetTextFaceW, HBITMAP, HFONT,
    HGDIOBJ, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO};
use windows::core::PCWSTR;

/// The Fluent glyphs used in the file manager (PUA code points).
///
/// Code points common to Segoe Fluent Icons / Segoe MDL2 Assets.
pub mod glyph {
    pub const COPY: u16 = 0xE8C8;
    /// Cut to the clipboard (`Cut` = scissors). Clipboard cut (#872).
    pub const CUT: u16 = 0xE8C6;
    /// Paste from the clipboard (`Paste` = clipboard). #873.
    pub const PASTE: u16 = 0xE77F;
    /// Move to a folder.
    pub const MOVE: u16 = 0xE8DE;
    pub const DELETE: u16 = 0xE74D;
    pub const RENAME: u16 = 0xE8AC;
    /// Create a new folder.
    pub const NEW_FOLDER: u16 = 0xE8F4;
    /// Create a shortcut (`Link` = chain). Makes a `.lnk` to the selected item (#882).
    pub const LINK: u16 = 0xE71B;
    pub const UP: u16 = 0xE74A;
    /// Go back in the history (`Back`). The navigation button of the command bar (#1038).
    pub const BACK: u16 = 0xE72B;
    /// Go forward in the history (`Forward`). Pairs with [`BACK`].
    pub const FORWARD: u16 = 0xE72A;
    /// The history list (`History`). The list popup of the navigation history (#1389).
    pub const HISTORY: u16 = 0xE81C;
    /// Overflow (`More`). The "…" button of the command bar (#677).
    pub const MORE: u16 = 0xE712;
    /// Grid / large icon view (`Tiles`). The details ⇄ grid switch button (#535).
    pub const GRID: u16 = 0xE15C;
    /// Toggle for showing hidden files (`View`). Shows / hides hidden items in the details list
    /// (#835).
    pub const SHOW_HIDDEN: u16 = 0xE890;
    /// Downward chevron (`ChevronDown`). The drop-down mark of the DriveBar (#832).
    pub const CHEVRON_DOWN: u16 = 0xE70D;
    /// Upward chevron (`ChevronUp`). Pairs with [`CHEVRON_DOWN`]. The scroll arrow for when the
    /// custom popup menu does not fit on the screen (#853).
    pub const CHEVRON_UP: u16 = 0xE70E;
    /// Left chevron (`ChevronLeft`). Horizontal scrolling of the tab bar (#1257).
    pub const CHEVRON_LEFT: u16 = 0xE76B;
    /// Right chevron (`ChevronRight`). Pairs with [`CHEVRON_LEFT`].
    pub const CHEVRON_RIGHT: u16 = 0xE76C;
    /// Open (`OpenFile`). "Open" of the context menu (#678).
    pub const OPEN: u16 = 0xE8E5;
    /// Extract (`Download` = a down arrow toward a line). "Extract..." that takes items out of an
    /// archive (#1364).
    ///
    /// [`OPEN`] is not reused because "Open" sits in the same context menu — if the same picture
    /// appeared twice, the two could no longer be told apart by the picture.
    pub const EXTRACT: u16 = 0xE896;
    /// Properties (`Info`). "Properties" of the context menu (#678).
    pub const PROPERTIES: u16 = 0xE946;
    /// Refresh (`Refresh`). "Refresh" of the context menu (#678).
    pub const REFRESH: u16 = 0xE72C;
    /// Pin (`Pin`). Adding / removing a pin in the context menu (#678).
    pub const PIN: u16 = 0xE718;
    /// Favorite folder (`FavoriteStar`). The toggle of a bookmark (#678).
    pub const FAVORITE_FOLDER: u16 = 0xE734;
    /// Undo / restore (`Undo`). "Restore" from the Recycle Bin (#678).
    pub const RESTORE: u16 = 0xE7A7;
    /// In progress (`Sync` = circular arrows). "Loading" of the in-view placeholder (#897).
    pub const SYNC: u16 = 0xE895;
    /// Folder (`FolderFill`). "Empty folder" of the in-view placeholder (#897).
    pub const FOLDER: u16 = 0xE838;
    /// A panel split into left and right. "Open in the Other Pane" (#1714).
    ///
    /// **A neutral picture that fills in neither side has been chosen.** "The other" is the
    /// opposite side of the active pane, and whether that is left or right is decided at run
    /// time. A picture that emphasizes one side (such as `0xE746`) would be a lie in the other
    /// half of the cases.
    pub const DUAL_PANE: u16 = 0xE90C;
    /// Search (`Search` = magnifying glass). "No match" of the in-view placeholder (#897).
    pub const SEARCH: u16 = 0xE721;
    /// Error (`StatusErrorFull`). The enumeration failure of the in-view placeholder (#897) and
    /// the kind glyph of the Error toast (#1108).
    pub const ERROR: u16 = 0xE783;
    /// Information (`InfoSolid`). The kind glyph of the Info toast (#1108).
    pub const INFO: u16 = 0xF167;
    /// Success (`CompletedSolid`). The kind glyph of the Success toast (#1108).
    pub const SUCCESS: u16 = 0xEC61;
    /// Caution (`Warning`). The kind glyph of the Warning toast (#1108).
    pub const WARNING: u16 = 0xE7BA;
    /// Lightning bolt (`LightningBolt`). The temporary glyph for when a command without a glyph
    /// is placed on the command bar (#2604. A stand-in until the individual glyphs are ready in
    /// F3/F4).
    pub const LIGHTNING_BOLT: u16 = 0xE945;
    /// Terminal (`CommandPrompt`). "Open terminal here" (#877).
    pub const TERMINAL: u16 = 0xE756;
    /// Add (`Add` = +). The new tab button at the right end of the tab bar (#679).
    pub const ADD: u16 = 0xE710;
    /// Check mark (`CheckMark`). The check item of the custom popup menu (#853).
    /// It places, at the same position of the icon column, the mark that `MF_CHECKED` of the
    /// standard menu used to draw.
    pub const CHECK: u16 = 0xE73E;
    /// Lock (`Lock`). Drawn at the position of the × button on a tab under a tab lock (#1395) (a
    /// mark that it cannot be closed). It also serves as the command glyph of the tab lock and
    /// the tree lock (#1898).
    pub const LOCK: u16 = 0xE72E;

    // ---- Glyphs of commands (#2606) ---------------------------------------------------------
    //
    // The assignment for making it possible to place any command on the command bar (#2604).
    // Which one is applied to which command has the `glyph` of `command_registry` as its single
    // source. The names are given by meaning, not by picture.
    //
    // **Use only the code points that also exist in Segoe MDL2 Assets.** On Windows 10,
    // [`icon_face`](super::icon_face) falls to MDL2, so a glyph that exists only in Fluent
    // (`PageAdd` U+EA1A, `FolderSearch` U+EE1A, etc.) becomes blank.
    // `registry_glyphs_exist_in_both_icon_fonts` watches both fonts, but what it can measure is
    // limited to **the MDL2 installed on the machine that ran the test** (the development machine
    // has the Windows 11 bundled one); it has not been measured that the same glyph exists in
    // the older version bundled with Windows 10.
    //
    // Where the right-click menu already applies a picture to the same command (change
    // attributes = [`PROPERTIES`], open in File Explorer = [`FOLDER`], empty the Recycle Bin =
    // [`DELETE`]), no new constant is made, to match it. This is so that the picture of the same
    // command does not differ between the menu and the bar.

    /// Undo (`Undo`). The same picture as [`RESTORE`] — restoring from the Recycle Bin is also a
    /// kind of "Undo", and the right-click menu (#678) already uses this picture.
    pub const UNDO: u16 = 0xE7A7;
    /// Redo (`Redo`). Pairs with [`UNDO`].
    pub const REDO: u16 = 0xE7A6;
    /// Select all (`SelectAll`).
    pub const SELECT_ALL: u16 = 0xE8B3;
    /// Mark by pattern / preset (`MultiSelect`).
    pub const MARK: u16 = 0xE762;
    /// Open by specifying a destination (`Go` = an arrow pointing up and away). "Go to place".
    pub const GO_TO: u16 = 0xE8AD;
    /// Swap the left and right panes (`Switch` = two arrows in opposite directions).
    pub const SWAP: u16 = 0xE8AB;
    /// New window (`OpenInNewWindow`).
    pub const NEW_WINDOW: u16 = 0xE8A7;
    /// New file (`Document`). Batch creation of files uses the same picture (a variant of the
    /// same verb).
    ///
    /// `PageAdd` (U+EA1A) with a "+" is not used because MDL2 does not have it.
    pub const NEW_FILE: u16 = 0xE8A5;
    /// Edit (`Edit` = pen).
    pub const EDIT: u16 = 0xE70F;
    /// Execute (`Play`).
    pub const EXECUTE: u16 = 0xE768;
    /// Open in the viewer (`ReadingMode` = an open book).
    ///
    /// It is made a different picture from [`SHOW_HIDDEN`] (`View` = eye) of the hidden file
    /// display.
    pub const VIEWER: u16 = 0xE736;
    /// Duplicate (`SaveCopy`).
    pub const DUPLICATE: u16 = 0xEA35;
    /// Compress (`ZipFolder`).
    pub const COMPRESS: u16 = 0xF012;
    /// Change the timestamp (`DateTime`).
    pub const TIMESTAMP: u16 = 0xEC92;
    /// Unblock (`Unlock`). Removes the mark of a file that came from the Internet.
    pub const UNBLOCK: u16 = 0xE785;
    /// Folder sync (`SyncFolder`).
    pub const SYNC_FOLDER: u16 = 0xE8F7;
    /// Filter (`Filter` = funnel). Shared by presets, saved filters and the filter of the tree.
    pub const FILTER: u16 = 0xE71C;
    /// File verification (`CheckList`).
    pub const VERIFY: u16 = 0xE9D5;
    /// Create a checksum file (`Certificate`).
    pub const CHECKSUM: u16 = 0xEB95;
    /// Batch verification with a checksum file (`DocumentApproval`).
    pub const VERIFY_CHECKSUM: u16 = 0xF28B;
    /// Conversion of the character encoding and line endings of a text (`Font` = "AA").
    pub const TEXT_ENCODING: u16 = 0xE8D2;
    /// Folder size calculation (`PieSingle`). The allocated size version uses the same picture.
    pub const SIZE: u16 = 0xEB05;
    /// File type summary (`AreaChart`).
    pub const SUMMARY: u16 = 0xE9D2;
    /// Export of the list (`Export`).
    pub const EXPORT: u16 = 0xEDE1;
    /// Eject a drive (`Eject`).
    pub const EJECT: u16 = 0xF847;
    /// Map a network drive (`MapDrive`).
    pub const MAP_DRIVE: u16 = 0xE8CE;
    /// Disconnect a network drive (`DisconnectDrive`). Pairs with [`MAP_DRIVE`].
    pub const DISCONNECT_DRIVE: u16 = 0xE8CD;
    /// User commands (`LightningBolt`).
    pub const USER_COMMANDS: u16 = 0xE945;
    /// Attach a tag (`Tag`).
    pub const TAG: u16 = 0xE8EC;
    /// The list of bookmarks (`FavoriteList`). Pairs with [`FAVORITE_FOLDER`].
    pub const FAVORITE_LIST: u16 = 0xE728;
    /// The list of tabs (`TaskView`).
    pub const TAB_LIST: u16 = 0xE7C4;
    /// Save (`Save`). Saving a tab set.
    pub const SAVE: u16 = 0xE74E;
    /// Open a tab set (`Set` = overlapping rounded frames).
    pub const TAB_SET: u16 = 0xF5ED;
    /// Pause automatic refresh (`Pause`).
    pub const PAUSE: u16 = 0xE769;
    /// Expand the tree down to the current folder (`Location`).
    pub const REVEAL: u16 = 0xE81D;
    /// Collapse the whole tree (`CollapseContent`).
    pub const COLLAPSE_ALL: u16 = 0xF165;
    /// Collapse the tree except for the current folder (`CollapseContentSingle`).
    pub const COLLAPSE_OTHERS: u16 = 0xF166;
    /// Choose the sort criterion (`Sort`).
    pub const SORT: u16 = 0xE8CB;
    /// Choose the grouping criterion (`GroupList`).
    pub const GROUP: u16 = 0xF168;
    /// Toggle the preview display (`Preview`).
    pub const PREVIEW: u16 = 0xE8FF;
    /// Settings (`Settings` = gear).
    pub const SETTINGS: u16 = 0xE713;
    /// The list of keyboard shortcuts (`KeyboardShortcut`).
    pub const SHORTCUTS: u16 = 0xEDA7;
    /// Notification history (`Ringer` = bell).
    pub const NOTIFICATIONS: u16 = 0xEA8F;
    /// Operation log (`ReportDocument`).
    pub const LOG: u16 = 0xE9F9;
    /// The list of jobs (`Processing` = two gears).
    pub const JOBS: u16 = 0xE9F5;
    /// The list of SMB connections (`Network`).
    pub const NETWORK: u16 = 0xE968;
    /// Manage connections (`Connect`).
    pub const CONNECTIONS: u16 = 0xE703;
    /// Manage cloud connections (`Cloud`).
    pub const CLOUD: u16 = 0xE753;

    // ---- Custom icons (#2607) ---------------------------------------------------------------
    //
    // Pictures for commands that a Fluent glyph cannot express. The font does not have them; the
    // code points reserved in [`CUSTOM_RANGE`](super::CUSTOM_RANGE) are used as **name tags**,
    // and the original SVG (`assets/icons/commands/`) is held by
    // [`CUSTOM_ICONS`](super::CUSTOM_ICONS). Drawing dispatches to SVG by looking at the name
    // tag, so a caller can handle them as a plain `u16` without distinguishing them from font
    // glyphs. The source and the license are in `docs/dev/development/command_icons.md`.

    /// Split a file: one document is cut into 3 pieces (pairs with join).
    pub const SPLIT: u16 = 0xE500;
    /// Properties (the shell's properties dialog): a sheet with tabs.
    pub const INFORMATION: u16 = 0xE501;
    /// Match the opposite pane to this pane: 2 panels + a right arrow.
    pub const SYNC_TO_OTHER: u16 = 0xE502;
    /// Match this pane to the opposite pane: 2 panels + a left arrow.
    pub const SYNC_FROM_OTHER: u16 = 0xE503;
    /// Invert the marks: a checked and an empty checkbox + swapping arrows.
    pub const MARK_INVERT: u16 = 0xE504;
    /// Restore the marks: a checkbox + a return arrow.
    pub const MARK_RESTORE: u16 = 0xE505;
    /// Mark the same extension: a checkbox + a wildcard (*).
    pub const MARK_SAME_EXTENSION: u16 = 0xE506;
    /// Mark the same base name: a checkbox + an "A" of a name.
    pub const MARK_SAME_BASENAME: u16 = 0xE507;
    /// Copy the marks to the opposite pane: a checkbox + a right arrow.
    pub const MARK_COPY_TO_OTHER: u16 = 0xE508;
    /// Copy the marks of the opposite pane: a checkbox + a left arrow.
    pub const MARK_COPY_FROM_OTHER: u16 = 0xE509;
    /// Mark by folder comparison: a check on each of the left and right panels.
    pub const COMPARE_MARK: u16 = 0xE50A;
    /// Find empty folders: a folder with nothing in it + a magnifying glass.
    pub const FIND_EMPTY_FOLDERS: u16 = 0xE50B;
    /// Rotate image files to the left: an image + a counterclockwise arrow (mirror image of the
    /// right rotation).
    pub const ROTATE_IMAGE_LEFT: u16 = 0xE50C;
    /// Rotate image files to the right: an image + a clockwise arrow (mirror image of the left
    /// rotation).
    pub const ROTATE_IMAGE_RIGHT: u16 = 0xE50D;
    /// Sort by similar names: one line branching into 2 folders.
    pub const SORT_SIMILAR: u16 = 0xE50E;
    /// Compare with a diff tool: 2 documents side by side, left and right.
    pub const COMPARE_FILES: u16 = 0xE50F;
    /// Find duplicate files: 2 overlapping documents + a magnifying glass.
    pub const FIND_DUPLICATES: u16 = 0xE510;
    /// Open the terminal as administrator: a terminal + a shield.
    pub const OPEN_TERMINAL_ADMIN: u16 = 0xE511;
    /// Mount a folder as a drive: folder → drive (a down arrow).
    pub const MOUNT_AS_DRIVE: u16 = 0xE512;
    /// Unmount a drive: a folder + × + a drive (pairs with mount).
    pub const UNMOUNT_DRIVE: u16 = 0xE513;
    /// Remove all tags: a tag + ×.
    pub const CLEAR_TAGS: u16 = 0xE514;
    /// Gather into a new temporary tag: a tag + +.
    pub const NEW_TEMPORARY_TAG: u16 = 0xE515;
    /// Open the Recycle Bin: a box + circular arrows (to tell it from the Recycle Bin of
    /// deletion).
    pub const RECYCLE_BIN: u16 = 0xE516;
    /// Open the Virtual Trash: a box + a cloud.
    pub const OPEN_VIRTUAL_TRASH: u16 = 0xE517;
    /// Undo history: a return arrow + a list.
    pub const UNDO_HISTORY: u16 = 0xE518;
    /// Join files: one document with a remaining seam (pairs with split).
    pub const JOIN: u16 = 0xE519;
    /// Single pane view: one panel with no divider (pairs with 2 panes).
    pub const SINGLE_PANE_VIEW: u16 = 0xE51A;
    /// Dual pane view: 2 separate panels, left and right (pairs with 1 pane).
    pub const DUAL_PANE_VIEW: u16 = 0xE51B;
    /// Open in a new tab: a tab + +.
    pub const OPEN_IN_NEW_TAB: u16 = 0xE51C;
    /// Reopen a closed tab: a tab + a return arrow.
    pub const REOPEN_CLOSED_TAB: u16 = 0xE51D;
    /// Navigation sync: 2 panels + a chain.
    pub const TOGGLE_NAV_SYNC: u16 = 0xE51E;
    /// Toggle the tree view: the branch lines of a hierarchy.
    pub const TOGGLE_TREE: u16 = 0xE51F;
    /// Show including subfolders: hierarchy → a flat single column.
    pub const TOGGLE_SUBFOLDERS: u16 = 0xE520;
    /// Temporarily lift the always-hidden patterns: an eye + pause.
    pub const TOGGLE_GLOBAL_HIDE: u16 = 0xE521;
    /// Switch holding of the filter: a funnel + a pin.
    pub const TOGGLE_HELD_FILTER: u16 = 0xE522;
    /// Toggle the details pane display: a panel + an i on the right side.
    pub const TOGGLE_INFO_PANE: u16 = 0xE523;
    /// Toggle the separate window display of the preview: a window + an eye.
    pub const TOGGLE_PREVIEW_WINDOW: u16 = 0xE524;
}

/// The band of code points reserved for custom icons (#2607).
///
/// Neither Segoe Fluent Icons nor Segoe MDL2 Assets has a glyph in U+E500 to E5AF (measured on
/// both fonts on the development machine in 2026-10. The only ones that exist in E5xx are E5B0 /
/// E5B1). Drawing looks up [`CUSTOM_ICONS`] first, so the picture does not change even if a
/// future font adds a glyph to this band.
pub(crate) const CUSTOM_RANGE: std::ops::RangeInclusive<u16> = 0xE500..=0xE57F;

/// The table mapping the name tags of custom icons (the constants of [`glyph`]) to the original
/// SVGs (#2607).
///
/// An SVG is drawn with 1px lines on a 16×16 grid and uses no color (only the coverage is taken,
/// and the color is applied from the theme at drawing time).
pub(crate) const CUSTOM_ICONS: &[(u16, &[u8])] = &[
    (
        glyph::SPLIT,
        include_bytes!("../../assets/icons/commands/split.svg"),
    ),
    (
        glyph::INFORMATION,
        include_bytes!("../../assets/icons/commands/information.svg"),
    ),
    (
        glyph::SYNC_TO_OTHER,
        include_bytes!("../../assets/icons/commands/sync-to-other.svg"),
    ),
    (
        glyph::SYNC_FROM_OTHER,
        include_bytes!("../../assets/icons/commands/sync-from-other.svg"),
    ),
    (
        glyph::MARK_INVERT,
        include_bytes!("../../assets/icons/commands/mark-invert.svg"),
    ),
    (
        glyph::MARK_RESTORE,
        include_bytes!("../../assets/icons/commands/mark-restore.svg"),
    ),
    (
        glyph::MARK_SAME_EXTENSION,
        include_bytes!("../../assets/icons/commands/mark-same-extension.svg"),
    ),
    (
        glyph::MARK_SAME_BASENAME,
        include_bytes!("../../assets/icons/commands/mark-same-basename.svg"),
    ),
    (
        glyph::MARK_COPY_TO_OTHER,
        include_bytes!("../../assets/icons/commands/mark-copy-to-other.svg"),
    ),
    (
        glyph::MARK_COPY_FROM_OTHER,
        include_bytes!("../../assets/icons/commands/mark-copy-from-other.svg"),
    ),
    (
        glyph::COMPARE_MARK,
        include_bytes!("../../assets/icons/commands/compare-mark.svg"),
    ),
    (
        glyph::FIND_EMPTY_FOLDERS,
        include_bytes!("../../assets/icons/commands/find-empty-folders.svg"),
    ),
    (
        glyph::ROTATE_IMAGE_LEFT,
        include_bytes!("../../assets/icons/commands/rotate-image-left.svg"),
    ),
    (
        glyph::ROTATE_IMAGE_RIGHT,
        include_bytes!("../../assets/icons/commands/rotate-image-right.svg"),
    ),
    (
        glyph::SORT_SIMILAR,
        include_bytes!("../../assets/icons/commands/sort-similar.svg"),
    ),
    (
        glyph::COMPARE_FILES,
        include_bytes!("../../assets/icons/commands/compare-files.svg"),
    ),
    (
        glyph::FIND_DUPLICATES,
        include_bytes!("../../assets/icons/commands/find-duplicates.svg"),
    ),
    (
        glyph::OPEN_TERMINAL_ADMIN,
        include_bytes!("../../assets/icons/commands/open-terminal-admin.svg"),
    ),
    (
        glyph::MOUNT_AS_DRIVE,
        include_bytes!("../../assets/icons/commands/mount-as-drive.svg"),
    ),
    (
        glyph::UNMOUNT_DRIVE,
        include_bytes!("../../assets/icons/commands/unmount-drive.svg"),
    ),
    (
        glyph::CLEAR_TAGS,
        include_bytes!("../../assets/icons/commands/clear-tags.svg"),
    ),
    (
        glyph::NEW_TEMPORARY_TAG,
        include_bytes!("../../assets/icons/commands/new-temporary-tag.svg"),
    ),
    (
        glyph::RECYCLE_BIN,
        include_bytes!("../../assets/icons/commands/recycle-bin.svg"),
    ),
    (
        glyph::OPEN_VIRTUAL_TRASH,
        include_bytes!("../../assets/icons/commands/open-virtual-trash.svg"),
    ),
    (
        glyph::UNDO_HISTORY,
        include_bytes!("../../assets/icons/commands/undo-history.svg"),
    ),
    (
        glyph::JOIN,
        include_bytes!("../../assets/icons/commands/join.svg"),
    ),
    (
        glyph::SINGLE_PANE_VIEW,
        include_bytes!("../../assets/icons/commands/single-pane.svg"),
    ),
    (
        glyph::DUAL_PANE_VIEW,
        include_bytes!("../../assets/icons/commands/dual-pane.svg"),
    ),
    (
        glyph::OPEN_IN_NEW_TAB,
        include_bytes!("../../assets/icons/commands/open-in-new-tab.svg"),
    ),
    (
        glyph::REOPEN_CLOSED_TAB,
        include_bytes!("../../assets/icons/commands/reopen-closed-tab.svg"),
    ),
    (
        glyph::TOGGLE_NAV_SYNC,
        include_bytes!("../../assets/icons/commands/toggle-nav-sync.svg"),
    ),
    (
        glyph::TOGGLE_TREE,
        include_bytes!("../../assets/icons/commands/toggle-tree.svg"),
    ),
    (
        glyph::TOGGLE_SUBFOLDERS,
        include_bytes!("../../assets/icons/commands/toggle-subfolders.svg"),
    ),
    (
        glyph::TOGGLE_GLOBAL_HIDE,
        include_bytes!("../../assets/icons/commands/toggle-global-hide.svg"),
    ),
    (
        glyph::TOGGLE_HELD_FILTER,
        include_bytes!("../../assets/icons/commands/toggle-held-filter.svg"),
    ),
    (
        glyph::TOGGLE_INFO_PANE,
        include_bytes!("../../assets/icons/commands/toggle-info-pane.svg"),
    ),
    (
        glyph::TOGGLE_PREVIEW_WINDOW,
        include_bytes!("../../assets/icons/commands/toggle-preview-window.svg"),
    ),
];

/// If `codepoint` is the name tag of a custom icon (#2607), returns its original SVG.
fn custom_svg(codepoint: u16) -> Option<&'static [u8]> {
    // A font glyph (outside the band) is returned without looking up the table. This is passed
    // through on every draw.
    if !CUSTOM_RANGE.contains(&codepoint) {
        return None;
    }
    CUSTOM_ICONS
        .iter()
        .find(|(cp, _)| *cp == codepoint)
        .map(|(_, svg)| *svg)
}

/// Whether `codepoint` is the name tag of a custom icon (#2607). It cannot be drawn with the font
/// (it becomes blank with `DrawTextW`), so a caller that draws glyphs itself dispatches with
/// this.
pub fn is_custom(codepoint: u16) -> bool {
    custom_svg(codepoint).is_some()
}

/// The coverage of a custom icon (0 to 255, row-major). Shared by the cache and the drawing
/// result.
type Coverage = std::rc::Rc<[u8]>;

/// The coverage of the custom icon `codepoint` drawn at `px` square.
///
/// Drawing happens on every theme switch, DPI change and menu redraw, so it is cached per
/// `(codepoint, px)` (fixed at a few dozen icons × a few sizes). If the original is broken it is
/// `None` (that is cached too).
fn custom_coverage(codepoint: u16, px: i32) -> Option<Coverage> {
    thread_local! {
        static COVERAGE_CACHE: RefCell<HashMap<(u16, i32), Option<Coverage>>> =
            RefCell::new(HashMap::new());
    }
    let svg = custom_svg(codepoint)?;
    if px <= 0 {
        return None;
    }
    COVERAGE_CACHE.with(|cache| {
        cache
            .borrow_mut()
            .entry((codepoint, px))
            .or_insert_with(|| {
                let bgra =
                    crate::presentation::image_loader::svg_to_bgra(svg, px as u32, px as u32, None)
                        .ok()?;
                // The alpha of the premultiplied alpha is the coverage as it is. The color is
                // discarded.
                Some(bgra.as_chunks::<4>().0.iter().map(|p| p[3]).collect())
            })
            .clone()
    })
}

/// Writes the coverage `coverage` (`glyph` square) into the center of the BGRA pixel array `px`
/// of `canvas` square, with the same value in all channels (the same form as drawing a white
/// font glyph on a black background). Whatever sticks out is discarded.
fn blit_coverage_centered(px: &mut [u8], canvas: i32, coverage: &[u8], glyph: i32) {
    let offset = (canvas - glyph) / 2;
    for gy in 0..glyph {
        let y = gy + offset;
        if !(0..canvas).contains(&y) {
            continue;
        }
        for gx in 0..glyph {
            let x = gx + offset;
            if !(0..canvas).contains(&x) {
                continue;
            }
            let c = coverage[(gy * glyph + gx) as usize];
            let i = ((y * canvas + x) * 4) as usize;
            px[i..i + 4].fill(c);
        }
    }
}

/// The recommended pixel sizes at which the font is drawn most crisply. Other sizes blur.
const CRISP_SIZES: [i32; 4] = [16, 20, 24, 32];

/// Rounds `px` to the nearest recommended size (16/20/24/32).
pub fn round_size(px: i32) -> i32 {
    CRISP_SIZES
        .iter()
        .copied()
        .min_by_key(|&s| (s - px).abs())
        .unwrap_or(24)
}

thread_local! {
    /// The icon font per pixel size. Disposal is left to process exit (fixed at a few).
    static FONT_CACHE: RefCell<HashMap<i32, HFONT>> = RefCell::new(HashMap::new());
    /// The usable icon font face name (determined only the first time).
    static ICON_FACE: RefCell<Option<&'static str>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Creates an icon font of face `face` and the given height.
unsafe fn create_font(face: &str, height: i32) -> HFONT {
    let face_w = wide(face);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(face_w.as_ptr()),
        )
    }
}

/// Determines the usable icon font face. If GDI substitutes another font for
/// `"Segoe Fluent Icons"`, `"Segoe MDL2 Assets"` is adopted.
fn detect_icon_face() -> &'static str {
    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return MDL2_FACE;
        }
        let font = create_font(FLUENT_FACE, -16);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let installed = selected_face_is(hdc, FLUENT_FACE);
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
        ReleaseDC(None, hdc);

        if installed { FLUENT_FACE } else { MDL2_FACE }
    }
}

/// The icon font face name that ships with Windows 11.
pub(crate) const FLUENT_FACE: &str = "Segoe Fluent Icons";
/// The fallback on Windows 10 (code-point compatible).
pub(crate) const MDL2_FACE: &str = "Segoe MDL2 Assets";

/// Whether the font selected in `hdc` is `face` itself (i.e. GDI has not substituted another
/// font).
unsafe fn selected_face_is(hdc: windows::Win32::Graphics::Gdi::HDC, face: &str) -> bool {
    let mut name = [0u16; 64];
    let n = unsafe { GetTextFaceW(hdc, Some(&mut name)) } as usize;
    // n is the number of characters including the terminating NUL. If the requested font comes
    // back as it is, it is installed.
    let end = n.saturating_sub(1).min(name.len());
    String::from_utf16_lossy(&name[..end]) == face
}

/// Whether the face `face` has the glyph `glyph`. `None` if `face` is not installed (cannot be
/// measured).
#[cfg(test)]
pub(crate) fn face_has_glyph(face: &str, glyph: u16) -> Option<bool> {
    use windows::Win32::Graphics::Gdi::{GGI_MARK_NONEXISTING_GLYPHS, GetGlyphIndicesW};

    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let font = create_font(face, -16);
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let result = if selected_face_is(hdc, face) {
            let mut index = [0u16; 1];
            let n = GetGlyphIndicesW(
                hdc,
                PCWSTR([glyph, 0].as_ptr()),
                1,
                index.as_mut_ptr(),
                GGI_MARK_NONEXISTING_GLYPHS,
            );
            // A failure (GDI_ERROR) is treated as not measurable. A missing glyph comes back as
            // 0xFFFF.
            (n == 1).then_some(index[0] != 0xFFFF)
        } else {
            None
        };
        SelectObject(hdc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
        ReleaseDC(None, hdc);
        result
    }
}

fn icon_face() -> &'static str {
    ICON_FACE.with(|c| {
        if let Some(f) = *c.borrow() {
            return f;
        }
        let f = detect_icon_face();
        *c.borrow_mut() = Some(f);
        f
    })
}

/// Returns the icon font whose character cell height is `size_px` (cached per size).
///
/// For callers that want to draw a glyph directly with `DrawTextW` (such as the chevron of the
/// breadcrumb #676, where the same glyph is placed many times in one draw). It saves generating
/// an HICON each time. The returned `HFONT` is owned by the cache, so **the caller must not
/// dispose of it**.
pub fn icon_font(size_px: i32) -> HFONT {
    FONT_CACHE.with(|cache| {
        if let Some(&f) = cache.borrow().get(&size_px) {
            return f;
        }
        // A negative height = specifies the character cell height (≈ fits inside a button) in
        // pixels.
        let font = unsafe { create_font(icon_face(), -size_px) };
        cache.borrow_mut().insert(size_px, font);
        font
    })
}

/// Draws the glyph `codepoint` as an HICON of `canvas_px` square in the color `color`.
///
/// `canvas_px` is the canvas size of the HICON, and the size after DPI conversion is passed as it
/// is (so the size relative to the button follows the DPI). The font that actually draws the
/// glyph is rounded internally to a recommended size (16/20/24/32) and placed at the center of
/// the canvas. This separates the canvas size (= follows the DPI) from the font drawing size
/// (= avoids blur). The caller is responsible for disposing of the returned HICON
/// (`DestroyIcon`).
pub fn render_hicon(codepoint: u16, canvas_px: i32, color: COLORREF) -> Option<HICON> {
    if canvas_px <= 0 {
        return None;
    }
    let glyph_px = round_size(canvas_px);
    unsafe { render_hicon_inner(codepoint, canvas_px, glyph_px, color) }
}

/// Draws the glyph `codepoint` in white as grayscale into a 32bpp top-down DIB of `canvas`
/// square, and returns that HBITMAP and the head pointer of the pixel buffer (BGRA).
///
/// For a custom icon (#2607), the coverage of the SVG drawn at `glyph` square is placed at the
/// center of the canvas in the same form.
///
/// The drawing result has the coverage (gray tone) in all channels. The caller composes the
/// alpha / RGB according to the purpose, and is responsible for disposing of the returned
/// HBITMAP (`DeleteObject`). The returned `bits` is valid only while the HBITMAP is alive (it has
/// been detached from the DC, but the memory of the DIB remains).
unsafe fn draw_glyph_dib(codepoint: u16, canvas: i32, glyph: i32) -> Option<(HBITMAP, *mut u8)> {
    unsafe {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return None;
        }

        // A top-down 32bpp DIB. Zero-initialized = black background, alpha 0.
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: canvas,
                biHeight: -canvas,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let dib: HBITMAP = match dib {
            Ok(h) if !h.is_invalid() && !bits.is_null() => h,
            _ => {
                let _ = DeleteDC(mem_dc);
                return None;
            }
        };

        // A custom icon (#2607) does not go through the font; the coverage of the SVG is placed
        // in the same form.
        if custom_svg(codepoint).is_some() {
            let _ = DeleteDC(mem_dc);
            let Some(coverage) = custom_coverage(codepoint, glyph) else {
                let _ = DeleteObject(HGDIOBJ(dib.0));
                return None;
            };
            let px =
                std::slice::from_raw_parts_mut(bits as *mut u8, (canvas * canvas * 4) as usize);
            blit_coverage_centered(px, canvas, &coverage, glyph);
            return Some((dib, bits as *mut u8));
        }

        let old_bmp = SelectObject(mem_dc, HGDIOBJ(dib.0));
        let font = icon_font(glyph);
        let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));

        // Draw the white glyph on a black background in grayscale (the coverage shows up as the
        // gray tone). DT_CENTER|DT_VCENTER places the glyph (glyph) at the center of the canvas
        // (canvas).
        let _ = SetBkMode(mem_dc, TRANSPARENT);
        let _ = SetTextColor(mem_dc, COLORREF(0x00FF_FFFF));
        let mut rect = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: canvas,
            bottom: canvas,
        };
        let mut text = [codepoint, 0];
        DrawTextW(
            mem_dc,
            &mut text,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );

        // Detach the DIB from the DC (the memory remains on the HBITMAP side). From here on, bits
        // is valid.
        SelectObject(mem_dc, old_font);
        SelectObject(mem_dc, old_bmp);
        let _ = DeleteDC(mem_dc);

        Some((dib, bits as *mut u8))
    }
}

unsafe fn render_hicon_inner(
    codepoint: u16,
    canvas: i32,
    glyph: i32,
    color: COLORREF,
) -> Option<HICON> {
    unsafe {
        let (dib, bits) = draw_glyph_dib(codepoint, canvas, glyph)?;

        // Build the BGRA by taking the coverage as the alpha and replacing the RGB with the
        // specified color (straight alpha).
        let pixel_count = (canvas * canvas) as usize;
        let px = std::slice::from_raw_parts_mut(bits, pixel_count * 4);
        let (r, g, b) = (
            (color.0 & 0xFF) as u8,
            ((color.0 >> 8) & 0xFF) as u8,
            ((color.0 >> 16) & 0xFF) as u8,
        );
        for chunk in px.as_chunks_mut::<4>().0 {
            // It is grayscale, so all channels are equal. Take any one as the coverage.
            let coverage = chunk[0];
            chunk[0] = b;
            chunk[1] = g;
            chunk[2] = r;
            chunk[3] = coverage;
        }

        // So that the alpha channel decides the shape, the AND mask is all 0 (opaque).
        let sz = canvas as u32;
        let mask_data = vec![0u8; (sz.div_ceil(16) * 2 * sz) as usize];
        let h_mask = windows::Win32::Graphics::Gdi::CreateBitmap(
            canvas,
            canvas,
            1,
            1,
            Some(mask_data.as_ptr() as *const _),
        );

        let icon = if h_mask.is_invalid() {
            None
        } else {
            let info = ICONINFO {
                fIcon: true.into(),
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: h_mask,
                hbmColor: dib,
            };
            CreateIconIndirect(&info).ok()
        };

        if !h_mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(h_mask.0));
        }
        let _ = DeleteObject(HGDIOBJ(dib.0));

        icon
    }
}

/// Draws the glyph `codepoint` as an HBITMAP for a menu, `canvas_px` square in the color `color`.
///
/// When it is passed to `MENUITEMINFO::hbmpItem`, the OS draws it with `AlphaBlend` (which
/// assumes premultiplied alpha), so it returns a 32bpp DIB with **premultiplied alpha**, not the
/// straight alpha of [`render_hicon`]. Passing the theme-following color (`text_primary`) as the
/// text color keeps it visible in both light and dark.
///
/// The caller is responsible for disposing of the returned HBITMAP (`DeleteObject`). The menu
/// references the bitmap only while it is shown, so it may be disposed of after `TrackPopupMenu`
/// returns (= after the menu is closed).
pub fn render_menu_bitmap(codepoint: u16, canvas_px: i32, color: COLORREF) -> Option<HBITMAP> {
    if canvas_px <= 0 {
        return None;
    }
    let glyph_px = round_size(canvas_px);
    unsafe {
        let (dib, bits) = draw_glyph_dib(codepoint, canvas_px, glyph_px)?;

        // Premultiplied alpha: attenuate each channel by the coverage and put the coverage in α.
        let pixel_count = (canvas_px * canvas_px) as usize;
        let px = std::slice::from_raw_parts_mut(bits, pixel_count * 4);
        let (r, g, b) = (
            (color.0 & 0xFF) as u16,
            ((color.0 >> 8) & 0xFF) as u16,
            ((color.0 >> 16) & 0xFF) as u16,
        );
        for chunk in px.as_chunks_mut::<4>().0 {
            // It is grayscale, so all channels are equal. Take any one as the coverage.
            let coverage = chunk[0] as u16;
            chunk[0] = (b * coverage / 255) as u8;
            chunk[1] = (g * coverage / 255) as u8;
            chunk[2] = (r * coverage / 255) as u8;
            chunk[3] = coverage as u8;
        }

        Some(dib)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_size_snaps_to_nearest_crisp_value() {
        assert_eq!(round_size(16), 16);
        assert_eq!(round_size(18), 16);
        assert_eq!(round_size(19), 20);
        assert_eq!(round_size(22), 20);
        assert_eq!(round_size(23), 24);
        assert_eq!(round_size(28), 24);
        assert_eq!(round_size(29), 32);
        // The canvas sizes at high DPI (200% → 48px, 300% → 72px) round the glyph font down to
        // the upper limit of 32px. The canvas itself is still allocated at the DPI-converted size
        // and the glyph is placed at its center (render_hicon), so the size relative to the
        // button follows the DPI while blur is avoided.
        assert_eq!(round_size(48), 32);
        assert_eq!(round_size(72), 32);
    }

    #[test]
    fn render_menu_bitmap_rejects_nonpositive_size() {
        assert!(render_menu_bitmap(glyph::COPY, 0, COLORREF(0x00FF_FFFF)).is_none());
        assert!(render_menu_bitmap(glyph::COPY, -8, COLORREF(0x00FF_FFFF)).is_none());
    }

    /// The name tags of the custom icons (#2607) are inside the reserved band and do not
    /// duplicate.
    ///
    /// Placing one outside the band could make a name tag out of the same number as a glyph that
    /// really exists in the font (the table is looked up first, so the picture becomes the SVG,
    /// but the font glyph of that number can no longer be used elsewhere). With a duplicate, the
    /// later row is never looked up.
    #[test]
    fn custom_icons_are_in_reserved_range_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for (cp, _) in CUSTOM_ICONS {
            assert!(
                CUSTOM_RANGE.contains(cp),
                "U+{cp:04X} is outside the reserved band"
            );
            assert!(seen.insert(*cp), "U+{cp:04X} is duplicated");
        }
    }

    /// All the originals of the custom icons can be read, and none becomes empty at any of the
    /// recommended sizes (#2607).
    ///
    /// If an SVG is broken or its lines are so thin that they vanish, that button silently loses
    /// its picture.
    #[test]
    fn custom_icons_render_nonempty_at_crisp_sizes() {
        for (cp, _) in CUSTOM_ICONS {
            for size in CRISP_SIZES {
                let coverage = custom_coverage(*cp, size)
                    .unwrap_or_else(|| panic!("U+{cp:04X} cannot be drawn"));
                assert_eq!(coverage.len(), (size * size) as usize);
                // If there is not a single pixel at half density or more, it is the same as not
                // being visible.
                assert!(
                    coverage.iter().any(|&c| c >= 128),
                    "U+{cp:04X} is empty at {size}px"
                );
            }
        }
    }

    /// When the DPI-converted canvas is larger than the recommended size, a custom icon is drawn
    /// at the recommended size and placed at the center, as with a font glyph (#2607).
    ///
    /// Stretching it over the whole canvas makes it larger than a font glyph, and placing it at
    /// the top left makes it lopsided inside the button.
    #[test]
    fn custom_icon_is_centered_in_larger_canvas() {
        let (canvas, glyph_px) = (48, 32);
        let (dib, bits) = unsafe { draw_glyph_dib(glyph::SPLIT, canvas, glyph_px) }
            .expect("custom icon must draw");
        let px = unsafe { std::slice::from_raw_parts(bits, (canvas * canvas * 4) as usize) };
        // Take the bounding rectangle of the pixels that have lines, as (min, max) per axis.
        let (mut xs, mut ys) = ((canvas, -1), (canvas, -1));
        for (i, p) in px.as_chunks::<4>().0.iter().enumerate() {
            if p[0] > 0 {
                let (x, y) = (i as i32 % canvas, i as i32 / canvas);
                xs = (xs.0.min(x), xs.1.max(x));
                ys = (ys.0.min(y), ys.1.max(y));
            }
        }
        unsafe {
            let _ = DeleteObject(HGDIOBJ(dib.0));
        }
        let offset = (canvas - glyph_px) / 2;
        assert!(xs.1 >= 0, "nothing is drawn");
        for (axis, (min, max)) in [("x", xs), ("y", ys)] {
            // It is not stretched or lopsided (it fits inside the frame of the recommended size
            // at the center).
            assert!(
                min >= offset && max < offset + glyph_px,
                "the picture sticks out of the central {glyph_px}px square in the {axis} direction (min={min}, max={max})"
            );
            // It is not drawn shrunk (the picture spans at least half of the frame of the
            // recommended size).
            assert!(
                max - min >= glyph_px / 2,
                "the picture is too small in the {axis} direction (min={min}, max={max})"
            );
        }
    }

    /// The name tags of the custom icons are in neither of the installed icon fonts (#2607).
    ///
    /// [`CUSTOM_RANGE`] was chosen as a free band of both fonts. If a font has a glyph at the same
    /// number, a place that tried to use the font glyph of that number is silently swapped for
    /// the SVG picture. A font that is not installed cannot be measured, so it is skipped.
    #[test]
    fn custom_icon_codepoints_are_absent_from_icon_fonts() {
        for face in [FLUENT_FACE, MDL2_FACE] {
            for (cp, _) in CUSTOM_ICONS {
                assert_ne!(
                    face_has_glyph(face, *cp),
                    Some(true),
                    "{face} has a glyph at the name tag U+{cp:04X} of a custom icon"
                );
            }
        }
    }

    /// The `HICON` of a custom icon is painted in the specified color (#2607). The theme color,
    /// the disabled color and the high-contrast color all arrive through this color argument, so
    /// if this does not work, none of them is followed.
    #[test]
    fn render_hicon_tints_custom_icon() {
        use windows::Win32::Graphics::Gdi::GetBitmapBits;
        use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo};

        let size = 24;
        // COLORREF is 0x00BBGGRR.
        let color = COLORREF(0x0030_6090);
        let icon = render_hicon(glyph::SPLIT, size, color).expect("custom icon must render");
        let mut info = ICONINFO::default();
        let mut buf = vec![0u8; (size * size * 4) as usize];
        unsafe {
            GetIconInfo(icon, &mut info).expect("GetIconInfo");
            GetBitmapBits(
                info.hbmColor,
                buf.len() as i32,
                buf.as_mut_ptr() as *mut std::ffi::c_void,
            );
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
            let _ = DestroyIcon(icon);
        }
        let opaque: Vec<_> = buf.as_chunks::<4>().0.iter().filter(|p| p[3] > 0).collect();
        assert!(!opaque.is_empty(), "nothing is drawn");
        for p in opaque {
            assert_eq!(
                (p[0], p[1], p[2]),
                (0x30, 0x60, 0x90),
                "the color is not applied"
            );
        }
    }

    #[test]
    fn render_menu_bitmap_is_premultiplied_and_tinted() {
        // The same invariant must hold for both a font glyph and a custom icon (#2607).
        for code in [glyph::COPY, glyph::SPLIT] {
            assert_menu_bitmap_is_premultiplied_and_tinted(code);
        }
    }

    fn assert_menu_bitmap_is_premultiplied_and_tinted(code: u16) {
        use windows::Win32::Graphics::Gdi::GetBitmapBits;

        // Draw the glyph in white (0x00FFFFFF = all of BGR 255). With premultiplied alpha, no
        // color channel may exceed α (the coverage), and since it is white, a pixel with coverage
        // has color==alpha.
        let size = 16;
        let hbmp = render_menu_bitmap(code, size, COLORREF(0x00FF_FFFF))
            .expect("valid glyph/size must yield a bitmap");

        let mut buf = vec![0u8; (size * size * 4) as usize];
        // SAFETY: hbmp is a 32bpp DIB of size×size. buf already holds room for all its pixels.
        let copied = unsafe {
            GetBitmapBits(
                hbmp,
                buf.len() as i32,
                buf.as_mut_ptr() as *mut std::ffi::c_void,
            )
        };
        // SAFETY: Releases the HBITMAP that this test owns.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
        }
        assert_eq!(
            copied as usize,
            buf.len(),
            "GetBitmapBits must fill the buffer"
        );

        let mut any_opaque = false;
        for px in buf.as_chunks::<4>().0 {
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            // Premultiplied invariant: no color channel exceeds α.
            assert!(
                b <= a && g <= a && r <= a,
                "premultiplied invariant violated"
            );
            if a > 0 {
                any_opaque = true;
                // It is a white tint, so a covered pixel has color==alpha (no attenuation).
                assert_eq!((b, g, r), (a, a, a), "white tint must keep color == alpha");
            }
        }
        assert!(any_opaque, "glyph must produce at least one opaque pixel");
    }
}
