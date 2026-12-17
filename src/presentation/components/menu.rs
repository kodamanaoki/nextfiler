//! The menu bar layout, and the canon of the command ids (`IDM_*`).
//!
//! # Numbering rule for command ids (#1015, #1158)
//!
//! - An `IDM_*` is always defined inside `define_menu_ids!`. The macro generates the constants and
//!   the list of all ids [`ALL_MENU_IDS`] from the same input, so an id can never be left out of
//!   the list.
//! - **Do not write the value.** Values are assigned automatically in declaration order from
//!   `MENU_ID_BASE`, so a new command only needs one line added at a place close to it in meaning.
//! - Inserting or deleting in the middle shifts the values of the ids that follow. This does not
//!   matter: no value is persisted anywhere (the config's `[keybindings]` looks commands up by
//!   **name**), and every reference goes through a constant. A raw numeric literal is forbidden by
//!   `registry_ids_are_defined_in_menu`.
//! - From `0x8000` on is the band lent to the shell context menu (#797)
//!   ([`SHELL_CMD_FIRST`](crate::presentation::itemviews::shell_context_menu::SHELL_CMD_FIRST)
//!   ..=`SHELL_CMD_LAST`). `IDM_*` never steps into this band (`menu_ids_stay_below_shell_band`).
//!
//! ## Why hand-written values were dropped (#1158)
//!
//! The old rule was "a new id is the maximum of [`ALL_MENU_IDS`] + 1". This **breaks with parallel
//! PRs**. Each PR looks at the maximum on its own branch, so everyone takes the same number, and
//! `menu_ids_are_unique` stays green on every branch until the collision shows up after the merge.
//! In #1156 three PRs (#40 / #877 / #1105) all took 208, and once the first two had entered `main`
//! the full CI went red on every branch forked from `origin/main`. With automatic numbering in
//! declaration order, the values are unique automatically even when branches that appended at
//! different positions are merged (appending at the same position shows up as a git conflict).
//!
//! # Defining is not enough to make it work (#1197)
//!
//! When you add an id, also add a branch to `dispatch_commands!` in
//! [`command_handler`](crate::presentation::command_handler). A state where only the definition,
//! the listing and the registry entry exist becomes "the menu has the item, but pressing it does
//! nothing" (the [`IDM_HELP_ABOUT`] of #1183). `every_command_id_reaches_a_handler` watches the
//! coverage of [`ALL_MENU_IDS`].
//!
//! A duplicate id **passes the compiler and the tests and first shows up as wrong behavior on a
//! real machine**. In #862 the newly added permanent-deletion id collided with the distant
//! [`IDM_EDIT_CUT`], and Shift+Delete ran "Cut" and opened the destination dialog. The mechanism
//! above and the tests prevent this from happening again.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{HMENU, SetMenu};

/// The first value assigned to `IDM_*` (#1158). From there it grows by 1 in declaration order.
///
/// It starts in the three-digit range so that the ids are easy to tell apart in the log from the
/// small Win32-side values such as dialog control ids. On the upper side there is room for about
/// 4000 up to the "New" template band ([`SHELLNEW_CMD_FIRST`], `0x1000`), and
/// `shellnew_band_is_disjoint_from_other_ids` watches it.
const MENU_ID_BASE: usize = 100;

/// Numbers the command ids (`IDM_*`) in declaration order and at the same time generates the list
/// of all ids [`ALL_MENU_IDS`] (#1015, #1158).
///
/// Do not write the value (it is the sequence from [`MENU_ID_BASE`]). Even when parallel PRs
/// append at different positions the values become unique automatically after the merge, so
/// "green on each branch, colliding only after the merge" (#1156) structurally cannot happen. The
/// definitions and the list are derived from the same input, so "a constant was added but left out
/// of the list and slipped past the check" cannot happen either. The doc comment of each constant
/// can be written as it is.
///
/// ```ignore
/// define_menu_ids! {
///     /// Description.
///     IDM_FILE_OPEN;
/// }
/// ```
macro_rules! define_menu_ids {
    ($(
        $(#[$attr:meta])*
        $name:ident;
    )*) => {
        /// A helper that turns declaration order into a value (#1158). The discriminants of a
        /// fieldless enum are assigned 0, 1, 2 … in declaration order, and `as usize` is a constant
        /// expression, so it can be used as is for the id offset. A form that counts with a
        /// recursive macro is not used: the number of expansion levels grows with the number of
        /// constants and hits `recursion_limit` (default 128).
        #[allow(non_camel_case_types, clippy::enum_variant_names)]
        enum MenuIdIndex {
            $($name),*
        }

        $(
            $(#[$attr])*
            pub const $name: usize = MENU_ID_BASE + MenuIdIndex::$name as usize;
        )*

        /// The list of all defined command ids (constant name, value). `define_menu_ids!`
        /// generates it together with the constant definitions, so it need not be maintained by
        /// hand. It is the basis of the duplicate check and the band boundary check.
        pub const ALL_MENU_IDS: &[(&str, usize)] = &[$((stringify!($name), $name)),*];
    };
}

define_menu_ids! {

    // Menu Command IDs
    IDM_FILE_OPEN;
    /// Opens a new top-level window at the current location of the active tab (#798).
    IDM_FILE_NEW_WINDOW;
    IDM_FILE_EXIT;
    IDM_DIR_NEW;
    /// Creates a new folder and moves the selected items into it together (#1412).
    IDM_DIR_NEW_WITH_SELECTION;
    IDM_TOGGLE_REGISTERED_FOLDER;
    IDM_SHOW_REGISTERED_FOLDER_DIALOG;
    IDM_TOGGLE_REGISTERED_FOLDER_ITEM;
    /// Toggles adding/removing the folder selected in the list to/from Pinned (#657).
    IDM_TOGGLE_PINNED_ITEM;
    /// Unpins a pin node of the tree (#657).
    IDM_UNPIN;
    IDM_EDIT_COPY;
    IDM_EDIT_MOVE;
    /// Hierarchy-preserving copy (#1645). Carries the selected items to the destination,
    /// recreating the location the list attached to each one beneath it. Not placed on the menu
    /// bar; it is called from the command palette and from `[keybindings]`.
    IDM_EDIT_COPY_KEEP_FOLDERS;
    /// Hierarchy-preserving move (#1645). The move version of [`IDM_EDIT_COPY_KEEP_FOLDERS`].
    IDM_EDIT_MOVE_KEEP_FOLDERS;
    /// Flatten copy (#1479). Carries the selected items directly under the destination, folding
    /// the location the list attached to each one into its name. The opposite direction of
    /// [`IDM_EDIT_COPY_KEEP_FOLDERS`]: the collection is the same, only the placement differs.
    IDM_EDIT_COPY_FLATTEN;
    /// Flatten move (#1479). The move version of [`IDM_EDIT_COPY_FLATTEN`].
    IDM_EDIT_MOVE_FLATTEN;
    /// Copy under another name (#1473). Carries one selected item, changing its name in the
    /// destination input dialog. Not placed on the menu bar; it is called from the command palette
    /// and from `[keybindings]`.
    IDM_EDIT_COPY_AS;
    /// Move under another name (#1473). The move version of [`IDM_EDIT_COPY_AS`].
    IDM_EDIT_MOVE_AS;
    /// Conditional copy (#1451). Picks a saved filter and carries only what matches.
    IDM_EDIT_COPY_FILTERED;
    /// Conditional move (#1451). The move version of [`IDM_EDIT_COPY_FILTERED`].
    IDM_EDIT_MOVE_FILTERED;
    /// Copy excluding (#1406). Enter an exclude pattern and carry only what does not match.
    IDM_EDIT_COPY_EXCLUDING;
    /// Move excluding (#1406). The move version of [`IDM_EDIT_COPY_EXCLUDING`].
    IDM_EDIT_MOVE_EXCLUDING;
    /// Conditional delete (#2240). Picks a saved filter and sends only what matches to the
    /// Recycle Bin.
    IDM_EDIT_DELETE_FILTERED;
    /// Lift the contents of a folder (#1439). Moves the direct children of the selected folder to
    /// the current folder and removes the folder that became empty. Not placed on the menu bar; it
    /// is called from the command palette, the context menu and `[keybindings]`.
    IDM_EDIT_LIFT_CONTENTS;
    IDM_EDIT_DELETE;
    /// Permanent deletion that bypasses the Recycle Bin (#862, `Shift+Delete` / `Ctrl+D`). Not
    /// subject to Undo.
    IDM_EDIT_DELETE_PERMANENT;
    IDM_EDIT_RENAME;
    IDM_EDIT_SELECT_ALL;
    IDM_EDIT_UNDO;
    IDM_EDIT_REDO;
    IDM_EDIT_UNDO_HISTORY;
    IDM_VIEW_REFRESH;
    /// Toggles the pause of auto update (directory watching) (#1375). While paused, neither the
    /// list nor the tree follows external changes, and the existence check of the displayed
    /// folder also stops. Session only; not saved.
    IDM_VIEW_AUTO_UPDATE;
    /// Toggles continuous path sync (navigation sync) (#1432). While on, the other pane follows
    /// the navigation of one pane. Session only; not saved.
    IDM_VIEW_NAV_SYNC;
    IDM_VIEW_TREE;
    /// Realigns the expansion and selection of the tree to the current location of the active
    /// pane (#1752). The tree follows the URL automatically in
    /// [`TreeViewPanel`](crate::presentation::panels::TreeViewPanel), but there was no route back
    /// to the current location after the user collapsed nodes or scrolled by hand
    /// ([`IDM_VIEW_REFRESH`] updates only the list of the active pane).
    IDM_TREE_REVEAL_CURRENT;
    /// Collapses all nodes of the tree (#1752). Pairs with [`IDM_TREE_REVEAL_CURRENT`]. The
    /// collapse of a section heading goes into `collapsed_tree_sections` on save (#659).
    IDM_TREE_COLLAPSE_ALL;
    /// Collapses everything except the branch leading to the current folder (#1468).
    /// [`IDM_TREE_COLLAPSE_ALL`] loses sight of the current location too, whereas this one
    /// collapses and keeps the current location visible.
    IDM_TREE_COLLAPSE_OTHERS;
    /// Enters the input that filters the tree (#1447). Enters the same tree filter mode
    /// (`OmnibarMode::TreeFilter`) as `/` while the tree has focus. Also listed in the margin menu
    /// of the tree.
    IDM_TREE_FILTER;
    /// Toggles the lock of the tree selection (#1898). While locked, the pane does not navigate
    /// when the selection moves, and Enter navigates to the selected node. Session only. Also
    /// listed in the margin menu of the tree.
    IDM_TREE_LOCK;
    /// Toggles showing and hiding the toolbar (command bar, #677) (#1505). Only the lower row of
    /// the header band is hidden; the address bar row remains. Persisted to
    /// `window.show_toolbar`.
    IDM_VIEW_TOOLBAR;
    /// Toggles showing and hiding the folder bar (the permanent bar of bookmarks, #1431). Adds one
    /// row below the command bar row of the header band. Persisted to `window.show_folder_bar`.
    IDM_VIEW_FOLDER_BAR;
    /// Toggles showing and hiding the status bar (#1505). The cloud connection icon is a part of
    /// the status bar, so it is hidden together. Persisted to `window.show_status_bar`.
    IDM_VIEW_STATUS_BAR;
    /// Toggles the content pane between Details and grid (large icon) display (#535).
    IDM_VIEW_GRID;
    /// Sets the icon size of the grid display to medium (96px frame) (#883). If Details is
    /// showing, switches to the grid. Persisted per folder to `ViewProperties.icon_size` (the #478
    /// route).
    IDM_VIEW_ICON_SIZE_MEDIUM;
    /// Sets the icon size of the grid display to large (144px frame) (#883).
    IDM_VIEW_ICON_SIZE_LARGE;
    /// Sets the icon size of the grid display to extra large (192px frame) (#883).
    IDM_VIEW_ICON_SIZE_EXTRA_LARGE;
    /// Changes the sort key and the direction from the keyboard and the palette (#1480). The 5
    /// keys and the 2 directions are each treated as an exclusive radio group. No default key is
    /// assigned.
    IDM_VIEW_SORT_NAME;
    IDM_VIEW_SORT_SIZE;
    IDM_VIEW_SORT_MODIFIED;
    IDM_VIEW_SORT_CREATED;
    IDM_VIEW_SORT_TYPE;
    /// Sorting by the 6 fields of the metadata (#1385) (#2571).
    IDM_VIEW_SORT_DATE_TAKEN;
    IDM_VIEW_SORT_DIMENSIONS;
    IDM_VIEW_SORT_TITLE;
    IDM_VIEW_SORT_ARTIST;
    IDM_VIEW_SORT_ALBUM;
    IDM_VIEW_SORT_PAGES;
    IDM_VIEW_SORT_ASCENDING;
    IDM_VIEW_SORT_DESCENDING;
    IDM_VIEW_SORT_NEXT_ROLE;
    IDM_VIEW_SORT_PREV_ROLE;
    /// Opens the popup that picks the sort key and the direction (#1480).
    IDM_VIEW_SORT_MENU;
    /// Opens the popup that picks the group key (#2570). The 12 keys are listed here.
    IDM_VIEW_GROUP_MENU;
    /// The secondary sort keys (multi-level sort, #1462). "Then sort by X" is the same operation
    /// as Ctrl+click (add to the secondary keys / cycle the direction / remove). They are listed in
    /// the submenu of the sort popup. No default key is assigned.
    IDM_VIEW_SORT_THEN_NAME;
    IDM_VIEW_SORT_THEN_SIZE;
    IDM_VIEW_SORT_THEN_MODIFIED;
    IDM_VIEW_SORT_THEN_CREATED;
    IDM_VIEW_SORT_THEN_TYPE;
    IDM_VIEW_SORT_THEN_DATE_TAKEN;
    IDM_VIEW_SORT_THEN_DIMENSIONS;
    IDM_VIEW_SORT_THEN_TITLE;
    IDM_VIEW_SORT_THEN_ARTIST;
    IDM_VIEW_SORT_THEN_ALBUM;
    IDM_VIEW_SORT_THEN_PAGES;
    /// Removes all secondary keys (#1462).
    IDM_VIEW_SORT_CLEAR_SECONDARY;
    /// The keys of the group display of Details (#880). 12 of them (the 6 metadata ones are #2570),
    /// treated as an exclusive radio group. Not placed on the menu bar but in the popup of
    /// `IDM_VIEW_GROUP_MENU`, and persisted per folder to `ViewProperties.group_role` (the #478
    /// route). The order inside a group stays that of the current sort (grouping is a later-stage
    /// projection that stably redistributes the already sorted display order).
    IDM_VIEW_GROUP_NONE;
    IDM_VIEW_GROUP_NAME;
    IDM_VIEW_GROUP_TYPE;
    IDM_VIEW_GROUP_MODIFIED;
    /// Groups by created date (#1500). The buckets of the headings are the same as for modified
    /// date (today / yesterday / this week …).
    IDM_VIEW_GROUP_CREATED;
    IDM_VIEW_GROUP_SIZE;
    IDM_VIEW_GROUP_DATE_TAKEN;
    IDM_VIEW_GROUP_DIMENSIONS;
    IDM_VIEW_GROUP_TITLE;
    IDM_VIEW_GROUP_ARTIST;
    IDM_VIEW_GROUP_ALBUM;
    IDM_VIEW_GROUP_PAGES;
    /// Toggles showing/hiding hidden files (`FILE_ATTRIBUTE_HIDDEN`) (#835). Persisted per folder
    /// to `ViewProperties.show_hidden` (the #478 route).
    IDM_VIEW_SHOW_HIDDEN;
    /// Subfolder flattening toggle (#1424). Navigates to `search://{current folder}?flatten=1`,
    /// which merges every item under the current folder into one list; releasing it returns to the
    /// original folder.
    IDM_VIEW_FLATTEN_SUBFOLDERS;
    /// Temporary release of the always-hidden patterns (#1457). Session only; not saved.
    IDM_VIEW_SUSPEND_GLOBAL_HIDE;
    /// Opens the popup that picks an instant filter preset (#1356). Adds a built-in condition such
    /// as "Modified today", "Modified this week (from Monday)" or "1 MB or larger" to the input box
    /// as a token. It has no default key (it is started from the menu and the command palette).
    IDM_FILTER_PRESET;
    /// Moves the matching word of the instant filter to held, or releases it (#1347). While held,
    /// the same matching word is re-applied at every rebuild even when moving to another folder.
    /// By default it affects only the display. When the setting `[filter] held_scopes_operations`
    /// (`IDM_FILTER_HOLD_SCOPE`) is on, it also affects copy / move and the folder size (#2229).
    IDM_FILTER_HOLD;
    /// Switches whether the matching word of the held filter also applies to copy / move of
    /// selected folders and to the computation of the folder size beneath them (#2229). Off by
    /// default.
    IDM_FILTER_HOLD_SCOPE;
    /// The "visible columns" menu item of the right-click on the column header (#836). Toggles
    /// showing/hiding each column of Details, and persists it per folder to
    /// `ViewProperties.visible_columns` (the #478 route). The Name column is required, so it is
    /// shown as a disabled item (checked, not toggleable). The item is only listed and fires no
    /// command, so this id alone has no branch (`UNDISPATCHED_ON_PURPOSE`, #1197).
    IDM_VIEW_COL_NAME;
    IDM_VIEW_COL_SIZE;
    IDM_VIEW_COL_TYPE;
    IDM_VIEW_COL_MODIFIED;
    /// The "Created" column (#1500). Hidden by default; it is shown and hidden from here.
    IDM_VIEW_COL_CREATED;
    /// The "Status" column for the cloud sync state (#1105). Hidden by default; it is shown and
    /// hidden from here.
    IDM_VIEW_COL_STATUS;
    /// The "Zone" column for `Zone.Identifier` (#1373). Hidden by default; it is shown and hidden
    /// from here.
    IDM_VIEW_COL_ZONE;
    /// The "Tags" column for file tags (#1317). Hidden by default; it is shown and hidden from
    /// here.
    IDM_VIEW_COL_TAGS;
    /// The columns of the item metadata (#1385). All are hidden by default and are shown and
    /// hidden from here. The values of all 6 columns come from one read of `RoleKind::Metadata`.
    IDM_VIEW_COL_DATE_TAKEN;
    IDM_VIEW_COL_DIMENSIONS;
    IDM_VIEW_COL_TITLE;
    IDM_VIEW_COL_ARTIST;
    IDM_VIEW_COL_ALBUM;
    IDM_VIEW_COL_PAGES;
    /// Fits the width of the one right-clicked column to its content (autofit, #1499).
    ///
    /// **Which column is not carried by the command id.** The target column is decided from the
    /// coordinates at the moment the menu was opened, so routing it through `WM_COMMAND` would grab
    /// a different column if the visible columns changed before the item was pressed (#1440). The
    /// stable ID is carried in the popup's payload and executed right after the popup closes, so
    /// these 2 ids have no branch in `dispatch_commands!` (`UNDISPATCHED_ON_PURPOSE`, #1197).
    IDM_VIEW_COL_AUTOFIT;
    /// Fits the widths of all displayed columns to their content (autofit, #1499).
    IDM_VIEW_COL_AUTOFIT_ALL;
    /// Applies the view settings of the current folder recursively to all subfolders beneath it
    /// (#485; equivalent to Dolphin's ApplyViewPropsJob). Called from the View menu and from the
    /// right-click of the file list.
    IDM_VIEW_APPLY_VIEWPROPS;
    /// Discards the individual view settings of the current folder (the `folder_views` entry of
    /// #478) and returns to the defaults (#1492). What it returns to is the global default
    /// (`view_defaults`); it only removes the entry, so the folder takes the same resolution route
    /// as an unconfigured folder. The reverse operation of [`IDM_VIEW_APPLY_VIEWPROPS`].
    IDM_VIEW_RESET_VIEWPROPS;
    /// Toggles the display of the Preview Pane (#795, `F3`). Turns the right-docked preview area
    /// on/off. There used to be a second destination, the Quick Look popup (#40), but its
    /// creation route was shared and only the container differed, so #1531 unified it here.
    IDM_VIEW_PREVIEW;
    /// Toggles the display of the details pane (#1507). Opens/closes the same right dock as the
    /// Preview Pane, on the Details (metadata) tab. If the dock already shows the Details tab it
    /// closes; if it shows the Preview tab it switches to the Details tab. No default key is
    /// handed out.
    IDM_VIEW_INFO_PANE;
    /// Shows the side pane in a floating window / returns it to the right dock (#1443). If it is
    /// closed, opens it in a floating window. No default key is handed out.
    IDM_VIEW_PREVIEW_WINDOW;
    /// Switches whether the floating window is always on top (#1443). No default key is handed
    /// out.
    IDM_VIEW_PREVIEW_WINDOW_TOPMOST;
    /// Swaps the tab of the side pane between [Details | Preview] (#2611). It does not open or
    /// close (does nothing if the pane is closed). No default key is handed out.
    IDM_VIEW_SWITCH_SIDE_PANE_TAB;
    /// Re-reads the text being previewed in another character encoding (#1361). Pressing it opens
    /// a popup of candidates, and decodes again with the chosen encoding **without re-reading**
    /// (the raw bytes are held). The choice is valid only while that file is displayed, and
    /// returns to auto-detection when the selection moves.
    IDM_PREVIEW_ENCODING;
    /// Loads the rest of the preview body (#2002). By default only the first 256KiB is read (the
    /// cost of putting the body into the EDIT is about 93 ms/MiB on the UI thread, paid every time
    /// the selection moves), so only when the rest is needed does the user re-read from here up to
    /// 8MiB.
    IDM_PREVIEW_LOAD_FULL;
    /// Loads, at the user's instruction, a file whose automatic loading was stopped by an exclude
    /// pattern (#1471). What was stopped is "reading just because it was selected", not reading
    /// itself.
    IDM_PREVIEW_LOAD_EXCLUDED;
    /// Rotates the image being previewed 90 degrees counterclockwise (#1488). It rotates **only
    /// the display** and does not rewrite the contents of the file. When the selection moves, it
    /// returns to the original orientation.
    IDM_PREVIEW_ROTATE_LEFT;
    /// Rotates the image being previewed 90 degrees clockwise (#1488).
    IDM_PREVIEW_ROTATE_RIGHT;
    /// Flips the image being previewed horizontally (#1488).
    IDM_PREVIEW_FLIP_HORIZONTAL;
    /// Flips the image being previewed vertically (#1488).
    IDM_PREVIEW_FLIP_VERTICAL;
    /// Shows the image being previewed at actual size (100%) (#1488). It is not a toggle, so
    /// nothing happens if it is already at actual size (a different operation from the
    /// double-click's fit ⇄ actual size).
    IDM_PREVIEW_ZOOM_ACTUAL;
    /// Returns the image being previewed to the fit display that fits the frame (#1488).
    IDM_PREVIEW_ZOOM_FIT;
    /// Copies the image being previewed to the clipboard **in the orientation it is shown in**
    /// (#1488).
    IDM_PREVIEW_COPY_IMAGE;
    /// Copies the selected range of the preview body — rectangular (#2003) or linear — to the
    /// clipboard.
    IDM_PREVIEW_COPY_TEXT;
    /// Advances the preview to the next file (#1408). What actually happens is the cursor move of
    /// the list, and the preview switches following the cursor. Directories and `..` are skipped;
    /// only files are targeted.
    IDM_PREVIEW_NEXT;
    /// Returns the preview to the previous file (#1408). The reverse direction of
    /// `IDM_PREVIEW_NEXT`.
    IDM_PREVIEW_PREV;
    /// Starts / stops the slideshow of the preview (#2015). A timer triggers, at a fixed interval,
    /// the same advance as `IDM_PREVIEW_NEXT`.
    IDM_PREVIEW_SLIDESHOW;
    /// Re-reads the file names of an archive in another code page (#1502). Pressing it opens a
    /// popup of candidates, and the chosen code page applies to **that archive only**. The choice
    /// applies to both the listing (browsing) and extraction at once (the invariant of #1283), and
    /// is session only; it does not remain in the settings file.
    IDM_ARCHIVE_ENCODING;
    /// The user explicitly deposits the password of an archive (#2177). An archive with only its
    /// contents encrypted lists fine, so it never reaches the merge point that asks for the key,
    /// and rar is not subject to extraction, so there is no prompt of an extraction job either.
    /// Pressing it opens the same password dialog, deposits the key with `ArchivePassword` and
    /// redraws the preview. Session only.
    IDM_ARCHIVE_PASSWORD;
    /// Navigates to the parent folder (#677). Called from the "Up" of the command bar and from the
    /// command palette. Not placed on the menu bar (it duplicates Backspace).
    IDM_NAV_UP;
    /// Starts the Omnibar search mode (#649). Not placed on the menu bar; called from the command
    /// palette (#42).
    IDM_OMNIBAR_SEARCH;
    /// Picks a saved filter and searches with it (#1451). Not placed on the menu bar; called from
    /// the command palette. The popup it opens is
    /// [`saved_filter_menu`](crate::presentation::windows::window_state::saved_filter_menu).
    IDM_SEARCH_SAVED_FILTER;
    IDM_SETTINGS_OPEN;
    /// Exports the whole set of settings to an archive (#1504). The same flow as the "Backup"
    /// panel of the settings dialog is called directly from the menu / command palette / key
    /// binding.
    IDM_SETTINGS_EXPORT;
    /// Imports the whole set of settings from an archive (#1504). Asks for confirmation before
    /// replacing.
    IDM_SETTINGS_IMPORT;
    IDM_NET_M365_LOGIN;
    IDM_NET_M365_LOGOUT;
    IDM_NET_ODP_LOGIN;
    IDM_NET_ODP_LOGOUT;
    IDM_NET_SMB_CONNECT;
    IDM_NET_SMB_CONNECTIONS;
    IDM_NET_SFTP_CONNECT;
    IDM_NET_FTP_CONNECT;
    /// WebDAV connection (#870).
    IDM_NET_WEBDAV_CONNECT;
    /// S3 / S3-compatible storage connection (#407).
    IDM_NET_S3_CONNECT;
    /// Seafile connection (#2537).
    IDM_NET_SEAFILE_CONNECT;
    /// MEGA connection (#2536).
    IDM_NET_MEGA_CONNECT;
    /// Connection management for SFTP / FTP / WebDAV / S3 (list, new, edit, disconnect, delete,
    /// #1329).
    IDM_NET_CONNECTIONS;
    IDM_NET_GD_LOGIN;
    IDM_NET_GD_LOGOUT;
    IDM_CLOUD_MANAGE;
    IDM_NET_DROPBOX_LOGIN;
    IDM_NET_DROPBOX_LOGOUT;
    IDM_NET_BOX_LOGIN;
    IDM_NET_BOX_LOGOUT;
    IDM_NET_PCLOUD_LOGIN;
    IDM_NET_PCLOUD_LOGOUT;
    IDM_HELP_ABOUT;
    /// Opens the list of keyboard shortcuts (cheat sheet) (#906, `F1`). The list is assembled from
    /// the binding table [`BINDINGS`](crate::presentation::keyboard::binding::BINDINGS) and the
    /// `category` of [`command_registry`](crate::presentation::command_registry), so there is no
    /// need to follow a change of key bindings by hand.
    IDM_HELP_SHORTCUTS;

    // Context Menu Specific IDs
    IDM_FILE_PROPERTIES;
    IDM_EDIT_CUT;
    IDM_EDIT_RESTORE;

    // ===== Recycle Bin (#1326) =====
    //
    // [`IDM_EDIT_RESTORE`] only means something while the Recycle Bin is open, but the only route
    // to get there was the Recycle Bin node of the tree, so it could not be reached once the tree
    // was hidden. The following 3 also let "open → restore / empty" through the menu and the
    // command palette.
    /// Opens the Recycle Bin in the active pane. Has no default key binding (#1381).
    IDM_GO_RECYCLE_BIN;
    /// Opens the set-aside folder of the Virtual Trash (#1434) in the active pane. Has no key
    /// binding.
    IDM_GO_VIRTUAL_TRASH;
    /// Restores all items of the Recycle Bin to their original locations. Enabled only while the
    /// Recycle Bin is open.
    IDM_EDIT_RESTORE_ALL;
    /// Empties the Recycle Bin (permanent deletion). The confirmation is left to the OS dialog.
    IDM_EDIT_EMPTY_RECYCLE_BIN;

    // ===== Command IDs for keyboard actions (#878) =====
    //
    // Gives a Command ID to the actions that used to call the controller directly from a keyboard
    // match, and merges them into the chord→Command ID binding table
    // ([`keyboard::binding`](crate::presentation::keyboard::binding)) and the `WM_COMMAND`
    // dispatch.

    // -- list file operations --
    /// `N`: Creates a new empty file.
    IDM_FILE_NEW;
    /// `E`: Opens the file on the cursor row in the editor (#1886 / #1490). The app that opens it
    /// is the one specified by the setting `[editor] command` if present, otherwise the `edit`
    /// verb of the association. Only a user who set `[editor] multiple` reaches a multiple
    /// selection of checked items.
    IDM_FILE_EDIT;
    /// `I`: The shell's property sheet for the item selected in the list (command name
    /// `information`). A different action from the attribute-change dialog of
    /// `A`=[`IDM_FILE_PROPERTIES`] (`attributes`) (#1528).
    IDM_FILE_INFO;
    /// `B`: Duplicates the selected files.
    IDM_FILE_DUPLICATE;
    /// `X`: Executes the selected files.
    IDM_FILE_EXECUTE;
    /// `V`: Opens the selected files with the **viewer app registered in the settings** (#855). A
    /// slot for a view-only app, independent of both the default app of the association
    /// (`X`=[`IDM_FILE_EXECUTE`]) and the edit verb (`E`=[`IDM_FILE_EDIT`]). When none is
    /// registered, or for a directory or a non-local item, it tells the user with a toast and does
    /// not launch.
    IDM_FILE_VIEW;
    /// `P`: Compresses the selected items (creates an archive).
    IDM_FILE_COMPRESS;
    /// `U`: Extracts the selected archives.
    IDM_FILE_EXTRACT;
    /// Splits the selected file into parts of a specified size (#868). Has no default key
    /// binding.
    IDM_FILE_SPLIT;
    /// Joins the original file from the first of the selected numbered parts (`.001`) (#868). Has
    /// no default key binding.
    IDM_FILE_JOIN;
    /// `T`: Updates the timestamps of the selected items.
    IDM_FILE_TIMESTAMP;
    /// Removes the `Zone.Identifier` (Mark of the Web) of the selected items in bulk (#1373). Has
    /// no default key binding. Folders are processed recursively beneath them.
    IDM_FILE_UNBLOCK;
    /// `^` (CARET): Toggles the current folder in Pinned (#657). Pairs with `Q`=bookmark. A
    /// different action from [`IDM_TOGGLE_PINNED_ITEM`] for the item selected in the list (the
    /// current folder itself is the target).
    IDM_PIN_FOLDER;
    /// `Ctrl+K`: Copy-transfers the selected items to a bookmark.
    IDM_TRANSFER_REGISTERED_COPY;
    /// `Ctrl+M`: Move-transfers the selected items to a bookmark.
    IDM_TRANSFER_REGISTERED_MOVE;
    /// Copy-transfers the selected items to the folder chosen in the hierarchical menu of
    /// bookmarks (the cascade destination menu, #1359). No default key (from the palette, by name
    /// in `[keybindings]`, and from "Browse Tree…" of the bookmark dialog).
    IDM_TRANSFER_CASCADE_COPY;
    /// The move version of [`IDM_TRANSFER_CASCADE_COPY`] (#1359).
    IDM_TRANSFER_CASCADE_MOVE;

    // -- tree-focus versions (same key, but a different action from the list) --
    /// Tree `I`: The shell's property sheet for the path selected in the tree (command name
    /// `folder-information`). A different route (path-specified) from list `I`=[`IDM_FILE_INFO`].
    IDM_TREE_INFO;
    /// Tree `A`: The attributes of the path selected in the tree (command name
    /// `folder-attributes`). A different route (path-specified) from list
    /// `A`=[`IDM_FILE_PROPERTIES`].
    IDM_TREE_ATTRIBUTES;
    /// Tree `T`: Updates the timestamps of the path selected in the tree (currently an
    /// unimplemented reserved no-op).
    IDM_TREE_TIMESTAMP;

    // -- display mode / Omnibar --
    /// `1`: Switches to single-pane display.
    IDM_VIEW_SINGLE_PANE;
    /// `2`: Switches to two-pane display.
    IDM_VIEW_DUAL_PANE;
    /// `4`: Moves focus to the address bar (Omnibar) edit mode (#676).
    IDM_OMNIBAR_EDIT;

    // -- selection / navigation --
    /// `Space`: Toggles the selection of the focused item and moves to the next item.
    IDM_SELECT_TOGGLE;
    /// `Home`: Toggles select all (select all ⇄ clear all). Different from [`IDM_EDIT_SELECT_ALL`],
    /// which always selects all.
    IDM_SELECT_ALL_TOGGLE;
    /// `Ctrl+Home`: Moves the focused item to the top (#1390). If the tree has focus, to the first
    /// node on the root side; otherwise to the first row of the list. Does not extend the
    /// selection.
    IDM_CURSOR_FIRST;
    /// `Ctrl+End`: Moves the focused item to the end (#1390). The reverse direction of
    /// [`IDM_CURSOR_FIRST`].
    IDM_CURSOR_LAST;
    /// `Ctrl+Shift+Home`: Moves the focused item to the top, extending the selection (#1390). The
    /// mark-linked version of [`IDM_CURSOR_FIRST`] (#1423). The tree has a single selection, so it
    /// ignores the extension.
    IDM_EXTEND_TO_FIRST;
    /// `Ctrl+Shift+End`: Moves the focused item to the end, extending the selection (#1390). The
    /// reverse direction of [`IDM_EXTEND_TO_FIRST`].
    IDM_EXTEND_TO_LAST;
    /// Toggles the marks with the pattern confirmed last (#860). If all matching rows are already
    /// marked it clears them, otherwise it sets them. A no-op if no pattern has been confirmed.
    /// Has no default key — #1525 gave up `End` and returned it to the ItemListView default of
    /// moving to the end (it is started from the menu and the command palette).
    IDM_MARK_PATTERN_TOGGLE;
    /// Marks by choosing from the popup of named presets (#1487). They are registered in the
    /// "Marks > Presets" of the settings dialog. Has no default key (it is started from the menu
    /// and the command palette).
    IDM_MARK_PATTERN_PRESET;
    /// `L`: Opens the destination dialog (Goto).
    IDM_NAV_GOTO;
    /// `\` (BACKSLASH): Navigates to the root of the current drive.
    IDM_NAV_ROOT;

    // -- tab operations (with Ctrl) --
    /// `Ctrl+Insert`: Opens the current path in a new tab.
    IDM_TAB_NEW;
    /// `Ctrl+F4`: Closes the active tab.
    IDM_TAB_CLOSE;
    /// `Ctrl+PageUp`: To the previous tab.
    IDM_TAB_PREV;
    /// `Ctrl+PageDown`: To the next tab.
    IDM_TAB_NEXT;
    /// Opens the folder at the cursor in a **background** new tab (#1418). Merges into the same
    /// [`tab_ops::open_path_in_background_tab`] as the middle click and the right-click menu. The
    /// target is the side that has focus (the selected node for the tree, the focused row of the
    /// list otherwise).
    ///
    /// [`tab_ops::open_path_in_background_tab`]:
    ///     crate::presentation::keyboard::tab_ops::open_path_in_background_tab
    IDM_TAB_OPEN_IN_NEW_TAB;

    // -- additional tab operations (#1428) --
    //
    // None has a default key (#2587 did not hand any out: principle 1 of #2584 §4).
    // `Ctrl+1` to `Ctrl+3` already switch the display mode (single / two panes / tree) through the
    // modifier fallback (the old dispatch compatibility that
    // `ctrl_fallback_preserves_non_alpha_commands` pins). Handing out only the free `Ctrl+4` to
    // `Ctrl+9` would put the numbers and the digits out of step, so, following #1379's "do not
    // hand out even if free", all of them are left to the command palette and `[keybindings]`.

    /// Opens the same location as the active tab in a new tab and switches to it (#1428).
    ///
    /// The difference from [`IDM_TAB_NEW`] is that it **does not look at the setting "New tabs
    /// open at" (#1261)**. That one opens `home://` when set to Home, so it would not be a
    /// duplicate.
    IDM_TAB_DUPLICATE;
    /// Moves the active tab to the other pane (#1417). The command itself is dimmed in a single
    /// pane (`is_dual_pane`). When the source pane has only one tab it is not narrowed here, and
    /// the executing side explains it with `toast-tab-move-last`. The dimming on the right-click
    /// menu (`TAB_MENU_ITEMS`) side uses [`tab_ops::transfer_availability`], which has both
    /// conditions.
    ///
    /// [`tab_ops::transfer_availability`]:
    ///     crate::presentation::keyboard::tab_ops::transfer_availability
    IDM_TAB_MOVE_TO_OTHER_PANE;
    /// Duplicates the active tab to the other pane (#1417). The command itself is dimmed in a
    /// single pane (`is_dual_pane`). The dimming on the right-click menu side uses
    /// [`tab_ops::transfer_availability`] (a duplicate has no condition on the number of tabs in
    /// the source pane).
    IDM_TAB_COPY_TO_OTHER_PANE;
    /// Closes all tabs except the active one (#1428).
    IDM_TAB_CLOSE_OTHERS;
    /// Closes all tabs to the left of the active tab (#1428).
    IDM_TAB_CLOSE_LEFT;
    /// Closes all tabs to the right of the active tab (#1428).
    IDM_TAB_CLOSE_RIGHT;
    /// Reopens the most recently closed tab (#1343). Does nothing if the history
    /// (`PaneManager::closed_tabs`) is empty.
    IDM_TAB_REOPEN_CLOSED;
    /// Opens the tab list in the Omnibar (#1392). Filters and picks from the open tabs and the
    /// closed tabs, then switches / reopens.
    IDM_TAB_LIST;
    /// Moves the active tab one to the left (#1428). The keyboard version of drag reordering
    /// (#901); does nothing at the edge (does not wrap around).
    IDM_TAB_MOVE_LEFT;
    /// Moves the active tab one to the right (#1428).
    IDM_TAB_MOVE_RIGHT;
    /// Switches to the 1st tab (#1428). Does nothing if it does not exist.
    IDM_TAB_SELECT_1;
    /// Switches to the 2nd tab (#1428).
    IDM_TAB_SELECT_2;
    /// Switches to the 3rd tab (#1428).
    IDM_TAB_SELECT_3;
    /// Switches to the 4th tab (#1428).
    IDM_TAB_SELECT_4;
    /// Switches to the 5th tab (#1428).
    IDM_TAB_SELECT_5;
    /// Switches to the 6th tab (#1428).
    IDM_TAB_SELECT_6;
    /// Switches to the 7th tab (#1428).
    IDM_TAB_SELECT_7;
    /// Switches to the 8th tab (#1428).
    IDM_TAB_SELECT_8;
    /// Switches to the last tab (#1428). Points to the end regardless of the number of tabs.
    IDM_TAB_SELECT_LAST;
    /// Toggles the lock of the active tab (#1395). Has no default key (it is started from the
    /// command palette, `[keybindings]` and the right-click menu of a tab; it is not on the menu
    /// bar).
    IDM_TAB_TOGGLE_LOCK;
    /// Saves the current tab layout of both panes under a name (#1396). Has no default key (it is
    /// started from the command palette and the right-click menu of a tab; it is not on the menu
    /// bar — the policy for `IDM_TAB_*` stays as in #1734).
    IDM_TAB_SET_SAVE;
    /// Picks a saved tab set and **replaces** the tabs with it (#1396).
    IDM_TAB_SET_OPEN;
    /// Picks a saved tab set and **appends** it (#1396).
    IDM_TAB_SET_APPEND;
    /// Picks a saved tab set and deletes it (#1396).
    IDM_TAB_SET_DELETE;
    /// Changes the custom name of the active tab (#1437). Has no default key (it is started from
    /// the command palette and the right-click menu of a tab; it is not on the menu bar — the
    /// policy for `IDM_TAB_*` stays as in #1734). It is executed through a modal post
    /// ([`ModalDialogKind::TabRename`] is posted to open it, #1940).
    ///
    /// [`ModalDialogKind::TabRename`]:
    ///     crate::presentation::windows::main_window::app_message::ModalDialogKind::TabRename
    IDM_TAB_RENAME;
    /// Removes the color band of a tab (#1437). Only for the right-click menu of a tab (delivered
    /// as `TabMenuCommand`; it is not on the palette or the menu bar).
    IDM_TAB_COLOR_NONE;
    /// Makes the color band of a tab red (#1437). Only for the right-click menu of a tab.
    IDM_TAB_COLOR_RED;
    /// Makes the color band of a tab orange (#1437). Only for the right-click menu of a tab.
    IDM_TAB_COLOR_ORANGE;
    /// Makes the color band of a tab yellow (#1437). Only for the right-click menu of a tab.
    IDM_TAB_COLOR_YELLOW;
    /// Makes the color band of a tab green (#1437). Only for the right-click menu of a tab.
    IDM_TAB_COLOR_GREEN;
    /// Makes the color band of a tab blue (#1437). Only for the right-click menu of a tab.
    IDM_TAB_COLOR_BLUE;
    /// Makes the color band of a tab purple (#1437). Only for the right-click menu of a tab.
    IDM_TAB_COLOR_PURPLE;
    /// Makes the color band of a tab gray (#1437). Only for the right-click menu of a tab.
    IDM_TAB_COLOR_GRAY;

    /// Opens the batch rename dialog for the selected items (#935, parent #43). An explicit
    /// command that always opens batch rename from the menu and the command palette, separate from
    /// [`IDM_EDIT_RENAME`] (`R`), which branches between single and multiple.
    IDM_BATCH_RENAME;

    /// Edits the focused row in place within the list view (#899, `F2`). Its entry point differs
    /// from [`IDM_EDIT_RENAME`] (`R`, menu), which opens a dialog, while submitting the rename job
    /// after confirmation and registering the Undo merge into the same route. When it cannot start
    /// inline (tree, multiple selection, `..`), it falls back as is to the same behavior as
    /// [`IDM_EDIT_RENAME`].
    IDM_EDIT_RENAME_INLINE;

    /// Copies the selected local files to the Windows clipboard (#872). A different action from
    /// the existing [`IDM_EDIT_COPY`] (`C` = transfer between panes); it puts them on
    /// `OleSetClipboard` and hands them to other apps such as Explorer. Local FS only.
    IDM_CLIPBOARD_COPY;
    /// Cuts the selected local files to the Windows clipboard (#872). In addition to the copy, it
    /// attaches `CFSTR_PREFERREDDROPEFFECT = DROPEFFECT_MOVE` and tells the pasting side to move.
    /// A different action from the existing [`IDM_EDIT_CUT`] (`M` = transfer between panes). Local
    /// FS only.
    IDM_CLIPBOARD_CUT;
    /// Pastes the files of the Windows clipboard into the current folder of the active pane
    /// (#873). Decides copy / move according to `CFSTR_PREFERREDDROPEFFECT`, and flows into the
    /// same transfer route as an external drop (#588). Enabled only when the clipboard has
    /// `CF_HDROP`.
    IDM_CLIPBOARD_PASTE;
    /// Pastes the files of the Windows clipboard **into the subfolder** selected in the list
    /// (#1501). The only difference from [`IDM_CLIPBOARD_PASTE`] is the destination; from there on
    /// the 3 routes, the availability check, the transfer and the completion report of move all go
    /// through the same implementation. The target is only a folder when exactly 1 item is selected
    /// in the list, and it does not act when the tree has focus.
    IDM_PASTE_INTO_FOLDER;
    /// Picks a generation from NextFiler's own clipboard history (#1433), puts it back on the
    /// clipboard and pastes it into the current folder of the active pane. The list popup is
    /// opened by posting.
    IDM_CLIPBOARD_PASTE_HISTORY;

    /// Copies the full path of the selected items to the clipboard as text (#863). Different from
    /// [`IDM_CLIPBOARD_COPY`], which puts the real files on it; this puts only a string
    /// (`CF_UNICODETEXT`).
    IDM_COPY_PATH;
    /// Copies only the name (with extension) of the selected items to the clipboard as text
    /// (#863).
    IDM_COPY_NAME;
    /// Copies the path of the folder the selected items belong to to the clipboard as text (#863).
    /// Has no default key binding; it is run from the context menu / menu bar / command
    /// palette.
    IDM_COPY_PARENT_PATH;

    // ---- Format variants of copying the full path (#1413) ----
    //
    // The target is the same as [`IDM_COPY_PATH`] (the full path of the selected items); only the
    // spelling differs. They are listed in the "Copy Path" submenu of the context menu / command
    // palette / `[keybindings]`, and **not in the "Edit" of the menu bar** (a band of 3 would
    // become 8 and grow vertically). Swapping the separator, `\\?\` and 8.3 only make sense for
    // local / UNC paths, so cloud and archive items come out in the base representation
    // (`clipboard::path_text::PathFormat`).

    /// Copies the full path of the selected items enclosed in double quotes (#1413).
    IDM_COPY_PATH_QUOTED;
    /// Copies the full path of the selected items with the separator replaced by a forward slash
    /// (#1413).
    IDM_COPY_PATH_FORWARD_SLASH;
    /// Copies the full path of the selected items with the separator replaced by a double
    /// backslash (#1413). For embedding in source code / JSON.
    IDM_COPY_PATH_DOUBLE_BACKSLASH;
    /// Copies the full path of the selected items in extended-length form (`\\?\…`) (#1413).
    IDM_COPY_PATH_EXTENDED;
    /// Copies the full path of the selected items in the 8.3 short form (#1413). An item whose
    /// short name could not be looked up comes out as its original path, and the count is
    /// announced with a toast.
    IDM_COPY_PATH_SHORT;
    /// Copies only the folders beneath as multi-line text of relative paths (#1365). Pasting it
    /// into "New Folder" at another location creates the whole hierarchy (duplicating a folder
    /// structure as a template).
    IDM_COPY_DIR_TREE;

    /// `O`: Aligns the opposite pane to the path of the active pane (#869). Enabled only in
    /// two-pane display; the navigation is done as an ordinary navigation (pushed onto the
    /// history) and the focus and the active pane do not move.
    IDM_PANE_SYNC_TO_OTHER;
    /// `Ctrl+O`: Aligns the active pane to the path of the opposite pane (#869). The reverse
    /// direction of [`IDM_PANE_SYNC_TO_OTHER`].
    IDM_PANE_SYNC_FROM_OTHER;
    /// Exchanges the displayed contents of the left and right panes (#1393; equivalent to Total
    /// Commander's `cm_Exchange`). Unlike [`IDM_PANE_SYNC_TO_OTHER`] /
    /// [`IDM_PANE_SYNC_FROM_OTHER`], which only align, the 2 panes navigate **to each other's
    /// path**. Has no default key.
    IDM_PANE_SWAP;
    /// Opens the folder at the cursor (the selected node if the tree has focus) in **the other
    /// pane** (#1496). Unlike [`IDM_PANE_SYNC_TO_OTHER`], which copies the current location, it
    /// **sends only the chosen location to the opposite pane, keeping the current location**. In
    /// single-pane display it switches to two panes and then opens. Has no default key (it is
    /// started from the right-click of the list / tree and from the palette).
    IDM_PANE_OPEN_IN_OTHER;
    /// `F6`: Moves focus to the opposite pane (#1404). Does not move paths, and goes back and
    /// forth between the panes only, without passing through the `Tab` cycle band, the tree or the
    /// preview. In single-pane display it does nothing but show a toast.
    IDM_PANE_FOCUS_OTHER;
    /// Left = moves focus to pane 0 (#1404). Pane 0 always exists even in single-pane display, so
    /// it works in a single pane too. No default key.
    IDM_PANE_FOCUS_LEFT;
    /// Right = moves focus to pane 1 (#1404). In single-pane display there is no pane 1, so it
    /// does nothing but show a toast. No default key.
    IDM_PANE_FOCUS_RIGHT;

    /// `G`: Marks by pattern in bulk (#860). Starts the mark mode of the Omnibar and marks at once
    /// the rows that match the confirmed wildcard pattern. Existing marks are kept.
    IDM_MARK_PATTERN;
    /// `Shift+Home`: Inverts the marks (#860). Inverts the mark of each row except `..`. Pairs with
    /// [`IDM_SELECT_ALL_TOGGLE`] (`Home`), the toggle of marking all.
    IDM_MARK_INVERT;
    /// Restores the marks (#1394). Restores the rows that were marked before the last file
    /// operation ran, only when they are displayed at the same location. Has no default key
    /// (#1379 principle 1, "do not hand out just because it is free").
    IDM_MARK_RESTORE;
    /// Marks from the cursor onward (#1346). Additively marks the displayed rows from the cursor
    /// row to the end (except `..`). Existing marks are kept. Rows hidden by the filter are not
    /// marked. After running, moves the origin of the range mark to the cursor row. Has no default
    /// key. The Edit menu has used up all 26 letters, so a digit is assigned (the same treatment
    /// as `menu-s3-connect`).
    IDM_MARK_TO_END;
    /// Marks up to the cursor (#1346). The reverse direction of [`IDM_MARK_TO_END`]: additively
    /// marks the displayed rows from the top to the cursor row, and moves the origin of the range
    /// mark to the cursor row. Has no default key.
    IDM_MARK_TO_START;
    /// Range mark from the last mark position (#1346). Additively marks from the row marked last
    /// to the cursor row, and updates the origin to the cursor row after running. When there is no
    /// origin or it is hidden by the filter, it does nothing and shows
    /// `toast-mark-range-no-anchor`. Has no default key.
    IDM_MARK_RANGE_FROM_LAST;
    /// Marks the same extension (#1459 M2; equivalent to Directory Opus's Select SIMILAR).
    /// Additively marks the displayed rows of the same kind (file/folder) and the same extension as
    /// the cursor row. Items with no extension are treated alike. When there is no cursor or it is
    /// on `..`, it shows the toast `toast-mark-similar-no-cursor`. Has no default key.
    IDM_MARK_SAME_EXTENSION;
    /// Marks the same base name (#1459 M2; equivalent to Directory Opus's Select SIMILARBASE).
    /// Additively marks the displayed rows with the same base name (`Path::file_stem`) as the
    /// cursor row, regardless of kind. When there is no cursor or it is on `..`, it shows the toast
    /// `toast-mark-similar-no-cursor`. Has no default key.
    IDM_MARK_SAME_BASENAME;
    /// Copies the marks to the opposite pane (#1459 M3; equivalent to Directory Opus's Select
    /// SOURCETODEST). Additively marks the displayed rows of the opposite pane that have the same
    /// **names** as the marks of the active pane. Name identity follows the stricter rule of
    /// the two folders shown (#3392). With fewer than 2 panes, a list where either side is not a
    /// real folder, or 0 marks, it does nothing and shows a toast of refusal. Has no default key.
    IDM_MARK_COPY_TO_OTHER;
    /// Copies the marks of the opposite pane (#1459 M3; equivalent to Directory Opus's Select
    /// DESTTOSOURCE). The reverse direction of [`IDM_MARK_COPY_TO_OTHER`]. Has no default key.
    IDM_MARK_COPY_FROM_OTHER;
    /// Folder comparison mark (#861). Matches against the opposite pane and marks at once the rows
    /// that fall under the difference chosen in the condition dialog (missing / newer / different
    /// size). Existing marks are kept. Enabled only in two-pane display. Has no default key (#1525
    /// gave up `W`).
    IDM_COMPARE_MARK;
    /// Folder sync (#940). Previews the differences and then transfers from the active pane to the
    /// opposite pane (mirror / update). Has no default key (started from the menu and the command
    /// palette). Enabled only in two-pane display.
    IDM_FOLDER_SYNC;
    /// Search for empty folders (#941). Scans beneath the current folder recursively and lists the
    /// effectively empty folders as the search results of
    /// `search://{current folder}?empty=folders`. The results have real-entity paths, so they can
    /// be multi-selected as they are and deleted (Recycle Bin, Undo possible). Has no default key
    /// (started from the menu and the command palette).
    IDM_TOOLS_FIND_EMPTY_FOLDERS;

    /// Goes back one in the navigation history (#900). Called from the mouse back button
    /// (`XBUTTON1`) and the command palette. Has no default key binding (because `Chord` has no
    /// `Alt` modifier; #1037).
    IDM_NAV_BACK;
    /// Goes forward one in the navigation history (#900). Called from the mouse forward button
    /// (`XBUTTON2`) and the command palette. Pairs with [`IDM_NAV_BACK`].
    IDM_NAV_FORWARD;
    /// The list popup of the navigation history (#1389). Opened from `Alt+↓` and the command
    /// palette, and navigates to the chosen point with `NavKind::Jump`.
    IDM_NAV_HISTORY_LIST;
    /// Opens go to a place (#1425) in the Omnibar. Merges bookmarks, Pinned, drives, standard
    /// folders and the visit history into one candidate list, filters it, and navigates to the
    /// chosen place. Has no default key.
    IDM_NAV_GO_TO_PLACE;

    /// `Ctrl+←`: Navigates to the root of the previous valid drive (#1491; equivalent to AFxW's
    /// `Ctrl+←`). The target is the list returned by
    /// [`FileSystem::list_drives`](crate::domain::file_system::FileSystem::list_drives), i.e. the
    /// same set that is lined up in the drive bar, and it wraps around at the ends.
    IDM_NAV_PREV_DRIVE;
    /// `Ctrl+→`: Navigates to the root of the next valid drive (#1491). Pairs with
    /// [`IDM_NAV_PREV_DRIVE`].
    IDM_NAV_NEXT_DRIVE;

    /// Creates a shortcut (`.lnk`) pointing to the selected items in the current folder (#882).
    /// Same generation route and same naming rule (`<original name> - Shortcut.lnk`, a serial
    /// number on a collision) as the Ctrl+Shift drop (#590), with only the destination fixed to
    /// "the current folder of the active pane". Local FS only.
    IDM_FILE_CREATE_SHORTCUT;

    /// Bulk file creation (#2678). Specify the kind (an empty file or a ShellNew template), the
    /// format of the serial number and the count in a dialog, and create them all in the current
    /// folder. Local physical folders only (the same as creating new from a template, #884). Has
    /// no default key.
    IDM_FILE_BULK_CREATE;

    /// Opens a terminal with the current folder as the working directory (#877). The launch
    /// target falls back in the order Windows Terminal → `pwsh` → `powershell`. The target is not
    /// the selected items but the **current folder**, so it does not matter whether the cursor is
    /// on `..`. Local FS only (UNC shares included). Has no default key (started from the menu,
    /// the command palette and the context menu).
    IDM_TOOLS_OPEN_TERMINAL;

    /// Opens [`IDM_TOOLS_OPEN_TERMINAL`] **as an administrator** (#1360). Both the candidate list
    /// and the following of the "Default terminal application" (#1503) are shared with the normal
    /// version; the only difference is that it is started with the `runas` verb. The UAC consent
    /// dialog is shown by the OS (if the user does not consent, nothing happens). Local FS only.
    /// Has no default key (started from the menu and the command palette). **It is not placed on
    /// the right-click of the blank area of the list** — Explorer's blank-area menu does not have
    /// it either, and making an operation that involves UAC a permanent item right under a
    /// right-click makes misoperation costly.
    IDM_TOOLS_OPEN_TERMINAL_ADMIN;

    /// Opens the current folder in Windows Explorer (#1360). The target is not the selected items
    /// but the **current folder**, and it only starts `explorer.exe <folder>`. Local FS only (UNC
    /// shares included). Has no default key (started from the menu, the command palette and the
    /// right-click of the blank area of the list).
    IDM_TOOLS_OPEN_IN_EXPLORER;

    /// Safely removes the current drive (#1495). The target is **the drive that holds the current
    /// folder** of the active pane, and it does not look at the selected items. Enabled only for a
    /// local drive-letter path whose drive has been determined to be removable. The entry point
    /// merges into `EjectController::start`. Has no default key (started from the menu and the
    /// command palette).
    IDM_EJECT_DRIVE;

    /// Mounts the **current folder** of the active pane to a drive letter (equivalent to `subst`,
    /// #1414). Lets the user pick a free letter in a popup (the choice is posted to
    /// `AppMessage::MountFolderRequested` and merges into `DriveMountController::mount`). Local
    /// real folders only. Has no default key (started from the menu and the command palette).
    IDM_MOUNT_AS_DRIVE;

    /// Unmounts the `subst` drive that holds the current folder of the active pane (#1414).
    /// Enabled only when the current folder is on a subst drive. The entry point merges into
    /// `DriveMountController::unmount`. Has no default key (started from the menu and the command
    /// palette).
    IDM_UNMOUNT_DRIVE;

    /// Assigns a network drive (equivalent to `net use`, #1378). Opens the OS standard assignment
    /// dialog (the choice of letter, reconnection and other credentials are handled by the OS).
    /// If the current folder is UNC, that share becomes the initial value. A different thing from
    /// the connection management of #1329 (saved connections inside the app). Has no default key
    /// (started from the menu and the command palette).
    IDM_MAP_NETWORK_DRIVE;

    /// Disconnects the network drive that holds the current folder (#1378). Enabled only when the
    /// current folder is on a network drive. The entry point merges into
    /// `NetworkDriveController::disconnect`. Has no default key (started from the menu and the
    /// command palette).
    IDM_DISCONNECT_NETWORK_DRIVE;

    /// File verification (#643). Computes the MD5 / SHA-1 / SHA-256 of the selected files, and
    /// judges whether they match by pasting a known hash. The target is the selected **files**
    /// (folders and `..` excluded), on every FS that has `open_read` (local / inside an archive /
    /// cloud / connection file system). Has no default key (started from the menu and the command
    /// palette).
    IDM_TOOLS_FILE_VERIFY;

    /// Creates a checksum file (#1391). Computes the SHA-256 / SHA-1 / MD5 / CRC32 of the selected
    /// files and writes `.sha256` / `.sha1` / `.md5` / `.sfv`. Has no default key.
    IDM_TOOLS_CREATE_CHECKSUM;

    /// Bulk verification with a checksum file (#1391). Checks each line of the selected `.sha256`
    /// etc. against the folder where that file is. Has no default key.
    IDM_TOOLS_VERIFY_CHECKSUM;

    /// Bulk conversion of the character encoding and line endings of text files (#1369). Rewrites
    /// the contents of the selected files (the original is set aside as `.bak`). Has no default
    /// key.
    IDM_TOOLS_CONVERT_TEXT;

    /// Rotates the image file itself to the left (counterclockwise) / right (clockwise) (#2016).
    /// Rotates the pixels of the selected JPEG, PNG and BMP files and writes them back (a JPEG is
    /// rotated silently only when it can be rotated losslessly). A different thing from the
    /// display-only rotation inside the preview (`IDM_PREVIEW_ROTATE_*`, #1488). Has no default
    /// key.
    IDM_TOOLS_ROTATE_IMAGE_LEFT;
    IDM_TOOLS_ROTATE_IMAGE_RIGHT;

    /// Automatic sorting copy / move to a folder with a similar name (#1368). Distributes the
    /// selected items by the similarity of their names to the subfolders of this folder / the
    /// opposite pane. Has no default key.
    IDM_TOOLS_SORT_SIMILAR;

    /// Compare with the diff tool (#1382). Hands 2 files (or folders) to an external diff tool
    /// (WinMerge etc.; `[diff] command`, and WinMerge is detected automatically if unset). The
    /// target is the 2 marks of the active pane, otherwise the cursor items of both panes (or the
    /// 1 mark of each pane). Has no default key (the policy of #1379; started from the menu, the
    /// command palette and `[keybindings]`).
    IDM_TOOLS_EXTERNAL_DIFF;

    /// Folder size calculation (#39). Obtains the total size of the selected items, counting what
    /// is beneath them. Folders are scanned recursively, and for files the size in the list is
    /// added as it is ("how many bytes do the selected items come to in total"). The result shows
    /// in the total of the status bar and in the size column of each row. Every FS that has
    /// `list_directory` is a target. Has no default key (started from the menu and the command
    /// palette).
    IDM_TOOLS_FOLDER_SIZE;

    /// Calculation of disk usage (#1481). In addition to the logical total, obtains the disk
    /// allocation (reflecting NTFS compression, sparse files, WOF and the online-only state of the
    /// cloud; a hard link is counted once). It opens a handle for each file, so it is heavier than
    /// [`IDM_TOOLS_FOLDER_SIZE`]. Local only. Has no default key (started from the menu and the
    /// command palette).
    IDM_TOOLS_FOLDER_SIZE_ON_DISK;

    /// File type summary (#1467). Tallies the count and size by extension of the current list (or
    /// of the checked items if any) and shows them in a read-only dialog. It **only aggregates
    /// items that have already been enumerated**, so there is no I/O and the kind of FS does not
    /// matter. Folders are put together in 1 row and what is beneath them is not counted (that is
    /// the job of [`IDM_TOOLS_FOLDER_SIZE`]). Has no default key (started from the menu and the
    /// command palette).
    IDM_TOOLS_FILE_TYPE_SUMMARY;

    /// Export of the file list (#1366). Writes the current list (or the checked items if any) to
    /// CSV / TSV. The columns, the format, the BOM and the recursion into subfolders are chosen in
    /// the dialog, and the writing is done by a job. Has no default key (started from the menu
    /// and the command palette).
    IDM_TOOLS_EXPORT_LIST;

    /// Opens the launcher of user-defined external commands (#867, `Ctrl+U`). Lines up the
    /// external tools registered in the setting `[[user_commands]]` in a popup at the cursor
    /// position, and launches the chosen one with the selected files (macro-expanded) as the
    /// argument. Individual registrations cannot have a fixed id, so the items of the popup are
    /// assigned from the dynamic band ([`USER_CMD_FIRST`]). When there are 0 registrations, it
    /// shows a toast instead of the popup.
    IDM_TOOLS_USER_COMMANDS;

    /// Search for duplicate files (#879). Scans beneath the selected folder (or the current
    /// folder if none) recursively and shows files whose **contents match** as groups. The
    /// judgment is a staged comparison of size → head hash → whole-file hash, and it does not look
    /// at names or modified dates. The result dialog leads to the existing deletion. Has no
    /// default key (started from the menu and the command palette).
    IDM_TOOLS_FIND_DUPLICATES;

    /// List of notification history (#1411). A read-only dialog that shows the toasts that were
    /// dismissed automatically, as sets of kind, body and time of occurrence, newest first. What
    /// holds them is
    /// [`NotificationHistory`](crate::presentation::components::notification_history::NotificationHistory),
    /// and only the latest 50 within the session (not persisted). Has no default key (started from
    /// the menu and the command palette; it can be assigned freely in `[keybindings]`).
    IDM_TOOLS_NOTIFICATIONS;

    /// Job list (#2019). Opens a **modeless** window that shows the running and waiting file
    /// operation jobs in submission order and cancels the chosen one. The container is modeless
    /// because it keeps reflecting the state of the jobs for as long as the list is open, i.e. it
    /// keeps processing `AppMessage`; making it modal would return to the family of "`&mut
    /// WindowState` across a modal loop" that #1940 / #1942 / #1957 closed. Has no default key
    /// (started from the menu and the command palette; it can be assigned freely in
    /// `[keybindings]`).
    IDM_TOOLS_JOB_LIST;

    /// Operation log (#1449). Shows the persistent record of the file operations that went through
    /// `JobManager` (including permanent deletion, compression, extraction and sync, which are not
    /// subject to Undo) in a read-only dialog that can be searched and exported. The record is
    /// `operation_log.jsonl` next to the exe (it remains across restarts). Has no default key
    /// (started from the menu and the command palette; it can be assigned freely in
    /// `[keybindings]`).
    IDM_TOOLS_OPERATION_LOG;

    /// Tag management (#1317). Opens the dialog for creating, renaming, recoloring and deleting.
    /// The assigning/removing itself is handled by the band of the tag list ([`TAG_CMD_FIRST`]).
    IDM_TAGS_MANAGE;

    /// Opens the quick-assign popup of tags (#1410). Lines up the registered tags in a popup shown
    /// at the corner of the list, and attaches **the accelerators of the number keys 1 to 9 to the
    /// first 9**. The chosen item falls to the same tag band ([`TAG_CMD_FIRST`]) as the right-click
    /// "Tags" submenu, so the semantics of the toggle stay in 1 place
    /// (`TagController::handle_toggle_tag`). Has no default key (started from the command palette
    /// and `[keybindings]`).
    IDM_TAGS_QUICK;

    /// Removes all tags of the selected items (#1410). A one-shot operation instead of removing
    /// the individual tags one by one; the target is the same "selection of the active pane" as the
    /// toggle of the tag band. If none is attached, nothing happens.
    IDM_TAGS_CLEAR;

    /// Puts the selected items into a new temporary tag (#1769). It is created with an
    /// automatically numbered name, is not saved to `tags.toml`, and is a throwaway working set
    /// that disappears when the process exits. Has no default key.
    IDM_TAGS_NEW_TEMPORARY;

    /// Automatic tag assignment rules (#1455). Opens the dialog that edits the rules that add,
    /// **on the spot**, the same tag as one attached by hand to the items that match a name
    /// pattern or a condition (`type:` / `after:` …).
    ///
    /// The tags a rule hands out are derived values that are not written to the assignment table,
    /// so neither [`IDM_TAGS_CLEAR`] nor the toggle of the tag band can remove them (see the module
    /// doc of [`tag_rule`](crate::application::tag_rule) for details).
    IDM_TAGS_RULES;

    /// Cleanup of assignments whose real entity cannot be found (#1319). The keys of items that
    /// were deleted or moved outside the app stay in `tags.toml`, so they are dropped by the user's
    /// explicit operation.
    ///
    /// **A form that drops them automatically at every enumeration is not adopted.** For a drive
    /// that is not connected or a cloud that is not signed in, the existence of the real entity
    /// cannot be confirmed, and reading that as "absent" would make the tags of that location
    /// vanish all at once.
    IDM_TAGS_SWEEP;

    /// Moves the window to the center of the work area of the primary monitor (#1419). A manual
    /// means of recovery when the monitor configuration changed and the window was lost; it uses
    /// the same pull-back destination as the automatic recovery at startup
    /// (`main_window::placement`). Not placed on the menu bar; started from the command palette
    /// and `[keybindings]`. Has no default key.
    IDM_WINDOW_CENTER;

    /// Creates a link (symbolic link / hard link / junction) pointing to the selected items
    /// (#1342). The destination is asked for in an input dialog whose initial value is the
    /// opposite pane, as with copy (itself for a single pane), and there the kind (symbolic /
    /// hard or junction) and whether it is a relative path are chosen. Unlike the shortcut
    /// ([`IDM_FILE_CREATE_SHORTCUT`]), which puts a `.lnk` "directly under the current folder",
    /// this one places it under the same name as the source, so without asking for the
    /// destination it would always collide. Both source and destination are local FS only. Has no
    /// default key.
    IDM_FILE_CREATE_LINK;
}

/// The start of the command id band lent to the "New" templates (#884).
///
/// The count and the order of the templates change with the contents of the registry
/// (`HKCR\<extension>\ShellNew`), so fixed ids cannot be assigned as for `IDM_*`. The order index
/// at menu construction time is assigned as `SHELLNEW_CMD_FIRST + index`, and the `WM_COMMAND`
/// receiving side turns it back into the index and looks up the template list held by
/// [`WindowState`](crate::presentation::windows::window_state::WindowState).
///
/// The band is placed **between** `IDM_*` (the three-digit range) and the shell menu band (from
/// `0x8000` on, #797). `shellnew_band_is_disjoint_from_other_ids` checks that it overlaps neither.
pub const SHELLNEW_CMD_FIRST: usize = 0x1000;
/// The end of the "New" template band (256 slots). Templates number a few dozen by measurement, so
/// there is plenty of room. What overflows is not put on the menu (no id is created for which
/// [`shellnew_cmd_index`] returns `None`).
pub const SHELLNEW_CMD_LAST: usize = SHELLNEW_CMD_FIRST + 0xFF;

/// Returns the index if the command id belongs to the "New" template band (#884).
pub fn shellnew_cmd_index(id: usize) -> Option<usize> {
    (SHELLNEW_CMD_FIRST..=SHELLNEW_CMD_LAST)
        .contains(&id)
        .then(|| id - SHELLNEW_CMD_FIRST)
}

/// The maximum number of templates that fit in the band (#884).
pub const SHELLNEW_CMD_CAPACITY: usize = SHELLNEW_CMD_LAST - SHELLNEW_CMD_FIRST + 1;

/// The start of the command id band lent to user-defined external commands (#867).
///
/// The count and the order of the registrations change with the contents of the settings file, so,
/// like the "New" templates (#884), fixed ids cannot be assigned. The **position in the order they
/// were lined up on the menu (slot)** is assigned as `USER_CMD_FIRST + slot`, and the chosen id is
/// turned back into the slot to look up **the same sequence that was lined up** (`MenuEntries`).
///
/// The origin of the slot is not "the position in `config.user_commands()`" (#1358 / PR #1923
/// review P3). Once the narrowing by `patterns` comes in, the two drift apart, and if the upper
/// limit of this band (64 slots) were applied before the narrowing, a registration that matches
/// the conditions but lies beyond the limit would become unreachable.
///
/// The band is placed where it overlaps none of `IDM_*` (the three-digit range), the template band
/// (`0x1000`) and the shell menu band (from `0x8000` on, #797)
/// (`command_bands_are_mutually_disjoint`).
pub const USER_CMD_FIRST: usize = 0x2000;
/// The end of the user-defined external command band (64 slots). The launcher is used with a
/// count that fits on one screen, so it may be narrower than the template band. What overflows is
/// not put on the popup.
pub const USER_CMD_LAST: usize = USER_CMD_FIRST + 0x3F;

/// Returns the index if the command id belongs to the user-defined external command band (#867).
pub fn user_cmd_index(id: usize) -> Option<usize> {
    (USER_CMD_FIRST..=USER_CMD_LAST)
        .contains(&id)
        .then(|| id - USER_CMD_FIRST)
}

/// The maximum number of user-defined external commands that fit in the band (#867).
pub const USER_CMD_CAPACITY: usize = USER_CMD_LAST - USER_CMD_FIRST + 1;

/// The start of the command id band lent to assigning/removing file tags (#1317).
///
/// There are as many registered tags as the user made and their order changes, so fixed ids cannot
/// be assigned. The order index at context menu construction time is assigned as
/// `TAG_CMD_FIRST + index`, and the chosen id is turned back into the index to look up **the tag
/// list in the same order** (the same practice as templates #884 and user commands #867).
///
/// The menu is rebuilt every time it is opened and uses the tag list at that moment directly as the
/// origin of the index, so "tags increasing or decreasing by another route while the menu is open"
/// does not happen.
///
/// The band is placed where it overlaps no other band (`command_bands_are_mutually_disjoint`).
pub const TAG_CMD_FIRST: usize = 0x3000;
/// The end of the file tag band (1024 slots, #2251).
///
/// There are as many tags as the user made, and a temporary tag (#1769) always comes last, in order
/// of creation. With the earlier 64 slots, the 65th and later — above all **a temporary tag just
/// created** — could be attached or removed neither from the menu nor from the quick-assign. The
/// popup scrolls once it exceeds the work area, so the band was widened to 1024 slots (`0x3400..`
/// [`USER_ALIAS_CMD_FIRST`] is left free). What still overflows is not put on the menu, and the
/// count is shown with a disabled item (`TagController::add_tag_items`).
///
/// The menu is built at every right-click while judging availability for each tag, so the effort of
/// building is proportional to the number of tags put on it. Raising the limit was also a decision
/// that may make the right-click heavier for users with many tags; if it is widened further,
/// measure the cost of building first.
pub const TAG_CMD_LAST: usize = TAG_CMD_FIRST + 0x3FF;

/// Returns the index if the command id belongs to the file tag band (#1317).
pub fn tag_cmd_index(id: usize) -> Option<usize> {
    (TAG_CMD_FIRST..=TAG_CMD_LAST)
        .contains(&id)
        .then(|| id - TAG_CMD_FIRST)
}

/// The maximum number of tags that fit in the band (#1317).
pub const TAG_CMD_CAPACITY: usize = TAG_CMD_LAST - TAG_CMD_FIRST + 1;

/// The start of the id band lent to bindings in `[keybindings]` that name a user-defined command
/// (#1344).
///
/// **[`USER_CMD_FIRST`] must not be reused.** That one is the position in the order lined up on
/// the menu, and means something only in the sequence from when that menu was built (reorder the
/// settings and the same position points to a different registration). The binding table is left
/// as it is until `[keybindings]` is read again, so baking in a position in the order would make
/// **a key launch a different command the moment the order is changed**.
///
/// So what this band points to is not the registration itself but the **slot of the alias string**
/// named by `[keybindings]`. On a key press it resolves slot → alias → the `config.user_commands()`
/// of that moment, so what it points to does not change even when the order changes.
///
/// The table is rebuilt on OK of the settings dialog ([`binding::reload_from_config`], #1409), and
/// the order of the slots may change each time. **So an id of the band means something only within
/// one version of the table and is not carried across versions** — a key press is resolved
/// synchronously, and a mouse gesture or double-click, which defers execution by posting, resolves
/// to the alias before posting and carries that (`gesture::run_command`). A scheme that does not
/// reuse slots is not adopted, because an alias that is no longer used would keep occupying one of
/// the 64 slots (PR#2370 review).
///
/// The band is placed where it overlaps no other band (`command_bands_are_mutually_disjoint`).
///
/// [`binding::reload_from_config`]: crate::presentation::keyboard::binding::reload_from_config
pub const USER_ALIAS_CMD_FIRST: usize = 0x4000;
/// The end of the band for named user-defined commands (64 slots). The same width as the upper
/// limit of the registrations that can be named ([`USER_CMD_CAPACITY`]) is enough.
pub const USER_ALIAS_CMD_LAST: usize = USER_ALIAS_CMD_FIRST + 0x3F;

/// Returns the slot if the command id belongs to the band for named user-defined commands
/// (#1344).
pub fn user_alias_cmd_slot(id: usize) -> Option<usize> {
    (USER_ALIAS_CMD_FIRST..=USER_ALIAS_CMD_LAST)
        .contains(&id)
        .then(|| id - USER_ALIAS_CMD_FIRST)
}

/// The maximum number of named bindings that fit in the band (#1344).
pub const USER_ALIAS_CMD_CAPACITY: usize = USER_ALIAS_CMD_LAST - USER_ALIAS_CMD_FIRST + 1;

/// The start of the command id band lent to the popup that specifies the character encoding of
/// the preview (#1361).
///
/// The candidates are the static sequence of [`TextEncoding::MENU_CANDIDATES`], so fixed ids could
/// be assigned, but then each candidate would need a set of an `IDM_*`, a registry entry and a
/// dispatch branch. What is chosen here is "an argument passed to the same command", not separate
/// commands, so, like the other dynamic popups (#884 / #867 / #1317), it is made a band that maps
/// an index to an id.
///
/// The first (`+ 0`) is "return to auto-detection", and the rest follow the order of
/// `TextEncoding::MENU_CANDIDATES`. The band is placed where it overlaps no other band
/// (`command_bands_are_mutually_disjoint`).
///
/// [`TextEncoding::MENU_CANDIDATES`]: crate::application::preview::TextEncoding::MENU_CANDIDATES
pub const ENCODING_CMD_FIRST: usize = 0x5000;
/// The end of the character encoding band (16 slots). The candidates are "Auto-detect" plus
/// [`TextEncoding::MENU_CANDIDATES`](crate::application::preview::TextEncoding::MENU_CANDIDATES),
/// kept within the range that can be lined up and chosen in one popup
/// (`encoding_band_holds_every_candidate` watches that they fit). **It is not the candidate list
/// but `TextEncoding::from_ansi_codepage` that covers the ANSI code pages of the localized
/// versions of Windows**, so this band does not widen even when ACPs increase.
pub const ENCODING_CMD_LAST: usize = ENCODING_CMD_FIRST + 0x0F;

/// Returns the index if the command id belongs to the character encoding band (#1361).
pub fn encoding_cmd_index(id: usize) -> Option<usize> {
    (ENCODING_CMD_FIRST..=ENCODING_CMD_LAST)
        .contains(&id)
        .then(|| id - ENCODING_CMD_FIRST)
}

/// The maximum number of character encoding candidates that fit in the band (#1361; including
/// "Auto-detect").
pub const ENCODING_CMD_CAPACITY: usize = ENCODING_CMD_LAST - ENCODING_CMD_FIRST + 1;

/// The start of the id band lent to the popup that specifies the file name encoding of an archive
/// (#1502).
///
/// **[`ENCODING_CMD_FIRST`] must not be reused.** What that one lets the user choose is the
/// character encoding of the text **contents** ([`TextEncoding`]), while this one is the Windows
/// code page number of the ZIP entry **names**. If two vocabularies in which the same index has a
/// different meaning were put on one band, "which table to look the chosen index up in" would
/// depend on the calling context (#1586's "do not make one predicate answer two questions").
///
/// The first (`+ 0`) is "return to default", and the rest follow the order of
/// [`archive_encoding::MENU_CANDIDATES`](crate::application::archive_encoding::MENU_CANDIDATES).
/// The band is placed where it overlaps no other band (`command_bands_are_mutually_disjoint`).
///
/// [`TextEncoding`]: crate::application::preview::TextEncoding
pub const ARCHIVE_ENCODING_CMD_FIRST: usize = 0x6000;
/// The end of the archive encoding band (16 slots). The candidates are "Default" plus
/// [`archive_encoding::MENU_CANDIDATES`](crate::application::archive_encoding::MENU_CANDIDATES),
/// kept within the range that can be lined up and chosen in one popup
/// (`archive_encoding_band_holds_every_candidate` watches that they fit).
pub const ARCHIVE_ENCODING_CMD_LAST: usize = ARCHIVE_ENCODING_CMD_FIRST + 0x0F;

/// Returns the index if the command id belongs to the archive encoding band (#1502).
pub fn archive_encoding_cmd_index(id: usize) -> Option<usize> {
    (ARCHIVE_ENCODING_CMD_FIRST..=ARCHIVE_ENCODING_CMD_LAST)
        .contains(&id)
        .then(|| id - ARCHIVE_ENCODING_CMD_FIRST)
}

/// The maximum number of archive encoding candidates that fit in the band (#1502; including
/// "Default").
pub const ARCHIVE_ENCODING_CMD_CAPACITY: usize =
    ARCHIVE_ENCODING_CMD_LAST - ARCHIVE_ENCODING_CMD_FIRST + 1;

/// The start of the command id band lent to the open-with app selection menu (#1919).
///
/// Used for the popup that lets the user choose on the spot which one to open with, when opening a
/// file that matched a dispatch rule with several prefixes on one line (`[[open_rules]]` /
/// `[[viewer.rules]]`). The candidates change in count and order with the contents of the settings,
/// so fixed ids cannot be assigned.
///
/// **The ids of this band are not sent to `WM_COMMAND`.** The order of the candidates is fixed at
/// the moment of activation and carried along with the popup (the `data` of `PopupRequest`), so the
/// resolution of the choice finishes on the spot right after the popup closes. If only the id were
/// thrown through `WM_COMMAND`, the receiving side would have no choice but to re-read the
/// settings, and if the settings changed in the gap while it was open, **a different external
/// process from the chosen one would be launched** (the form stepped on twice, in #1440 / #1358).
///
/// The band is placed where it overlaps no other band (`command_bands_are_mutually_disjoint`).
pub const OPEN_WITH_CMD_FIRST: usize = 0x7000;
/// The end of the open-with app selection band (64 slots). It is lined up and chosen in one popup,
/// so the same width as the user-defined command band and the tag band is enough. What overflows
/// is not put on it, and **the number omitted is stated explicitly in the popup** (silently
/// dropping it would be misread as "everything is shown").
pub const OPEN_WITH_CMD_LAST: usize = OPEN_WITH_CMD_FIRST + 0x3F;

/// Returns the index if the command id belongs to the open-with app selection band (#1919).
pub fn open_with_cmd_index(id: usize) -> Option<usize> {
    (OPEN_WITH_CMD_FIRST..=OPEN_WITH_CMD_LAST)
        .contains(&id)
        .then(|| id - OPEN_WITH_CMD_FIRST)
}

/// The maximum number of open-with app candidates that fit in the band (#1919).
pub const OPEN_WITH_CMD_CAPACITY: usize = OPEN_WITH_CMD_LAST - OPEN_WITH_CMD_FIRST + 1;

/// The start of the preset selection band for pattern marks (#1487).
///
/// Used for the popup that recalls, by name, the patterns registered in
/// `[[mark_pattern_presets]]`. The count and the order change with the settings, so fixed ids
/// cannot be assigned.
///
/// **The ids of this band are not sent to `WM_COMMAND`.** The reason is the same as for
/// [`OPEN_WITH_CMD_FIRST`] — the candidates are fixed at the moment of activation and carried along
/// with the popup (the `data` of `PopupRequest`), and the resolution of the choice finishes on the
/// spot right after it closes. If only the id were thrown, the receiving side would have no choice
/// but to re-read the settings, and if the settings changed in the gap while it was open, **the
/// marking would run with a different pattern from the chosen one**.
pub const MARK_PRESET_CMD_FIRST: usize = 0x7100;
/// The end of the preset selection band for pattern marks (64 slots). **It is wider than the 32 of
/// AFxW** — there is no reason to match the limit of the source, and keeping the same width as the
/// other bands means there is only 1 kind of band to manage. What overflows is not put on it, and
/// the number omitted is stated explicitly in the popup.
pub const MARK_PRESET_CMD_LAST: usize = MARK_PRESET_CMD_FIRST + 0x3F;

/// Returns the index if the command id belongs to the preset band for pattern marks (#1487).
pub fn mark_preset_cmd_index(id: usize) -> Option<usize> {
    (MARK_PRESET_CMD_FIRST..=MARK_PRESET_CMD_LAST)
        .contains(&id)
        .then(|| id - MARK_PRESET_CMD_FIRST)
}

/// The maximum number of presets that fit in the band (#1487).
pub const MARK_PRESET_CMD_CAPACITY: usize = MARK_PRESET_CMD_LAST - MARK_PRESET_CMD_FIRST + 1;

/// The start of the preset selection band for the instant filter (#1356).
///
/// The candidates are a built-in fixed table (`filter_preset_menu::FilterPreset`) whose count and
/// order do not change, but what is chosen is not a "command" but "a token to add to the input
/// box", so it is not made an `IDM_*` (command id) — it is not sent to `WM_COMMAND` and is resolved
/// on the spot right after the popup closes (the same treatment as [`MARK_PRESET_CMD_FIRST`]).
pub const FILTER_PRESET_CMD_FIRST: usize = 0x7200;
/// The end of the preset selection band for the instant filter (64 slots). The fixed table has 6
/// entries, and the rest is room for the user-defined saved filters (#1451) to go in the lower
/// section of the same popup — the fixed table and the saved section are both assigned through
/// one band (`filter_preset_menu::PresetChoice`), so it is given the same width as the other
/// bands.
pub const FILTER_PRESET_CMD_LAST: usize = FILTER_PRESET_CMD_FIRST + 0x3F;

/// Returns the index if the command id belongs to the preset band for the instant filter (#1356).
pub fn filter_preset_cmd_index(id: usize) -> Option<usize> {
    (FILTER_PRESET_CMD_FIRST..=FILTER_PRESET_CMD_LAST)
        .contains(&id)
        .then(|| id - FILTER_PRESET_CMD_FIRST)
}

/// The start of the selection band of the popup that shows only the saved filters (#1451).
///
/// Recalls, by name, the conditions registered in `[[saved_filters]]`. The count and the order
/// change with the settings, so fixed ids cannot be assigned. With the same treatment as
/// [`MARK_PRESET_CMD_FIRST`], the ids of this band are not sent to `WM_COMMAND` and are resolved on
/// the spot right after the popup closes (the candidates are carried by value at the moment of
/// activation).
pub const SAVED_FILTER_CMD_FIRST: usize = 0x7300;
/// The end of the saved filter selection band (64 slots). The same width as the other bands.
pub const SAVED_FILTER_CMD_LAST: usize = SAVED_FILTER_CMD_FIRST + 0x3F;

/// Returns the index if the command id belongs to the saved filter band (#1451).
pub fn saved_filter_cmd_index(id: usize) -> Option<usize> {
    (SAVED_FILTER_CMD_FIRST..=SAVED_FILTER_CMD_LAST)
        .contains(&id)
        .then(|| id - SAVED_FILTER_CMD_FIRST)
}

/// The maximum number of saved filters that fit in the band (#1451).
pub const SAVED_FILTER_CMD_CAPACITY: usize = SAVED_FILTER_CMD_LAST - SAVED_FILTER_CMD_FIRST + 1;

/// The start of the selection band of the popup that shows only the tab sets (#1396).
///
/// The count and the order change with the contents of `tab_sets.toml`, so fixed ids cannot be
/// assigned. With the same treatment as [`SAVED_FILTER_CMD_FIRST`], the ids of this band are not
/// sent to `WM_COMMAND` and are resolved on the spot right after the popup closes (the candidates
/// are carried by value at the moment of activation).
pub const TAB_SET_CMD_BASE: usize = 0x7400;
/// The end of the tab set selection band (64 slots). The same width as the other bands.
pub const TAB_SET_CMD_LAST: usize = TAB_SET_CMD_BASE + 0x3F;

/// Returns the index if the command id belongs to the tab set band (#1396).
pub fn tab_set_cmd_index(id: usize) -> Option<usize> {
    (TAB_SET_CMD_BASE..=TAB_SET_CMD_LAST)
        .contains(&id)
        .then(|| id - TAB_SET_CMD_BASE)
}

/// The maximum number of tab sets that fit in the band (#1396).
pub const TAB_SET_CMD_CAPACITY: usize = TAB_SET_CMD_LAST - TAB_SET_CMD_BASE + 1;

/// The start of the destination folder selection band of the cascade destination menu (#1359).
///
/// The items **increase later, by as many as the levels opened** (child folders are enumerated
/// when opened), so they cannot be assigned by order index. A correspondence table that lives only
/// while the menu is shown (`cascade_dest_menu::CascadeInbox`) hands out ids from here in order
/// each time an item is created and pairs each with its destination path. With the same treatment
/// as [`MARK_PRESET_CMD_FIRST`], the ids of this band are not sent to `WM_COMMAND` and are
/// resolved on the spot right after the popup closes.
pub const CASCADE_DEST_CMD_FIRST: usize = 0x7500;
/// The end of the selection band of the cascade destination menu. It uses everything up to just
/// before the shell band (`0x8000`). The ids are used only for the bookmarks at the root and for
/// **"This Folder" of an opened submenu** (the items of child folders are keys of lazy submenus
/// and do not use ids). So the width is "the number of folders that can be opened in one menu",
/// and since it is used to go down many levels, it is made wide. Once it is used up, the later
/// "This Folder" entries are shown in a form that cannot be chosen (they do not spill into other
/// bands).
pub const CASCADE_DEST_CMD_LAST: usize = 0x7FFF;

/// Returns the sequence number if the command id belongs to the band of the cascade destination
/// menu (#1359).
pub fn cascade_dest_cmd_index(id: usize) -> Option<usize> {
    (CASCADE_DEST_CMD_FIRST..=CASCADE_DEST_CMD_LAST)
        .contains(&id)
        .then(|| id - CASCADE_DEST_CMD_FIRST)
}

/// The maximum number of destinations that fit in the band of the cascade destination menu
/// (#1359).
pub const CASCADE_DEST_CMD_CAPACITY: usize = CASCADE_DEST_CMD_LAST - CASCADE_DEST_CMD_FIRST + 1;

/// The start of the band for choosing the drive letter to mount to (#1414). 26 slots (`A:` to
/// `Z:`). Placed in the free space right after the tab set band (before the cascade destination
/// band).
///
/// Unlike the other bands, the id maps **the letter itself, not an order index** (`FIRST +
/// (letter - 'A')`). The list of free letters is a snapshot from the moment it was opened, but the
/// id directly represents the letter, so even when it goes through `WM_COMMAND` (for example from
/// the submenu of the list's right-click) it is never mixed up with a different letter.
pub const MOUNT_LETTER_CMD_FIRST: usize = 0x7440;
/// The end of the mount-target letter band (26 slots).
pub const MOUNT_LETTER_CMD_LAST: usize = MOUNT_LETTER_CMD_FIRST + 25;

/// The command id for a drive letter (an alphabetic character of either case). `None` for a
/// non-alphabetic character.
pub fn mount_letter_cmd_id(letter: char) -> Option<usize> {
    letter
        .is_ascii_alphabetic()
        .then(|| MOUNT_LETTER_CMD_FIRST + (letter.to_ascii_uppercase() as u8 - b'A') as usize)
}

/// Returns the letter (uppercase) if the command id belongs to the mount-target letter band
/// (#1414).
pub fn mount_letter_of_cmd(cmd: usize) -> Option<char> {
    (MOUNT_LETTER_CMD_FIRST..=MOUNT_LETTER_CMD_LAST)
        .contains(&cmd)
        .then(|| (b'A' + (cmd - MOUNT_LETTER_CMD_FIRST) as u8) as char)
}

/// A layout element of one item of the menu bar. The label is looked up from the command id via the
/// `menu_key` of the registry ([`command_registry`](crate::presentation::command_registry)).
pub enum MenuNode {
    /// A command item. The label and the enabling condition are resolved from the id via the
    /// registry.
    Item(usize),
    /// A separator line.
    Separator,
    /// A submenu (#3016). `title_key` is the i18n key of its heading (`menu-*`, ending in an
    /// access key like the items), and `items` its contents.
    ///
    /// The menu bar allows **one level only** (`menubar_submenus_are_one_level_and_non_empty`):
    /// a submenu inside a submenu makes an item two hovers away, which defeats the purpose of
    /// grouping a long menu to make it easier to scan. The check / enabled state of the items
    /// inside needs no extra wiring — `WM_INITMENUPOPUP` arrives for the submenu too, and the
    /// `MF_BYCOMMAND` lookups of `apply_menu_enable` / `apply_menu_check` and of the sign-in swap
    /// search nested submenus (`menu_state_reaches_items_inside_submenus`).
    Submenu {
        title_key: &'static str,
        items: &'static [MenuNode],
    },
}

/// The items lined up in the "Copy Path" submenu of the context menu (#863 / #1413), in the very
/// order they are listed.
///
/// Most of the right-click menu cannot have a static layout because its contents change with the
/// selection and the location, but **this submenu alone has no conditional branch and always has
/// the same 9 items**, so it can be held as a constant in the same form as [`MENUBAR`]. It has three
/// readers, `main_window_actions::copy_path_submenu` (the construction of the context menu), the
/// "Copy Path" submenu of the Edit menu of the menu bar (#3016), and
/// `menubar_access_keys_are_unique_within_each_menu` (the duplicate check of the access keys), and
/// **all derive from the same one sequence** — with a copied-out form, adding an item would update
/// only some of them, and a state of "it shows on the menu but the keystroke is dead" would arise
/// silently.
pub const COPY_PATH_SUBMENU: &[MenuNode] = &[
    MenuNode::Item(IDM_COPY_PATH),
    MenuNode::Item(IDM_COPY_NAME),
    MenuNode::Item(IDM_COPY_PARENT_PATH),
    MenuNode::Separator,
    // The 5 kinds that differ only in spelling (#1413). They are listed here, so in both the
    // context menu and the "Edit" of the menu bar (#3016), and in the command palette /
    // `[keybindings]`.
    MenuNode::Item(IDM_COPY_PATH_QUOTED),
    MenuNode::Item(IDM_COPY_PATH_FORWARD_SLASH),
    MenuNode::Item(IDM_COPY_PATH_DOUBLE_BACKSLASH),
    MenuNode::Item(IDM_COPY_PATH_EXTENDED),
    MenuNode::Item(IDM_COPY_PATH_SHORT),
    MenuNode::Separator,
    // It copies the folder structure, not the real entities (#1365). Its purpose differs from the
    // format variants of the path, so it is separated.
    MenuNode::Item(IDM_COPY_DIR_TREE),
];

/// One submenu of the menu bar (a top-level item).
struct MenuSection {
    /// The i18n key of the submenu heading (`menu-*`).
    title_key: &'static str,
    /// The sequence of items to list.
    items: &'static [MenuNode],
}

/// The composition of the menu bar (#876). Only the layout — "which commands go in which submenu in
/// which order" — is declared here, and the display name and enabling condition of each item are
/// looked up from the registry. The network sign-in items are swapped for sign-out by
/// `WM_INITMENUPOPUP` (`lifecycle.rs`) according to the authentication state, so only the sign-in
/// ids are listed here.
const MENUBAR: &[MenuSection] = &[
    MenuSection {
        title_key: "menu-file",
        items: &[
            MenuNode::Item(IDM_FILE_NEW_WINDOW),
            MenuNode::Separator,
            // Operations on the files themselves (#3016 moved them from Edit). Edit had mixed the
            // undo history, these, the clipboard, the selection and the Recycle Bin, and ran off a
            // 1366x768 screen at 150%; the File menu, which held only 5 items, is where operations
            // on the selected files belong.
            MenuNode::Item(IDM_EDIT_COPY),
            MenuNode::Item(IDM_EDIT_MOVE),
            MenuNode::Item(IDM_EDIT_DELETE),
            MenuNode::Item(IDM_EDIT_DELETE_PERMANENT),
            MenuNode::Item(IDM_EDIT_RENAME),
            MenuNode::Item(IDM_BATCH_RENAME),
            MenuNode::Separator,
            // Bulk file creation (#2678). As an item that creates into the current folder, it goes
            // in the same band as creating a shortcut or a link.
            MenuNode::Item(IDM_FILE_BULK_CREATE),
            MenuNode::Item(IDM_FILE_CREATE_SHORTCUT),
            MenuNode::Item(IDM_FILE_CREATE_LINK),
            MenuNode::Separator,
            MenuNode::Item(IDM_FILE_EXIT),
        ],
    },
    MenuSection {
        title_key: "menu-dir",
        items: &[
            MenuNode::Item(IDM_DIR_NEW),
            // Move the selected items together into a new folder (#1412). The same outcome as
            // Shift+Enter in the dialog; an entry point not hidden behind a modifier key is shown
            // here (a proposal of Dolphin #1340).
            MenuNode::Item(IDM_DIR_NEW_WITH_SELECTION),
            MenuNode::Separator,
            MenuNode::Item(IDM_TOGGLE_REGISTERED_FOLDER),
            MenuNode::Item(IDM_SHOW_REGISTERED_FOLDER_DIALOG),
            MenuNode::Separator,
            // Open the Recycle Bin (#1326). It is an item that chooses where to go, so it is put
            // in the directory menu. A second entry point alongside the Recycle Bin node of the
            // tree, so restoring can be reached even with the tree hidden.
            MenuNode::Item(IDM_GO_RECYCLE_BIN),
            MenuNode::Item(IDM_GO_VIRTUAL_TRASH),
        ],
    },
    MenuSection {
        title_key: "menu-network",
        items: &[
            MenuNode::Item(IDM_NET_SMB_CONNECT),
            MenuNode::Item(IDM_NET_SMB_CONNECTIONS),
            MenuNode::Item(IDM_NET_SFTP_CONNECT),
            MenuNode::Item(IDM_NET_FTP_CONNECT),
            MenuNode::Item(IDM_NET_WEBDAV_CONNECT),
            MenuNode::Item(IDM_NET_S3_CONNECT),
            MenuNode::Item(IDM_NET_SEAFILE_CONNECT),
            MenuNode::Item(IDM_NET_MEGA_CONNECT),
            MenuNode::Item(IDM_NET_CONNECTIONS),
            MenuNode::Separator,
            MenuNode::Item(IDM_NET_M365_LOGIN),
            MenuNode::Item(IDM_NET_ODP_LOGIN),
            MenuNode::Item(IDM_NET_GD_LOGIN),
            MenuNode::Item(IDM_NET_DROPBOX_LOGIN),
            MenuNode::Item(IDM_NET_BOX_LOGIN),
            MenuNode::Item(IDM_NET_PCLOUD_LOGIN),
            MenuNode::Separator,
            MenuNode::Item(IDM_CLOUD_MANAGE),
        ],
    },
    MenuSection {
        title_key: "menu-edit",
        items: &[
            MenuNode::Item(IDM_EDIT_UNDO),
            MenuNode::Item(IDM_EDIT_REDO),
            MenuNode::Item(IDM_EDIT_UNDO_HISTORY),
            MenuNode::Separator,
            MenuNode::Item(IDM_CLIPBOARD_COPY),
            MenuNode::Item(IDM_CLIPBOARD_CUT),
            MenuNode::Item(IDM_CLIPBOARD_PASTE),
            // Paste directly into the selected subfolder (#1501). It is a paste that differs only
            // in the destination, so it is lined up right below.
            MenuNode::Item(IDM_PASTE_INTO_FOLDER),
            MenuNode::Item(IDM_CLIPBOARD_PASTE_HISTORY),
            // The path copy family (#3016). The same sequence as the context menu's "Copy Path"
            // (`COPY_PATH_SUBMENU`, single source), so the 5 spelling variants and the directory
            // tree are reachable here too instead of the 3 flat items.
            MenuNode::Submenu {
                title_key: "menu-copy-path-submenu",
                items: COPY_PATH_SUBMENU,
            },
            MenuNode::Separator,
            // Selection and marking (#3016). All of them act on which rows are selected / marked
            // and nothing else, so they form one group instead of 16 flat entries.
            MenuNode::Submenu {
                title_key: "menu-mark-submenu",
                items: &[
                    MenuNode::Item(IDM_EDIT_SELECT_ALL),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_MARK_PATTERN),
                    MenuNode::Item(IDM_MARK_PATTERN_PRESET),
                    MenuNode::Item(IDM_MARK_PATTERN_TOGGLE),
                    MenuNode::Item(IDM_MARK_INVERT),
                    MenuNode::Item(IDM_MARK_RESTORE),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_MARK_TO_END),
                    MenuNode::Item(IDM_MARK_TO_START),
                    MenuNode::Item(IDM_MARK_RANGE_FROM_LAST),
                    MenuNode::Item(IDM_MARK_SAME_EXTENSION),
                    MenuNode::Item(IDM_MARK_SAME_BASENAME),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_MARK_COPY_TO_OTHER),
                    MenuNode::Item(IDM_MARK_COPY_FROM_OTHER),
                    MenuNode::Item(IDM_COMPARE_MARK),
                ],
            },
            // Recycle Bin (#1326 / #3016). Restore and restore all are enabled only while the
            // Recycle Bin is open, and are lined up dimmed otherwise (`apply_menu_enable`). The 3
            // items are about the Recycle Bin alone, so they are grouped.
            MenuNode::Submenu {
                title_key: "menu-recycle-bin-submenu",
                items: &[
                    MenuNode::Item(IDM_EDIT_RESTORE),
                    MenuNode::Item(IDM_EDIT_RESTORE_ALL),
                    MenuNode::Item(IDM_EDIT_EMPTY_RECYCLE_BIN),
                ],
            },
        ],
    },
    MenuSection {
        title_key: "menu-view",
        items: &[
            MenuNode::Item(IDM_VIEW_REFRESH),
            // Pause auto update (#1375). Placed right below the explicit re-listing (refresh), so
            // that "follow automatically / do not follow" can be chosen next to the manual
            // refresh.
            MenuNode::Item(IDM_VIEW_AUTO_UPDATE),
            // Continuous path sync (#1432). Placed next to auto update (a mode switch of the whole
            // window).
            MenuNode::Item(IDM_VIEW_NAV_SYNC),
            MenuNode::Separator,
            // Window parts (#3016). Pane split (#1496), the tree and its lock (#1898), and the
            // toolbar / folder bar / status bar (#1505) are all "show / put away a window part", so
            // they form one group. The pane split items are exclusive radios (`checked`); the tree
            // lock's check state is applied only to the menu bar by `WM_INITMENUPOPUP`
            // (`checkable_commands_are_listed_in_the_menubar`), so the margin menu alone is not
            // enough. It is also an entry point when the tree is filled with rows and has no
            // margin.
            MenuNode::Submenu {
                title_key: "menu-layout-submenu",
                items: &[
                    MenuNode::Item(IDM_VIEW_SINGLE_PANE),
                    MenuNode::Item(IDM_VIEW_DUAL_PANE),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_VIEW_TREE),
                    MenuNode::Item(IDM_TREE_LOCK),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_VIEW_TOOLBAR),
                    MenuNode::Item(IDM_VIEW_FOLDER_BAR),
                    MenuNode::Item(IDM_VIEW_STATUS_BAR),
                ],
            },
            // Preview and details (#3016). The preview, the info pane and the preview window are
            // views of the same selected item, and the encoding choice (#1361) and loading the rest
            // of the body (#2002) are operations on the preview, so they sit together. The encoding
            // candidates themselves go in a popup that opens when chosen (the same treatment as
            // #867); lining up the 8 candidates directly would stretch the menu with items that are
            // not used regularly. When there is no target for load-the-rest (no text is shown / it
            // was not cut off), the controller answers with a toast, so it may be permanently
            // listed here as well.
            MenuNode::Submenu {
                title_key: "menu-preview-submenu",
                items: &[
                    MenuNode::Item(IDM_VIEW_PREVIEW),
                    MenuNode::Item(IDM_VIEW_INFO_PANE),
                    MenuNode::Item(IDM_VIEW_PREVIEW_WINDOW),
                    MenuNode::Item(IDM_VIEW_PREVIEW_WINDOW_TOPMOST),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_PREVIEW_ENCODING),
                    MenuNode::Item(IDM_PREVIEW_LOAD_FULL),
                ],
            },
            MenuNode::Separator,
            MenuNode::Item(IDM_VIEW_GRID),
            // Icon size tiers (#883 / #3016). A submenu of its own, from small to large, right
            // after the grid toggle.
            MenuNode::Submenu {
                title_key: "menu-icon-size-submenu",
                items: &[
                    MenuNode::Item(IDM_VIEW_ICON_SIZE_MEDIUM),
                    MenuNode::Item(IDM_VIEW_ICON_SIZE_LARGE),
                    MenuNode::Item(IDM_VIEW_ICON_SIZE_EXTRA_LARGE),
                ],
            },
            // Sort key and direction (#1480). Laying the 7 candidates flat would stretch the menu,
            // so, as with the character encoding choice (#1361), they go in a popup that opens
            // when chosen.
            MenuNode::Item(IDM_VIEW_SORT_MENU),
            // Group display key (#880 / #1500 / #2570). Laying 12 items flat would stretch the
            // menu and also run out the access keys of the View menu, so, as with sorting, they go
            // in a popup that opens when chosen.
            MenuNode::Item(IDM_VIEW_GROUP_MENU),
            MenuNode::Separator,
            MenuNode::Item(IDM_VIEW_SHOW_HIDDEN),
            // Subfolder flattening (#1424). Placed in the same "which rows to show" band as the
            // display of hidden files.
            MenuNode::Item(IDM_VIEW_FLATTEN_SUBFOLDERS),
            MenuNode::Item(IDM_VIEW_SUSPEND_GLOBAL_HIDE),
            // The instant filter (#3016). Presets (#1356: a built-in fixed table, and choosing one
            // adds a token to the input box), holding the matching word (#1347), and whether the
            // held filter also applies to operations (#2229) are all about the one filter, so they
            // are grouped.
            MenuNode::Submenu {
                title_key: "menu-filter-submenu",
                items: &[
                    MenuNode::Item(IDM_FILTER_PRESET),
                    MenuNode::Item(IDM_FILTER_HOLD),
                    MenuNode::Item(IDM_FILTER_HOLD_SCOPE),
                ],
            },
            // How to read an archive (#3016). The file name encoding (#1502) and the password
            // (#2177) are both "specify how to read an archive". When there is no target (the
            // selected archive / the archive currently open), the controller side answers with a
            // toast, so they may be permanently listed here.
            MenuNode::Submenu {
                title_key: "menu-archive-submenu",
                items: &[
                    MenuNode::Item(IDM_ARCHIVE_ENCODING),
                    MenuNode::Item(IDM_ARCHIVE_PASSWORD),
                ],
            },
            MenuNode::Separator,
            MenuNode::Item(IDM_VIEW_APPLY_VIEWPROPS),
            // Discard the individual settings and return to the default (#1492). The reverse of the
            // bulk apply, so it is lined up in the same band.
            MenuNode::Item(IDM_VIEW_RESET_VIEWPROPS),
        ],
    },
    MenuSection {
        title_key: "menu-tools",
        items: &[
            // Analysis of the place you are in (#3016). The folder size (logical, and with the
            // allocation in the same scan #1481), the file type summary (#1467) and the export of
            // the list (#1366) answer "what is in here", so they are grouped with the empty folder
            // and duplicate searches.
            MenuNode::Submenu {
                title_key: "menu-analysis-submenu",
                items: &[
                    MenuNode::Item(IDM_TOOLS_FIND_EMPTY_FOLDERS),
                    MenuNode::Item(IDM_TOOLS_FOLDER_SIZE),
                    MenuNode::Item(IDM_TOOLS_FOLDER_SIZE_ON_DISK),
                    MenuNode::Item(IDM_TOOLS_FILE_TYPE_SUMMARY),
                    MenuNode::Item(IDM_TOOLS_EXPORT_LIST),
                    MenuNode::Item(IDM_TOOLS_FIND_DUPLICATES),
                ],
            },
            // Verification of distributed files (#3016). File verification and the checksum files
            // (#1391) are the same band.
            MenuNode::Submenu {
                title_key: "menu-verify-submenu",
                items: &[
                    MenuNode::Item(IDM_TOOLS_FILE_VERIFY),
                    MenuNode::Item(IDM_TOOLS_CREATE_CHECKSUM),
                    MenuNode::Item(IDM_TOOLS_VERIFY_CHECKSUM),
                ],
            },
            // Tools that rewrite the selected files (#3016): conversion of character encoding and
            // line endings (#1369), image rotation (#2016), split and join (#868) and unblock
            // (#1373). Split, join and unblock have no default key binding, so this is the only
            // permanent entry point (the others are the command palette and an arbitrary binding in
            // `[keybindings]`). The less frequent an operation, the less the keys are remembered,
            // so it is put where it can be found from the menu.
            MenuNode::Submenu {
                title_key: "menu-modify-files-submenu",
                items: &[
                    MenuNode::Item(IDM_TOOLS_CONVERT_TEXT),
                    MenuNode::Item(IDM_TOOLS_ROTATE_IMAGE_LEFT),
                    MenuNode::Item(IDM_TOOLS_ROTATE_IMAGE_RIGHT),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_FILE_SPLIT),
                    MenuNode::Item(IDM_FILE_JOIN),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_FILE_UNBLOCK),
                ],
            },
            // Sorting into folders with similar names (#1368). Placed in the band of launching a
            // dialog that targets the selected items.
            MenuNode::Item(IDM_TOOLS_SORT_SIMILAR),
            MenuNode::Item(IDM_TOOLS_EXTERNAL_DIFF),
            // Folder sync (#3016 moved it from Edit). It compares two folders and copies the
            // differences, the same "compare the two sides" band as the diff tool; in Edit it was
            // the row that made the menu run off a 1366x768 screen at 150%.
            MenuNode::Item(IDM_FOLDER_SYNC),
            MenuNode::Separator,
            MenuNode::Item(IDM_TOOLS_OPEN_TERMINAL),
            // The administrator version and Explorer (#1360). Placed right after the normal
            // version, to make the sequence "the same place, opened a different way".
            MenuNode::Item(IDM_TOOLS_OPEN_TERMINAL_ADMIN),
            MenuNode::Item(IDM_TOOLS_OPEN_IN_EXPLORER),
            MenuNode::Separator,
            // Drive operations (#3016). Safe removal (#1495), mounting a folder to a drive letter
            // and unmounting it (#1414), and assigning / disconnecting a network drive (#1378) are
            // all "drive letter operations". The network drive is an OS network connection
            // (`net use`), a different thing from the connection management of #1329 (saved
            // connections inside the app). Their nature differs from the terminal group (a device
            // operation), hence the separators inside.
            MenuNode::Submenu {
                title_key: "menu-drives-submenu",
                items: &[
                    MenuNode::Item(IDM_EJECT_DRIVE),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_MOUNT_AS_DRIVE),
                    MenuNode::Item(IDM_UNMOUNT_DRIVE),
                    MenuNode::Separator,
                    MenuNode::Item(IDM_MAP_NETWORK_DRIVE),
                    MenuNode::Item(IDM_DISCONNECT_NETWORK_DRIVE),
                ],
            },
            MenuNode::Separator,
            // Launcher of registered external tools (#867). The individual registrations are not
            // lined up here but go in a popup that opens when chosen — the menu bar is built only
            // once at startup, so a settings change would not be reflected until the next launch.
            MenuNode::Item(IDM_TOOLS_USER_COMMANDS),
            MenuNode::Separator,
            // Notification history (#1411). It is neither Help (the explanation of how to use the
            // app) nor the View menu (the band of toggles for window parts and display modes), so
            // it is put here, the band of practical dialogs that open once. It has no default key,
            // so the menu is the only permanent entry point (the others are the palette and an
            // arbitrary binding in `[keybindings]`).
            MenuNode::Item(IDM_TOOLS_NOTIFICATIONS),
            // Job list (#2019). Placed in the same "practical dialogs that open once" band as the
            // notification history. It has no default key, so the menu is the only permanent entry
            // point.
            MenuNode::Item(IDM_TOOLS_JOB_LIST),
            // Operation log (#1449). The same "practical dialogs that open once" band as the
            // notification history and the job list. It has no default key, so the menu is the only
            // permanent entry point.
            MenuNode::Item(IDM_TOOLS_OPERATION_LOG),
        ],
    },
    MenuSection {
        title_key: "menu-settings",
        items: &[
            MenuNode::Item(IDM_SETTINGS_OPEN),
            MenuNode::Separator,
            MenuNode::Item(IDM_SETTINGS_EXPORT),
            MenuNode::Item(IDM_SETTINGS_IMPORT),
        ],
    },
    MenuSection {
        title_key: "menu-help",
        items: &[
            MenuNode::Item(IDM_HELP_SHORTCUTS),
            MenuNode::Separator,
            MenuNode::Item(IDM_HELP_ABOUT),
        ],
    },
];

pub fn create_menu(window: HWND) -> Result<(), windows::core::Error> {
    let menubar = build_menubar()?;
    unsafe {
        SetMenu(window, Some(menubar))?;
    }
    Ok(())
}

/// Builds the menu bar `HMENU` from [`MENUBAR`] (#876). Separated from [`create_menu`] so that
/// tests can read the real `HMENU` without a window (#3016).
fn build_menubar() -> Result<HMENU, windows::core::Error> {
    use crate::infrastructure::i18n::tr;
    use crate::presentation::components::menu_builder::MenuBuilder;

    let mut builder = MenuBuilder::new_menubar()?;
    for section in MENUBAR {
        let popup = build_popup(section.items)?;
        builder = builder.add_submenu(popup, &tr(section.title_key));
    }
    Ok(builder.build())
}

/// Builds one popup of the menu bar from `items`, recursing into [`MenuNode::Submenu`] (#3016).
fn build_popup(
    items: &[MenuNode],
) -> Result<crate::presentation::components::menu_builder::MenuBuilder, windows::core::Error> {
    use crate::infrastructure::i18n::tr;
    use crate::presentation::command_registry;
    use crate::presentation::components::menu_builder::MenuBuilder;

    let mut popup = MenuBuilder::new_popup()?;
    for node in items {
        popup = match node {
            MenuNode::Item(id) => {
                // A command listed on the menu always has a menu_key (guaranteed on the registry
                // side).
                let label = command_registry::by_id(*id)
                    .and_then(|c| c.menu_key)
                    .map(tr)
                    .unwrap_or_default();
                popup.add_item(*id, &label)
            }
            MenuNode::Separator => popup.add_separator(),
            MenuNode::Submenu { title_key, items } => {
                popup.add_submenu(build_popup(items)?, &tr(title_key))
            }
        };
    }
    Ok(popup)
}

#[cfg(test)]
/// Every command id listed in `items`, including those inside submenus, in layout order (#3016).
fn item_ids(items: &[MenuNode]) -> Vec<usize> {
    let mut ids = Vec::new();
    for node in items {
        match node {
            MenuNode::Item(id) => ids.push(*id),
            MenuNode::Separator => {}
            MenuNode::Submenu { items, .. } => ids.extend(item_ids(items)),
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::itemviews::shell_context_menu::SHELL_CMD_FIRST;
    use std::collections::HashMap;

    /// Detects duplicate command ids (#1015).
    ///
    /// Now that numbering is automatic in declaration order (#1158), a duplicate cannot occur in
    /// principle. It is kept all the same so that this check works first if the numbering scheme is
    /// ever returned to hand-written values. A duplicate value is not a compile error, and in #862
    /// the newly added permanent-deletion id collided with [`IDM_EDIT_CUT`] and Shift+Delete ran
    /// "Cut", **first revealed on a real machine**.
    #[test]
    fn menu_ids_are_unique() {
        let mut seen: HashMap<usize, &str> = HashMap::new();
        for &(name, id) in ALL_MENU_IDS {
            if let Some(prev) = seen.insert(id, name) {
                panic!(
                    "command id {id} is duplicated by {prev} and {name}. \
                     ids are assigned by define_menu_ids! in declaration order, so do not write \
                     values by hand (the numbering rule at the top of menu.rs)"
                );
            }
        }
    }

    /// The ids are a sequence from [`MENU_ID_BASE`] (#1158).
    ///
    /// The guardian of the numbering scheme "1 at a time in declaration order" itself. If this
    /// property broke, for example by giving a discriminant of `MenuIdIndex` a hand-written value,
    /// a gap in the numbers could get in unnoticed until the upper limit of the bands
    /// (`shellnew_band_is_disjoint_from_other_ids`).
    #[test]
    fn menu_ids_are_a_contiguous_block_from_base() {
        let expected: Vec<usize> = (MENU_ID_BASE..MENU_ID_BASE + ALL_MENU_IDS.len()).collect();
        let actual: Vec<usize> = ALL_MENU_IDS.iter().map(|&(_, id)| id).collect();
        assert_eq!(
            actual, expected,
            "ids must be a sequence in declaration order from MENU_ID_BASE (assigned by \
             define_menu_ids!)"
        );
    }

    /// The app's own command ids do not step into the shell context menu band (#797).
    ///
    /// If they did, they could not be told apart from shell items by the return value of
    /// `TrackPopupMenu`, and a selection in the right-click menu would run as a different command.
    #[test]
    fn menu_ids_stay_below_shell_band() {
        let shell_first = SHELL_CMD_FIRST as usize;
        for &(name, id) in ALL_MENU_IDS {
            assert!(
                id < shell_first,
                "{name} = {id} is inside the shell band ({shell_first:#x} and above)"
            );
        }
    }

    /// Commands that have a check state (#1266) are listed in the menu bar.
    ///
    /// The state is reflected by applying `CheckMenuItem` to the submenu opened by
    /// `WM_INITMENUPOPUP`, so attaching `checked` to a command that is not in the menu bar shows
    /// the state nowhere (`CheckMenuItem` on an id not in `hmenu` is a no-op). This prevents adding
    /// only the definition and forgetting to list it.
    #[test]
    fn checkable_commands_are_listed_in_the_menubar() {
        use crate::presentation::command_registry::COMMANDS;

        // Including the items inside submenus (#3016) — `CheckMenuItem` by command reaches them
        // (`menu_state_reaches_items_inside_submenus`).
        let listed: Vec<usize> = MENUBAR.iter().flat_map(|s| item_ids(s.items)).collect();
        // The sort commands (#1480) are called from the keys and the palette and are not placed
        // directly in the menu bar (they appear, with checks, in the popup (`sort_menu`) that
        // `IDM_VIEW_SORT_MENU` of the View menu opens), so they are excluded from this check.
        let sort_ids = [
            // The 12 group keys (#2570) also appear in the popup (`group_menu`) of
            // `IDM_VIEW_GROUP_MENU`.
            IDM_VIEW_GROUP_NONE,
            IDM_VIEW_GROUP_NAME,
            IDM_VIEW_GROUP_TYPE,
            IDM_VIEW_GROUP_MODIFIED,
            IDM_VIEW_GROUP_CREATED,
            IDM_VIEW_GROUP_SIZE,
            IDM_VIEW_GROUP_DATE_TAKEN,
            IDM_VIEW_GROUP_DIMENSIONS,
            IDM_VIEW_GROUP_TITLE,
            IDM_VIEW_GROUP_ARTIST,
            IDM_VIEW_GROUP_ALBUM,
            IDM_VIEW_GROUP_PAGES,
            IDM_VIEW_SORT_NAME,
            IDM_VIEW_SORT_SIZE,
            IDM_VIEW_SORT_MODIFIED,
            IDM_VIEW_SORT_CREATED,
            IDM_VIEW_SORT_TYPE,
            IDM_VIEW_SORT_ASCENDING,
            IDM_VIEW_SORT_DESCENDING,
            // The 5 secondary keys (#1462) also appear in the submenu of the sort popup.
            IDM_VIEW_SORT_THEN_NAME,
            IDM_VIEW_SORT_THEN_SIZE,
            IDM_VIEW_SORT_THEN_MODIFIED,
            IDM_VIEW_SORT_THEN_CREATED,
            IDM_VIEW_SORT_THEN_TYPE,
            // The 6 + 6 of the metadata (#2571) also appear in the same submenu.
            IDM_VIEW_SORT_DATE_TAKEN,
            IDM_VIEW_SORT_DIMENSIONS,
            IDM_VIEW_SORT_TITLE,
            IDM_VIEW_SORT_ARTIST,
            IDM_VIEW_SORT_ALBUM,
            IDM_VIEW_SORT_PAGES,
            IDM_VIEW_SORT_THEN_DATE_TAKEN,
            IDM_VIEW_SORT_THEN_DIMENSIONS,
            IDM_VIEW_SORT_THEN_TITLE,
            IDM_VIEW_SORT_THEN_ARTIST,
            IDM_VIEW_SORT_THEN_ALBUM,
            IDM_VIEW_SORT_THEN_PAGES,
        ];
        for c in COMMANDS
            .iter()
            .filter(|c| c.checked.is_some() && !sort_ids.contains(&c.id))
        {
            assert!(
                listed.contains(&c.id),
                "command id {} with checked is not listed in the menu bar",
                c.id
            );
        }
    }

    /// No `IDM_*` is defined outside the macro (#1015).
    ///
    /// Writing `pub const IDM_FOO: usize = 126;` outside the macro would not be listed in
    /// [`ALL_MENU_IDS`] and could collide with an existing id while slipping past the duplicate
    /// check above (exactly the reproduction of #862). The definitions are confined to this file,
    /// so it watches directly by reading its own source.
    #[test]
    fn no_menu_ids_are_defined_outside_the_macro() {
        // The expansion template line of `define_menu_ids!` is `pub const $name:`, so it does not
        // match here.
        let source = crate::source_of!("menu.rs");
        let strays: Vec<&str> = source
            .lines()
            .filter(|l| l.trim_start().starts_with("pub const IDM_"))
            .collect();
        assert!(
            strays.is_empty(),
            "IDM_* must be defined inside define_menu_ids! (a definition outside the macro is not covered by the duplicate check): {strays:?}"
        );
    }

    /// The dynamic bands (the "New" templates of #884 / the user-defined external commands of #867
    /// / the tags of #1317) overlap neither `IDM_*`, nor the shell band (#797), nor each other.
    ///
    /// If they overlapped, a chosen item would run as an unrelated command (the same way of
    /// breaking as #862). The bands are handed out dynamically, so the individual ids cannot be
    /// put in the duplicate check; the boundaries are watched instead.
    ///
    /// **The comparison is exhaustive.** With a form where the combinations are written out when a
    /// band is added, a band that was added but left out of the check would still stay green.
    #[test]
    fn command_bands_are_mutually_disjoint() {
        // (band name, first, last). Above `IDM_*`, below the shell band, and not overlapping each
        // other. **When a band is added, add one line here** (the exhaustive comparison below sees
        // it automatically).
        let bands = [
            (
                "\"New\" template band",
                SHELLNEW_CMD_FIRST,
                SHELLNEW_CMD_LAST,
            ),
            ("external command band", USER_CMD_FIRST, USER_CMD_LAST),
            ("tag band", TAG_CMD_FIRST, TAG_CMD_LAST),
            (
                "named user-defined command band",
                USER_ALIAS_CMD_FIRST,
                USER_ALIAS_CMD_LAST,
            ),
            ("text encoding band", ENCODING_CMD_FIRST, ENCODING_CMD_LAST),
            (
                "archive encoding band",
                ARCHIVE_ENCODING_CMD_FIRST,
                ARCHIVE_ENCODING_CMD_LAST,
            ),
            ("open-with band", OPEN_WITH_CMD_FIRST, OPEN_WITH_CMD_LAST),
            (
                "pattern mark preset band",
                MARK_PRESET_CMD_FIRST,
                MARK_PRESET_CMD_LAST,
            ),
            (
                "instant filter preset band",
                FILTER_PRESET_CMD_FIRST,
                FILTER_PRESET_CMD_LAST,
            ),
            (
                "saved filter band",
                SAVED_FILTER_CMD_FIRST,
                SAVED_FILTER_CMD_LAST,
            ),
            ("tab set band", TAB_SET_CMD_BASE, TAB_SET_CMD_LAST),
            (
                "cascade destination menu band",
                CASCADE_DEST_CMD_FIRST,
                CASCADE_DEST_CMD_LAST,
            ),
            (
                "mount-target letter band",
                MOUNT_LETTER_CMD_FIRST,
                MOUNT_LETTER_CMD_LAST,
            ),
        ];

        for &(band, first, last) in &bands {
            assert!(first <= last, "the range of {band} is reversed");
            for &(name, id) in ALL_MENU_IDS {
                assert!(
                    id < first,
                    "{name} = {id} is inside the {band} ({first:#x} and above)"
                );
            }
            assert!(
                last < SHELL_CMD_FIRST as usize,
                "the {band} steps into the shell band"
            );
        }

        for (i, left) in bands.iter().enumerate() {
            for right in &bands[i + 1..] {
                assert!(
                    left.2 < right.1 || right.2 < left.1,
                    "{} and {} overlap",
                    left.0,
                    right.0
                );
            }
        }
    }

    /// The mount-target letter band (#1414) round-trips id ↔ letter for all of A..=Z, and is `None`
    /// outside the band.
    ///
    /// A lowercase letter is read as uppercase. If it drifts, it shows up as "mounting to a
    /// different drive letter from the chosen one".
    #[test]
    fn mount_letter_band_roundtrip() {
        for letter in 'A'..='Z' {
            let id = mount_letter_cmd_id(letter).expect("A..=Z are in the band");
            assert_eq!(mount_letter_of_cmd(id), Some(letter));
            assert_eq!(mount_letter_cmd_id(letter.to_ascii_lowercase()), Some(id));
        }
        assert_eq!(mount_letter_cmd_id('A'), Some(MOUNT_LETTER_CMD_FIRST));
        assert_eq!(mount_letter_cmd_id('Z'), Some(MOUNT_LETTER_CMD_LAST));
        assert_eq!(mount_letter_cmd_id('1'), None);
        assert_eq!(mount_letter_cmd_id('é'), None);
        assert_eq!(mount_letter_of_cmd(MOUNT_LETTER_CMD_FIRST - 1), None);
        assert_eq!(mount_letter_of_cmd(MOUNT_LETTER_CMD_LAST + 1), None);
        assert_eq!(mount_letter_of_cmd(IDM_MOUNT_AS_DRIVE), None);
        assert_eq!(mount_letter_of_cmd(TAB_SET_CMD_BASE), None);
        assert_eq!(mount_letter_of_cmd(CASCADE_DEST_CMD_FIRST), None);
        assert_eq!(mount_letter_of_cmd(0), None);
    }

    /// The tag band (#1317) also round-trips id ↔ index.
    ///
    /// If it drifts, it shows up as "a different tag from the one chosen in the menu gets
    /// attached". Outside the boundary is `None` so that an `IDM_*` or the id of another band is
    /// not read as an index.
    #[test]
    fn tag_cmd_index_round_trips() {
        assert_eq!(tag_cmd_index(TAG_CMD_FIRST), Some(0));
        assert_eq!(tag_cmd_index(TAG_CMD_LAST), Some(TAG_CMD_CAPACITY - 1));
        assert_eq!(tag_cmd_index(TAG_CMD_FIRST - 1), None);
        assert_eq!(tag_cmd_index(TAG_CMD_LAST + 1), None);
        assert_eq!(tag_cmd_index(IDM_TAGS_MANAGE), None);
        assert_eq!(tag_cmd_index(IDM_TAGS_NEW_TEMPORARY), None);
        assert_eq!(tag_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(tag_cmd_index(SHELLNEW_CMD_FIRST), None);
    }

    /// The character encoding band (#1361) also round-trips id ↔ index.
    ///
    /// If it drifts, it shows up as "re-reading with a different encoding from the chosen one".
    /// Note also that the first of the band is "return to auto-detection", so index 0 is not the
    /// same as the first of the candidate list (the correspondence table is
    /// `PreviewController::encoding_for_index`).
    #[test]
    fn encoding_cmd_index_round_trips() {
        assert_eq!(encoding_cmd_index(ENCODING_CMD_FIRST), Some(0));
        assert_eq!(
            encoding_cmd_index(ENCODING_CMD_LAST),
            Some(ENCODING_CMD_CAPACITY - 1)
        );
        assert_eq!(encoding_cmd_index(ENCODING_CMD_FIRST - 1), None);
        assert_eq!(encoding_cmd_index(ENCODING_CMD_LAST + 1), None);
        assert_eq!(encoding_cmd_index(IDM_PREVIEW_ENCODING), None);
        assert_eq!(encoding_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(encoding_cmd_index(TAG_CMD_FIRST), None);
        assert_eq!(encoding_cmd_index(SHELLNEW_CMD_FIRST), None);
    }

    /// The width of the band holds all the candidates ("Auto-detect" plus
    /// [`TextEncoding::MENU_CANDIDATES`]) (#1361).
    ///
    /// If the band is forgotten to be widened when a candidate is added, the last candidate
    /// silently drops out of the popup.
    ///
    /// [`TextEncoding::MENU_CANDIDATES`]: crate::application::preview::TextEncoding::MENU_CANDIDATES
    #[test]
    fn encoding_band_holds_every_candidate() {
        let needed = 1 + crate::application::preview::TextEncoding::MENU_CANDIDATES.len();
        assert!(
            needed <= ENCODING_CMD_CAPACITY,
            "the band has only {ENCODING_CMD_CAPACITY} slots for {needed} encoding candidates"
        );
    }

    /// The archive encoding band (#1502) also round-trips id ↔ index.
    ///
    /// If it drifts, it shows up as "re-reading the archive with a different code page from the
    /// chosen one". It explicitly pins that **the ids of the character encoding band (#1361) are
    /// not mixed up** — these two are adjacent id bands, and the meaning of the index (the order
    /// of `TextEncoding` / the order of the code page candidates) differs, so mixing them breaks
    /// not as "the encoding one over is chosen" but as "a completely different table is
    /// consulted".
    #[test]
    fn archive_encoding_cmd_index_round_trips() {
        assert_eq!(
            archive_encoding_cmd_index(ARCHIVE_ENCODING_CMD_FIRST),
            Some(0)
        );
        assert_eq!(
            archive_encoding_cmd_index(ARCHIVE_ENCODING_CMD_LAST),
            Some(ARCHIVE_ENCODING_CMD_CAPACITY - 1)
        );
        assert_eq!(
            archive_encoding_cmd_index(ARCHIVE_ENCODING_CMD_FIRST - 1),
            None
        );
        assert_eq!(
            archive_encoding_cmd_index(ARCHIVE_ENCODING_CMD_LAST + 1),
            None
        );
        assert_eq!(archive_encoding_cmd_index(IDM_ARCHIVE_ENCODING), None);
        assert_eq!(archive_encoding_cmd_index(IDM_ARCHIVE_PASSWORD), None);
        assert_eq!(archive_encoding_cmd_index(ENCODING_CMD_FIRST), None);
        assert_eq!(archive_encoding_cmd_index(ENCODING_CMD_LAST), None);
        assert_eq!(archive_encoding_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(archive_encoding_cmd_index(TAG_CMD_FIRST), None);
        assert_eq!(archive_encoding_cmd_index(SHELLNEW_CMD_FIRST), None);
        // Look at the reverse direction too: the band reading on the preview side must not pick up
        // an id on the archive side.
        assert_eq!(encoding_cmd_index(ARCHIVE_ENCODING_CMD_FIRST), None);
    }

    /// The width of the band holds all the candidates ("Default" plus
    /// [`archive_encoding::MENU_CANDIDATES`]) (#1502).
    ///
    /// If the band is forgotten to be widened when a candidate is added, the last candidate
    /// silently drops out of the popup.
    ///
    /// [`archive_encoding::MENU_CANDIDATES`]: crate::application::archive_encoding::MENU_CANDIDATES
    #[test]
    fn archive_encoding_band_holds_every_candidate() {
        let needed = 1 + crate::application::archive_encoding::MENU_CANDIDATES.len();
        assert!(
            needed <= ARCHIVE_ENCODING_CMD_CAPACITY,
            "the band has only {ARCHIVE_ENCODING_CMD_CAPACITY} slots for {needed} archive encoding candidates"
        );
    }

    /// The id ↔ index of the band round-trips. Outside the boundary is `None` (no other command is
    /// mixed up).
    #[test]
    fn shellnew_cmd_index_round_trips() {
        assert_eq!(shellnew_cmd_index(SHELLNEW_CMD_FIRST), Some(0));
        assert_eq!(
            shellnew_cmd_index(SHELLNEW_CMD_LAST),
            Some(SHELLNEW_CMD_CAPACITY - 1)
        );
        assert_eq!(shellnew_cmd_index(SHELLNEW_CMD_FIRST - 1), None);
        assert_eq!(shellnew_cmd_index(SHELLNEW_CMD_LAST + 1), None);
        assert_eq!(shellnew_cmd_index(IDM_DIR_NEW), None);
        // The id of another dynamic band (#867 / #1317) is not accepted as a template.
        assert_eq!(shellnew_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(shellnew_cmd_index(TAG_CMD_FIRST), None);
    }

    /// The user-defined external command band (#867) also round-trips id ↔ index.
    ///
    /// If it drifts, it shows up as "a different command from the one chosen in the launcher is
    /// launched". Outside the boundary is `None` so that an `IDM_*` or the id of another band is
    /// not read as an index.
    #[test]
    fn user_cmd_index_round_trips() {
        assert_eq!(user_cmd_index(USER_CMD_FIRST), Some(0));
        assert_eq!(user_cmd_index(USER_CMD_LAST), Some(USER_CMD_CAPACITY - 1));
        assert_eq!(user_cmd_index(USER_CMD_FIRST - 1), None);
        assert_eq!(user_cmd_index(USER_CMD_LAST + 1), None);
        assert_eq!(user_cmd_index(IDM_TOOLS_USER_COMMANDS), None);
        assert_eq!(user_cmd_index(SHELLNEW_CMD_FIRST), None);
        assert_eq!(user_cmd_index(TAG_CMD_FIRST), None);
        // The named band (#1344) is not an "order index" but the "slot of an alias", so mixing them
        // up would swap the side that is robust against reordering with the side that is not.
        assert_eq!(user_cmd_index(USER_ALIAS_CMD_FIRST), None);
        assert_eq!(user_cmd_index(OPEN_WITH_CMD_FIRST), None);
    }

    /// The open-with selection band (#1919) also round-trips id ↔ index.
    ///
    /// If it drifts, it shows up as "the file opens with a different app from the one chosen in the
    /// menu". It also pins that the ids of other bands are not read as an index — the index of this
    /// band is nothing but **the position of the candidate lined up in that popup**, and is not
    /// compatible with the meaning given by another band.
    #[test]
    fn open_with_cmd_index_round_trips() {
        assert_eq!(open_with_cmd_index(OPEN_WITH_CMD_FIRST), Some(0));
        assert_eq!(
            open_with_cmd_index(OPEN_WITH_CMD_LAST),
            Some(OPEN_WITH_CMD_CAPACITY - 1)
        );
        assert_eq!(open_with_cmd_index(OPEN_WITH_CMD_FIRST - 1), None);
        assert_eq!(open_with_cmd_index(OPEN_WITH_CMD_LAST + 1), None);
        assert_eq!(open_with_cmd_index(USER_CMD_FIRST), None);
        assert_eq!(open_with_cmd_index(TAG_CMD_FIRST), None);
        assert_eq!(open_with_cmd_index(ARCHIVE_ENCODING_CMD_FIRST), None);
        // "Nothing selected" (0) is not read as index 0. `TrackPopupMenu` returns "nothing was
        // chosen" as 0.
        assert_eq!(open_with_cmd_index(0), None);
    }

    /// The named user-defined command band (#1344) also round-trips id ↔ slot.
    ///
    /// This band alone carries **the slot of an alias** rather than an index. If it drifts, it
    /// shows up as "an assigned key launches a different user command" — the very purpose of
    /// introducing a mechanism independent of the order would be lost, so the boundary is pinned
    /// explicitly.
    #[test]
    fn user_alias_cmd_slot_round_trips() {
        assert_eq!(user_alias_cmd_slot(USER_ALIAS_CMD_FIRST), Some(0));
        assert_eq!(
            user_alias_cmd_slot(USER_ALIAS_CMD_LAST),
            Some(USER_ALIAS_CMD_CAPACITY - 1)
        );
        assert_eq!(user_alias_cmd_slot(USER_ALIAS_CMD_FIRST - 1), None);
        assert_eq!(user_alias_cmd_slot(USER_ALIAS_CMD_LAST + 1), None);
        assert_eq!(user_alias_cmd_slot(IDM_TOOLS_USER_COMMANDS), None);
        assert_eq!(user_alias_cmd_slot(USER_CMD_FIRST), None);
        assert_eq!(user_alias_cmd_slot(TAG_CMD_FIRST), None);
        assert_eq!(user_alias_cmd_slot(SHELLNEW_CMD_FIRST), None);
    }

    /// The access keys of items lined up at the same level do not duplicate (#1666).
    ///
    /// Even with a duplicate the keystroke does not die (`find_by_mnemonic` cycles through the
    /// candidates), but an item arises that **does not run with a single press**, and which one is
    /// chosen is decided by the order. When it was filed, in ja `M` was assigned to 3 items in the
    /// Network menu (managing SMB shares / Microsoft 365 sign-in / managing connection targets),
    /// and `Y` to 2 items in the Edit menu (Redo / folder sync).
    ///
    /// What it looks at is [`MENUBAR`] (every menu and every submenu of it as a level of its own,
    /// #3016), [`COPY_PATH_SUBMENU`] as the context menu shows it, the margin menu of the tree
    /// (`TREE_BLANK_MENU_COMMANDS`, #1752 / #1468), and the right-click menu of a tab
    /// (`TAB_MENU_ITEMS`, #1734). The rest of the right-click menus are assembled
    /// at run time according to the selection and the location, so the combination lined up is not
    /// statically decided ("Copy Path" and the margin of the tree have no conditional branch and
    /// always the same sequence, so they can be measured, #1413). The items of the tree margin and
    /// of the tab menu appear nowhere in the menu bar, so if they are not measured here nobody
    /// measures them. The network sign-out items do not appear here either, but
    /// `login_and_logout_share_their_access_key` (`i18n`) guarantees they are the same letter as
    /// the sign-in, so the swapped appearance is also covered by this check.
    #[test]
    fn menubar_access_keys_are_unique_within_each_menu() {
        use crate::infrastructure::i18n::menu_access_key;
        use crate::presentation::command_registry;

        fn collect_duplicates(
            locale: &str,
            menu: &str,
            entries: &[(&str, &String)],
            out: &mut Vec<String>,
        ) -> usize {
            let mut seen: HashMap<char, &str> = HashMap::new();
            let mut measured = 0usize;
            for (key, label) in entries {
                // The notation itself (whether it ends in `(&X)`) is checked on the i18n side. Only
                // duplicates here.
                let Some(access_key) = menu_access_key::of(label) else {
                    continue;
                };
                measured += 1;
                let access_key = access_key.to_ascii_uppercase();
                if let Some(previous) = seen.insert(access_key, key) {
                    out.push(format!(
                        "  {locale} / {menu}: {access_key} is duplicated by {previous} and {key}"
                    ));
                }
            }
            measured
        }

        let labels_by_locale = menu_access_key::labels_by_locale();
        assert!(
            labels_by_locale.len() >= 2,
            "not enough locales to match against: {:?}",
            labels_by_locale.keys().collect::<Vec<_>>()
        );

        let mut violations = Vec::new();
        let mut measured = 0usize;
        for (locale, labels) in &labels_by_locale {
            let label_of = |key: &'static str| {
                labels
                    .get(key)
                    .unwrap_or_else(|| panic!("the {locale} catalog has no {key}"))
            };
            let titles: Vec<(&str, &String)> = MENUBAR
                .iter()
                .map(|section| (section.title_key, label_of(section.title_key)))
                .collect();
            measured += collect_duplicates(locale, "menu bar", &titles, &mut violations);
            // Each (sub)menu is one level of its own (#3016): a submenu heading competes with the
            // items of its parent, and the items inside it only with each other.
            fn level<'a>(
                items: &'static [MenuNode],
                label_of: &dyn Fn(&'static str) -> &'a String,
            ) -> Vec<(&'static str, &'a String)> {
                items
                    .iter()
                    .filter_map(|node| match node {
                        MenuNode::Item(id) => {
                            let key = command_registry::by_id(*id)
                                .and_then(|command| command.menu_key)
                                .unwrap_or_else(|| panic!("id {id} has no menu_key"));
                            Some((key, label_of(key)))
                        }
                        MenuNode::Separator => None,
                        MenuNode::Submenu { title_key, .. } => {
                            Some((*title_key, label_of(title_key)))
                        }
                    })
                    .collect()
            }
            fn submenus(items: &'static [MenuNode]) -> Vec<(&'static str, &'static [MenuNode])> {
                items
                    .iter()
                    .filter_map(|node| match node {
                        MenuNode::Submenu { title_key, items } => Some((*title_key, *items)),
                        _ => None,
                    })
                    .collect()
            }
            for section in MENUBAR {
                let items = level(section.items, &label_of);
                measured += collect_duplicates(locale, section.title_key, &items, &mut violations);
                for (title_key, sub_items) in submenus(section.items) {
                    let items = level(sub_items, &label_of);
                    let menu = format!("{} > {title_key}", section.title_key);
                    measured += collect_duplicates(locale, &menu, &items, &mut violations);
                }
            }
            // The "Copy Path" submenu of the context menu (#1413). The menu bar measures the same
            // sequence under the Edit menu (#3016); the context menu is a separate construction
            // that shows it as a menu of its own, so it is measured as well.
            let submenu: Vec<(&str, &String)> = COPY_PATH_SUBMENU
                .iter()
                .filter_map(|node| match node {
                    MenuNode::Item(id) => {
                        let key = command_registry::by_id(*id)
                            .and_then(|command| command.menu_key)
                            .unwrap_or_else(|| panic!("id {id} has no menu_key"));
                        Some((key, label_of(key)))
                    }
                    MenuNode::Separator | MenuNode::Submenu { .. } => None,
                })
                .collect();
            assert_eq!(
                submenu.len(),
                9,
                "number of items of the \"Copy Path\" submenu"
            );
            measured += collect_duplicates(
                locale,
                "Copy Path submenu (context)",
                &submenu,
                &mut violations,
            );
            // The margin menu of the tree (#1752 / #1468). This too has no conditional branch and a
            // statically decided sequence — it appears nowhere in the menu bar, so if it is not
            // measured here nobody measures it.
            let tree_blank: Vec<(&str, &String)> =
                crate::presentation::windows::main_window_actions::TREE_BLANK_MENU_COMMANDS
                    .iter()
                    .map(|&id| {
                        let key = command_registry::by_id(id)
                            .and_then(|command| command.menu_key)
                            .unwrap_or_else(|| panic!("id {id} has no menu_key"));
                        (key, label_of(key))
                    })
                    .collect();
            assert_eq!(
                tree_blank.len(),
                5,
                "number of items of the tree margin menu"
            );
            measured += collect_duplicates(
                locale,
                "tree margin (context)",
                &tree_blank,
                &mut violations,
            );
            // The right-click menu of a tab (#1734). The same condition as the tree margin —
            // `IDM_TAB_*` appear nowhere in the menu bar and the sequence is statically decided by
            // `TAB_MENU_ITEMS`, so if they are not measured here nobody measures them.
            let tab_menu: Vec<(&str, &String)> =
                crate::presentation::windows::main_window_actions::TAB_MENU_ITEMS
                    .iter()
                    .map(|item| {
                        let key = command_registry::by_id(item.command)
                            .and_then(|command| command.menu_key)
                            .unwrap_or_else(|| panic!("id {} has no menu_key", item.command));
                        (key, label_of(key))
                    })
                    .collect();
            assert_eq!(
                tab_menu.len(),
                13,
                "number of items of the right-click menu of a tab"
            );
            measured += collect_duplicates(locale, "tab (context)", &tab_menu, &mut violations);
        }
        // Vacuity guard. Per locale it measures menu bar 8 + the menus and submenus of the menu
        // bar 146 (each one level, #3016: 5 + 6 + 16 + 44 + 37 + 33 + 3 + 2 for File / Directory /
        // Network / Edit / View / Tools / Settings / Help, the submenu headings counted in their
        // parent) + the context "Copy Path" submenu 9 + tree margin 5 + tab 13 (#1437 added 1,
        // "Rename Tab". The "Tab Color" submenu is not in `TAB_MENU_ITEMS`, so it is not measured
        // here) = 181, times the 5 catalogs = 905.
        assert!(
            measured >= 905,
            "measured only {measured} access keys (the layout or the reading of the catalog is broken)"
        );
        assert!(
            violations.is_empty(),
            "access keys are duplicated within the same menu:\n{}",
            violations.join("\n")
        );
    }

    /// The height a popup of the menu bar may take at 150% scaling, in physical px (#3016): a
    /// 1366x768 screen minus the menu bar (its bottom at 74 px) and the taskbar (72 px).
    const MENU_HEIGHT_LIMIT_PX: usize = 768 - 74 - 72;
    /// The height of one item row of the real menu at 144 DPI (#3016, measured).
    const MENU_ITEM_PX: usize = 35;
    /// The height of one separator row of the real menu at 144 DPI (#3016, measured).
    const MENU_SEPARATOR_PX: usize = 11;
    /// The popup's frame, top and bottom together (#3016, measured).
    const MENU_FRAME_PX: usize = 6;

    /// The height `items` take as a popup at 150% scaling.
    ///
    /// The constants come from the real menu bar on a 144 DPI monitor: Edit with 17 items and 3
    /// separators measured 634 px, View with 16 items and 4 separators 610 px, Tools with 14 and 4
    /// 540 px — solving these gives 35 px per item and 11 per separator plus a 6 px frame. A row
    /// count alone misjudges it: Edit and View both had 20 rows, and only Edit ran off.
    fn popup_height_px(items: &[MenuNode]) -> usize {
        let separators = items
            .iter()
            .filter(|node| matches!(node, MenuNode::Separator))
            .count();
        (items.len() - separators) * MENU_ITEM_PX + separators * MENU_SEPARATOR_PX + MENU_FRAME_PX
    }

    /// The model reproduces the 3 heights it was derived from (#3016), so a change of the constants
    /// that no longer matches the measurement is caught here rather than trusted.
    #[test]
    fn popup_height_model_matches_the_measured_menus() {
        let rows = |items: usize, separators: usize| -> Vec<MenuNode> {
            let mut nodes: Vec<MenuNode> = (0..items).map(|_| MenuNode::Item(0)).collect();
            nodes.extend((0..separators).map(|_| MenuNode::Separator));
            nodes
        };
        assert_eq!(popup_height_px(&rows(17, 3)), 634, "Edit before the fix");
        assert_eq!(popup_height_px(&rows(16, 4)), 610, "View");
        assert_eq!(popup_height_px(&rows(14, 4)), 540, "Tools");
    }

    fn entry_count(items: &[MenuNode]) -> usize {
        items
            .iter()
            .filter(|node| !matches!(node, MenuNode::Separator))
            .count()
    }

    /// No command is listed twice in the menu bar, counting the items inside submenus (#3016).
    ///
    /// The state is applied by command (`MF_BYCOMMAND`), which stops at the first match, so the
    /// second listing of an id would keep a stale check / enabled state forever.
    #[test]
    fn menubar_lists_each_command_once() {
        let mut seen: HashMap<usize, &str> = HashMap::new();
        for section in MENUBAR {
            for id in item_ids(section.items) {
                if let Some(previous) = seen.insert(id, section.title_key) {
                    panic!(
                        "command id {id} is listed twice in the menu bar ({previous} and {})",
                        section.title_key
                    );
                }
            }
        }
        assert!(seen.len() > 100, "only {} items were seen", seen.len());
    }

    /// Every menu and submenu of the menu bar fits a 1366x768 screen at 150% scaling (#3016).
    ///
    /// The Edit / View / Tools menus had grown to 35 / 32 / 29 entries and ran off smaller
    /// screens. A new item goes into a fitting submenu instead of lengthening the top level.
    #[test]
    fn menubar_menus_fit_a_small_screen() {
        let mut over = Vec::new();
        for section in MENUBAR {
            let height = popup_height_px(section.items);
            if height > MENU_HEIGHT_LIMIT_PX {
                over.push(format!("{}: {height} px", section.title_key));
            }
            for node in section.items {
                if let MenuNode::Submenu { title_key, items } = node {
                    let height = popup_height_px(items);
                    if height > MENU_HEIGHT_LIMIT_PX {
                        over.push(format!("{} > {title_key}: {height} px", section.title_key));
                    }
                }
            }
        }
        assert!(
            over.is_empty(),
            "menus taller than {MENU_HEIGHT_LIMIT_PX} px at 150% (move items into a submenu or \
             another menu):\n{}",
            over.join("\n")
        );
    }

    /// Submenus of the menu bar are one level deep and hold at least 2 items (#3016).
    ///
    /// A nested submenu puts an item two hovers away; a submenu of one item is a detour with
    /// nothing to group. A separator at either end or twice in a row is also rejected, as it draws
    /// an empty band.
    #[test]
    fn menubar_submenus_are_one_level_and_non_empty() {
        fn separators_are_between_items(items: &[MenuNode]) -> bool {
            let separator = |node: &MenuNode| matches!(node, MenuNode::Separator);
            !items.first().is_some_and(separator)
                && !items.last().is_some_and(separator)
                && !items
                    .windows(2)
                    .any(|pair| separator(&pair[0]) && separator(&pair[1]))
        }
        for section in MENUBAR {
            assert!(
                separators_are_between_items(section.items),
                "{} has a separator at an end or twice in a row",
                section.title_key
            );
            for node in section.items {
                let MenuNode::Submenu { title_key, items } = node else {
                    continue;
                };
                assert!(
                    !items
                        .iter()
                        .any(|node| matches!(node, MenuNode::Submenu { .. })),
                    "{} > {title_key} nests another submenu",
                    section.title_key
                );
                assert!(
                    entry_count(items) >= 2,
                    "{} > {title_key} holds fewer than 2 items",
                    section.title_key
                );
                assert!(
                    separators_are_between_items(items),
                    "{} > {title_key} has a separator at an end or twice in a row",
                    section.title_key
                );
            }
        }
    }

    /// The built menu bar `HMENU` contains every command [`MENUBAR`] lists, including those inside
    /// submenus (#3016).
    ///
    /// Reads the real `HMENU` from [`build_menubar`]: a construction that skipped a
    /// [`MenuNode::Submenu`] (or built it empty) would leave its commands listed in the table but
    /// absent from the screen, while every table-only check stays green.
    #[test]
    fn menubar_hmenu_contains_every_listed_command() {
        use windows::Win32::UI::WindowsAndMessaging::{DestroyMenu, GetMenuState, MF_BYCOMMAND};

        let hmenu = build_menubar().expect("build the menu bar");
        let ids: Vec<usize> = MENUBAR.iter().flat_map(|s| item_ids(s.items)).collect();
        let missing: Vec<usize> = ids
            .iter()
            .copied()
            .filter(|&id| unsafe { GetMenuState(hmenu, id as u32, MF_BYCOMMAND) } == u32::MAX)
            .collect();
        unsafe {
            let _ = DestroyMenu(hmenu);
        }
        assert!(ids.len() > 100, "only {} items were listed", ids.len());
        assert!(
            missing.is_empty(),
            "listed in MENUBAR but absent from the built HMENU: {missing:?}"
        );
    }

    /// The by-command state APIs used on `WM_INITMENUPOPUP` reach an item inside a submenu when
    /// called on the parent popup (#3016).
    ///
    /// `apply_menu_enable` / `apply_menu_check` and the network sign-in swap are all called with
    /// the `hmenu` of the popup being opened. The menu bar now nests submenus, so this pins the
    /// documented Win32 behavior they rely on: `MF_BYCOMMAND` searches nested submenus. Were it
    /// not so, the check and graying of the items moved into submenus would silently stop.
    #[test]
    fn menu_state_reaches_items_inside_submenus() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CheckMenuItem, DestroyMenu, EnableMenuItem, GetMenuState, GetSubMenu, MENU_ITEM_FLAGS,
            MF_BYCOMMAND, MF_CHECKED, MF_GRAYED, MF_STRING, ModifyMenuW,
        };

        static NESTED: &[MenuNode] =
            &[MenuNode::Item(IDM_COPY_PATH), MenuNode::Item(IDM_COPY_NAME)];
        static LAYOUT: &[MenuNode] = &[
            MenuNode::Item(IDM_EDIT_UNDO),
            MenuNode::Submenu {
                title_key: "menu-copy-path-submenu",
                items: NESTED,
            },
        ];
        let parent = build_popup(LAYOUT).expect("build the popup").build();
        let nested = unsafe { GetSubMenu(parent, 1) };
        assert!(!nested.is_invalid(), "the submenu was not built as a popup");

        let by_command = |hmenu, id: usize| unsafe { GetMenuState(hmenu, id as u32, MF_BYCOMMAND) };
        assert_ne!(
            by_command(parent, IDM_COPY_NAME),
            u32::MAX,
            "lookup from the parent"
        );

        unsafe {
            CheckMenuItem(parent, IDM_COPY_PATH as u32, MF_BYCOMMAND.0 | MF_CHECKED.0);
            let _ = EnableMenuItem(
                parent,
                IDM_COPY_NAME as u32,
                MENU_ITEM_FLAGS(MF_BYCOMMAND.0 | MF_GRAYED.0),
            );
        }
        assert_ne!(by_command(nested, IDM_COPY_PATH) & MF_CHECKED.0, 0, "check");
        assert_ne!(
            by_command(nested, IDM_COPY_NAME) & MF_GRAYED.0,
            0,
            "graying"
        );

        // The sign-in swap replaces an item by command with a different id.
        let text: Vec<u16> = "swapped".encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            ModifyMenuW(
                parent,
                IDM_COPY_PATH as u32,
                MF_BYCOMMAND | MF_STRING,
                IDM_COPY_PARENT_PATH,
                windows::core::PCWSTR(text.as_ptr()),
            )
            .expect("modify by command through the parent");
        }
        assert_ne!(by_command(nested, IDM_COPY_PARENT_PATH), u32::MAX, "swap");
        assert_eq!(by_command(nested, IDM_COPY_PATH), u32::MAX, "swapped out");

        unsafe {
            let _ = DestroyMenu(parent);
        }
    }

    /// A guardian that the list is not empty (the macro expansion is not broken). The 2 tests above
    /// would pass even if [`ALL_MENU_IDS`] were empty.
    #[test]
    fn all_menu_ids_is_populated() {
        assert!(
            ALL_MENU_IDS.len() > 50,
            "ALL_MENU_IDS has fewer entries than expected: {}",
            ALL_MENU_IDS.len()
        );
        assert!(
            ALL_MENU_IDS
                .iter()
                .any(|&(name, id)| { name == "IDM_EDIT_CUT" && id == IDM_EDIT_CUT })
        );
    }
}

#[cfg(test)]
mod id_probe {
    //! A command id list output for in-app verification scripts (`#[ignore]`, not a CI target).
    //!
    //! The only way to "press a menu item" on a real machine is to `PostMessage` a `WM_COMMAND`,
    //! and that needs **the actual value of the id**. But the values are numbered automatically in
    //! declaration order (#1158), so writing fixed values into a verification script would **hit a
    //! different command after a rebase** (in #1164 it really drifted from 121 to 108, and "no
    //! modal appears = regression" was nearly misread). Look up the actual values from here every
    //! time you verify.
    //!
    //! ```text
    //! cargo test --lib menu::id_probe -- --ignored --nocapture
    //! ```

    /// Prints all command ids, one line each, as `name=value`.
    #[test]
    #[ignore]
    fn print_all_menu_ids() {
        for (name, id) in super::ALL_MENU_IDS {
            eprintln!("{name}={id}");
        }
    }
}
