//! The single command registry (#876).
//!
//! The menu bar ([`menu`](crate::presentation::components::menu)), the command bar
//! ([`toolbar`](crate::presentation::components::toolbar)) and the command palette (#42, the
//! Omnibar's Command mode) each used to keep their own catalog of "id → display name / glyph /
//! search aliases / enabled condition". This module unifies those catalogs. Every screen looks up
//! the metadata and the enabled condition in this registry, and keeps only **which commands go
//! where, in what order** (the layout) on its own side.
//!
//! User-defined commands that come from the settings (#1344) cannot be put into the static
//! [`COMMANDS`], so [`user_entries`] holds them as a separate layer. The palette candidates
//! ([`palette_candidates`]) and the lookup of `[keybindings]` resolve across both layers.
//!
//! The definition of the command ids (`IDM_*`) stays as before:
//! [`menu`](crate::presentation::components::menu) is the only canonical source, and this
//! registry refers to it. The execution route is unchanged too: each screen sends
//! `WM_COMMAND(id)` to the main window on click/selection and joins the existing 5-tier dispatch
//! of the [`CommandHandler`](crate::presentation::command_handler::CommandHandler) (this registry
//! does not execute anything).

pub mod user_entries;

use crate::presentation::components::menu;
use crate::presentation::glyph_icon::glyph;
use crate::presentation::keyboard::binding::{self, Chord};
use windows::Win32::UI::Input::KeyboardAndMouse::VK_BACK;
use windows::Win32::UI::WindowsAndMessaging::{
    CheckMenuItem, EnableMenuItem, HMENU, MENU_ITEM_FLAGS, MF_BYCOMMAND, MF_CHECKED, MF_ENABLED,
    MF_GRAYED, MF_UNCHECKED,
};

/// The focus context of a key binding. It expresses the current situation where the same chord
/// becomes a different command depending on where the focus is (#878; moved from
/// [`keyboard::binding`](crate::presentation::keyboard::binding) in #1530).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    /// The list view has the focus.
    List,
    /// The tree view has the focus.
    Tree,
    /// Independent of the focus (both list and tree). Used for commands where the target
    /// controller picks the target according to the focus (`last_focused_pane`) (delete / copy /
    /// move / rename, etc.), and for commands that do not depend on the focus, such as the view
    /// modes, the tab operations and `L` / `\`.
    Any,
}

/// The headings that group commands in the shortcut list (#906) (moved from
/// [`keyboard::binding`](crate::presentation::keyboard::binding) in #1530).
///
/// The list is ordered by the declaration order of this enum, and the order inside each category
/// is the declaration order of [`COMMANDS`]. Independently of the menu sections and the order of
/// the command palette, it is decided only by "how easy the keys are to find when learning them".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Category {
    /// Navigation, history, bookmarks and Pinned.
    Navigation,
    /// Operations on files / folders.
    FileOps,
    /// Selection and marks.
    Selection,
    /// View modes, panes, refresh and preview.
    View,
    /// Tab operations.
    Tab,
    /// Input modes, help and network connections that belong to none of the above.
    Misc,
}

impl Category {
    /// The i18n key of the heading (`shortcut-category-*`).
    pub fn title_key(self) -> &'static str {
        match self {
            Self::Navigation => "shortcut-category-navigation",
            Self::FileOps => "shortcut-category-file-ops",
            Self::Selection => "shortcut-category-selection",
            Self::View => "shortcut-category-view",
            Self::Tab => "shortcut-category-tab",
            Self::Misc => "shortcut-category-misc",
        }
    }

    /// The order shown in the list (declaration order).
    pub const ALL: &'static [Category] = &[
        Self::Navigation,
        Self::FileOps,
        Self::Selection,
        Self::View,
        Self::Tab,
        Self::Misc,
    ];
}

/// The definition of one command. It gathers the metadata for four screens and the enabled
/// condition in one place.
///
/// `name_key` is the plain display name (`cmd-*`) used by the toolbar / palette / tooltip.
/// The menu bar uses a separate wording with a mnemonic, so a command that is listed there also
/// has a `menu_key` (`menu-*`). A command that is menu-only and not on the palette or the toolbar
/// has no `cmd-*` key, so in that case `name_key` holds the same key as `menu_key` (`name_key` is
/// not referenced on those screens).
pub struct Command {
    /// The command id (`menu::IDM_*`). Sent as `WM_COMMAND(id)` at execution time.
    pub id: usize,
    /// The command name. An English name that is **unique** among all commands, and is always
    /// shown alongside in the palette's dropdown too (#1355). For the naming convention see
    /// `docs/dev/specs/operations/commands.md`.
    pub name: &'static str,
    /// The i18n key of the display name (`cmd-*`). For the toolbar / palette / tooltip.
    pub name_key: &'static str,
    /// The i18n key of the label when listed in a menu (`menu-*`, with a mnemonic). `None` when
    /// not listed.
    ///
    /// Not only the menu bar but also the **context menus** look it up here (tree margin #1752 /
    /// tab #1734). If a context menu had its own wording, the same command would get a different
    /// name in the palette and in the menu.
    pub menu_key: Option<&'static str>,
    /// The button glyph of the command bar (`glyph_icon::glyph`). The "Copy Path" submenu of the
    /// context menu also looks it up here (the menu bar has no icons).
    ///
    /// A command that a Fluent glyph cannot express has its own icon (#2607. It is a name tag in
    /// the reserved band of `glyph_icon`, and the original is an SVG). `None` is only for commands
    /// that "make little sense to put on the command bar", and that classification is held by the
    /// test's `NOT_FOR_COMMAND_BAR` (#2606). Putting a `None` command on the bar gives a
    /// provisional glyph (a lightning bolt) (`toolbar::commands::glyph_for`).
    pub glyph: Option<u16>,
    /// Aliases for the palette search (short forms and other names of [`name`](Self::name)). Zero
    /// is fine.
    ///
    /// The word space made of the command names and the aliases together is **unique overall**,
    /// and one word always points at exactly one command (#1355. `aliases_are_globally_unique`
    /// watches it). Empty when not on the palette.
    pub aliases: &'static [&'static str],
    /// Whether the command is listed in the command palette (#42). `true` only for commands
    /// already wired to `WM_COMMAND`.
    pub in_palette: bool,
    /// The focus context in which this command takes effect (#878 / #1530).
    ///
    /// When the user binds a key in `[keybindings]` of `config.toml`, it decides which scope that
    /// chord goes into. **It cannot be changed in the settings** (only the chord can be swapped).
    /// The same key becomes a different command depending on the focus only for the list version /
    /// tree version of `I` / `A` / `T`; everything else is [`Scope::Any`] — because the target
    /// controller picks the target by `last_focused_pane`.
    pub scope: Scope,
    /// The heading grouping in the shortcut list (`F1`, #906).
    ///
    /// **Every command has one, whether or not it has a default key** (#1530). Only commands that
    /// actually have a key bound appear in the list, so a command without a default key shows up
    /// in this category's section at the moment the user binds a key to it in `[keybindings]`.
    pub category: Category,
    /// A pure function that decides whether the command can run in the current context. A command
    /// that does not depend on the context points at [`always`].
    pub enabled: fn(&CommandContext) -> bool,
    /// A pure function that decides "is it ON now" of a toggle command (#1266). A command that is
    /// not a toggle is `None` = it has no check state ([`apply_menu_check`] does not touch it).
    ///
    /// The state changes per pane / folder, so it is looked up again from [`CommandContext`]
    /// **every time the menu is opened**, not at execution time. If it were updated when the
    /// command runs, the display would be left behind by a pane switch, a tab switch or a folder
    /// move.
    pub checked: Option<fn(&CommandContext) -> bool>,
}

/// The current UI state needed to decide whether a command can run and what its toggle state is.
///
/// "Is there an operation target" is aligned with the meaning of `Pane::get_selected_items` (if
/// the check set is empty, the focused row is the target). If this drifts, you get a mismatch:
/// the button can be pressed but nothing happens, or it cannot be pressed although the menu can
/// run it.
///
/// **`..` (`ParentDir`) under the cursor is not a target** (#3049), the same as in
/// `Pane::get_selected_file_items`, which drops it (#1274). Counting it left delete, copy and the
/// like enabled in the menu, the command bar and the palette, and running one did nothing. The one
/// command that legitimately acts on `..` — Execute (`X`), which moves up — takes its row from
/// `NavigationController::get_focused_item` rather than from the selection, and is kept enabled
/// through [`parent_dir_focused`](Self::parent_dir_focused) instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommandContext {
    /// There is an operation target: one or more items are checked, or the focused row is one
    /// (`..` is not counted, #3049).
    pub has_target: bool,
    /// The list has the focus, nothing is checked and the cursor is on `..` (#3049).
    ///
    /// [`has_target`](Self::has_target) is false in that state, because no file operation receives
    /// `..`. This keeps the commands that act on the **cursor row itself** and do something
    /// meaningful with `..` enabled — Execute (`X`) moves up from it.
    pub parent_dir_focused: bool,
    /// The list has items.
    pub has_items: bool,
    /// The focus is on the **list** (not the tree).
    ///
    /// While [`has_target`](Self::has_target) answers only "is there a target", this one tells
    /// "is that target a selection of the list". The selection of the tree is a single item and is
    /// that place itself, so a command that **only makes sense with a list selection**, such as
    /// "gather the scattered selection into a new folder" (#1412), looks at this.
    pub list_focused: bool,
    /// The operation target of the **list** is exactly one item, and it is a folder (#1501).
    ///
    /// Looked at by commands that make no sense unless the destination is settled to one, such as
    /// "paste into the selected subfolder". The counting follows the same rule as
    /// `Pane::get_selected_file_items` (if the check set is empty, it falls back to the one
    /// focused row, and `..` is not a target).
    ///
    /// It does not look at where the focus is (it is set from the list selection even when the
    /// tree has the focus). **A command that only makes sense with a list selection must look at
    /// it together with [`list_focused`](Self::list_focused)** — when the tree has the focus, the
    /// user's target is the tree node, so running it on the list selection would mix up the
    /// target.
    ///
    /// The decision looks only at the number of checked items (`ItemListViewSpec::checked_count`,
    /// O(1)) and the kind of the one target row. This is a hot path that runs every time the
    /// selection moves (#1266), so `get_selected_file_items`, which builds the target list (a scan
    /// of all rows), cannot be used here.
    pub single_folder_target: bool,
    /// The active pane's current location is writable (false for a read-only FS such as an
    /// archive).
    pub writable: bool,
    /// The **operation target** can be rewritten (#1328). Whether a command that deletes /
    /// rewrites the selected items themselves rather than the current location, such as delete
    /// and rename, is allowed.
    ///
    /// It is separate from [`writable`](Self::writable) because the target's FS does not always
    /// match the active pane's current location (when the tree has the focus the target is a tree
    /// node, and there are legitimate operations such as deleting a cloud node while a local
    /// folder is open). Only when the focus is one where the match is certain (the content pane)
    /// does it get the same value as `writable`; when it is not certain, it stays true (the policy
    /// of [`needs_writable_target`]).
    ///
    /// The only source of the decision is the FS's `as_writable()`; it does not look at "whether
    /// it is an archive". With #1477 ZIP (a physical archive) became writable
    /// (`ArchiveFileSystem::as_writable()` returns `Some`), and both this and the execution-time
    /// guard opened automatically. Nested archives and everything other than ZIP stay read-only as
    /// before.
    pub target_writable: bool,
    /// Whether the rows of the active pane's list **look up the real FS per row** instead of using
    /// the current FS. There are two: the cross-FS aggregated listing (`pinned://` /
    /// `tag://{id}`, #1644) and the Shell listing (`shell:Desktop` etc., excluding the Recycle Bin,
    /// #2408; the real paths of the rows are carried by the local FS).
    ///
    /// In neither case is the item's FS the current FS (the read-only section pseudo file system /
    /// `ShellFileSystem`). So even when [`target_writable`](Self::target_writable) is false,
    /// **the target itself can be rewritten** — a mismatch of the same shape as when the tree has
    /// the focus, and it gets the same treatment (let it through as true and leave it to the last
    /// line of defense on the execution side). What it opens is only move and delete
    /// ([`needs_movable_target`] / [`needs_deletable_target`]). Rename and lift, which open only
    /// for the Shell listing, are handled by [`shell_listing`](Self::shell_listing).
    ///
    /// **Search results are not included.** The target FS there is the pane's `SearchFileSystem`
    /// itself (it delegates to the base FS), so `target_writable` already answers correctly.
    ///
    /// The decision looks only at the shape of the current path
    /// (`FileOperationController::rows_resolve_own_fs`), so it does not touch the FS even when put
    /// on the hot path (#1266) that runs every time the selection moves.
    pub rows_resolve_own_fs: bool,
    /// The active pane has a **Shell listing** (`shell:Desktop` etc., excluding the Recycle Bin,
    /// #2414) open.
    ///
    /// Only the Shell side of [`rows_resolve_own_fs`](Self::rows_resolve_own_fs). The rows are
    /// real paths and the execution side resolves all rows to one local FS, so rename / batch
    /// rename ([`needs_renamable_target`]) and lift ([`needs_liftable_target`]) also work. The
    /// cross-FS aggregated listing is not included because a row of `pinned://` (a pin) refuses
    /// rename, and for lift the destination (the row's parent) is not settled per listing —
    /// opening it would become "can be pressed but returns with a warning". The decision looks
    /// only at the shape of the path (`FileOperationController::is_shell_listing`).
    pub shell_listing: bool,
    /// The selection is **the root of a synced folder itself** (#2449).
    ///
    /// The same single decision as the gatekeeper `FileOperationController::synced_root_selection`
    /// (a node directly under the synced section of the tree, or, with the list focused, a current
    /// location of `sync://`). It looks only at the structure and the shape of the path, so it
    /// does not look up the FS (a hot path that runs every time the selection moves, #1266).
    /// Deleting or moving it would affect even the cloud side, so the gatekeeper refuses move,
    /// delete and cut. When true, they are dimmed ([`needs_movable_target`] /
    /// [`needs_deletable_target`] / [`needs_movable_source`]). With the tree focus
    /// `target_writable` is always true, so without this it would become "can be pressed but
    /// refused". Nodes of the Pinned section are out of scope (delete is turned into unpin).
    pub synced_root_target: bool,
    /// The tree has the focus and the selected node is a **pseudo node that cannot be renamed**
    /// (#2461).
    ///
    /// Section headings, drives, cloud roots, Pinned, synced folder entries and so on. It is
    /// filled by the same single predicate as the refusal of the rename merge point
    /// `FileOperationController::rename_target`
    /// (`FileOperationController::unrenamable_tree_selection`). With the tree focus
    /// `target_writable` is always true, so without this rename and batch rename would become "can
    /// be pressed but nothing happens". When true, [`needs_renamable_target`] dims them.
    pub unrenamable_tree_target: bool,
    /// There is a parent folder (false at the root).
    pub has_parent: bool,
    /// The Windows clipboard holds files that can be pasted (`CF_HDROP`) (#873). Re-taking the
    /// context on `WM_CLIPBOARDUPDATE` follows copies made in other applications too.
    pub clipboard_has_files: bool,
    /// The Windows clipboard holds text or an image that can be pasted as a file (smart paste,
    /// #1367). Used only when there are no files
    /// ([`clipboard_has_files`](Self::clipboard_has_files)), and what can be created is limited to
    /// local physical folders.
    pub clipboard_has_content: bool,
    /// NextFiler's own clipboard history (#1433) has one or more generations.
    pub clipboard_history_nonempty: bool,
    /// The active pane's current location is a **directory with a real entity** (#873). A search
    /// results location (#482) is a collection of several real folders and has no real entity to
    /// be a write destination, but `SearchFileSystem::as_writable()` delegates to the base FS, so
    /// `writable` alone cannot reject it.
    pub has_real_dest: bool,
    /// The active pane's current location is a **local physical folder** (#882). A shortcut
    /// (`.lnk`) is a mechanism that points at a local path of the shell, so while a cloud /
    /// archive / pseudo file system is open it cannot be the place to create one. `writable`
    /// cannot reject it (the cloud is writable).
    pub local_dest: bool,
    /// The active pane's current location is under a **local drive-letter path** (`E:\…`), and the
    /// drive is already judged removable (#1495). The enabled condition of safely removing a
    /// drive.
    ///
    /// The I/O of the judgment only reads the cache that a background thread has filled
    /// (`application::removable_drives`), and together with the judgment of the path shape it is
    /// light enough to pay on the UI thread (filled on the hot path).
    pub drive_ejectable: bool,
    /// The active pane's current location is **on a drive set up with `subst`** (the `E:` of
    /// `E:\…` can be judged as subst by `QueryDosDeviceW`, #1414). The enabled condition of
    /// unmounting.
    ///
    /// `QueryDosDeviceW` does no I/O, so it may be paid on the UI thread (filled on the hot path).
    pub drive_is_subst: bool,
    /// The active pane's current location is **on a network drive** (the `E:` of `E:\…` can be
    /// looked up by `WNetGetConnectionW` as connected, or as persistently assigned but not
    /// connected, #1378). The enabled condition of disconnecting.
    ///
    /// It only looks up the connection information (for the measured time see the doc of
    /// `network_drive::drive_connection`. Filled on the hot path).
    pub drive_is_network: bool,
    /// Whether the active pane's current location is a **Recycle Bin context** (#1326 / #1586).
    /// It is true for the Recycle Bin (shell namespace) and what is under it, and also for
    /// **search results based at the Recycle Bin** (`search://`).
    ///
    /// Restore and restore all make sense only inside the Recycle Bin. They used to be enabled by
    /// `always`, so they were always on the palette, and running them in an ordinary folder ended
    /// in an unreachable state: a modal saying that matching against the Recycle Bin failed (if
    /// there was a target), or no reaction if there was no target.
    ///
    /// Search results are included because **the item side cannot tell that it is in the Recycle
    /// Bin** (#1586). What an item of the search results holds is a local physical path like
    /// `C:\$Recycle.Bin\…\$R…`, not a shell namespace one. There is no clue other than looking at
    /// the base.
    ///
    /// The decision looks only at the shape of the current path (`VirtualPath::is_recycle_bin`), so
    /// it does not touch the FS even when put on the hot path (#1266) that runs every time the
    /// selection moves.
    pub in_recycle_bin: bool,
    /// The active pane's current location is **search results** (`VirtualPath::Search`) that are
    /// not based at the Recycle Bin (#2261).
    ///
    /// Looked at only by duplicate (`needs_duplicatable_target`). For search results
    /// [`has_real_dest`](Self::has_real_dest) is false (there is no single destination with a
    /// real entity), but the duplicate destination is decided per item as its original parent
    /// folder, so this enables it in place of `has_real_dest`. Search based at the Recycle Bin is
    /// excluded because the duplicate destination cannot be derived (`search_hit_parent` returns
    /// `None`) — pressing it would end in a toast on the execution side.
    ///
    /// The decision looks only at the shape of the current path (`VirtualPath::is_recycle_bin` /
    /// `Search`), so it does not touch the FS even when put on the hot path (#1266) that runs
    /// every time the selection moves.
    pub in_search_view: bool,
    /// The active tab's navigation history has a place to go back to (#900).
    pub can_go_back: bool,
    /// The active tab's navigation history has a place to go forward to (#900).
    pub can_go_forward: bool,

    // ===== Current state of the toggle commands (#1266) =====
    //
    // From here down, the fields express not "can it run" but "is it ON now". They are held to be
    // reflected in the check marks of the menu ([`Command::checked`]). The default (`Default`) is
    // all OFF.
    //
    // As a rule only `StatusUiController::menu_command_context` (for `WM_INITMENUPOPUP`) fills
    // them, and `command_context`, which runs every time the selection moves, leaves them at
    // `false`. Resolving the hidden files involves reading the config, so putting it on the hot
    // path would run file I/O on the UI thread for every single arrow-key stroke.
    //
    // **The exception is `tree_visible` (#1468).** It is used not only for `checked` but also as
    // the predicate of `enabled` ([`is_tree_visible`]), and fixing it to `false` on the hot-path
    // side makes the corresponding commands vanish altogether from the command palette candidates
    // (because `palette_candidates` filters by `(c.enabled)(ctx)`). **When you add a field
    // referenced from `enabled` here, fill it on the `command_context` side too.** `side_pane_open`
    // (#2611) and `dual_pane` (#3043) are the same kind; `enabled_never_reads_check_only_fields`
    // makes the classification of every field explicit.
    /// The tree pane is shown (`IDM_VIEW_TREE`). A state of the whole window.
    ///
    /// Looked at by both the check display (`IDM_VIEW_TREE`) and the enabled condition
    /// (`tree-collapse-all` etc.).
    pub tree_visible: bool,
    /// The toolbar (command bar) is shown (`IDM_VIEW_TOOLBAR`, #1505). A state of the whole
    /// window.
    pub toolbar_visible: bool,
    /// The folder bar is shown (`IDM_VIEW_FOLDER_BAR`, #1431).
    pub folder_bar_visible: bool,
    /// The status bar is shown (`IDM_VIEW_STATUS_BAR`, #1505). A state of the whole window.
    pub status_bar_visible: bool,
    /// The view mode of the active content pane is grid (`IDM_VIEW_GRID`, #535). Changes per pane
    /// / tab.
    pub grid_view: bool,
    /// Hidden files are shown in the current folder of the active pane (`IDM_VIEW_SHOW_HIDDEN`,
    /// #835). Changes per folder.
    pub show_hidden: bool,
    /// Whether the active pane's current location is a flattened search
    /// (`IDM_VIEW_FLATTEN_SUBFOLDERS`, #1424). Filled only by `menu_command_context` (the decision
    /// looks only at the shape of the path so it involves no I/O, but it follows the same policy
    /// as the other toggle fields). On the `command_context` side it stays at the default `false`
    /// and is not referenced from `enabled`.
    pub flattened: bool,
    /// The preview pane is shown (`IDM_VIEW_PREVIEW`, #795). A state of the whole window.
    ///
    /// True **only while it shows the Preview tab** (#1507). While it shows the Details tab,
    /// [`info_pane_visible`](Self::info_pane_visible) is true, and the two are never true at the
    /// same time.
    pub preview_visible: bool,
    /// The details pane is shown (`IDM_VIEW_INFO_PANE`, #1507). True only when the pane is open
    /// and shows the Details tab.
    pub info_pane_visible: bool,
    /// Whether the side pane is set to be shown in a separate window (`IDM_VIEW_PREVIEW_WINDOW`,
    /// #1443). `layout_state.preview_floating`. It is kept as a setting even while the pane is
    /// closed.
    pub preview_floating: bool,
    /// Whether the separate window is set to be always on top (`IDM_VIEW_PREVIEW_WINDOW_TOPMOST`,
    /// #1443).
    pub preview_window_topmost: bool,
    /// The side pane is open (either tab will do, #2611). Unlike the two above, which are for the
    /// check display, **the predicate of `enabled`** (`switch-side-pane-tab`) looks at it, so like
    /// `tree_visible` it is also filled by the hot-path `command_context` (it only reads a bool of
    /// `LayoutState`).
    pub side_pane_open: bool,
    /// The grid icon size tier of the active content pane (#883). "Medium / Large / Extra Large
    /// Icons" of the View menu are checked radio-style from this one value, **exactly one of
    /// them** (making them three separate bools would let the type allow a state where two are
    /// checked at the same time).
    ///
    /// It is independent of the view mode, and the tier is kept even in the Details view (= the
    /// check points at "the size the next time it is made a grid"). `Default` is the Medium
    /// tier, the default tier.
    pub icon_size: crate::presentation::itemviews::item_list_view::IconSize,
    /// Automatic refresh (directory watching) is paused (`IDM_VIEW_AUTO_UPDATE`, #1375). A state
    /// of the whole window, for the session only (not saved to the config).
    pub auto_update_paused: bool,
    /// Continuous path sync (navigation sync) is on (`IDM_VIEW_NAV_SYNC`, #1432). A state of the
    /// whole window, for the session only (not saved to the config).
    pub nav_sync_on: bool,
    /// The tree selection is locked (`IDM_TREE_LOCK`, #1898). A state of the whole window, for the
    /// session only (not saved to the config). For the check display of the margin menu.
    pub tree_locked: bool,
    /// The always-hidden patterns are temporarily lifted (`IDM_VIEW_SUSPEND_GLOBAL_HIDE`, #1457).
    /// A state of the whole window, for the session only (not saved to the config).
    pub global_hide_suspended: bool,
    /// The instant filter of the active tab is held (`IDM_FILTER_HOLD`, #1347). A per-tab state,
    /// for the session only (not saved to the config).
    pub filter_held: bool,
    /// The setting that applies the held filter to operations too (`IDM_FILTER_HOLD_SCOPE`,
    /// #2229). Read from the setting `[filter] held_scopes_operations`. It is the setting value
    /// itself that is saved to the config, so it is fixed across tabs and states
    /// ([`AppConfig::held_filter_scopes_operations`]).
    pub held_filter_scoped: bool,
    /// Dual-pane view is on (`IDM_VIEW_DUAL_PANE`, #1496). "Single Pane / Dual Pane" of the View
    /// menu are checked radio-style from this one value, **only one of the two** (making them two
    /// bools would let the type allow a state where both are checked at the same time). A state of
    /// the whole window, and reading it touches neither the FS nor the config.
    ///
    /// It is also **the predicate of `enabled`** (`move-tab-to-other-pane` /
    /// `copy-tab-to-other-pane`), so like `tree_visible` it is filled by the hot-path
    /// `command_context` too (#3043).
    pub dual_pane: bool,
    /// The grouping criterion of the active content pane (#880). "No Grouping" and the 11
    /// criteria of the grouping popup (#2570) are checked radio-style from this one value,
    /// **exactly one of them** (for the same reason as `icon_size`, it is not a bool per
    /// criterion). `None` is no grouping = `Default`.
    pub group_role: Option<crate::application::item_model::SortRole>,
    /// The current sort of the active content pane (the criterion as the user sees it, and whether
    /// it is descending, #1480). "The 5 criteria" and "ascending / descending" of the sort
    /// commands are each checked radio-style from this one value, **exactly one each**. `None` is
    /// a view that is not initialized yet, with no check.
    pub sort: Option<crate::application::item_model::SortSpec>,
}

// ===== Predicates of the enabled condition =====
//
// The decision is made **only by conditions that can surely rule it out**. A button that can be
// pressed but does nothing is a minor annoyance, but one that could run and is grayed out and
// cannot be pressed is a loss of function, so when in doubt, enable it.

/// Always enabled, regardless of the context.
pub fn always(_: &CommandContext) -> bool {
    true
}
/// Enabled only when there is an operation target (copy / properties).
///
/// Commands that **rewrite** the target (delete / rename / duplicate …) use
/// [`needs_writable_target`]. Copy stays here because copying out of a read-only place is a
/// legitimate operation (copying the contents of an archive out is the typical case).
fn needs_target(ctx: &CommandContext) -> bool {
    ctx.has_target
}
/// Enabled when there is an operation target **or the cursor is on `..`** (execute, #3049).
///
/// For commands that take the cursor row itself (`NavigationController::get_focused_item`) and
/// have something to do on `..`: Execute moves up from it, the same as activating the row. Every
/// other target command does nothing on `..`, so it stays on [`needs_target`] and is dimmed there.
fn needs_target_or_parent_dir(ctx: &CommandContext) -> bool {
    ctx.has_target || ctx.parent_dir_focused
}
/// Enabled only when the current location is writable and has a **destination with a real
/// entity** (new folder / new file, #2256).
///
/// For commands that write to the **current location** rather than to a target. Commands that
/// rewrite the target use [`needs_writable_target`] (the fields they look at differ). It looks at
/// `has_real_dest` too because of the search results location (`search://`) —
/// `SearchFileSystem::as_writable()` delegates to the base FS, so `writable` alone is true, and
/// pressing it would pass an invalid canonical URL to the base FS and always fail at run time
/// (the same reason as [`needs_real_dest_target`]).
fn needs_writable_real_dest(ctx: &CommandContext) -> bool {
    ctx.writable && ctx.has_real_dest
}
/// Enabled only when there is an operation target and that target can be rewritten (delete /
/// permanent delete / rename / batch rename / duplicate / timestamp / move, #1328).
///
/// When a read-only FS such as an archive was open, these went as far as the confirmation dialog
/// and then failed all the way down in the job layer. The point is that it looks at
/// [`CommandContext::target_writable`] rather than `writable` (= whether the current location
/// allows it), because the target's FS does not always match the current location of the active
/// pane — with the tree focus `target_writable` stays true, so it does not create "could run but
/// cannot be pressed".
///
/// **Only the dimming holds this back.** The execution side
/// (`FileOperationController::writable_or_warn`) decides the target and the FS as a pair (#1545),
/// so it always checks regardless of where the focus is. The same resolution is not done here
/// because looking up the node's FS requires going through the router, which for an archive means
/// opening the real entity — `CommandContext` is built every time the menu is opened and every
/// time the selection changes, a hot path (#1266), so it cannot go there. As a result, a read-only
/// node of the tree is not dimmed and can be run, and it returns with a warning toast.
fn needs_writable_target(ctx: &CommandContext) -> bool {
    ctx.has_target && ctx.target_writable
}
/// Enabled only when there is an operation target and it **can be moved** (move, #1644).
///
/// [`needs_writable_target`] **plus the cross-FS aggregated listing**. Items of `pinned://` /
/// `tag://{id}` point at real entities elsewhere, so they can be moved even when the current FS
/// (the read-only section pseudo file system) is not writable. If this stayed
/// `needs_writable_target`, a move across file systems could **never be pressed from the menu**
/// (a mismatch where drag and drop works).
///
/// **Added to move and delete.** For rename, duplicate and timestamp, whether they are possible
/// cannot be decided without looking up the target's real FS, and the execution side has no route
/// that resolves per item — enabling them would only create "can be pressed but returns with a
/// warning". Delete got a per-item container in #1757, so
/// [`needs_deletable_target`] is treated the same way.
///
/// **The root of a synced folder is excluded** (#2449). The gatekeeper (`synced_root_selection`)
/// refuses it, so when [`CommandContext::synced_root_target`] is true it is dimmed.
fn needs_movable_target(ctx: &CommandContext) -> bool {
    ctx.has_target && !ctx.synced_root_target && (ctx.target_writable || ctx.rows_resolve_own_fs)
}
/// Enabled only when there is an operation target and it **can be the origin of a move** (cut,
/// move to a bookmark, move to the tree menu, #2449).
///
/// These used to be [`needs_target`] because they do not look at the target's FS, but the
/// gatekeeper refuses the root of a synced folder, so when [`CommandContext::synced_root_target`]
/// is true it is dimmed. The copy family stays `needs_target` because it does not rewrite the
/// target.
fn needs_movable_source(ctx: &CommandContext) -> bool {
    needs_target(ctx) && !ctx.synced_root_target
}
/// Enabled only when there is an operation target and it **can be renamed** (rename / batch
/// rename, #1328 / #2414).
///
/// [`needs_writable_target`] **plus the Shell listing**. The current FS (`ShellFileSystem`) cannot
/// be written to, but the rows are real paths, and the execution side
/// (`FileOperationController::rename_target`) resolves them to the local FS and renames. The
/// cross-FS aggregated listing is not added (the doc of [`CommandContext::shell_listing`]).
///
/// **Pseudo nodes of the tree are excluded** (#2461). The merge point refuses them, so when
/// [`CommandContext::unrenamable_tree_target`] is true it is dimmed.
fn needs_renamable_target(ctx: &CommandContext) -> bool {
    !ctx.unrenamable_tree_target
        && (needs_writable_target(ctx) || (ctx.has_target && ctx.shell_listing))
}
/// Enabled only when there is an operation target and it **can be deleted** (delete / permanent
/// delete, #1328 / #1600 / #1757).
///
/// [`needs_writable_target`] **plus the Recycle Bin and the cross-FS aggregated listing**. Items
/// of the Recycle Bin do not go through `WritableFileSystem` (`ShellFileSystem` has no
/// `as_writable()`), but they can be permanently deleted with the shell's `delete` verb — by
/// measurement the verbs a Recycle Bin item has are the four `undelete` / `cut` / `delete` /
/// `properties`, and SFGAO has `SFGAO_CANDELETE` set too (the measurement table of #1564).
///
/// **Rename and batch rename stay at [`needs_writable_target`].** The `rename` verb does not
/// exist on Recycle Bin items, and enabling it would only create "can be pressed but has no
/// effect". For the same reason move, duplicate and timestamp are not added either.
///
/// In the Recycle Bin a normal delete is also executed as a permanent deletion (there is no point
/// in sending an item that is already in the Recycle Bin to the Recycle Bin. Explorer does the
/// same). That branch is held by the execution side
/// (`FileOperationController::handle_delete_selection`), and this only answers "can it be
/// deleted".
///
/// **The cross-FS aggregated listing is added from #1757.** Until then there was no per-item FS
/// container for delete, and enabling it only gave "can be pressed but returns with a warning".
/// Now that the container is in, it is treated like move: the execution side dispatches a row of
/// `tag://{id}` to deleting the real entity and a row of `pinned://` to unpinning (#1755) — both
/// can be pressed and take effect.
///
/// **The root of a synced folder is excluded** (#2449). The gatekeeper refuses it, so when
/// [`CommandContext::synced_root_target`] is true it is dimmed (nodes of the Pinned section are
/// out of scope).
fn needs_deletable_target(ctx: &CommandContext) -> bool {
    !ctx.synced_root_target
        && (needs_writable_target(ctx)
            || needs_recycle_bin_target(ctx)
            || (ctx.has_target && ctx.rows_resolve_own_fs))
}
/// Enabled only when the current location is writable and has a destination with a real entity,
/// and there is an operation target in the **list** (move the selected items together into a new
/// folder, #1412 / #2256).
///
/// [`needs_writable_real_dest`] (the creation destination is the current location) plus "there is
/// a list selection". It is made the **same rule** as the execution side's
/// `FileOperationController::can_offer_move_into_new_dir` — if they drift, a dialog opens that can
/// be pressed but shows no checkbox (= the same outcome as a plain creation).
fn needs_writable_and_list_target(ctx: &CommandContext) -> bool {
    ctx.writable && ctx.has_target && ctx.list_focused && ctx.has_real_dest
}
/// Enabled only when the contents of a folder can be lifted (#1439 / #2414).
///
/// [`needs_writable_and_list_target`] (the destination is the current location) plus the **Shell
/// listing**. The current location of a Shell listing (`::{GUID}`) cannot be a destination, but
/// the execution side (`handle_lift_contents`) makes the row's parent the destination and carries
/// the items with the local FS (if the parents are split, it refuses at run time).
fn needs_liftable_target(ctx: &CommandContext) -> bool {
    needs_writable_and_list_target(ctx) || (ctx.shell_listing && ctx.has_target && ctx.list_focused)
}
/// Enabled only when there is a parent folder (up).
fn needs_parent(ctx: &CommandContext) -> bool {
    ctx.has_parent
}
/// Enabled only when the list has items (select all).
fn needs_items(ctx: &CommandContext) -> bool {
    ctx.has_items
}
/// Enabled only when the clipboard has files and the paste destination (the active pane's current
/// location) is a writable directory with a real entity (paste from the clipboard, #873).
///
/// The paste destination is always the active pane's current location, not a coordinate, so
/// `writable` / `has_real_dest` here do not drift from the actual destination (for why copy /
/// move / delete do not look at writability, see the comment of [`needs_writable_real_dest`]). It
/// looks at `has_real_dest` too because a search results location gets `writable == true` and yet
/// is always refused at run time (to prevent "enabled, but a warning when pressed").
///
/// When there are no files and only text or an image (smart paste, #1367), it is enabled only when
/// the current location is a local physical folder. The content is written directly to the local
/// disk by the same route as the "New" templates (#884), so it **cannot in principle** be created
/// in the cloud / an archive (the same exception to "when in doubt, enable it" as
/// [`needs_local_dest`]).
fn needs_paste(ctx: &CommandContext) -> bool {
    ctx.writable
        && ctx.has_real_dest
        && (ctx.clipboard_has_files || (ctx.clipboard_has_content && ctx.local_dest))
}
/// Whether paste from the clipboard history (#1433) is possible. The destination is the current
/// location, so like [`needs_paste`] it looks at the material of the current location
/// (writability, presence of a real entity). The generation to put back is on the history side,
/// so it does not look at the actual contents of the clipboard (`clipboard_has_files` etc.).
fn needs_paste_history(ctx: &CommandContext) -> bool {
    needs_writable_real_dest(ctx) && ctx.clipboard_history_nonempty
}
/// Enabled only when the clipboard has files and **exactly one folder** is selected in the list
/// (paste into the selected folder, #1501).
///
/// Unlike [`needs_paste`], it **does not look at** `writable` / `has_real_dest`. Both are material
/// that represents the **current location** of the active pane, and the destination of this
/// command is the selected folder = a place different from the current location. What actually
/// drifts is the search results (`search://`): the current location has no real entity
/// (`has_real_dest` is false), yet the folder a row points at is a real entity of the base FS, so
/// it **can be pasted into** — looking at the material of the current location here would gray
/// out an operation that works when pressed (the same policy as [`needs_writable_target`]).
///
/// Whether the destination's FS is writable is checked as the last line of defense by the
/// execution side, which resolves the path and the FS as a pair (`writable_or_warn` and
/// `evaluate_drop` in `FileOperationController::handle_paste_into_folder`).
///
/// When there is only text or an image (smart paste, #1367), it is enabled only when the current
/// location is a local physical folder. Text is almost always on the clipboard, so without this
/// an item that is "always refused when pressed" would appear every time a folder is selected in
/// the cloud or an archive. A child of a local folder is local, so it may be decided by the
/// current location. In cross-source views such as search results it is dimmed (even if the real
/// entity of the row is local) — in that case, open the destination and then paste. The final
/// decision on the destination is held by the execution side
/// (`FileOperationController::paste_clipboard_content`).
fn needs_paste_into_folder(ctx: &CommandContext) -> bool {
    (ctx.clipboard_has_files || (ctx.clipboard_has_content && ctx.local_dest))
        && ctx.list_focused
        && ctx.single_folder_target
}
/// Enabled only when there is an operation target and the current location is a local physical
/// folder (create shortcut, #882).
///
/// The kind of the destination is looked at here because a `.lnk` is a mechanism of the Windows
/// shell that points at a local path, and it **cannot in principle** be created in the cloud /
/// an archive / a pseudo file system (an exception to "when in doubt, enable it"). Whether the
/// selection side is local is decided at run time and returned with a warning toast (because it
/// cannot be decided by the current FS alone, as with the target when the tree has the focus or
/// the local pins of pinned://).
fn needs_local_dest(ctx: &CommandContext) -> bool {
    ctx.has_target && ctx.local_dest
}
/// Enabled only when the current location is a local physical folder (open a terminal here,
/// #877).
///
/// The same kind of decision as [`needs_local_dest`], but the target is not the selected items
/// but the **current folder**, so it does not look at `has_target` (it can be opened even with
/// nothing selected). It is limited to local because only an OS file system path can be passed as
/// the working directory of a terminal (a cloud / archive / pseudo file system has no matching
/// real entity).
fn needs_local_folder(ctx: &CommandContext) -> bool {
    ctx.local_dest
}
/// Enabled only when the current location is a local drive-letter path and that drive is already
/// judged removable (safely remove the drive, #1495).
fn needs_ejectable_drive(ctx: &CommandContext) -> bool {
    ctx.drive_ejectable
}
/// Enabled only when the current location is on a `subst` drive (unmount, #1414).
fn needs_subst_drive(ctx: &CommandContext) -> bool {
    ctx.drive_is_subst
}
/// Enabled only when the current location is on a network drive (disconnect, #1378).
fn needs_network_drive(ctx: &CommandContext) -> bool {
    ctx.drive_is_network
}
/// Enabled only when there is an operation target and the current location is a **folder with a
/// real entity** (split / join files, #868).
///
/// It looks at `has_real_dest` because of the search results location (`search://`). The output
/// destination of split and join is always the active pane's current location, and search results
/// are a collection of several real folders and cannot be a write destination. **`writable` alone
/// cannot reject it** — `SearchFileSystem::as_writable()` delegates to the base FS, so it is true
/// (compress does not fall into the same hole because it does not delegate `as_compressible()`,
/// whereas this one uses only the generic read/write and so must check by itself).
fn needs_real_dest_target(ctx: &CommandContext) -> bool {
    ctx.has_target && ctx.has_real_dest
}
/// Enabled only when there is an operation target, it can be rewritten
/// ([`needs_writable_target`]), and it has a duplicate destination (duplicate, #2256 / #2261).
///
/// In the normal view the duplicate destination is the same folder as the target (the active
/// pane's current location), so it looks at `has_real_dest` because the search results location
/// (`search://`) has no real entity — the same reason as [`needs_writable_real_dest`]. However,
/// search results **have a different duplicate destination** (the original parent folder of each
/// item, #2261), so even when `has_real_dest` is false it lets it through here if
/// [`CommandContext::in_search_view`] is true. The cross-FS aggregation of tags (`tag://{id}`)
/// leaves `in_search_view` false, so as long as `has_real_dest` is false it stays disabled.
fn needs_duplicatable_target(ctx: &CommandContext) -> bool {
    needs_writable_target(ctx) && (ctx.has_real_dest || ctx.in_search_view)
}
/// Enabled only when the Recycle Bin is open and there is an operation target (restore, #1326).
///
/// What restores is the shell's `undelete` verb, which **exists only on items of the Recycle Bin
/// namespace** (`E_INVALIDARG` for a plain file item). There is no room for it to run in an
/// ordinary folder, so it is removed by the context as an exception to "when in doubt, enable
/// it". The result of removing it is that it vanishes from the palette candidates (#876), so a
/// command that does nothing when pressed no longer stays in the list.
fn needs_recycle_bin_target(ctx: &CommandContext) -> bool {
    ctx.in_recycle_bin && ctx.has_target
}
/// Enabled only when the Recycle Bin is open (restore all, #1326).
///
/// The target is all items of the Recycle Bin, not the list selection, so it does not look at
/// `has_target` (it can run with nothing selected). Running it on an empty Recycle Bin does no
/// harm (it does not look at `has_items` to avoid the button becoming unpressable while the
/// enumeration of the shell namespace is still coming in asynchronously).
fn needs_recycle_bin(ctx: &CommandContext) -> bool {
    ctx.in_recycle_bin
}
/// Enabled only when the history has a place to go back to (back, #900). Even with an empty
/// history `prepare_go_back` falls back to re-enumeration so no harm is done, but a button that
/// does nothing when pressed is not shown.
fn needs_history_back(ctx: &CommandContext) -> bool {
    ctx.can_go_back
}
/// Enabled only when the history has a place to go forward to (forward, #900).
fn needs_history_forward(ctx: &CommandContext) -> bool {
    ctx.can_go_forward
}
/// Enabled only when there is either a place to go back to or one to go forward to (history list,
/// #1389).
fn needs_history_any(ctx: &CommandContext) -> bool {
    ctx.can_go_back || ctx.can_go_forward
}

// ===== Predicates of the toggle state (#1266) =====
//
// For [`Command::checked`]. Like the predicates of the enabled condition, they are pure functions
// that look only at `CommandContext`, so that the answer is the same wherever they are looked up
// from, the menu or the toolbar.

/// The toolbar is shown (`IDM_VIEW_TOOLBAR`, #1505).
fn is_toolbar_visible(ctx: &CommandContext) -> bool {
    ctx.toolbar_visible
}

/// The folder bar is shown (`IDM_VIEW_FOLDER_BAR`, #1431).
fn is_folder_bar_visible(ctx: &CommandContext) -> bool {
    ctx.folder_bar_visible
}
/// The status bar is shown (`IDM_VIEW_STATUS_BAR`, #1505).
fn is_status_bar_visible(ctx: &CommandContext) -> bool {
    ctx.status_bar_visible
}
/// The tree is shown (`IDM_VIEW_TREE`).
fn is_tree_visible(ctx: &CommandContext) -> bool {
    ctx.tree_visible
}
/// The grid view is shown (`IDM_VIEW_GRID`, #535).
fn is_grid_view(ctx: &CommandContext) -> bool {
    ctx.grid_view
}
/// Hidden files are shown (`IDM_VIEW_SHOW_HIDDEN`, #835).
fn is_show_hidden(ctx: &CommandContext) -> bool {
    ctx.show_hidden
}
/// Subfolders are flattened (`IDM_VIEW_FLATTEN_SUBFOLDERS`, #1424).
fn is_flattened(ctx: &CommandContext) -> bool {
    ctx.flattened
}
/// Automatic refresh is paused (`IDM_VIEW_AUTO_UPDATE`, #1375).
fn is_auto_update_paused(ctx: &CommandContext) -> bool {
    ctx.auto_update_paused
}
/// Continuous path sync is on (`IDM_VIEW_NAV_SYNC`, #1432).
fn is_nav_sync_on(ctx: &CommandContext) -> bool {
    ctx.nav_sync_on
}
/// The tree selection is locked (`IDM_TREE_LOCK`, #1898).
fn is_tree_locked(ctx: &CommandContext) -> bool {
    ctx.tree_locked
}
/// The always-hidden patterns are temporarily lifted (`IDM_VIEW_SUSPEND_GLOBAL_HIDE`, #1457).
fn is_global_hide_suspended(ctx: &CommandContext) -> bool {
    ctx.global_hide_suspended
}
/// The instant filter is held (`IDM_FILTER_HOLD`, #1347).
fn is_filter_held(ctx: &CommandContext) -> bool {
    ctx.filter_held
}
/// The setting that the held filter also applies to operations (`IDM_FILTER_HOLD_SCOPE`, #2229).
fn is_held_filter_scoped(ctx: &CommandContext) -> bool {
    ctx.held_filter_scoped
}
/// The preview pane is shown (`IDM_VIEW_PREVIEW`, #795).
fn is_preview_visible(ctx: &CommandContext) -> bool {
    ctx.preview_visible
}
/// The setting to show the side pane in a separate window (`IDM_VIEW_PREVIEW_WINDOW`, #1443).
fn is_preview_floating(ctx: &CommandContext) -> bool {
    ctx.preview_floating
}

/// The setting to keep the separate window always on top (`IDM_VIEW_PREVIEW_WINDOW_TOPMOST`,
/// #1443).
fn is_preview_window_topmost(ctx: &CommandContext) -> bool {
    ctx.preview_window_topmost
}

/// The details pane is shown (`IDM_VIEW_INFO_PANE`, #1507).
fn is_info_pane_visible(ctx: &CommandContext) -> bool {
    ctx.info_pane_visible
}
/// The side pane is open (either tab will do. `IDM_VIEW_SWITCH_SIDE_PANE_TAB`, #2611).
fn is_side_pane_open(ctx: &CommandContext) -> bool {
    ctx.side_pane_open
}
/// The icon size is medium (`IDM_VIEW_ICON_SIZE_MEDIUM`, #883).
fn is_icon_size_medium(ctx: &CommandContext) -> bool {
    ctx.icon_size == crate::presentation::itemviews::item_list_view::IconSize::Medium
}
/// The icon size is large (`IDM_VIEW_ICON_SIZE_LARGE`, #883).
fn is_icon_size_large(ctx: &CommandContext) -> bool {
    ctx.icon_size == crate::presentation::itemviews::item_list_view::IconSize::Large
}
/// The icon size is extra large (`IDM_VIEW_ICON_SIZE_EXTRA_LARGE`, #883).
fn is_icon_size_extra_large(ctx: &CommandContext) -> bool {
    ctx.icon_size == crate::presentation::itemviews::item_list_view::IconSize::ExtraLarge
}

/// Single-pane view is on (`IDM_VIEW_SINGLE_PANE`, #1496). Exclusive with the dual-pane version.
fn is_single_pane(ctx: &CommandContext) -> bool {
    !ctx.dual_pane
}
/// Dual-pane view is on (`IDM_VIEW_DUAL_PANE`, #1496). Exclusive with the single-pane version.
fn is_dual_pane(ctx: &CommandContext) -> bool {
    ctx.dual_pane
}

/// Whether the current sort criterion is `role` (#1480). All are false for an uninitialized view
/// (`None`).
fn is_sort_role(ctx: &CommandContext, role: crate::application::item_model::SortRole) -> bool {
    ctx.sort.map(|s| s.primary().0) == Some(role)
}
fn is_sort_name(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::Name)
}
fn is_sort_size(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::Size)
}
fn is_sort_modified(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::ModifiedTime)
}
fn is_sort_created(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::CreatedTime)
}
fn is_sort_type(ctx: &CommandContext) -> bool {
    is_sort_role(ctx, crate::application::item_model::SortRole::Type)
}
fn is_sort_date_taken(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::DateTaken,
        ),
    )
}
fn is_sort_dimensions(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Dimensions,
        ),
    )
}
fn is_sort_title(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Title,
        ),
    )
}
fn is_sort_artist(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Artist,
        ),
    )
}
fn is_sort_album(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Album,
        ),
    )
}
fn is_sort_pages(ctx: &CommandContext) -> bool {
    is_sort_role(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::PageCount,
        ),
    )
}
fn is_sort_ascending(ctx: &CommandContext) -> bool {
    ctx.sort.map(|s| !s.primary().1) == Some(true)
}
fn is_sort_descending(ctx: &CommandContext) -> bool {
    ctx.sort.map(|s| s.primary().1) == Some(true)
}

/// Whether the secondary keys of the sort (#1462) contain `role`. The same criterion as the
/// primary key is not contained (false).
fn is_sort_then(ctx: &CommandContext, role: crate::application::item_model::SortRole) -> bool {
    ctx.sort
        .is_some_and(|s| s.secondary().iter().any(|&(r, _)| r == role))
}
fn is_sort_then_name(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::Name)
}
fn is_sort_then_size(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::Size)
}
fn is_sort_then_modified(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::ModifiedTime)
}
fn is_sort_then_created(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::CreatedTime)
}
fn is_sort_then_type(ctx: &CommandContext) -> bool {
    is_sort_then(ctx, crate::application::item_model::SortRole::Type)
}
fn is_sort_then_date_taken(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::DateTaken,
        ),
    )
}
fn is_sort_then_dimensions(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Dimensions,
        ),
    )
}
fn is_sort_then_title(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Title,
        ),
    )
}
fn is_sort_then_artist(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Artist,
        ),
    )
}
fn is_sort_then_album(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Album,
        ),
    )
}
fn is_sort_then_pages(ctx: &CommandContext) -> bool {
    is_sort_then(
        ctx,
        crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::PageCount,
        ),
    )
}

/// Whether the grouping criterion is `role` (`None` is no grouping) (#880 / #1500 / #2570). The 12
/// items are exclusive.
fn is_group_role(
    ctx: &CommandContext,
    role: Option<crate::application::item_model::SortRole>,
) -> bool {
    ctx.group_role == role
}
fn is_group_none(ctx: &CommandContext) -> bool {
    is_group_role(ctx, None)
}
fn is_group_name(ctx: &CommandContext) -> bool {
    is_group_role(ctx, Some(crate::application::item_model::SortRole::Name))
}
fn is_group_type(ctx: &CommandContext) -> bool {
    is_group_role(ctx, Some(crate::application::item_model::SortRole::Type))
}
fn is_group_modified(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::ModifiedTime),
    )
}
fn is_group_created(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::CreatedTime),
    )
}
fn is_group_size(ctx: &CommandContext) -> bool {
    is_group_role(ctx, Some(crate::application::item_model::SortRole::Size))
}
fn is_group_date_taken(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::DateTaken,
        )),
    )
}
fn is_group_dimensions(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Dimensions,
        )),
    )
}
fn is_group_title(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Title,
        )),
    )
}
fn is_group_artist(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Artist,
        )),
    )
}
fn is_group_album(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::Album,
        )),
    )
}
fn is_group_pages(ctx: &CommandContext) -> bool {
    is_group_role(
        ctx,
        Some(crate::application::item_model::SortRole::Metadata(
            crate::domain::item_metadata::MetadataField::PageCount,
        )),
    )
}

/// The single source of all commands (the union of the three screens).
///
/// The order also affects the palette's tie-break on equal scores (a stable sort), so the commands
/// on the palette are, on the whole, declared grouped by kind.
pub const COMMANDS: &[Command] = &[
    // ===== File / navigation =====
    Command {
        id: menu::IDM_FILE_OPEN,
        name: "open",
        name_key: "cmd-file-open",
        menu_key: None,
        glyph: Some(glyph::OPEN),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // `A`: NextFiler's own attribute-change dialog. **It is not the Windows "Properties"** —
    // that one is `I`, [`menu::IDM_FILE_INFO`] (`information`), and the spelling `properties` also
    // belongs to it (#1528).
    Command {
        id: menu::IDM_FILE_PROPERTIES,
        name: "attributes",
        name_key: "cmd-file-properties",
        menu_key: None,
        glyph: Some(glyph::PROPERTIES),
        aliases: &["attr"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_UP,
        name: "go-up",
        name_key: "cmd-nav-up",
        menu_key: None,
        glyph: Some(glyph::UP),
        // "back" is left to the history back ([`menu::IDM_NAV_BACK`], #900). Moving to the parent
        // and moving in the history are different things, so if both appeared as candidates for
        // the same word they could not be told apart.
        aliases: &["up", "parent"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: needs_parent,
        checked: None,
    },
    // Back / forward of the navigation history (#900). The entry points are the mouse side buttons
    // (XBUTTON1/2), the keyboard's `Alt+←` / `Alt+→` (#1037) and the command bar buttons (#1038);
    // it is not put on the menu bar (like `IDM_NAV_UP`, keyboard / palette / mouse only).
    Command {
        id: menu::IDM_NAV_BACK,
        name: "go-back",
        name_key: "cmd-nav-back",
        menu_key: None,
        glyph: Some(glyph::BACK),
        aliases: &["back"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: needs_history_back,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_FORWARD,
        name: "go-forward",
        name_key: "cmd-nav-forward",
        menu_key: None,
        glyph: Some(glyph::FORWARD),
        aliases: &["forward"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: needs_history_forward,
        checked: None,
    },
    // The navigation history list popup (#1389). Like back / forward, it is not put on the menu
    // bar. The default key is `Alt+↓` (equivalent to TC's `cm_DirectoryHistory`).
    Command {
        id: menu::IDM_NAV_HISTORY_LIST,
        name: "history-list",
        name_key: "cmd-nav-history-list",
        menu_key: None,
        glyph: Some(glyph::HISTORY),
        aliases: &["history", "dir-history"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: needs_history_any,
        checked: None,
    },
    // Go to place (#1425). Opens the Omnibar's `Go` mode. **There is no default key** — following
    // principle 1 of #1379 (do not hand out a key just because it is free), it is called from the
    // palette and `[keybindings]`. The bookmark list (`Ctrl+B`) doubles as the management UI and
    // the choice of a transfer destination, so it is not replaced. There is always at least one
    // drive, so `always`. It is not put on the menu bar.
    Command {
        id: menu::IDM_NAV_GO_TO_PLACE,
        name: "go-to-place",
        name_key: "cmd-nav-go-to-place",
        menu_key: None,
        glyph: Some(glyph::GO_TO),
        aliases: &["places", "jump"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // Cycling to the previous / next available drive (#1491). It is not put on the menu bar (like
    // history back / forward, keyboard / palette only). Even with a single drive there is a
    // destination, so `always`. The default keys are `Ctrl+←` / `Ctrl+→` (the same as AFxW). The
    // arrows are in the pass-through set, so they are intercepted only in the **exact-match
    // lane** (`intercept_exact_in_view` of #1575), and a plain arrow or the range selection of
    // `Shift+↑` is not caught up in it. The `Ctrl` tier is outside "modifier key + letter is
    // permanently reserved" (principle 2 of #1379) and also outside the domain of the list of free
    // keys (#1381), so it does not consume the scarce unmodified / `Shift` tiers. It has no default
    // key (the F1 cheat sheet and the tooltip are derived from the effective table).
    Command {
        id: menu::IDM_NAV_PREV_DRIVE,
        name: "prev-drive",
        name_key: "cmd-nav-prev-drive",
        menu_key: None,
        glyph: None,
        aliases: &["drive-prev", "previous-drive"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_NEXT_DRIVE,
        name: "next-drive",
        name_key: "cmd-nav-next-drive",
        menu_key: None,
        glyph: None,
        aliases: &["drive-next"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // Path sync of the two panes (#869). It is not put on the menu bar (like `1` / `2` that switch
    // the pane mode, keyboard / palette only). In single-pane view running it ends with a warning
    // toast, so `CommandContext` is not given the pane count and it is `always` (the policy of
    // enabling it when in doubt).
    Command {
        id: menu::IDM_PANE_SYNC_TO_OTHER,
        name: "sync-to-other",
        name_key: "cmd-pane-sync-to-other",
        menu_key: None,
        glyph: Some(glyph::SYNC_TO_OTHER),
        aliases: &["sync-pane", "sync-other"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PANE_SYNC_FROM_OTHER,
        name: "sync-from-other",
        name_key: "cmd-pane-sync-from-other",
        menu_key: None,
        glyph: Some(glyph::SYNC_FROM_OTHER),
        aliases: &["sync-self", "sync-active"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // Swapping the contents shown in the left and right panes (#1393). Like the two sync commands
    // it is not put on the menu bar, and is run from the palette and `[keybindings]`. **It has no
    // default key** — the `Ctrl+U` proposal in the Issue body was taken in #2585 by the launcher
    // of user commands, and assigning some other key from the free ones was judged not to be
    // taken either, by principle 1 (choose by frequency of use, do not hand out a key because it
    // is free).
    Command {
        id: menu::IDM_PANE_SWAP,
        name: "swap-panes",
        name_key: "cmd-pane-swap",
        menu_key: None,
        glyph: Some(glyph::SWAP),
        aliases: &["swap", "exchange"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // Open the folder at the cursor in the other pane (#1496). It is a pane command like the three
    // sync ones, so it is lined up here, and is not put on the menu bar (it is listed in the
    // right-click menus of the list / tree, which are built so that the clicked row is the
    // target). It has no default key — as per the principle of #1379, a key is not handed out
    // because it is free.
    //
    // The reason `enabled` stays at `needs_target` is the same as for
    // [`menu::IDM_TAB_OPEN_IN_NEW_TAB`]. `CommandContext` does not hold whether the target is a
    // folder, and narrowing it strictly would mean looking up the kind at every selection. If it
    // is not a folder it is only a no-op and does no harm.
    Command {
        id: menu::IDM_PANE_OPEN_IN_OTHER,
        name: "open-in-other-pane",
        name_key: "cmd-pane-open-in-other",
        menu_key: None,
        glyph: Some(glyph::DUAL_PANE),
        aliases: &["other-pane", "open-other"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: needs_target,
        checked: None,
    },
    // One-shot focus switch to the opposite pane (#1404). The default key is `F6` — the common
    // Windows "move between panes" key, it can be taken from the function-key tier (room for
    // extension in #1379), and the judgment is that switching the focus is a more frequent
    // operation than path sync (`O` = [`menu::IDM_PANE_SYNC_TO_OTHER`]). The two commands that
    // specify left / right absolutely are derived forms, so by principle 1 of #1379 (choose by
    // frequency of use, do not hand out a key because it is free) no default key is handed out.
    Command {
        id: menu::IDM_PANE_FOCUS_OTHER,
        name: "focus-other-pane",
        name_key: "cmd-pane-focus-other",
        menu_key: None,
        glyph: None,
        aliases: &["switch-pane", "other-pane-focus"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PANE_FOCUS_LEFT,
        name: "focus-left-pane",
        name_key: "cmd-pane-focus-left",
        menu_key: None,
        glyph: None,
        aliases: &["left-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PANE_FOCUS_RIGHT,
        name: "focus-right-pane",
        name_key: "cmd-pane-focus-right",
        menu_key: None,
        glyph: None,
        aliases: &["right-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_NEW_WINDOW,
        name: "new-window",
        name_key: "cmd-file-new-window",
        menu_key: Some("menu-file-new-window"),
        glyph: Some(glyph::NEW_WINDOW),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_EXIT,
        name: "exit",
        name_key: "cmd-file-exit",
        menu_key: Some("menu-file-exit"),
        glyph: None,
        aliases: &["quit"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // ===== Edit =====
    Command {
        id: menu::IDM_EDIT_COPY,
        name: "copy",
        name_key: "cmd-edit-copy",
        menu_key: Some("menu-edit-copy"),
        glyph: Some(glyph::COPY),
        aliases: &["cp"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE,
        name: "move",
        name_key: "cmd-edit-move",
        menu_key: Some("menu-edit-move"),
        glyph: Some(glyph::MOVE),
        // Move involves deleting the source, so it cannot be done from a read-only place (#1328).
        // Copy can be done in the same situation, so that stays at `needs_target`. In the cross-FS
        // aggregated listing (`pinned://`) the target can be moved even when the current FS is
        // read-only (#1644).
        aliases: &["mv"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // Hierarchy-preserving copy / move (#1645. Equivalent to PPx `-keepdir`). It carries the items
    // after cutting subfolders under the destination by the location the list attached
    // (`FileItem::relative_dir`). Only a recursively enumerated list (search results) has a
    // location, and in an ordinary folder the result is the same as `copy` / `move`.
    //
    // **It is made `Scope::List`.** The location is held by the items of the list and the tree
    // selection has none (running it there would be a plain copy), so a chord bound in
    // `[keybindings]` takes effect only when the list has the focus.
    //
    // **`scope` is not a condition for being listed on the palette** (confirmed by the in-app
    // verification of #1479). What `palette_candidates` looks at is only `in_palette` and
    // `enabled`, and the only thing that reads `scope` is the key binding table of
    // [`keyboard::binding`](crate::presentation::keyboard::binding). Even when the tree has the
    // focus it appears as a candidate if there is a target — the same treatment as `copy` /
    // `move`, and the result of choosing it is only a plain copy. While this said "do not show it
    // in the tree", there was not a single test that checked it.
    //
    // **It is not put on the menu bar** (`menu_key: None`). It has no default key binding either —
    // since #1379 the policy is not to hand out a key even if there is room, and if needed it is
    // bound in `[keybindings]`.
    Command {
        id: menu::IDM_EDIT_COPY_KEEP_FOLDERS,
        name: "copy-keep-folders",
        name_key: "cmd-edit-copy-keep-folders",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-keepdir"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_KEEP_FOLDERS,
        name: "move-keep-folders",
        name_key: "cmd-edit-move-keep-folders",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-keepdir"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // Flatten copy / flatten move (#1479. Equivalent to the Shift+W utility menu of AFxW). It folds
    // the location the list attached into the head of the name and carries the items directly under
    // the destination. The hierarchy-preserving copy above has the **same selection and the same
    // collection, and only the placement differs**, so `scope` and `enabled` are aligned — if only
    // one of them appeared as a candidate or only one of them responded to a chord, the user would
    // have to guess the placement from "which one can be chosen". `scope` takes effect only for the
    // key bindings and is not a condition for being listed on the palette (see the note above).
    //
    // It is not put on the menu bar and has no default key binding (the policy of #1379).
    Command {
        id: menu::IDM_EDIT_COPY_FLATTEN,
        name: "copy-flatten",
        name_key: "cmd-edit-copy-flatten",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-flat"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_FLATTEN,
        name: "move-flatten",
        name_key: "cmd-edit-move-flatten",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-flat"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // Copy / move under another name (#1473). The target is a single item only, and two or more are
    // refused by the entry point (`handle_transfer_as`). `scope` is `Any`, the same as `copy` (one
    // node of the tree can also be the target). No menu bar, no default key (the policy since
    // #1379).
    Command {
        id: menu::IDM_EDIT_COPY_AS,
        name: "copy-as",
        name_key: "cmd-edit-copy-as",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-rename"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_AS,
        name: "move-as",
        name_key: "cmd-edit-move-as",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-rename"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // Conditional copy / move (#1451. Equivalent to DOpus's operations with a filter). A saved
    // filter (`[[saved_filters]]`) is chosen in a popup, and under a folder only the matching files
    // are carried to the opposite pane, keeping the hierarchy, and of the files chosen directly
    // only the matching ones are carried. `scope` and `enabled` are aligned with `copy` / `move`
    // (tree nodes can also be the target). No menu bar, no default key (the policy since #1379).
    Command {
        id: menu::IDM_EDIT_COPY_FILTERED,
        name: "copy-filtered",
        name_key: "cmd-edit-copy-filtered",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-with-filter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_FILTERED,
        name: "move-filtered",
        name_key: "cmd-edit-move-filtered",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-with-filter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // Copy / move excluding (#1406). With an exclude pattern typed on the spot (`;`-separated, a
    // trailing `/` limits it to folders), only the items that do not match are carried to the
    // opposite pane. `scope` and `enabled` are aligned with `copy` / `move` (tree nodes can also be
    // the target). No menu bar, no default key (the policy since #1379).
    Command {
        id: menu::IDM_EDIT_COPY_EXCLUDING,
        name: "copy-excluding",
        name_key: "cmd-edit-copy-excluding",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["copy-with-exclude"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_MOVE_EXCLUDING,
        name: "move-excluding",
        name_key: "cmd-edit-move-excluding",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["move-with-exclude"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_target,
        checked: None,
    },
    // Conditional delete (#2240. Equivalent to DOpus's delete with a filter). A saved filter
    // (`[[saved_filters]]`) is chosen in a popup, and only the matching files are sent to the
    // Recycle Bin (the folders themselves are not deleted). No menu bar, no default key (the policy
    // since #1379).
    Command {
        id: menu::IDM_EDIT_DELETE_FILTERED,
        name: "delete-filtered",
        name_key: "cmd-edit-delete-filtered",
        menu_key: None,
        glyph: Some(glyph::DELETE),
        aliases: &["delete-with-filter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_deletable_target,
        checked: None,
    },
    // Lift the contents of a folder (#1439). The target is **the list selection only** (tree nodes
    // are not targets), and the destination is the current location, so
    // `needs_writable_and_list_target` (the same as #1412).
    Command {
        id: menu::IDM_EDIT_LIFT_CONTENTS,
        name: "lift-contents",
        name_key: "cmd-edit-lift-contents",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["lift", "move-content-up", "unnest"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_liftable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_DELETE,
        name: "delete",
        name_key: "cmd-edit-delete",
        menu_key: Some("menu-edit-delete"),
        glyph: Some(glyph::DELETE),
        aliases: &["del", "rm", "remove", "trash"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_deletable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_DELETE_PERMANENT,
        name: "delete-permanent",
        name_key: "cmd-edit-delete-permanent",
        menu_key: Some("menu-edit-delete-permanent"),
        glyph: Some(glyph::DELETE),
        aliases: &["wipe", "shred"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_deletable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_RENAME,
        name: "rename",
        name_key: "cmd-edit-rename",
        menu_key: Some("menu-edit-rename"),
        glyph: Some(glyph::RENAME),
        aliases: &["ren"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_renamable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_BATCH_RENAME,
        name: "batch-rename",
        name_key: "cmd-batch-rename",
        menu_key: Some("menu-batch-rename"),
        glyph: Some(glyph::RENAME),
        // `F2` / `R` are bound to `IDM_EDIT_RENAME`, which branches into single / batch by the
        // number of selected items, and this command is the explicit route that always opens the
        // batch dialog. It has no default key of its own.
        aliases: &["bulk-rename", "bulk"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_renamable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_CLIPBOARD_COPY,
        name: "clipboard-copy",
        name_key: "cmd-clipboard-copy",
        menu_key: Some("menu-clipboard-copy"),
        glyph: Some(glyph::COPY),
        // The default key is `Ctrl+C` (#2587). In the tree, the node chosen in the tree is the
        // target.
        aliases: &["clip-copy", "os-copy"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_CLIPBOARD_CUT,
        name: "clipboard-cut",
        name_key: "cmd-clipboard-cut",
        menu_key: Some("menu-clipboard-cut"),
        glyph: Some(glyph::CUT),
        // The default key is `Ctrl+X` (#2587). The target is the same as `Ctrl+C`
        // (`clipboard-copy`).
        aliases: &["clip-cut", "os-cut", "cut"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_movable_source,
        checked: None,
    },
    // Batch file creation (#2678). Like creation from templates (#884), it can create only in a
    // local physical folder, so the dimming condition also looks at the kind of the current
    // location (`needs_local_folder`). The selection is not used. It has no default key (the
    // policy of #1379).
    Command {
        id: menu::IDM_FILE_BULK_CREATE,
        name: "bulk-create",
        name_key: "cmd-bulk-create",
        menu_key: Some("menu-bulk-create"),
        glyph: Some(glyph::NEW_FILE),
        aliases: &["new-files", "bulk-new", "filenewex"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // Shortcut (`.lnk`) creation (#882). The destination is the active pane's current location, and
    // it merges into the same job and the same naming rule as the Ctrl+Shift drop (#590).
    Command {
        id: menu::IDM_FILE_CREATE_SHORTCUT,
        name: "create-shortcut",
        name_key: "cmd-create-shortcut",
        menu_key: Some("menu-create-shortcut"),
        glyph: Some(glyph::LINK),
        // It has no default key binding (#2587 did not hand one out. Principle 1 of #2584 §4: only
        // the frequently used ones).
        aliases: &["shortcut", "link", "lnk"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_dest,
        checked: None,
    },
    // Link (symbolic link / hard link / junction) creation (#1342). The destination is asked for in
    // an input dialog with the opposite pane as the initial value, so the enabled condition is
    // only "there is a target". Whether the source and the destination are local is checked by the
    // gatekeeper on the execution side, which returns the reason in a toast if they are not
    // (`local_dest` is the decision about the active pane's **current location**, and here it is
    // neither the destination nor the source).
    Command {
        id: menu::IDM_FILE_CREATE_LINK,
        name: "create-link",
        name_key: "cmd-create-link",
        menu_key: Some("menu-create-link"),
        glyph: Some(glyph::LINK),
        // It has no default key binding (#2587 did not hand one out. Principle 1 of #2584 §4: only
        // the frequently used ones). `link` is already held by `create-shortcut` (#882), so it is
        // not repeated here.
        aliases: &["symlink", "hardlink", "junction", "mklink"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Text copy of the path string (#863). While the two above put the file itself on the
    // clipboard, this puts only a string in `CF_UNICODETEXT`.
    Command {
        id: menu::IDM_COPY_PATH,
        name: "copy-path",
        name_key: "cmd-copy-path",
        menu_key: Some("menu-copy-path"),
        glyph: Some(glyph::COPY),
        // It has no default key binding (#1288). The former `V` was handed over in #855 to the
        // registered viewer (`IDM_FILE_VIEW`). It can be re-bound with `copy_path` in
        // `[keybindings]`, and the tooltip and the "…" notation are derived from the effective
        // binding table, so they follow the binding (#2372).
        aliases: &["full-path", "path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_NAME,
        name: "copy-name",
        name_key: "cmd-copy-name",
        menu_key: Some("menu-copy-name"),
        glyph: Some(glyph::COPY),
        // Same as above (#1288). The former `Shift+V` became a modified fallback to `V` (the
        // viewer).
        aliases: &["file-name"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PARENT_PATH,
        name: "copy-parent-path",
        name_key: "cmd-copy-parent-path",
        menu_key: Some("menu-copy-parent-path"),
        glyph: Some(glyph::COPY),
        // A command with no default key binding (#863). A letter key has only two slots, alone and
        // with `Shift+` (at the time of #863. From #2585 `Shift`+letter starts the incremental
        // search), and the full path and the name alone use up `V` / `Shift+V`, so this one is
        // menu / palette only.
        aliases: &["copy-folder-path", "folder-path", "dir-path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Format variants of copying the full path (#1413). The target is the same as `IDM_COPY_PATH`
    // and only the spelling differs.
    //
    // **The enabled condition is `needs_target` for all of them** (the same as the three above).
    // One is tempted to narrow it to "only for a local physical path", but there is no material to
    // narrow it with — `CommandContext::local_dest` is the **active pane's current location**, not
    // the target, and when the tree has the focus it points at a different place. As for 8.3,
    // `GetShortPathNameW` involves an existence check, so calling it from `WM_INITMENUPOPUP` for
    // as many items as are selected stops the UI thread on an unreachable share (#881). In line
    // with the policy of this registry ("being grayed out although it could run is a loss of
    // function, so when in doubt enable it") it is left enabled, and a target that cannot be
    // converted falls back to the base representation and the result side tells the user.
    Command {
        id: menu::IDM_COPY_PATH_QUOTED,
        name: "copy-path-quoted",
        name_key: "cmd-copy-path-quoted",
        menu_key: Some("menu-copy-path-quoted"),
        glyph: Some(glyph::COPY),
        aliases: &["quoted-path", "quote"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PATH_FORWARD_SLASH,
        name: "copy-path-forward-slash",
        name_key: "cmd-copy-path-forward-slash",
        menu_key: Some("menu-copy-path-forward-slash"),
        glyph: Some(glyph::COPY),
        aliases: &["forward-slash", "slash-path", "unix-path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PATH_DOUBLE_BACKSLASH,
        name: "copy-path-double-backslash",
        name_key: "cmd-copy-path-double-backslash",
        menu_key: Some("menu-copy-path-double-backslash"),
        glyph: Some(glyph::COPY),
        aliases: &["double-backslash", "escaped-path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PATH_EXTENDED,
        name: "copy-path-extended",
        name_key: "cmd-copy-path-extended",
        menu_key: Some("menu-copy-path-extended"),
        glyph: Some(glyph::COPY),
        aliases: &["long-path", "verbatim-path"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_COPY_PATH_SHORT,
        name: "copy-path-short",
        name_key: "cmd-copy-path-short",
        menu_key: Some("menu-copy-path-short"),
        glyph: Some(glyph::COPY),
        aliases: &["short-path", "8dot3"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Copy of the folder structure (#1365). **The whole tree under the current location can be the
    // target even with no selection**, so it is `always` rather than `needs_target` (the same as
    // `export-list`. When there is no target it returns with a toast).
    Command {
        id: menu::IDM_COPY_DIR_TREE,
        name: "copy-dir-tree",
        name_key: "cmd-copy-dir-tree",
        menu_key: Some("menu-copy-dir-tree"),
        glyph: Some(glyph::COPY),
        aliases: &["copy-folder-tree", "dir-tree"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_CLIPBOARD_PASTE,
        name: "clipboard-paste",
        name_key: "cmd-clipboard-paste",
        menu_key: Some("menu-clipboard-paste"),
        glyph: Some(glyph::PASTE),
        // The default key is `Ctrl+V` (#2587). The destination is the active pane's current
        // location whether in the tree or the list (the same as the menu).
        aliases: &["clip-paste", "paste"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_paste,
        checked: None,
    },
    // Paste directly into the selected subfolder (#1501). The only difference from
    // [`IDM_CLIPBOARD_PASTE`], which pastes into the current location, is the destination, and
    // from there on it goes through the same implementation.
    Command {
        id: menu::IDM_PASTE_INTO_FOLDER,
        name: "paste-into-folder",
        name_key: "cmd-paste-into-folder",
        menu_key: Some("menu-paste-into-folder"),
        glyph: Some(glyph::PASTE),
        // It has no default key binding. The plain paste got `Ctrl+V` (#2587), but #2587 did not
        // hand one out here (principle 1 of #2584 §4: only the frequently used ones). It is not a
        // case for giving a free key to a variant that differs only in the destination.
        // It can be bound with `paste-into-folder` in `[keybindings]`.
        aliases: &["paste-into", "paste-to-folder"],
        in_palette: true,
        // It only makes sense with a list selection (the tree selection is that place itself).
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_paste_into_folder,
        checked: None,
    },
    // Paste from the clipboard history (#1433). Opens the popup listing the generations.
    Command {
        id: menu::IDM_CLIPBOARD_PASTE_HISTORY,
        name: "clipboard-paste-history",
        name_key: "cmd-clipboard-paste-history",
        menu_key: Some("menu-clipboard-paste-history"),
        glyph: Some(glyph::PASTE),
        // It has no default key binding (the policy of #1379. #2587 did not hand one out: principle
        // 1 of #2584 §4).
        aliases: &["paste-history", "clipboard-history"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_paste_history,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_SELECT_ALL,
        name: "select-all",
        name_key: "cmd-edit-select-all",
        menu_key: Some("menu-edit-select-all"),
        glyph: Some(glyph::SELECT_ALL),
        // The default key is `Ctrl+A` (#2587. From #1288 to #2587 it had no key). `Home` is the
        // binding of the select-all toggle (`IDM_SELECT_ALL_TOGGLE`, select all ⇄ clear all), which
        // is a different thing from this command, which does not toggle (see `menu.rs`).
        // `FileOpsHandler` already wires `WM_COMMAND(IDM_EDIT_SELECT_ALL)` (#677), so it is on the
        // palette too. The enabled condition is `needs_items`, so it appears as a candidate only in
        // a context with items.
        //
        // The scope is `List` (changed from `Any` in #2587). The target always selects all of the
        // active pane's list, so making it work in the tree would change only the selection of a
        // list that is not visible. The key (`Ctrl+A`) and the mouse gestures do not look it up in
        // the tree. The menu, the command bar and the palette do not look at the scope.
        aliases: &["all"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // Marking by pattern in bulk (#860). All three are already wired by `FileOpsHandler`, so they
    // are on the palette too. The enabled condition is `needs_items` (it makes sense only in a
    // context with items).
    Command {
        id: menu::IDM_MARK_PATTERN,
        name: "mark-pattern",
        name_key: "cmd-mark-pattern",
        menu_key: Some("menu-mark-pattern"),
        glyph: Some(glyph::MARK),
        aliases: &["mark", "glob", "wildcard"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // Named presets (#1487). Even with zero registrations the handler tells the user with a toast,
    // so the enabled condition is aligned with the other mark commands, `needs_items`.
    Command {
        id: menu::IDM_MARK_PATTERN_PRESET,
        name: "mark-pattern-preset",
        name_key: "cmd-mark-pattern-preset",
        menu_key: Some("menu-mark-pattern-preset"),
        glyph: Some(glyph::MARK),
        aliases: &["preset"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_PATTERN_TOGGLE,
        name: "mark-pattern-toggle",
        name_key: "cmd-mark-pattern-toggle",
        menu_key: Some("menu-mark-pattern-toggle"),
        glyph: Some(glyph::MARK),
        // The default key `End` was given up in #1525.
        aliases: &["remark"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_INVERT,
        name: "mark-invert",
        name_key: "cmd-mark-invert",
        menu_key: Some("menu-mark-invert"),
        glyph: Some(glyph::MARK_INVERT),
        aliases: &["invert"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // Restore marks (#1394). It has no default key (principle 1 of #1379, "do not hand out a key
    // just because it is free").
    Command {
        id: menu::IDM_MARK_RESTORE,
        name: "mark-restore",
        name_key: "cmd-mark-restore",
        menu_key: Some("menu-mark-restore"),
        glyph: Some(glyph::MARK_RESTORE),
        aliases: &["restore-selection", "reselect"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // Range marking (#1346). It has no default key.
    Command {
        id: menu::IDM_MARK_TO_END,
        name: "mark-to-end",
        name_key: "cmd-mark-to-end",
        menu_key: Some("menu-mark-to-end"),
        glyph: None,
        aliases: &["mark-below"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_TO_START,
        name: "mark-to-start",
        name_key: "cmd-mark-to-start",
        menu_key: Some("menu-mark-to-start"),
        glyph: None,
        aliases: &["mark-above"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_RANGE_FROM_LAST,
        name: "mark-range-from-last",
        name_key: "cmd-mark-range-from-last",
        menu_key: Some("menu-mark-range-from-last"),
        glyph: None,
        aliases: &["mark-range"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // Same-kind marking (#1459 M2). It has no default key.
    Command {
        id: menu::IDM_MARK_SAME_EXTENSION,
        name: "mark-same-extension",
        name_key: "cmd-mark-same-extension",
        menu_key: Some("menu-mark-same-extension"),
        glyph: Some(glyph::MARK_SAME_EXTENSION),
        aliases: &["similar", "same-ext"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_SAME_BASENAME,
        name: "mark-same-basename",
        name_key: "cmd-mark-same-basename",
        menu_key: Some("menu-mark-same-basename"),
        glyph: Some(glyph::MARK_SAME_BASENAME),
        aliases: &["similar-base", "same-base"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // Copying the marks to the opposite pane (#1459 M3). If it is not dual-pane view the handler
    // tells the user with a toast, so the enabled condition is aligned with the folder-comparison
    // marks, `needs_items`.
    Command {
        id: menu::IDM_MARK_COPY_TO_OTHER,
        name: "mark-copy-to-other",
        name_key: "cmd-mark-copy-to-other",
        menu_key: Some("menu-mark-copy-to-other"),
        glyph: Some(glyph::MARK_COPY_TO_OTHER),
        aliases: &["sourcetodest", "mark-to-other"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    Command {
        id: menu::IDM_MARK_COPY_FROM_OTHER,
        name: "mark-copy-from-other",
        name_key: "cmd-mark-copy-from-other",
        menu_key: Some("menu-mark-copy-from-other"),
        glyph: Some(glyph::MARK_COPY_FROM_OTHER),
        aliases: &["desttosource", "mark-from-other"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // Folder-comparison marks (#861). If it is not dual-pane view the handler tells the user with
    // a toast, so the enabled condition is aligned with the other mark commands, `needs_items`.
    Command {
        id: menu::IDM_COMPARE_MARK,
        name: "compare-mark",
        name_key: "cmd-compare-mark",
        menu_key: Some("menu-compare-mark"),
        glyph: Some(glyph::COMPARE_MARK),
        // The default key `W` was given up in #1525 (the reason is the same as the note on
        // `mark-pattern-toggle`).
        aliases: &["diff", "compare-folders"],
        in_palette: true,
        scope: Scope::List,
        category: Category::Selection,
        enabled: needs_items,
        checked: None,
    },
    // Folder sync (#940). The target is the whole folder, not the selection, so it is always
    // enabled regardless of whether there is a selection. If it is not dual-pane view the handler
    // tells the user with a toast (treated the same as the comparison marks).
    Command {
        id: menu::IDM_FOLDER_SYNC,
        name: "sync-folders",
        name_key: "cmd-folder-sync",
        menu_key: Some("menu-folder-sync"),
        glyph: Some(glyph::SYNC_FOLDER),
        aliases: &["mirror"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // Search for empty folders (#941). The target is everything under the current folder, so it is
    // always enabled regardless of whether there is a selection. If the base is not a local folder
    // (cloud etc.) the navigation ends in an ordinary error. It is treated the same as starting the
    // search mode ([`menu::IDM_OMNIBAR_SEARCH`]), which has the same restriction.
    Command {
        id: menu::IDM_TOOLS_FIND_EMPTY_FOLDERS,
        name: "find-empty-folders",
        name_key: "cmd-find-empty-folders",
        menu_key: Some("menu-find-empty-folders"),
        glyph: Some(glyph::FIND_EMPTY_FOLDERS),
        aliases: &["empty", "cleanup"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // Search with a saved filter (#1451). With the condition chosen from a popup, it moves to
    // `search://` from where you are. It is not put on the menu (`menu_key: None`) and is called
    // from the command palette and `[keybindings]` — as with `find-empty-folders`, no default key
    // is assigned.
    Command {
        id: menu::IDM_SEARCH_SAVED_FILTER,
        name: "search-saved-filter",
        name_key: "cmd-search-saved-filter",
        menu_key: None,
        glyph: Some(glyph::FILTER),
        aliases: &["saved-search", "find-preset"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // File verification (#643). The target is the selected files, so `needs_target`. It is not
    // narrowed by the kind of FS (local / inside an archive / cloud / connection) — all of them
    // implement `open_read`, and an FS that cannot be read holds only directories, so at run time
    // it fails with "the target file does not exist".
    Command {
        id: menu::IDM_TOOLS_FILE_VERIFY,
        name: "verify-file",
        name_key: "cmd-file-verify",
        menu_key: Some("menu-file-verify"),
        glyph: Some(glyph::VERIFY),
        aliases: &["hash", "checksum", "sha256", "md5", "digest", "signature"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Creating a checksum file and verifying in bulk (#1391). It has no default key (the policy of
    // #1379). The alias `checksum` is held by verify-file, so it is not taken (it still appears on
    // the palette by partial match of the name). It is not narrowed by the kind of FS, and places
    // that cannot be written to and search results are refused with a toast at run time.
    Command {
        id: menu::IDM_TOOLS_CREATE_CHECKSUM,
        name: "create-checksum",
        name_key: "cmd-create-checksum",
        menu_key: Some("menu-create-checksum"),
        glyph: Some(glyph::CHECKSUM),
        aliases: &["sfv", "crc-create"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TOOLS_VERIFY_CHECKSUM,
        name: "verify-checksum",
        name_key: "cmd-verify-checksum",
        menu_key: Some("menu-verify-checksum"),
        glyph: Some(glyph::VERIFY_CHECKSUM),
        aliases: &["sfv-check", "crc-check"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Bulk conversion of the character encoding and line endings of text (#1369). It has no
    // default key (the policy of #1379). Whether the place is acceptable (an FS that cannot be
    // written to, an archive, search results, etc.) is not narrowed by the FS, and it is refused
    // with a toast at run time.
    Command {
        id: menu::IDM_TOOLS_CONVERT_TEXT,
        name: "convert-text",
        name_key: "cmd-convert-text",
        menu_key: Some("menu-convert-text"),
        glyph: Some(glyph::TEXT_ENCODING),
        aliases: &["chgtxt", "encoding"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Rotating the image file itself (#2016). It has no default key (the policy of #1379). Whether
    // the place is acceptable (non-local, an archive, search results) and formats that are out of
    // scope are refused with a toast at run time. `image` is put in the name so that it is not
    // mistaken for the display-only rotation inside the preview (`preview-rotate-*`, aliases
    // `rotate-left` / `rotate-right`).
    Command {
        id: menu::IDM_TOOLS_ROTATE_IMAGE_LEFT,
        name: "rotate-image-left",
        name_key: "cmd-rotate-image-left",
        menu_key: Some("menu-rotate-image-left"),
        glyph: Some(glyph::ROTATE_IMAGE_LEFT),
        aliases: &["rotate-file-left"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TOOLS_ROTATE_IMAGE_RIGHT,
        name: "rotate-image-right",
        name_key: "cmd-rotate-image-right",
        menu_key: Some("menu-rotate-image-right"),
        glyph: Some(glyph::ROTATE_IMAGE_RIGHT),
        aliases: &["rotate-file-right"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Automatic sorting copy / move into folders with similar names (#1368). It has no default key
    // (the policy of #1379). Whether the place is acceptable (a synthetic view such as search
    // results, or the focus being on the tree side) is refused with a toast at run time.
    Command {
        id: menu::IDM_TOOLS_SORT_SIMILAR,
        name: "sort-similar",
        name_key: "cmd-sort-similar",
        menu_key: Some("menu-sort-similar"),
        glyph: Some(glyph::SORT_SIMILAR),
        aliases: &["similarcopy", "auto-sort"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Compare with the diff tool (#1382). The target is decided from the cursor / marks of both
    // panes, so the dimming condition stops at `needs_target` (it does not read the config = a
    // measure for the hot path of #1266. A shortage of targets or an unconfigured tool is reported
    // with a toast at run time). `diff` (compare-mark) and `merge` (join) cannot be used as
    // aliases, and `winmerge` is used in the user's user command examples, so the built-in does not
    // take it away.
    Command {
        id: menu::IDM_TOOLS_EXTERNAL_DIFF,
        name: "compare-files",
        name_key: "cmd-compare-files",
        menu_key: Some("menu-compare-files"),
        glyph: Some(glyph::COMPARE_FILES),
        aliases: &["external-diff"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Folder size calculation (#39). The target is the selected items, so `needs_target`. It is
    // not narrowed by the kind of FS (every FS implements `list_directory`).
    Command {
        id: menu::IDM_TOOLS_FOLDER_SIZE,
        name: "folder-size",
        name_key: "cmd-folder-size",
        menu_key: Some("menu-folder-size"),
        glyph: Some(glyph::SIZE),
        aliases: &["du", "calc-size"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Disk usage calculation (#1481). The allocated size cannot be obtained without opening the
    // local file with a handle (a cloud / archive / pseudo file system has no matching real
    // entity), so `needs_local_dest`. Reusing the decision about the current location
    // (destination) is intentional. The allocation is measured only inside a physical folder.
    // Search results (`search://`) are not made a target even if the items are real files — keeping
    // the decision simple was preferred over the demand for showing the allocation next to the
    // total of a collection.
    Command {
        id: menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK,
        name: "folder-size-on-disk",
        name_key: "cmd-folder-size-on-disk",
        menu_key: Some("menu-folder-size-on-disk"),
        glyph: Some(glyph::SIZE),
        aliases: &["disk-usage"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_dest,
        checked: None,
    },
    // File type summary (#1467). **It counts the current list even with no selection**, so
    // `always` (if there is a selection it only becomes the default target, and a selection is not
    // required). It only folds the already enumerated items, so it is not narrowed by the kind of
    // FS either.
    Command {
        id: menu::IDM_TOOLS_FILE_TYPE_SUMMARY,
        name: "file-type-summary",
        name_key: "cmd-file-type-summary",
        menu_key: Some("menu-file-type-summary"),
        glyph: Some(glyph::SUMMARY),
        aliases: &["types", "extensions", "ext", "breakdown"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // Export of the file list (#1366). Like the file type summary, **if nothing is checked it
    // targets the whole current list**, so `always`. It writes out the already enumerated items, so
    // it is not narrowed by the kind of FS either (for a list that cannot be descended
    // recursively, the dialog side disables only the recursion).
    Command {
        id: menu::IDM_TOOLS_EXPORT_LIST,
        name: "export-list",
        name_key: "cmd-export-list",
        menu_key: Some("menu-export-list"),
        glyph: Some(glyph::EXPORT),
        aliases: &["csv", "tsv", "export"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // Search for duplicate files (#879). **It searches under the current folder even with no
    // selection**, so `always` (if there is a selected folder it only becomes the origin, and a
    // selection is not required). It is not narrowed by the kind of FS — anything with
    // `list_directory` and `open_read` passes, and a pseudo file system without them errors at
    // the origin of the scan and goes through the ordinary error notification.
    Command {
        id: menu::IDM_TOOLS_FIND_DUPLICATES,
        name: "find-duplicates",
        name_key: "cmd-find-duplicates",
        menu_key: Some("menu-find-duplicates"),
        glyph: Some(glyph::FIND_DUPLICATES),
        aliases: &["duplicates", "dupes", "dedupe", "identical"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // Open a terminal here (#877). The target is the current folder so it does not depend on
    // whether there is a selection, but it is enabled only for local (including UNC shares)
    // locations that have a real entity that can be passed as the working directory.
    Command {
        id: menu::IDM_TOOLS_OPEN_TERMINAL,
        name: "open-terminal",
        name_key: "cmd-open-terminal",
        menu_key: Some("menu-open-terminal"),
        glyph: Some(glyph::TERMINAL),
        aliases: &["terminal", "console", "shell", "powershell", "wt", "cmd"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // Open a terminal here as administrator (#1360). The enabled condition is the same as the
    // ordinary version — "can it be elevated" is not known until you press it (UAC also changes by
    // policy), and a look-ahead here would be wrong.
    Command {
        id: menu::IDM_TOOLS_OPEN_TERMINAL_ADMIN,
        name: "open-terminal-admin",
        name_key: "cmd-open-terminal-admin",
        menu_key: Some("menu-open-terminal-admin"),
        glyph: Some(glyph::OPEN_TERMINAL_ADMIN),
        aliases: &["admin-terminal", "elevated", "runas", "sudo"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // Safely removing a drive (#1495). The target is the drive that holds the current folder. It is
    // enabled only for a local drive-letter path that has already been judged "removable" in the
    // background (the decision only reads the cache and does no I/O on the UI thread).
    Command {
        id: menu::IDM_EJECT_DRIVE,
        name: "eject-drive",
        name_key: "cmd-eject-drive",
        menu_key: Some("menu-eject-drive"),
        glyph: Some(glyph::EJECT),
        aliases: &["eject", "safely-remove"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_ejectable_drive,
        checked: None,
    },
    // Mounting a folder to a drive letter (equivalent to `subst`, #1414). The target is the current
    // folder, and only an OS file system path can be passed to `DefineDosDeviceW`, so it is
    // limited to local.
    Command {
        id: menu::IDM_MOUNT_AS_DRIVE,
        name: "mount-as-drive",
        name_key: "cmd-mount-as-drive",
        menu_key: Some("menu-mount-as-drive"),
        glyph: Some(glyph::MOUNT_AS_DRIVE),
        aliases: &["subst", "mount", "map-drive-letter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // Unmounting (#1414). Enabled only when the current location is on a subst drive. It can remove
    // a subst set up by anyone (it keeps no record).
    Command {
        id: menu::IDM_UNMOUNT_DRIVE,
        name: "unmount-drive",
        name_key: "cmd-unmount-drive",
        menu_key: Some("menu-unmount-drive"),
        glyph: Some(glyph::UNMOUNT_DRIVE),
        aliases: &["unsubst", "unmount"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_subst_drive,
        checked: None,
    },
    // Mapping and disconnecting a network drive (#1378). This is the OS network connection (`net
    // use`), a different thing from the connection management of #1329 (connections saved inside
    // the app). The mapping is left to the OS standard dialog. `connections` has `disconnect` as
    // an alias, so `disconnect` alone is not used as an alias of disconnect.
    Command {
        id: menu::IDM_MAP_NETWORK_DRIVE,
        name: "map-network-drive",
        name_key: "cmd-map-network-drive",
        menu_key: Some("menu-map-network-drive"),
        glyph: Some(glyph::MAP_DRIVE),
        aliases: &["net-use", "map-drive"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_DISCONNECT_NETWORK_DRIVE,
        name: "disconnect-network-drive",
        name_key: "cmd-disconnect-network-drive",
        menu_key: Some("menu-disconnect-network-drive"),
        glyph: Some(glyph::DISCONNECT_DRIVE),
        aliases: &["net-use-delete", "disconnect-drive"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_network_drive,
        checked: None,
    },
    // Open in Explorer (#1360). Like the terminal, the target is the current folder, and only an OS
    // file system path can be passed to `explorer.exe`, so it is limited to local.
    Command {
        id: menu::IDM_TOOLS_OPEN_IN_EXPLORER,
        name: "open-in-explorer",
        name_key: "cmd-open-in-explorer",
        menu_key: Some("menu-open-in-explorer"),
        glyph: Some(glyph::FOLDER),
        aliases: &["explorer", "file-explorer", "reveal", "open-folder"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_local_folder,
        checked: None,
    },
    // The launcher of user-defined external commands (#867). All that opens here is a popup, so it
    // is always enabled, and zero registrations or no target are returned with a toast by the
    // controller side. If "are there one or more registrations" went into the enabled condition,
    // `CommandContext` would have to carry a config read, and file I/O would run on the UI thread
    // every time the selection moves (the same reason as #1266).
    Command {
        id: menu::IDM_TOOLS_USER_COMMANDS,
        name: "user-commands",
        name_key: "cmd-user-commands",
        menu_key: Some("menu-user-commands"),
        glyph: Some(glyph::USER_COMMANDS),
        aliases: &["launcher", "external", "tools"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // Quick tag assignment of a file (#1410). A popup is built from the tag list at the moment of
    // the press, and the number keys toggle. It has no default key (principle 1 of #1379, "do not
    // hand out a key just because it is free") — the permanent entry points are the "Tags" submenu
    // of the right-click menu and the command palette, and from `[keybindings]` it can be bound to
    // any chord as `tag-items` (#1530).
    //
    // `enabled` looks only at whether there is a selection. Whether the tag feature is on or off
    // and whether it is inside the Recycle Bin are returned as a toast by the `TagController` side
    // — `CommandContext` does not carry the tag state, and carrying it would add a decision every
    // time the selection moves (the same reason as #1266).
    Command {
        id: menu::IDM_TAGS_QUICK,
        name: "tag-items",
        name_key: "cmd-tag-items",
        // It is not put on the menu bar (the entry points are the "Tags" submenu of the
        // right-click menu and the palette).
        menu_key: None,
        glyph: Some(glyph::TAG),
        aliases: &["quick-tag"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Remove all tags of the selected items (#1410). A one-shot operation in place of repeating the
    // individual toggles, and this one also has no default key.
    Command {
        id: menu::IDM_TAGS_CLEAR,
        name: "clear-tags",
        name_key: "cmd-clear-tags",
        menu_key: Some("menu-tags-clear"),
        glyph: Some(glyph::CLEAR_TAGS),
        aliases: &["untag", "remove-tags"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // Group the selected items into a new temporary tag (#1769). What is created is a disposable
    // working set with an automatically numbered name, which is not saved to `tags.toml` and
    // vanishes when the process ends. This one also has no default key (principle 1 of #1379).
    Command {
        id: menu::IDM_TAGS_NEW_TEMPORARY,
        name: "new-temporary-tag",
        name_key: "cmd-new-temporary-tag",
        menu_key: Some("menu-tags-new-temporary"),
        glyph: Some(glyph::NEW_TEMPORARY_TAG),
        aliases: &["temp-tag", "work-set"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // ===== Recycle Bin (#1326) =====
    Command {
        id: menu::IDM_EDIT_RESTORE,
        name: "restore",
        name_key: "cmd-edit-restore",
        menu_key: Some("menu-edit-restore"),
        glyph: Some(glyph::RESTORE),
        aliases: &["undelete"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_recycle_bin_target,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_RESTORE_ALL,
        name: "restore-all",
        name_key: "cmd-edit-restore-all",
        menu_key: Some("menu-edit-restore-all"),
        glyph: Some(glyph::RESTORE),
        aliases: &["undelete-all"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_recycle_bin,
        checked: None,
    },
    // Emptying the Recycle Bin makes sense even when the Recycle Bin is not open, so `always` (the
    // same as Explorer's "Empty Recycle Bin" can be run from the desktop too). It is a permanent
    // deletion, but it shows no confirmation of its own — the shell's `SHEmptyRecycleBin` shows a
    // confirmation dialog with the item count, so adding another would ask the same question
    // twice.
    Command {
        id: menu::IDM_EDIT_EMPTY_RECYCLE_BIN,
        name: "empty-recycle-bin",
        name_key: "cmd-edit-empty-recycle-bin",
        menu_key: Some("menu-edit-empty-recycle-bin"),
        glyph: Some(glyph::DELETE),
        aliases: &["empty-trash", "empty-bin"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // The route to open the Recycle Bin (#1326). If the Recycle Bin node of the tree were the only
    // entry point, restore could not be reached while the tree is hidden.
    Command {
        id: menu::IDM_GO_RECYCLE_BIN,
        name: "recycle-bin",
        name_key: "cmd-go-recycle-bin",
        menu_key: Some("menu-go-recycle-bin"),
        glyph: Some(glyph::RECYCLE_BIN),
        // `trash` is already held by delete (`IDM_EDIT_DELETE`). The entry point that "opens" the
        // Recycle Bin cannot share a word with the operation that "sends" to it, so it does not go
        // for it (the word space of #1528).
        aliases: &["bin", "recycle"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // The route to open the set-aside folder of the Virtual Trash (#1434). The Undo history is
    // lost on restart but the set-aside items remain, so this becomes the entry point for putting
    // them back by hand.
    Command {
        id: menu::IDM_GO_VIRTUAL_TRASH,
        name: "open-virtual-trash",
        name_key: "cmd-go-virtual-trash",
        menu_key: Some("menu-go-virtual-trash"),
        glyph: Some(glyph::OPEN_VIRTUAL_TRASH),
        aliases: &["vtrash", "virtual-trash"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_UNDO,
        name: "undo",
        name_key: "cmd-edit-undo",
        menu_key: Some("menu-edit-undo"),
        glyph: Some(glyph::UNDO),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_REDO,
        name: "redo",
        name_key: "cmd-edit-redo",
        menu_key: Some("menu-edit-redo"),
        glyph: Some(glyph::REDO),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EDIT_UNDO_HISTORY,
        name: "undo-history",
        name_key: "cmd-edit-undo-history",
        menu_key: Some("menu-edit-undo-history"),
        glyph: Some(glyph::UNDO_HISTORY),
        aliases: &["undo-list"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // ===== Directory =====
    Command {
        id: menu::IDM_DIR_NEW,
        name: "new-folder",
        name_key: "cmd-dir-new",
        menu_key: Some("menu-dir-new"),
        glyph: Some(glyph::NEW_FOLDER),
        aliases: &["mkdir", "new-dir"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_writable_real_dest,
        checked: None,
    },
    Command {
        id: menu::IDM_DIR_NEW_WITH_SELECTION,
        name: "new-folder-with-selection",
        name_key: "cmd-dir-new-with-selection",
        menu_key: Some("menu-dir-new-with-selection"),
        glyph: Some(glyph::NEW_FOLDER),
        // No default key is handed out (#1412). The main entry point is Shift+Enter in the dialog,
        // and modifier + letter is permanently reserved for the incremental search (the inventory
        // of #1379).
        aliases: &["mkdir-move", "new-dir-with-selection"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_writable_and_list_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TOGGLE_REGISTERED_FOLDER,
        name: "register-folder",
        name_key: "cmd-register-folder",
        menu_key: Some("menu-register-folder"),
        glyph: Some(glyph::FAVORITE_FOLDER),
        aliases: &["bookmark", "favorite"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_SHOW_REGISTERED_FOLDER_DIALOG,
        name: "registered-folders",
        name_key: "cmd-show-registered-folders",
        menu_key: Some("menu-show-registered-folders"),
        glyph: Some(glyph::FAVORITE_LIST),
        aliases: &["bookmarks", "favorites"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // ===== Keyboard file operations (#878) =====
    // File operations to which the keyboard bindings
    // ([`keyboard::binding`](crate::presentation::keyboard::binding)) gave a Command ID.
    // `WM_COMMAND` is already wired (`FileOpsHandler`), so they are on the palette too. They are
    // not shown on the menu bar / toolbar (`menu_key` / `glyph` are None).
    Command {
        id: menu::IDM_FILE_NEW,
        name: "new-file",
        name_key: "cmd-file-new",
        menu_key: None,
        glyph: Some(glyph::NEW_FILE),
        aliases: &["touch"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_writable_real_dest,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_EDIT,
        name: "edit",
        name_key: "cmd-file-edit",
        menu_key: None,
        glyph: Some(glyph::EDIT),
        aliases: &["editor"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    // `I`: the Windows shell property sheet (separate from the attribute editing dialog of
    // [`IDM_FILE_PROPERTIES`]).
    Command {
        id: menu::IDM_FILE_INFO,
        name: "information",
        name_key: "cmd-file-info",
        menu_key: None,
        glyph: Some(glyph::INFORMATION),
        // The `properties` family is held here (#1528) — because this is the one that shows the
        // same thing as Explorer's "Properties". `shell-properties` is the command name from before
        // #1528, and is kept so that existing `[keybindings]` keep working as they are (`by_name`
        // looks at aliases too).
        aliases: &[
            "properties",
            "prop",
            "property",
            "shell-properties",
            "info",
            "details",
        ],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_DUPLICATE,
        name: "duplicate",
        name_key: "cmd-file-duplicate",
        menu_key: None,
        glyph: Some(glyph::DUPLICATE),
        // The duplicate destination is the same folder as the target, so whether the target is in a
        // writable place is directly the answer (#1328). A synthetic view such as search results
        // has no destination with a real entity, so it is rejected additionally (#2256).
        aliases: &["dup", "clone"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_duplicatable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_EXECUTE,
        name: "execute",
        name_key: "cmd-file-execute",
        menu_key: None,
        glyph: Some(glyph::EXECUTE),
        aliases: &["run", "exec", "launch"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: needs_target_or_parent_dir,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_VIEW,
        name: "view",
        name_key: "cmd-file-view",
        menu_key: None,
        glyph: Some(glyph::VIEWER),
        aliases: &["viewer"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::FileOps,
        // "Is a viewer registered" is not looked at here. The enabled condition is evaluated in the
        // assembly of `CommandContext`, which is a hot path that runs every time the menu is opened
        // and every time the selection changes, so a config read must not be mixed in (#1266). The
        // decision that none is registered is returned with a toast at run time.
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_COMPRESS,
        name: "compress",
        name_key: "cmd-file-compress",
        menu_key: None,
        glyph: Some(glyph::COMPRESS),
        aliases: &["zip", "archive"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_EXTRACT,
        name: "extract",
        name_key: "cmd-file-extract",
        menu_key: None,
        glyph: Some(glyph::EXTRACT),
        aliases: &["unzip", "decompress", "unpack"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_SPLIT,
        name: "split",
        name_key: "cmd-file-split",
        menu_key: Some("menu-file-split"),
        glyph: Some(glyph::SPLIT),
        aliases: &["divide"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_real_dest_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_JOIN,
        name: "join",
        name_key: "cmd-file-join",
        menu_key: Some("menu-file-join"),
        glyph: Some(glyph::JOIN),
        aliases: &["merge", "concat"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_real_dest_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_TIMESTAMP,
        name: "timestamp",
        name_key: "cmd-file-timestamp",
        menu_key: None,
        glyph: Some(glyph::TIMESTAMP),
        // Changing a timestamp is a write to the target itself (#1328).
        aliases: &["mtime", "date"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_writable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_FILE_UNBLOCK,
        name: "unblock",
        name_key: "cmd-file-unblock",
        menu_key: Some("menu-file-unblock"),
        glyph: Some(glyph::UNBLOCK),
        // Deleting the Zone.Identifier is a write to the target itself.
        aliases: &["zone", "motw", "remove-zone-id"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_writable_target,
        checked: None,
    },
    Command {
        id: menu::IDM_PIN_FOLDER,
        name: "pin-folder",
        name_key: "cmd-pin-folder",
        menu_key: None,
        glyph: Some(glyph::PIN),
        aliases: &["pin", "unpin"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        // The pin toggle of the current folder itself. Always enabled regardless of the selection.
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TRANSFER_REGISTERED_COPY,
        name: "copy-to-registered",
        name_key: "cmd-transfer-registered-copy",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &["transfer-copy"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TRANSFER_REGISTERED_MOVE,
        name: "move-to-registered",
        name_key: "cmd-transfer-registered-move",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &["transfer-move"],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_movable_source,
        checked: None,
    },
    // The tree menu of bookmarks (cascading destination menu, #1359). No default key is attached
    // (modifier + letter is permanently reserved). It is reached from the palette, from naming it
    // in `[keybindings]`, and from [Browse Tree…] of the bookmarks dialog.
    Command {
        id: menu::IDM_TRANSFER_CASCADE_COPY,
        name: "copy-to-folder-menu",
        name_key: "cmd-transfer-cascade-copy",
        menu_key: None,
        glyph: Some(glyph::COPY),
        aliases: &[],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_target,
        checked: None,
    },
    Command {
        id: menu::IDM_TRANSFER_CASCADE_MOVE,
        name: "move-to-folder-menu",
        name_key: "cmd-transfer-cascade-move",
        menu_key: None,
        glyph: Some(glyph::MOVE),
        aliases: &[],
        in_palette: true,
        scope: Scope::List,
        category: Category::FileOps,
        enabled: needs_movable_source,
        checked: None,
    },
    // ===== Keyboard only (display names for the shortcut list, #906) =====
    //
    // The group of commands that are in the binding table
    // ([`keyboard::binding`](crate::presentation::keyboard::binding)) but had not been registered
    // here. The key worked but the state was that **the display name could not be looked up from
    // the registry**, which left a hole where the shortcut list (#906) could not show a name. This
    // fulfills the "single source of display names" of #876.
    //
    // - `in_palette: false`: whether to list on the palette is a UX decision and is not needed to
    //   generate the list. If they newly appeared as candidates the existing filter results would
    //   change, so this Issue does not change the current state.
    // - `enabled: always`: they are shown on neither the menu bar nor the palette, so the predicate
    //   is not referenced. Making it context-dependent would only make [`apply_menu_enable`] count
    //   it as a scan target every time (even though it is a no-op for an id that is not in
    //   `hmenu`).
    // - Key notation: both the shortcut list and the tooltip are derived mechanically from the
    //   binding table. No hand-written notation is kept here (the purpose of this Issue, "do not
    //   diverge from the implementation").
    Command {
        id: menu::IDM_EDIT_RENAME_INLINE,
        name: "rename-inline",
        name_key: "cmd-edit-rename-inline",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_SELECT_TOGGLE,
        name: "select-toggle",
        name_key: "cmd-select-toggle",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::List,
        category: Category::Selection,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_SELECT_ALL_TOGGLE,
        name: "select-all-toggle",
        name_key: "cmd-select-all-toggle",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::List,
        category: Category::Selection,
        enabled: always,
        checked: None,
    },
    // Cursor jump to the first / last item (#1390). `Ctrl+Home`/`Ctrl+End` are not letters, so
    // they do not touch the reserved band of the incremental search. It is made `Scope::Any`
    // because the intercept lane on the binding side (`intercept_ctrl_in_view`) does not look at
    // the scope — if it were assigned only to `Scope::List`, even the tree's `Ctrl+End` (currently
    // passed through to the last node) would be intercepted and swallowed while unbound. The
    // handler side dispatches according to the focus (tree / list).
    Command {
        id: menu::IDM_CURSOR_FIRST,
        name: "cursor-first",
        name_key: "cmd-cursor-first",
        menu_key: None,
        glyph: None,
        aliases: &["top"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_CURSOR_LAST,
        name: "cursor-last",
        name_key: "cmd-cursor-last",
        menu_key: None,
        glyph: None,
        aliases: &["bottom"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EXTEND_TO_FIRST,
        name: "extend-to-first",
        name_key: "cmd-extend-to-first",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_EXTEND_TO_LAST,
        name: "extend-to-last",
        name_key: "cmd-extend-to-last",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_GOTO,
        name: "goto",
        name_key: "cmd-nav-goto",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NAV_ROOT,
        name: "go-root",
        name_key: "cmd-nav-root",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    Command {
        // The default key is `Ctrl+L` (#2587). The former `4` was removed in #1526, and since the
        // only ways to reach editing the address bar then became a mouse click and `Tab` cycling
        // (#1532), it was put on the palette too.
        id: menu::IDM_OMNIBAR_EDIT,
        name: "focus-address-bar",
        name_key: "cmd-omnibar-edit",
        menu_key: None,
        glyph: None,
        aliases: &["address-bar", "address"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // Pane split (#1496). It used to have no `menu_key` and `in_palette: false`, and its only
    // execution routes were the `1` / `2` keys and the checkbox of the settings dialog (the
    // [UI spec](layout.md) §1 stated that state). It is now put on the View menu and can be typed
    // from the palette too. The two items are exclusive radios, and the check is derived from the
    // single `dual_pane`.
    Command {
        id: menu::IDM_VIEW_SINGLE_PANE,
        name: "single-pane",
        name_key: "cmd-view-single-pane",
        menu_key: Some("menu-view-single-pane"),
        glyph: Some(glyph::SINGLE_PANE_VIEW),
        aliases: &["one-pane", "unsplit"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_single_pane),
    },
    Command {
        id: menu::IDM_VIEW_DUAL_PANE,
        name: "dual-pane",
        name_key: "cmd-view-dual-pane",
        menu_key: Some("menu-view-dual-pane"),
        glyph: Some(glyph::DUAL_PANE_VIEW),
        // `split` on its own is held by the file split (`cmd-file-split`).
        aliases: &["two-pane", "split-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_dual_pane),
    },
    Command {
        id: menu::IDM_TAB_NEW,
        name: "new-tab",
        name_key: "cmd-tab-new",
        menu_key: Some("menu-tab-new"),
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_CLOSE,
        name: "close-tab",
        name_key: "cmd-tab-close",
        menu_key: Some("menu-tab-close"),
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_PREV,
        name: "prev-tab",
        name_key: "cmd-tab-prev",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_NEXT,
        name: "next-tab",
        name_key: "cmd-tab-next",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // Open the folder at the cursor in a new tab (#1418). No default key is handed out — modifier
    // + letter is permanently reserved (incremental search), and the policy (#1379) is that the
    // remaining free keys are not handed out "because they are free" either. It is reached from the
    // palette and from user bindings.
    //
    // `enabled` stays at `needs_target` because of the "when in doubt, enable it" policy (see the
    // comment on the enabled-condition predicates). `CommandContext` does not hold whether the
    // target is a folder, so trying to narrow it strictly here would mean looking up the kind of
    // the target at every selection. If it is not a folder, the execution is only a no-op and does
    // no harm.
    Command {
        id: menu::IDM_TAB_OPEN_IN_NEW_TAB,
        name: "open-in-new-tab",
        name_key: "cmd-tab-open-in-new-tab",
        menu_key: None,
        glyph: Some(glyph::OPEN_IN_NEW_TAB),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: needs_target,
        checked: None,
    },
    // Extension of the tab operations (#1428). **None of them has a default key** — #2587 did not
    // hand any out (principle 1 of #2584 §4: only the frequently used ones). `Ctrl+1` to `Ctrl+3`
    // already switch the view mode through the modified fallback. Handing out only the free
    // `Ctrl+4` to `Ctrl+9` would make the numbers and the digits drift apart, so, following "do not
    // hand out a key even if it is free" of #1379, they are left to the palette and
    // `[keybindings]`.
    //
    // `enabled` is `always` for all of them. They are treated the same as the four existing tab
    // operations, and when there is no target (there is only one tab, or you are at the edge) the
    // execution side becomes a no-op. The tab count could be added to `CommandContext` to narrow
    // them strictly, but that would create the trap where the `0` of `Default` makes the candidates
    // vanish altogether (see the comment on `tree_visible`), and it also goes against the
    // registry's "when in doubt, enable it" policy.
    //
    // Only the two of move / duplicate (#1417), however, use `is_dual_pane` — because it is
    // obvious that neither can run in single-pane view. `dual_pane` is filled by the hot-path
    // `command_context` as well, so the palette lists them in dual-pane view (#3043; before that
    // it never did). The tab count of the source pane ("move refuses a source pane with only one
    // tab") is not held in `CommandContext` — the trap where the `0` of `Default` makes the
    // candidates vanish altogether applies here as well. This condition is not narrowed by
    // `enabled` and is explained by `toast-tab-move-last` on the execution side.
    Command {
        id: menu::IDM_TAB_DUPLICATE,
        name: "duplicate-tab",
        name_key: "cmd-tab-duplicate",
        menu_key: Some("menu-tab-duplicate"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_MOVE_TO_OTHER_PANE,
        name: "move-tab-to-other-pane",
        name_key: "cmd-tab-move-to-other-pane",
        menu_key: Some("menu-tab-move-to-other-pane"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: is_dual_pane,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_COPY_TO_OTHER_PANE,
        name: "copy-tab-to-other-pane",
        name_key: "cmd-tab-copy-to-other-pane",
        menu_key: Some("menu-tab-copy-to-other-pane"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: is_dual_pane,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_CLOSE_OTHERS,
        name: "close-other-tabs",
        name_key: "cmd-tab-close-others",
        menu_key: Some("menu-tab-close-others"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_CLOSE_LEFT,
        name: "close-left-tabs",
        name_key: "cmd-tab-close-left",
        menu_key: Some("menu-tab-close-left"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_CLOSE_RIGHT,
        name: "close-right-tabs",
        name_key: "cmd-tab-close-right",
        menu_key: Some("menu-tab-close-right"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // Reopen a closed tab (#1343). Like the 15 of #1428, it has no default key — the browser
    // convention `Ctrl+Shift+T` is reserved for starting the incremental search in the reverse
    // direction. It is reached from the palette and `[keybindings]`. `enabled` is `always` ("when
    // in doubt, enable it") — if the history is empty the execution side becomes a no-op.
    Command {
        id: menu::IDM_TAB_REOPEN_CLOSED,
        name: "reopen-closed-tab",
        name_key: "cmd-tab-reopen-closed",
        menu_key: Some("menu-tab-reopen-closed"),
        glyph: Some(glyph::REOPEN_CLOSED_TAB),
        aliases: &["undo-close-tab"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // Tab list (#1392). Opens the Omnibar's `Tabs` mode. The default key is `Ctrl+↓` (a pair with
    // `Alt+↓` of the history list. TC's `cm_SrcTabsList` = `Ctrl+Shift+A` is reserved for starting
    // the incremental search in the reverse direction). The arrows are in the pass-through set, so
    // they are intercepted only in the exact-match lane, and a plain `↓` stays the cursor movement
    // of the list. `enabled` is `always` — even with one tab there are rows if there is a record
    // of closed ones, and if there are none an empty list opens and you just return with Esc. It is
    // not put on the menu bar.
    Command {
        id: menu::IDM_TAB_LIST,
        name: "tab-list",
        name_key: "cmd-tab-list",
        menu_key: None,
        glyph: Some(glyph::TAB_LIST),
        aliases: &["tabs", "switch-tab"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_MOVE_LEFT,
        name: "move-tab-left",
        name_key: "cmd-tab-move-left",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_MOVE_RIGHT,
        name: "move-tab-right",
        name_key: "cmd-tab-move-right",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // The numbered selection is not listed on the palette (the same "keyboard only" class as the
    // four existing tab operations). Listing them would fill 9 rows of the palette candidates with
    // numbers, and if you can open the palette you can click the tab itself. They can be looked up
    // by name from `[keybindings]`, so the way to bind a key is not blocked.
    Command {
        id: menu::IDM_TAB_SELECT_1,
        name: "select-tab-1",
        name_key: "cmd-tab-select-1",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_2,
        name: "select-tab-2",
        name_key: "cmd-tab-select-2",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_3,
        name: "select-tab-3",
        name_key: "cmd-tab-select-3",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_4,
        name: "select-tab-4",
        name_key: "cmd-tab-select-4",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_5,
        name: "select-tab-5",
        name_key: "cmd-tab-select-5",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_6,
        name: "select-tab-6",
        name_key: "cmd-tab-select-6",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_7,
        name: "select-tab-7",
        name_key: "cmd-tab-select-7",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_8,
        name: "select-tab-8",
        name_key: "cmd-tab-select-8",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SELECT_LAST,
        name: "select-last-tab",
        name_key: "cmd-tab-select-last",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // Toggle the lock of the active tab (#1395). **It has no default key** — for the same reason as
    // the extension of the tab operations (#1428), #2587 did not hand one out either (principle 1
    // of #2584 §4), and it is left to the palette and `[keybindings]`. It has no `checked` because
    // not one `IDM_TAB_*` is on the menu bar (#1734), so the predicate has no reader
    // (`apply_menu_check`). The check display is looked up by the tab's right-click menu directly
    // from the lock of the **clicked tab** (`TabMenuEffect::is_checked`).
    Command {
        id: menu::IDM_TAB_TOGGLE_LOCK,
        name: "toggle-tab-lock",
        name_key: "cmd-tab-toggle-lock",
        menu_key: Some("menu-tab-toggle-lock"),
        glyph: Some(glyph::LOCK),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // Tab sets (#1396). It has no default key — for the same reason as the extension of the tab
    // operations, it is left to the palette and the tab's right-click menu. `menu_key` is looked up
    // only by the tab's right-click menu (it is not on the menu bar, the same policy as #1734).
    Command {
        id: menu::IDM_TAB_SET_SAVE,
        name: "tab-set-save",
        name_key: "cmd-tab-set-save",
        menu_key: Some("menu-tab-set-save"),
        glyph: Some(glyph::SAVE),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SET_OPEN,
        name: "tab-set-open",
        name_key: "cmd-tab-set-open",
        menu_key: Some("menu-tab-set-open"),
        glyph: Some(glyph::TAB_SET),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SET_APPEND,
        name: "tab-set-append",
        name_key: "cmd-tab-set-append",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TAB_SET_DELETE,
        name: "tab-set-delete",
        name_key: "cmd-tab-set-delete",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // Change the custom name of the active tab (#1437). It has no default key — for the same reason
    // as the extension of the tab operations, it is left to the palette and the tab's right-click
    // menu. It is executed via a modal post (`ShowModalDialog(ModalDialogKind::TabRename)`, #1940).
    Command {
        id: menu::IDM_TAB_RENAME,
        name: "tab-rename",
        name_key: "cmd-tab-rename",
        menu_key: Some("menu-tab-rename"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Tab,
        enabled: always,
        checked: None,
    },
    // Tree-focus versions (separate commands from the list's `I` / `A` / `T`).
    Command {
        id: menu::IDM_TREE_INFO,
        name: "folder-information",
        name_key: "cmd-tree-info",
        menu_key: None,
        glyph: None,
        // `folder-info` is the command name from before #1528 (kept so that existing
        // `[keybindings]` keep working).
        aliases: &["folder-info"],
        in_palette: false,
        scope: Scope::Tree,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TREE_ATTRIBUTES,
        name: "folder-attributes",
        name_key: "cmd-tree-attributes",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Tree,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_TREE_TIMESTAMP,
        name: "folder-timestamp",
        name_key: "cmd-tree-timestamp",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Tree,
        category: Category::FileOps,
        enabled: always,
        checked: None,
    },
    // ===== View =====
    Command {
        id: menu::IDM_VIEW_REFRESH,
        name: "refresh",
        name_key: "cmd-view-refresh",
        menu_key: Some("menu-view-refresh"),
        glyph: Some(glyph::REFRESH),
        aliases: &["reload"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_OMNIBAR_SEARCH,
        name: "search",
        name_key: "cmd-search",
        menu_key: None,
        glyph: Some(glyph::SEARCH),
        aliases: &["find", "grep"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Navigation,
        enabled: always,
        checked: None,
    },
    // Pausing automatic refresh (#1375). No default key is assigned — the policy is not to hand out
    // a key even if one is free (#1381), and a user who needs it can assign any chord in
    // `[keybindings]`.
    Command {
        id: menu::IDM_VIEW_AUTO_UPDATE,
        name: "toggle-auto-update",
        name_key: "cmd-view-auto-update",
        menu_key: Some("menu-view-auto-update"),
        glyph: Some(glyph::PAUSE),
        aliases: &["auto-update", "pause-watch"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // It is a state of the whole window, so it can always be toggled regardless of the
        // selection and the FS being shown.
        enabled: always,
        // It is checked **while paused**. As with the other toggles, it is aligned to "the default
        // is OFF, and it is checked when the state is set" (the opposite direction, checking
        // "Auto Update" = running, would always put a check in the default context and break the
        // invariant that `view_toggles_are_unchecked_by_default` protects).
        checked: Some(is_auto_update_paused),
    },
    // Continuous path sync (#1432). No default key is assigned — the policy is not to hand out a
    // key even if one is free (#1381), and a user who needs it can assign any chord in
    // `[keybindings]`.
    Command {
        id: menu::IDM_VIEW_NAV_SYNC,
        name: "toggle-nav-sync",
        name_key: "cmd-view-nav-sync",
        menu_key: Some("menu-view-nav-sync"),
        glyph: Some(glyph::TOGGLE_NAV_SYNC),
        aliases: &["nav-sync", "sync-lock", "navigation-lock"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // `always` is a decision, not a leftover. In single-pane view the execution side stops
        // with a warning toast that says why it cannot run, which explains more than a candidate
        // that silently disappears. `command_context` fills `dual_pane` since #3043, so gating on
        // `is_dual_pane` would now work — it is kept `always` for the explanation, not for the
        // old trap.
        enabled: always,
        checked: Some(is_nav_sync_on),
    },
    Command {
        id: menu::IDM_VIEW_TREE,
        name: "toggle-tree",
        name_key: "cmd-view-tree",
        menu_key: Some("menu-view-tree"),
        glyph: Some(glyph::TOGGLE_TREE),
        aliases: &["tree", "tree-view", "tree-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_tree_visible),
    },
    // The contents of the tree's margin (background) right-click menu (#1752). Both are operations
    // that do not depend on a place and take no node as the target.
    //
    // **They are put on the palette too.** If their only source were the margin menu, they would
    // become items that can never be opened when the tree is full of rows and there is no margin
    // (the same reason as what #1530 fixed, "a command not listed in the catalog cannot be given a
    // key either"). They are given no default key binding (the decision of #1379 — even if a key is
    // free, keys are handed out only to frequently used commands).
    Command {
        id: menu::IDM_TREE_REVEAL_CURRENT,
        name: "tree-reveal-current",
        name_key: "cmd-tree-reveal-current",
        menu_key: Some("menu-tree-reveal-current"),
        glyph: Some(glyph::REVEAL),
        // `reveal` cannot be used — `open-in-explorer` (open in Explorer = reveal in Explorer)
        // already holds it, and the word space is unique overall (#1355).
        aliases: &["reveal-current", "tree-sync"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // The effect cannot be seen unless the tree is shown (`sync_tree_with_current_path` does
        // nothing if there is no view), so it is enabled only while the tree is shown.
        enabled: is_tree_visible,
        checked: None,
    },
    Command {
        id: menu::IDM_TREE_COLLAPSE_ALL,
        name: "tree-collapse-all",
        name_key: "cmd-tree-collapse-all",
        menu_key: Some("menu-tree-collapse-all"),
        glyph: Some(glyph::COLLAPSE_ALL),
        aliases: &["collapse-all", "collapse"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: is_tree_visible,
        checked: None,
    },
    // Collapse leaving only the branch that leads to the current location (#1468). A composition of
    // "collapse everything" of `tree-collapse-all` and "open down to the current location" of
    // `tree-reveal-current`, so that after tidying up a bloated tree you do not have to reopen it
    // by hand. It is lined up in the margin menu too.
    Command {
        id: menu::IDM_TREE_COLLAPSE_OTHERS,
        name: "tree-collapse-others",
        name_key: "cmd-tree-collapse-others",
        menu_key: Some("menu-tree-collapse-others"),
        glyph: Some(glyph::COLLAPSE_OTHERS),
        // `collapse` / `collapse-all` are held by `tree-collapse-all` (the word space is unique
        // overall, #1355).
        aliases: &["collapse-others"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: is_tree_visible,
        checked: None,
    },
    // Enter the tree's filter input (#1447). The same entry point as `/` (the special tier) when
    // the tree has the focus, and it is made reachable from the margin menu and the command
    // palette too. It has no default key (`/` is a special tier outside the binding table, and as
    // per the policy of #1379 free keys are not handed out either).
    Command {
        id: menu::IDM_TREE_FILTER,
        name: "tree-filter",
        name_key: "cmd-tree-filter",
        menu_key: Some("menu-tree-filter"),
        glyph: Some(glyph::FILTER),
        aliases: &["filter-tree"],
        in_palette: true,
        scope: Scope::Tree,
        category: Category::View,
        enabled: is_tree_visible,
        checked: None,
    },
    // The lock of the tree selection (#1898). It is reached from the margin menu and the command
    // palette. It has no default key (as per the policy of #1379 free keys are not handed out
    // either).
    Command {
        id: menu::IDM_TREE_LOCK,
        name: "toggle-tree-lock",
        name_key: "cmd-tree-lock",
        menu_key: Some("menu-tree-lock"),
        glyph: Some(glyph::LOCK),
        aliases: &["tree-lock", "lock-tree"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: is_tree_visible,
        checked: Some(is_tree_locked),
    },
    Command {
        id: menu::IDM_VIEW_TOOLBAR,
        name: "toggle-toolbar",
        name_key: "cmd-view-toolbar",
        menu_key: Some("menu-view-toolbar"),
        glyph: None,
        // No default key is handed out (the inventory policy of #1379. Not handed out even if a key
        // is free). It can be bound by writing `toggle-toolbar` in `[keybindings]`.
        aliases: &["toolbar", "command-bar"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // It is a state of the whole window, so it can always be toggled regardless of the
        // selection and the FS being shown.
        enabled: always,
        checked: Some(is_toolbar_visible),
    },
    Command {
        id: menu::IDM_VIEW_FOLDER_BAR,
        name: "toggle-folder-bar",
        name_key: "cmd-view-folder-bar",
        menu_key: Some("menu-view-folder-bar"),
        glyph: None,
        // No default key is handed out. It can be bound by writing `toggle-folder-bar` in
        // `[keybindings]`.
        aliases: &["folder-bar", "bookmark-bar"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // It is a state of the whole window, so it can always be toggled regardless of the
        // selection and the FS being shown.
        enabled: always,
        checked: Some(is_folder_bar_visible),
    },
    Command {
        id: menu::IDM_VIEW_STATUS_BAR,
        name: "toggle-status-bar",
        name_key: "cmd-view-status-bar",
        menu_key: Some("menu-view-status-bar"),
        glyph: None,
        // `statusbar` is not added — `by_name` ignores separators when looking up, so it becomes
        // the same word as `status-bar`, and `aliases_are_globally_unique` fails it as a
        // collision.
        aliases: &["status-bar"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_status_bar_visible),
    },
    Command {
        id: menu::IDM_VIEW_GRID,
        name: "toggle-grid",
        name_key: "cmd-view-grid",
        menu_key: Some("menu-view-grid"),
        glyph: Some(glyph::GRID),
        aliases: &["grid", "thumbnails", "gallery"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // The view mode toggle (#535) is always enabled regardless of the selection and the item
        // count (it can be switched even in an empty folder).
        enabled: always,
        checked: Some(is_grid_view),
    },
    Command {
        id: menu::IDM_VIEW_ICON_SIZE_MEDIUM,
        name: "icon-size-medium",
        name_key: "cmd-view-icon-size-medium",
        menu_key: Some("menu-view-icon-size-medium"),
        glyph: None,
        aliases: &["medium-icons"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // The icon size tier (#883) is also always enabled regardless of the selection and the item
        // count, like the view mode toggle.
        enabled: always,
        // Only the current tier gets the check (riding on the route of #1266). The 3 items are
        // exclusive.
        checked: Some(is_icon_size_medium),
    },
    Command {
        id: menu::IDM_VIEW_ICON_SIZE_LARGE,
        name: "icon-size-large",
        name_key: "cmd-view-icon-size-large",
        menu_key: Some("menu-view-icon-size-large"),
        glyph: None,
        aliases: &["large-icons"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_icon_size_large),
    },
    Command {
        id: menu::IDM_VIEW_ICON_SIZE_EXTRA_LARGE,
        name: "icon-size-extra-large",
        name_key: "cmd-view-icon-size-extra-large",
        menu_key: Some("menu-view-icon-size-extra-large"),
        glyph: None,
        aliases: &["extra-large-icons", "huge-icons"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_icon_size_extra_large),
    },
    Command {
        id: menu::IDM_VIEW_SORT_NAME,
        name: "sort-by-name",
        name_key: "cmd-view-sort-name",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_name),
    },
    Command {
        id: menu::IDM_VIEW_SORT_SIZE,
        name: "sort-by-size",
        name_key: "cmd-view-sort-size",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_size),
    },
    Command {
        id: menu::IDM_VIEW_SORT_MODIFIED,
        name: "sort-by-modified",
        name_key: "cmd-view-sort-modified",
        menu_key: None,
        glyph: None,
        aliases: &["sort-by-date"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_modified),
    },
    Command {
        id: menu::IDM_VIEW_SORT_CREATED,
        name: "sort-by-created",
        name_key: "cmd-view-sort-created",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_created),
    },
    Command {
        id: menu::IDM_VIEW_SORT_TYPE,
        name: "sort-by-type",
        name_key: "cmd-view-sort-type",
        menu_key: None,
        glyph: None,
        aliases: &["sort-by-extension"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_type),
    },
    Command {
        id: menu::IDM_VIEW_SORT_DATE_TAKEN,
        name: "sort-by-date-taken",
        name_key: "cmd-view-sort-date-taken",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_date_taken),
    },
    Command {
        id: menu::IDM_VIEW_SORT_DIMENSIONS,
        name: "sort-by-dimensions",
        name_key: "cmd-view-sort-dimensions",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_dimensions),
    },
    Command {
        id: menu::IDM_VIEW_SORT_TITLE,
        name: "sort-by-title",
        name_key: "cmd-view-sort-title",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_title),
    },
    Command {
        id: menu::IDM_VIEW_SORT_ARTIST,
        name: "sort-by-artist",
        name_key: "cmd-view-sort-artist",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_artist),
    },
    Command {
        id: menu::IDM_VIEW_SORT_ALBUM,
        name: "sort-by-album",
        name_key: "cmd-view-sort-album",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_album),
    },
    Command {
        id: menu::IDM_VIEW_SORT_PAGES,
        name: "sort-by-pages",
        name_key: "cmd-view-sort-pages",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_pages),
    },
    Command {
        id: menu::IDM_VIEW_SORT_ASCENDING,
        name: "sort-ascending",
        name_key: "cmd-view-sort-ascending",
        menu_key: None,
        glyph: None,
        aliases: &["ascending"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_ascending),
    },
    Command {
        id: menu::IDM_VIEW_SORT_DESCENDING,
        name: "sort-descending",
        name_key: "cmd-view-sort-descending",
        menu_key: None,
        glyph: None,
        aliases: &["descending"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_descending),
    },
    Command {
        id: menu::IDM_VIEW_SORT_NEXT_ROLE,
        name: "sort-next-role",
        name_key: "cmd-view-sort-next-role",
        menu_key: None,
        glyph: None,
        aliases: &["next-sort"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_SORT_PREV_ROLE,
        name: "sort-prev-role",
        name_key: "cmd-view-sort-prev-role",
        menu_key: None,
        glyph: None,
        aliases: &["previous-sort"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_SORT_MENU,
        name: "sort-menu",
        name_key: "cmd-view-sort-menu",
        menu_key: Some("menu-view-sort-menu"),
        glyph: Some(glyph::SORT),
        aliases: &["sort"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_GROUP_MENU,
        name: "group-menu",
        name_key: "cmd-view-group-menu",
        menu_key: Some("menu-view-group-menu"),
        glyph: Some(glyph::GROUP),
        aliases: &["group"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_NAME,
        name: "sort-then-by-name",
        name_key: "cmd-view-sort-then-name",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_name),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_SIZE,
        name: "sort-then-by-size",
        name_key: "cmd-view-sort-then-size",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_size),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_MODIFIED,
        name: "sort-then-by-modified",
        name_key: "cmd-view-sort-then-modified",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_modified),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_CREATED,
        name: "sort-then-by-created",
        name_key: "cmd-view-sort-then-created",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_created),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_TYPE,
        name: "sort-then-by-type",
        name_key: "cmd-view-sort-then-type",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_type),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
        name: "sort-then-by-date-taken",
        name_key: "cmd-view-sort-then-date-taken",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_date_taken),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
        name: "sort-then-by-dimensions",
        name_key: "cmd-view-sort-then-dimensions",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_dimensions),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_TITLE,
        name: "sort-then-by-title",
        name_key: "cmd-view-sort-then-title",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_title),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_ARTIST,
        name: "sort-then-by-artist",
        name_key: "cmd-view-sort-then-artist",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_artist),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_ALBUM,
        name: "sort-then-by-album",
        name_key: "cmd-view-sort-then-album",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_album),
    },
    Command {
        id: menu::IDM_VIEW_SORT_THEN_PAGES,
        name: "sort-then-by-pages",
        name_key: "cmd-view-sort-then-pages",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_sort_then_pages),
    },
    Command {
        id: menu::IDM_VIEW_SORT_CLEAR_SECONDARY,
        name: "sort-clear-secondary",
        name_key: "cmd-view-sort-clear-secondary",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_GROUP_NONE,
        name: "group-none",
        name_key: "cmd-view-group-none",
        menu_key: None,
        glyph: None,
        aliases: &["ungroup", "no-group"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // The grouping criterion (#880) is also always enabled regardless of the selection and the
        // item count, like the view mode toggle.
        enabled: always,
        // Only the current criterion gets the check (riding on the route of #1266). The 6 items are
        // exclusive.
        checked: Some(is_group_none),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_NAME,
        name: "group-by-name",
        name_key: "cmd-view-group-name",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_name),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_TYPE,
        name: "group-by-type",
        name_key: "cmd-view-group-type",
        menu_key: None,
        glyph: None,
        aliases: &["group-by-extension"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_type),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_MODIFIED,
        name: "group-by-modified",
        name_key: "cmd-view-group-modified",
        menu_key: None,
        glyph: None,
        aliases: &["group-by-date"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_modified),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_CREATED,
        name: "group-by-created",
        name_key: "cmd-view-group-created",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_created),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_SIZE,
        name: "group-by-size",
        name_key: "cmd-view-group-size",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_size),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_DATE_TAKEN,
        name: "group-by-date-taken",
        name_key: "cmd-view-group-date-taken",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_date_taken),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_DIMENSIONS,
        name: "group-by-dimensions",
        name_key: "cmd-view-group-dimensions",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_dimensions),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_TITLE,
        name: "group-by-title",
        name_key: "cmd-view-group-title",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_title),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_ARTIST,
        name: "group-by-artist",
        name_key: "cmd-view-group-artist",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_artist),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_ALBUM,
        name: "group-by-album",
        name_key: "cmd-view-group-album",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_album),
    },
    Command {
        id: menu::IDM_VIEW_GROUP_PAGES,
        name: "group-by-pages",
        name_key: "cmd-view-group-pages",
        menu_key: None,
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_group_pages),
    },
    Command {
        id: menu::IDM_VIEW_SHOW_HIDDEN,
        name: "toggle-hidden",
        name_key: "cmd-view-show-hidden",
        menu_key: Some("menu-view-show-hidden"),
        glyph: Some(glyph::SHOW_HIDDEN),
        aliases: &["hidden", "dotfiles", "show-hidden"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // The hidden files toggle (#835) is also always enabled regardless of the state.
        enabled: always,
        checked: Some(is_show_hidden),
    },
    // The subfolder flattening toggle (#1424). No default key is assigned (the policy of not
    // handing out a key even if one is free, #1381. Any chord can be assigned in `[keybindings]`).
    // The enabled condition is `always` (aligned with `search` / `find-empty-folders`, so that it
    // can be pressed even on a base that cannot be searched, and when it cannot be run it is left
    // to the ordinary navigation error).
    Command {
        id: menu::IDM_VIEW_FLATTEN_SUBFOLDERS,
        name: "toggle-subfolders",
        name_key: "cmd-view-flatten-subfolders",
        menu_key: Some("menu-view-flatten-subfolders"),
        glyph: Some(glyph::TOGGLE_SUBFOLDERS),
        aliases: &["flatten", "subfolders", "unfold", "deep"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_flattened),
    },
    // Temporarily lifting the always-hidden patterns (#1457). No default key is assigned (the
    // policy of not handing out a key even if one is free, #1381. Any chord can be assigned in
    // `[keybindings]`).
    Command {
        id: menu::IDM_VIEW_SUSPEND_GLOBAL_HIDE,
        name: "toggle-global-hide",
        name_key: "cmd-view-suspend-global-hide",
        menu_key: Some("menu-view-suspend-global-hide"),
        glyph: Some(glyph::TOGGLE_GLOBAL_HIDE),
        aliases: &["show-everything", "suspend-global-hide"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        // It can be pressed even with no patterns set (the check only flips and it is harmless).
        // The decision is not made to read the config — `CommandContext` is a hot path evaluated
        // every time the selection moves (#1266).
        enabled: always,
        // It is checked **while lifted** (the same "default is OFF" direction as pausing automatic
        // refresh).
        checked: Some(is_global_hide_suspended),
    },
    // Instant filter presets (#1356). A built-in fixed candidate (Today / This week / This month /
    // 1 MB or larger …) is chosen from a popup and added to the filter input as a token. No default
    // key is assigned (the policy of not handing out a key even if one is free, #1381). Where there
    // is no list there is nothing to filter, so `needs_items`.
    Command {
        id: menu::IDM_FILTER_PRESET,
        name: "filter-preset",
        name_key: "cmd-filter-preset",
        menu_key: Some("menu-filter-preset"),
        glyph: Some(glyph::FILTER),
        aliases: &["quick-filter", "filter-by-preset"],
        in_palette: true,
        scope: Scope::List,
        category: Category::View,
        enabled: needs_items,
        checked: None,
    },
    // Holding the matching word of the instant filter (#1347). While it is held, the same matching
    // word is re-applied at every rebuild even when moving to another folder. Even when nothing is
    // held, pressing it opens the input and gives the same state as `/` (the ON side of the toggle
    // is the operation of "move the current matching word into the held one", so it may always be
    // enabled). No default key is assigned (the policy of not handing out a key even if one is
    // free, #1381).
    Command {
        id: menu::IDM_FILTER_HOLD,
        name: "toggle-held-filter",
        name_key: "cmd-toggle-held-filter",
        menu_key: Some("menu-toggle-held-filter"),
        glyph: Some(glyph::TOGGLE_HELD_FILTER),
        aliases: &["hold-filter", "pin-filter", "sticky-filter"],
        in_palette: true,
        scope: Scope::List,
        category: Category::View,
        enabled: always,
        checked: Some(is_filter_held),
    },
    // The setting toggle for whether the held filter is also applied to operations (#2229). It
    // flips and saves the config `[filter] held_scopes_operations` (default off, opt-in). No
    // default key is assigned (the policy of not handing out a key even if one is free, #1381).
    Command {
        id: menu::IDM_FILTER_HOLD_SCOPE,
        name: "toggle-held-filter-scope",
        name_key: "cmd-toggle-held-filter-scope",
        menu_key: Some("menu-toggle-held-filter-scope"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::List,
        category: Category::View,
        enabled: always,
        checked: Some(is_held_filter_scoped),
    },
    Command {
        id: menu::IDM_VIEW_PREVIEW,
        name: "toggle-preview",
        name_key: "cmd-view-preview",
        menu_key: Some("menu-view-preview"),
        glyph: Some(glyph::PREVIEW),
        aliases: &["preview", "peek"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_preview_visible),
    },
    // The details pane (#1507). Opens and closes the same right dock as the preview pane, with the
    // Details tab. No default key is handed out (the policy of not handing out a key even if one
    // is free, #1381).
    Command {
        id: menu::IDM_VIEW_INFO_PANE,
        name: "toggle-info-pane",
        name_key: "cmd-view-info-pane",
        menu_key: Some("menu-view-info-pane"),
        glyph: Some(glyph::TOGGLE_INFO_PANE),
        aliases: &["info-pane", "details-pane"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_info_pane_visible),
    },
    // The floating preview (#1443). Moves the side pane to a separate window. No default key is
    // handed out (the policy of not handing out a key even if one is free, #1381).
    Command {
        id: menu::IDM_VIEW_PREVIEW_WINDOW,
        name: "toggle-preview-window",
        name_key: "cmd-view-preview-window",
        menu_key: Some("menu-view-preview-window"),
        glyph: Some(glyph::TOGGLE_PREVIEW_WINDOW),
        aliases: &["preview-window", "float-preview"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_preview_floating),
    },
    Command {
        id: menu::IDM_VIEW_PREVIEW_WINDOW_TOPMOST,
        name: "toggle-preview-window-topmost",
        name_key: "cmd-view-preview-window-topmost",
        menu_key: Some("menu-view-preview-window-topmost"),
        glyph: None,
        aliases: &["preview-topmost"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: Some(is_preview_window_topmost),
    },
    // Swap the side pane's tab between [Details | Preview] (#2611). F3 and `toggle-info-pane`
    // close the pane when pressed on the tab being shown, so this is the entry point that switches
    // only the tab without closing. No default key is handed out (principle 1 of #1379). While the
    // pane is closed there is nothing decided to open, so it is disabled.
    Command {
        id: menu::IDM_VIEW_SWITCH_SIDE_PANE_TAB,
        name: "switch-side-pane-tab",
        name_key: "cmd-view-switch-side-pane-tab",
        menu_key: None,
        glyph: None,
        aliases: &["switch-pane-tab"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: is_side_pane_open,
        checked: None,
    },
    // Specifying the character encoding of the preview (#1361). All that opens here is a popup, so
    // it is always enabled, and "no text is being shown" is returned with a toast by the
    // controller side (treated the same as #867. If "is text being shown now" went into the
    // enabled condition, `CommandContext` would carry the internal state of the preview and bring
    // it into the evaluation done at every selection move).
    Command {
        id: menu::IDM_PREVIEW_ENCODING,
        name: "preview-encoding",
        name_key: "cmd-preview-encoding",
        menu_key: Some("menu-preview-encoding"),
        glyph: None,
        // `charset` is a word for character encodings in general, but no other command deals with
        // them, so it does not conflict.
        aliases: &["charset", "codepage"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // Load the rest of the preview body (#2002). "No text is being shown" and "it has not been cut
    // off any more" are returned with a toast by the controller side (treated the same as #1361) —
    // putting them into the enabled condition would make `CommandContext` carry the internal state
    // of the preview (the decoding source and the cut-off flag).
    Command {
        id: menu::IDM_PREVIEW_LOAD_FULL,
        name: "preview-load-full",
        name_key: "cmd-preview-load-full",
        menu_key: Some("menu-preview-load-full"),
        glyph: None,
        aliases: &["load-full-text", "preview-full"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // Load a file that was stopped by the exclude pattern (#1471). "It was not stopped" is
    // returned with a toast by the controller side (the same division as #2002). It is not put on
    // the menu bar — the permanent entry points are the preview's right-click menu and the command
    // palette. No default key is handed out either.
    Command {
        id: menu::IDM_PREVIEW_LOAD_EXCLUDED,
        name: "preview-load-excluded",
        name_key: "cmd-preview-load-excluded",
        menu_key: Some("menu-preview-load-excluded"),
        glyph: None,
        aliases: &["preview-load", "load-preview"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // Image preview operations (#1488). The enabled condition is always true — "no image is being
    // shown" and "the pane is closed" are returned with a toast by the controller side (the same
    // division as #1361 and #2002). Putting them into the enabled condition would make
    // `CommandContext` carry the internal state of the preview (the kind of content currently
    // shown) and bring it into the evaluation done at every selection move. They are not put on
    // the menu bar (they are not added to `MENU_TREE` of `menu.rs`) — the permanent entry points
    // are the preview's right-click menu and the command palette. Lining up the 7 under "View"
    // would multiply the number of existing items by 1.3.
    Command {
        id: menu::IDM_PREVIEW_ROTATE_LEFT,
        name: "preview-rotate-left",
        name_key: "cmd-preview-rotate-left",
        menu_key: Some("menu-preview-rotate-left"),
        glyph: None,
        aliases: &["rotate-left", "preview-rotate-ccw"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_ROTATE_RIGHT,
        name: "preview-rotate-right",
        name_key: "cmd-preview-rotate-right",
        menu_key: Some("menu-preview-rotate-right"),
        glyph: None,
        aliases: &["rotate-right", "preview-rotate-cw"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_FLIP_HORIZONTAL,
        name: "preview-flip-horizontal",
        name_key: "cmd-preview-flip-horizontal",
        menu_key: Some("menu-preview-flip-horizontal"),
        glyph: None,
        aliases: &["flip-horizontal", "flip-h"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_FLIP_VERTICAL,
        name: "preview-flip-vertical",
        name_key: "cmd-preview-flip-vertical",
        menu_key: Some("menu-preview-flip-vertical"),
        glyph: None,
        aliases: &["flip-vertical", "flip-v"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_ZOOM_ACTUAL,
        name: "preview-actual-size",
        name_key: "cmd-preview-zoom-actual",
        menu_key: Some("menu-preview-zoom-actual"),
        glyph: None,
        aliases: &["actual-size", "zoom-100"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_ZOOM_FIT,
        name: "preview-fit",
        name_key: "cmd-preview-zoom-fit",
        menu_key: Some("menu-preview-zoom-fit"),
        glyph: None,
        aliases: &["fit-to-window", "zoom-fit"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_COPY_IMAGE,
        name: "preview-copy-image",
        name_key: "cmd-preview-copy-image",
        menu_key: Some("menu-preview-copy-image"),
        glyph: None,
        aliases: &["copy-image"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_COPY_TEXT,
        name: "preview-copy-text",
        name_key: "cmd-preview-copy-text",
        menu_key: Some("menu-preview-copy-text"),
        glyph: None,
        // Having no default key is the same as `preview-copy-image` (no default key is handed out).
        // `Ctrl+C` is not a binding but fixed handling of the lane, so it does not appear in the
        // tooltip notation either.
        aliases: &["copy-text", "copy-selection"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // Advancing the preview (#1408). What it actually does is move the cursor of the list, and the
    // preview switches by following the cursor. `enabled: always` is so as not to bring the
    // internal state of whether the preview is shown or hidden into `CommandContext` (the same
    // division as the other `IDM_PREVIEW_*`). When it is hidden, or when the end is reached, the
    // controller side returns a toast. It has no default key because of the policy of not handing
    // out a key by default even if one is free (the permanent entry points are the command palette
    // and the preview's right-click menu).
    Command {
        id: menu::IDM_PREVIEW_NEXT,
        name: "preview-next",
        name_key: "cmd-preview-next",
        menu_key: Some("menu-preview-next"),
        glyph: None,
        aliases: &["next-file", "preview-advance"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_PREVIEW_PREV,
        name: "preview-prev",
        name_key: "cmd-preview-prev",
        menu_key: Some("menu-preview-prev"),
        glyph: None,
        aliases: &["prev-file", "previous-file"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // The preview slideshow (#2015). What it actually does is have the main window's timer invoke
    // the same advance as `IDM_PREVIEW_NEXT` at regular intervals, and it holds no rule of
    // advancing itself. `enabled: always` and having no default key are for the same reasons as
    // the two advance commands (`preview-next` / `preview-prev`) (not bringing the internal state
    // into `CommandContext`, and not handing out a key by default even if one is free).
    Command {
        id: menu::IDM_PREVIEW_SLIDESHOW,
        name: "preview-slideshow",
        name_key: "cmd-preview-slideshow",
        menu_key: Some("menu-preview-slideshow"),
        glyph: None,
        aliases: &["slideshow", "preview-slideshow-toggle"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // Specifying the file name encoding of an archive (#1502). As on the preview side (#1361), all
    // that opens here is a popup, so it is always enabled, and "there is no target archive" and
    // "that format does not use a code page" are returned with a toast by the controller side.
    // Putting them into the enabled condition would make `CommandContext` carry the provider
    // resolution of the selected items and bring it into the evaluation done at every selection
    // move.
    Command {
        id: menu::IDM_ARCHIVE_ENCODING,
        name: "archive-encoding",
        name_key: "cmd-archive-encoding",
        menu_key: Some("menu-archive-encoding"),
        glyph: None,
        // `codepage` is already held by `preview-encoding`, so it is not repeated (aliases are
        // unique).
        aliases: &["zip-encoding", "archive-charset"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // The user explicitly deposits the password of an archive (#2177). As with the encoding
    // (#1502), all that opens here is a dialog, so it is always enabled, and "there is no target
    // archive" and "that format does not accept a key" are returned with a toast by the controller
    // side. Putting them into the enabled condition would make `CommandContext` carry the provider
    // resolution of the selected items and bring it into the evaluation done at every selection
    // move.
    Command {
        id: menu::IDM_ARCHIVE_PASSWORD,
        name: "archive-password",
        name_key: "cmd-archive-password",
        menu_key: Some("menu-archive-password"),
        glyph: None,
        aliases: &["archive-key", "zip-password"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_VIEW_APPLY_VIEWPROPS,
        name: "apply-view-props",
        // Menu only (it has no `cmd-*` key). `name_key` is not referenced here.
        name_key: "menu-view-apply-viewprops",
        menu_key: Some("menu-view-apply-viewprops"),
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // Discarding the per-folder view settings (#1492). Unlike the bulk apply above, it is put on
    // the palette too — an operation that is infrequent and whose menu position nobody remembers
    // needs an entry point that can be looked up by name (the bulk apply rewrites a whole subtree,
    // so it is not placed where it would be found and run immediately).
    //
    // The enabled condition is `always`. "Does this folder have an individual setting" is a config
    // read, so it cannot go into `CommandContext` (#1266), which is evaluated every time the
    // selection moves. That there was none is returned with a toast at run time (treated the same
    // as `preview-encoding` / `archive-encoding`).
    Command {
        id: menu::IDM_VIEW_RESET_VIEWPROPS,
        name: "reset-view-props",
        name_key: "cmd-view-reset-props",
        menu_key: Some("menu-view-reset-props"),
        glyph: None,
        aliases: &["reset-view", "default-view"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::View,
        enabled: always,
        checked: None,
    },
    // ===== Settings / help =====
    Command {
        id: menu::IDM_SETTINGS_OPEN,
        name: "settings",
        name_key: "cmd-settings-open",
        menu_key: Some("menu-settings-open"),
        glyph: Some(glyph::SETTINGS),
        aliases: &["config", "preferences", "options"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // Export / import of the whole settings (#1504). No default key is handed out — an operation
    // that replaces the settings wholesale must not be one that can run by a mistaken press (it can
    // still be assigned explicitly in `[keybindings]`).
    Command {
        id: menu::IDM_SETTINGS_EXPORT,
        name: "settings-export",
        name_key: "cmd-settings-export",
        menu_key: Some("menu-settings-export"),
        glyph: None,
        aliases: &["export-settings", "backup-settings"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_SETTINGS_IMPORT,
        name: "settings-import",
        name_key: "cmd-settings-import",
        menu_key: Some("menu-settings-import"),
        glyph: None,
        aliases: &["import-settings", "restore-settings"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_HELP_ABOUT,
        name: "about",
        // Menu only (it has no `cmd-*` key).
        name_key: "menu-help-about",
        menu_key: Some("menu-help-about"),
        glyph: None,
        aliases: &[],
        in_palette: false,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // The keyboard shortcut list (#906). The default key is `F1` (defined on the binding table
    // side).
    Command {
        id: menu::IDM_HELP_SHORTCUTS,
        name: "shortcuts",
        name_key: "cmd-shortcuts-help",
        menu_key: Some("menu-help-shortcuts"),
        glyph: Some(glyph::SHORTCUTS),
        aliases: &["keys", "keyboard", "cheatsheet", "help"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // The notification history list (#1411). Look back later at toasts that were dismissed
    // automatically. It has no default key (started from the menu and the command palette. It can
    // be assigned freely in `[keybindings]`).
    Command {
        id: menu::IDM_TOOLS_NOTIFICATIONS,
        name: "notifications",
        name_key: "cmd-notifications",
        menu_key: Some("menu-notifications"),
        glyph: Some(glyph::NOTIFICATIONS),
        aliases: &["notification-history", "toasts"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // The operation log (#1449). Search and export the record of file operations that survives
    // restarts. It has no default key (started from the menu and the command palette. It can be
    // assigned freely in `[keybindings]`).
    Command {
        id: menu::IDM_TOOLS_OPERATION_LOG,
        name: "operation-log",
        name_key: "cmd-operation-log",
        menu_key: Some("menu-operation-log"),
        glyph: Some(glyph::LOG),
        aliases: &["file-log", "operation-history"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // The job list (#2019). The queue waiting in the Exclusive lane is not visible from the UI, so
    // running and waiting jobs are lined up so that they can be stopped individually. It has no
    // default key (started from the menu and the command palette. It can be assigned freely in
    // `[keybindings]`).
    Command {
        id: menu::IDM_TOOLS_JOB_LIST,
        name: "jobs",
        name_key: "cmd-job-list",
        menu_key: Some("menu-job-list"),
        glyph: Some(glyph::JOBS),
        aliases: &["job-list", "queue", "tasks"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // Move the window to the center of the primary monitor (#1419). A manual way to recover when
    // the monitor configuration changed and the window was lost. It has no default key (it can be
    // assigned in `[keybindings]`).
    Command {
        id: menu::IDM_WINDOW_CENTER,
        name: "center-window",
        name_key: "cmd-window-center",
        menu_key: None,
        glyph: None,
        aliases: &["center", "recenter"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    // ===== Network / cloud (first alias = an informative representative word that is not in the
    // display name) =====
    Command {
        id: menu::IDM_NET_SMB_CONNECT,
        name: "smb-connect",
        name_key: "cmd-smb-connect",
        menu_key: Some("menu-smb-connect"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_SMB_CONNECTIONS,
        name: "smb-connections",
        name_key: "cmd-smb-connections",
        menu_key: Some("menu-smb-connections"),
        glyph: Some(glyph::NETWORK),
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_SFTP_CONNECT,
        name: "sftp-connect",
        name_key: "cmd-sftp-connect",
        menu_key: Some("menu-sftp-connect"),
        glyph: None,
        aliases: &["ssh"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_FTP_CONNECT,
        name: "ftp-connect",
        name_key: "cmd-ftp-connect",
        menu_key: Some("menu-ftp-connect"),
        glyph: None,
        aliases: &["ftps"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_WEBDAV_CONNECT,
        name: "webdav-connect",
        name_key: "cmd-webdav-connect",
        menu_key: Some("menu-webdav-connect"),
        glyph: None,
        aliases: &["davs", "nextcloud", "owncloud", "nas"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_S3_CONNECT,
        name: "s3-connect",
        name_key: "cmd-s3-connect",
        menu_key: Some("menu-s3-connect"),
        glyph: None,
        aliases: &["aws", "amazon", "minio", "wasabi", "r2", "bucket"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_SEAFILE_CONNECT,
        name: "seafile-connect",
        name_key: "cmd-seafile-connect",
        menu_key: Some("menu-seafile-connect"),
        glyph: None,
        aliases: &["seafile", "seahub"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_MEGA_CONNECT,
        name: "mega-connect",
        name_key: "cmd-mega-connect",
        menu_key: Some("menu-mega-connect"),
        glyph: None,
        aliases: &["mega"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        // #1329: connection management for SFTP / FTP / WebDAV / S3. `connections` is taken as the
        // representative word because until now only the management of SMB and the cloud came up
        // for this word, and there was no way to reach the saved connections of the connection
        // file systems.
        id: menu::IDM_NET_CONNECTIONS,
        name: "connection-manage",
        name_key: "cmd-connection-manage",
        menu_key: Some("menu-connection-manage"),
        glyph: Some(glyph::CONNECTIONS),
        aliases: &["connections", "disconnect"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_M365_LOGIN,
        name: "m365-login",
        name_key: "cmd-m365-login",
        menu_key: Some("menu-microsoft365-login"),
        glyph: None,
        aliases: &["microsoft-login", "office-login"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_M365_LOGOUT,
        name: "m365-logout",
        name_key: "cmd-m365-logout",
        menu_key: Some("menu-microsoft365-logout"),
        glyph: None,
        aliases: &["microsoft-logout", "office-logout"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_ODP_LOGIN,
        name: "onedrive-login",
        name_key: "cmd-onedrive-login",
        menu_key: Some("menu-onedrive-personal-login"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_ODP_LOGOUT,
        name: "onedrive-logout",
        name_key: "cmd-onedrive-logout",
        menu_key: Some("menu-onedrive-personal-logout"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_GD_LOGIN,
        name: "google-drive-login",
        name_key: "cmd-google-drive-login",
        menu_key: Some("menu-google-drive-login"),
        glyph: None,
        aliases: &["gdrive-login"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_GD_LOGOUT,
        name: "google-drive-logout",
        name_key: "cmd-google-drive-logout",
        menu_key: Some("menu-google-drive-logout"),
        glyph: None,
        aliases: &["gdrive-logout"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_DROPBOX_LOGIN,
        name: "dropbox-login",
        name_key: "cmd-dropbox-login",
        menu_key: Some("menu-dropbox-login"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_DROPBOX_LOGOUT,
        name: "dropbox-logout",
        name_key: "cmd-dropbox-logout",
        menu_key: Some("menu-dropbox-logout"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_BOX_LOGIN,
        name: "box-login",
        name_key: "cmd-box-login",
        menu_key: Some("menu-box-login"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_BOX_LOGOUT,
        name: "box-logout",
        name_key: "cmd-box-logout",
        menu_key: Some("menu-box-logout"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_PCLOUD_LOGIN,
        name: "pcloud-login",
        name_key: "cmd-pcloud-login",
        menu_key: Some("menu-pcloud-login"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_NET_PCLOUD_LOGOUT,
        name: "pcloud-logout",
        name_key: "cmd-pcloud-logout",
        menu_key: Some("menu-pcloud-logout"),
        glyph: None,
        aliases: &[],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
    Command {
        id: menu::IDM_CLOUD_MANAGE,
        name: "cloud-manage",
        name_key: "cmd-cloud-manage",
        menu_key: Some("menu-cloud-manage"),
        glyph: Some(glyph::CLOUD),
        aliases: &["cloud-connections", "cloud-accounts"],
        in_palette: true,
        scope: Scope::Any,
        category: Category::Misc,
        enabled: always,
        checked: None,
    },
];

/// Looks up the command definition of `id`.
pub fn by_id(id: usize) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

/// Whether the command `id` can run in the context `ctx`. An unknown id is let through (enabled)
/// (a no-op when pressed is safer than a button that is dead because the decision was missed).
pub fn enabled(id: usize, ctx: &CommandContext) -> bool {
    by_id(id).is_none_or(|c| (c.enabled)(ctx))
}

/// The display name of the command `id`. If there is a shortcut, it is appended tab-separated for
/// the menu (a Win32 menu draws what follows `\t` as a right-aligned accelerator notation). For
/// the "…" overflow menu of the toolbar. The key notation is derived from the effective binding
/// table ([`shortcut_label`]).
///
/// The key is decided at run time, so it is resolved with
/// [`tr`](crate::infrastructure::i18n::tr) rather than `fl!`, which requires a literal.
pub fn display_name(id: usize) -> String {
    use crate::infrastructure::i18n::tr;

    let Some(c) = by_id(id) else {
        return String::new();
    };
    let name = tr(c.name_key);
    match shortcut_label(id) {
        Some(keys) => format!("{name}\t{keys}"),
        None => name,
    }
}

/// Keys (id, chord) that are not in the binding table ([`binding::Binding`]) but actually work.
///
/// `Backspace` is a reserved key (`parse::is_reserved`) and is not in the binding table, but the
/// `ILVN_BACKSPACE` notification of the list view is handled by `listview_notify_handler` as a
/// move to the parent folder, i.e. it actually works. If it were dropped from the notation, the
/// key would vanish from the tooltip of the go-up button.
const KEYS_OUTSIDE_TABLE: &[(usize, Chord)] = &[(
    menu::IDM_NAV_UP,
    Chord {
        key: VK_BACK.0,
        ctrl: false,
        shift: false,
        alt: false,
    },
)];

/// Derives the shortcut notation of the command `id` from the effective binding table (#2372).
///
/// Re-binding (`[keybindings]`), unbinding and collisions with the modifier that starts the
/// incremental search are already reflected in the effective table, so unlike a hand-written
/// notation it does not drift. `None` when nothing is bound.
pub fn shortcut_label(id: usize) -> Option<String> {
    shortcut_label_in(&binding::effective(), id)
}

/// The body of [`shortcut_label`] (a pure function that takes the effective table as an
/// argument).
///
/// It writes the bindings of `id` in `table` in table order (regardless of scope), and then adds
/// [`KEYS_OUTSIDE_TABLE`]. Duplicates are removed first-wins, and they are joined with
/// [`parse::KEY_SEPARATOR`].
///
/// It does not narrow by scope and adds no note, to match the treatment of the hand-written
/// notation before the replacement (which showed `Properties (A)`, List only, without a note).
/// In which context a key works is shown, with notes, by the shortcut list (F1).
///
/// [`parse::KEY_SEPARATOR`]: crate::presentation::keyboard::binding::parse::KEY_SEPARATOR
fn shortcut_label_in(table: &[binding::Binding], id: usize) -> Option<String> {
    use crate::presentation::keyboard::binding::parse;

    let from_table = table
        .iter()
        .filter(|b| b.command == id)
        .map(|b| parse::display_sequence(b.chord, b.then));
    let outside = KEYS_OUTSIDE_TABLE
        .iter()
        .filter(|&&(i, _)| i == id)
        .map(|&(_, chord)| parse::display_chord(chord));
    let mut labels: Vec<String> = Vec::new();
    for label in from_table.chain(outside) {
        if !labels.contains(&label) {
            labels.push(label);
        }
    }
    (!labels.is_empty()).then(|| labels.join(parse::KEY_SEPARATOR))
}

/// Reflects the enabled / disabled state of the commands in the current context onto the menu bar
/// popup `hmenu` (#876). Called from `WM_INITMENUPOPUP`.
///
/// It touches only the **context-dependent commands that can be disabled in an empty context**
/// (copy / move / delete / rename / select all / new folder, etc.). The state of always-enabled
/// commands is not touched, out of respect for the decisions of other components.
/// `EnableMenuItem` on an id that is not in `hmenu` is a no-op, so only the items contained in the
/// opened submenu are actually updated.
pub fn apply_menu_enable(hmenu: HMENU, ctx: &CommandContext) {
    for c in COMMANDS {
        // If it is enabled even in an empty context, it is context-independent. Its state is not
        // touched.
        if (c.enabled)(&CommandContext::default()) {
            continue;
        }
        let flag = if (c.enabled)(ctx) {
            MF_ENABLED
        } else {
            MF_GRAYED
        };
        unsafe {
            let _ = EnableMenuItem(hmenu, c.id as u32, MENU_ITEM_FLAGS(MF_BYCOMMAND.0 | flag.0));
        }
    }
}

/// Reflects the current state of the toggle commands as check marks onto the menu bar popup
/// `hmenu` (#1266). Like [`apply_menu_enable`], it is called from `WM_INITMENUPOPUP`.
///
/// It touches only commands that have [`Command::checked`]. The state changes per pane / tab /
/// folder, so **it is re-applied from the current value every time the menu is opened** (if it
/// were updated at execution time, it would be left behind by a switch and drift from the real
/// state). `CheckMenuItem` on an id that is not in `hmenu` is a no-op that returns `-1`, so only
/// the items contained in the opened submenu are actually updated.
pub fn apply_menu_check(hmenu: HMENU, ctx: &CommandContext) {
    for c in COMMANDS {
        let Some(checked) = c.checked else {
            continue;
        };
        let flag = if checked(ctx) {
            MF_CHECKED
        } else {
            MF_UNCHECKED
        };
        unsafe {
            CheckMenuItem(hmenu, c.id as u32, MF_BYCOMMAND.0 | flag.0);
        }
    }
}

// ===== Fuzzy matching of the command palette (#42) =====

/// The fuzzy matching score. The larger, the better the match. `None` for a non-match.
///
/// The priority is "prefix match > substring match > subsequence (fuzzy)". Within the same kind,
/// a shorter target / an earlier match position is rated higher. An empty query matches
/// everything (`Some(0)`). Case is ignored.
pub fn fuzzy_score(query: &str, target: &str) -> Option<i32> {
    let q = query.to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let t = target.to_lowercase();
    let t_len = t.chars().count() as i32;

    if t.starts_with(&q) {
        // Prefix match: highest priority. The shorter the target, the higher.
        return Some(3000 - t_len);
    }
    if let Some(byte_pos) = t.find(&q) {
        // Substring match: the earlier the match position / the shorter the target, the higher.
        let char_pos = t[..byte_pos].chars().count() as i32;
        return Some(2000 - char_pos - t_len);
    }
    if is_subsequence(&q, &t) {
        // Subsequence (fuzzy): the shorter the target, the higher.
        return Some(1000 - t_len);
    }
    None
}

/// The exact-match score of a command name. Higher than any band of [`fuzzy_score`] (prefix match
/// 3000 / substring match 2000 / subsequence 1000).
const SCORE_EXACT_NAME: i32 = 6000;
/// The exact-match score of an alias. Lower than the exact match of a command name, but higher
/// than any other match.
///
/// These two tiers stop #1325 from recurring (typing `duplicate` put "Find duplicate files" at the
/// top, so "Duplicate" could not be run). The word space is unique
/// (`aliases_are_globally_unique`), so once something matches exactly, the candidate is settled to
/// one.
const SCORE_EXACT_ALIAS: i32 = 5000;

/// The word form of command names and aliases. Only lowercase ASCII / digits separated by hyphens
/// are allowed (`^[a-z0-9]+(-[a-z0-9]+)*$`).
///
/// If words with spaces (formerly `"delete permanently"`) and run-together words (`newfolder`)
/// are mixed in, the convention stops being something "you can tell by reading", and every
/// addition adds more variation.
///
/// Built-in commands are checked by `command_names_are_well_formed`, and the aliases of
/// user-defined commands (#1344) by [`user_entries::resolve`], with **this same function** — with
/// two conventions there would be "words that the settings dialog lets through but that do not
/// stand on the same ground as the built-ins".
pub fn is_well_formed_word(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && !word.ends_with('-')
        && !word.contains("--")
        && word
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Normalization for matching. Lowercases and drops the word separators (`-` / `_`).
///
/// Command names are held hyphen-separated like `copy-path`, but users sometimes type them run
/// together as `copypath`. If both are folded into the same word here, either can be treated as an
/// exact match. `_` is dropped too because the `[keybindings]` of `config.toml` was written in
/// snake_case before #1355 (so that `delete_permanent` can be looked up as `delete-permanent`).
///
/// Treating command names as identical must follow the **same rule** in the palette and in the
/// settings file (if only one side were strict, a spelling accepted by the palette would become an
/// "unknown command name" in the settings file). That is why
/// [`binding::command_for_name`](crate::presentation::keyboard::binding::command_for_name), which
/// looks up old command names, uses it too.
pub fn normalize_word(s: &str) -> String {
    s.to_lowercase().replace(['-', '_'], "")
}

/// Looks up a command definition from a command name / alias. Separators (`-` / `_`) and case are
/// ignored.
///
/// Used by the `[keybindings]` of `config.toml` (#41) to resolve the command name the user wrote.
/// It is the single entry point so that key bindings and the palette do not get separate names
/// (#1355).
///
/// **It looks at aliases too** (#1528). The exact match of the palette ([`best_score`]) and the
/// acceptance of user-defined commands ([`user_entries`] also holds the built-ins' aliases as
/// reserved words and rejects a user command with the same spelling) have always worked in a word
/// space that includes aliases, and if only `[keybindings]` looked at names, there would be "words
/// that are reserved by the built-ins but cannot be looked up from anywhere".
///
/// **A name always beats an alias** — `aliases_are_globally_unique` guarantees the uniqueness of
/// the word space, so at present the two never conflict, but unless the tiers of matching are kept
/// separate, the moment an alias is added in the future an existing name could become impossible
/// to look up.
pub fn by_name(name: &str) -> Option<&'static Command> {
    let q = normalize_word(name);
    if q.is_empty() {
        return None;
    }
    COMMANDS
        .iter()
        .find(|c| normalize_word(c.name) == q)
        .or_else(|| {
            COMMANDS
                .iter()
                .find(|c| c.aliases.iter().any(|a| normalize_word(a) == q))
        })
}

/// Returns the best score among the feature name / command name / aliases. `None` for a
/// non-match.
///
/// The priority is "exact match of the command name > exact match of an alias > prefix match >
/// substring match > subsequence". The feature name (Japanese) gets no exact-match tier — even
/// though it has the advantage of being typeable with an IME, only the command name is unique as
/// an identifier.
pub fn best_score(query: &str, display_name: &str, name: &str, aliases: &[&str]) -> Option<i32> {
    let q = normalize_word(query);
    if !q.is_empty() {
        if normalize_word(name) == q {
            return Some(SCORE_EXACT_NAME);
        }
        if aliases.iter().any(|a| normalize_word(a) == q) {
            return Some(SCORE_EXACT_ALIAS);
        }
    }

    let mut best = fuzzy_score(query, display_name);
    let mut consider = |s: Option<i32>| {
        if let Some(s) = s {
            best = Some(best.map_or(s, |b: i32| b.max(s)));
        }
    };
    for t in std::iter::once(name).chain(aliases.iter().copied()) {
        consider(fuzzy_score(query, t));
        // It also matches in the form with the hyphens dropped. `copyp` is not a prefix match of
        // `copy-path`, but it is a prefix match of `copypath` (with plain matching alone it would
        // fall to the weak subsequence match).
        let nt = normalize_word(t);
        if nt != t {
            consider(fuzzy_score(&q, &nt));
        }
    }
    best
}

/// What to execute when a candidate of the command palette (#42) is chosen.
///
/// The key point is **not to hold a user-defined command by its position index** (PR #1534 review
/// P2). The candidates are a snapshot taken when the palette was opened, but the execution comes
/// after the choice, and in between the config can be edited or synced from outside. If held by
/// index, when "a different registration took the same position", an **arbitrary external
/// process** different from the one chosen on screen would be started (the existing guard that
/// rejects only out-of-range indexes cannot detect it). The alias represents the identity of the
/// registration, so even when looked up again at execution time the target does not drift.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteTarget {
    /// A built-in command. Sends `WM_COMMAND(id)` to the main window.
    Builtin(usize),
    /// A user-defined command (#1344). Looked up again from the settings at execution time by this
    /// alias.
    UserCommand(String),
}

/// One row of the dropdown of the command palette (#42).
///
/// Built-in commands and user-defined commands (#1344) are mixed in the same column, so it cannot
/// be expressed as `&'static Command` (the latter come from the settings and their lifetime is not
/// `'static`). What the UI needs is only **the execution target and the text to show**, so it is
/// made to own just those.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteEntry {
    /// The execution target when chosen.
    pub target: PaletteTarget,
    /// The one row shown in the dropdown (feature name + command name).
    pub label: String,
}

/// Returns the candidates of the command palette (#42) in descending score order.
///
/// There are two kinds of entries, and they are sorted on the same ground:
///
/// - Built-in commands: those listed on the palette (`in_palette`) and **able to run in the
///   current context** (#876)
/// - User-defined commands (#1344): registrations that can be named (the ones adopted by
///   [`user_entries::resolve`])
///
/// The context is not applied as a filter to the user-defined side because whether it can run is
/// decided by the presence of macro values (a registration with only `$O` works as long as the
/// opposite pane is local), which [`CommandContext`] cannot express. The decision is made by
/// `UserCommandController` at launch, which shows the reason with a toast if it fails — the same
/// policy as [`needs_target`], that being "grayed out and unpressable" does more harm than
/// "pressable but nothing happens".
///
/// Ties keep the declaration order (a stable sort), and built-ins line up first. The word space is
/// unique, so once something matches exactly the candidate is settled to one, and no contest for
/// rank occurs.
///
/// The filtering and sorting are placed here so that tests can hit the same route as the UI
/// (#1355). If the caller reassembled them, the tests could pass while the palette on a real
/// machine stayed broken.
pub fn palette_candidates(
    query: &str,
    ctx: &CommandContext,
    user: &[user_entries::UserEntry],
) -> Vec<PaletteEntry> {
    let mut scored: Vec<(i32, PaletteEntry)> = COMMANDS
        .iter()
        .filter(|c| c.in_palette && (c.enabled)(ctx))
        .filter_map(|c| {
            let display = crate::infrastructure::i18n::tr(c.name_key);
            let score = best_score(query, &display, c.name, c.aliases)?;
            Some((
                score,
                PaletteEntry {
                    target: PaletteTarget::Builtin(c.id),
                    label: palette_label(&display, c.name),
                },
            ))
        })
        .collect();

    scored.extend(user.iter().filter_map(|e| {
        let score = best_score(query, &e.display, &e.alias, &[])?;
        Some((
            score,
            PaletteEntry {
                target: PaletteTarget::UserCommand(e.alias.clone()),
                label: palette_label(&e.display, &e.alias),
            },
        ))
    }));

    scored.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    scored.into_iter().map(|(_, entry)| entry).collect()
}

/// The one row shown in the palette dropdown. The command name is **always** shown next to the
/// feature name (#1355).
///
/// In the days when it was shown alongside "only when unique" (`representative`), a command with
/// duplicated words such as `login` / `logout` gave no English name at all, and without an IME it
/// was not clear from the screen what to type. User-defined commands (#1344) have the same form,
/// with the alias shown next to the display name.
fn palette_label(display: &str, name: &str) -> String {
    format!("{display}  —  {name}")
}

/// Whether all characters of `q` appear in `t` in order (not necessarily consecutively).
fn is_subsequence(q: &str, t: &str) -> bool {
    let mut tc = t.chars();
    for qc in q.chars() {
        if !tc.any(|c| c == qc) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state where all conditions hold. Each test breaks only the conditions it needs. The
    /// toggle states (#1266) are also all set ON, and the tests of the check predicates turn off
    /// only what they need.
    fn full() -> CommandContext {
        CommandContext {
            has_target: true,
            // Exclusive with `has_target` in a real state (it is only set when nothing is the
            // target), so "all conditions hold" leaves it off; the tests of #3049 set it.
            parent_dir_focused: false,
            has_items: true,
            // The state where the list has the focus (#1412). The tree-side branch is broken by a
            // dedicated test.
            list_focused: true,
            // The state where exactly one folder is selected in the list (#1501).
            single_folder_target: true,
            writable: true,
            target_writable: true,
            // The cross-FS aggregated listing (#1644) is not part of "all conditions hold" — on the
            // premise that an ordinary folder is open, move is enabled by `target_writable` alone.
            // The branch is broken by a dedicated test.
            rows_resolve_own_fs: false,
            // The Shell listing (#2414) is likewise not part of "all conditions hold". The branch
            // is broken by a dedicated test.
            shell_listing: false,
            // The root of a synced folder (#2449) is not part of "all conditions hold" either. It
            // is broken by a dedicated test.
            synced_root_target: false,
            // A pseudo node of the tree that cannot be renamed (#2461) is not part of "all
            // conditions hold" either. It is broken by a dedicated test.
            unrenamable_tree_target: false,
            has_parent: true,
            clipboard_has_files: true,
            clipboard_has_content: true,
            clipboard_history_nonempty: true,
            has_real_dest: true,
            local_dest: true,
            // On a removable drive (#1495).
            drive_ejectable: true,
            // On a subst drive (#1414).
            drive_is_subst: true,
            // On a network drive (#1378).
            drive_is_network: true,
            // The state where the Recycle Bin is open (#1326). The restore commands are disabled if
            // this is false.
            in_recycle_bin: true,
            // The search results location (#2261) is incompatible with the "all conditions hold"
            // state of `has_real_dest: true` — on the premise that an ordinary folder is open,
            // duplicate is enabled by `has_real_dest` alone. The branch is broken by a dedicated
            // test (treated the same as `cross_fs_listing`).
            in_search_view: false,
            can_go_back: true,
            can_go_forward: true,
            tree_visible: true,
            toolbar_visible: true,
            folder_bar_visible: true,
            status_bar_visible: true,
            // The pane split (#1496) is also an exclusive choice of two and has no state equivalent
            // to "all ON". The dual-pane side is set, and the check predicate of the single-pane
            // side is broken by a dedicated test.
            dual_pane: true,
            grid_view: true,
            // The icon size tier (#883) is an exclusive value, not a bool, so there is no state
            // equivalent to "all ON". The default (medium) is set, and the check predicates of the
            // tiers are checked individually by dedicated tests.
            icon_size: Default::default(),
            // The grouping criterion (#880) is likewise an exclusive value. The default (no
            // grouping) is set.
            group_role: None,
            // The sort (#1480) is also an exclusive value. An uninitialized view is set, and the
            // predicates are checked by dedicated tests.
            sort: None,
            show_hidden: true,
            flattened: true,
            preview_visible: true,
            info_pane_visible: true,
            preview_floating: true,
            preview_window_topmost: true,
            side_pane_open: true,
            auto_update_paused: true,
            nav_sync_on: true,
            tree_locked: true,
            global_hide_suspended: true,
            filter_held: true,
            held_filter_scoped: true,
        }
    }

    /// Lists the commands that can be disabled in an empty context (= context-dependent ones).
    fn context_gated() -> Vec<&'static Command> {
        COMMANDS
            .iter()
            .filter(|c| !(c.enabled)(&CommandContext::default()))
            .collect()
    }

    /// One way of moving a single check-only field: the field's name and the mutation.
    type Variation = (&'static str, Box<dyn Fn(&mut CommandContext)>);

    /// Variations of the fields that the hot-path `StatusUiController::command_context` leaves at
    /// their default (#1266) — each closure moves exactly one of them off the value it was given.
    ///
    /// **The destructuring below is exhaustive on purpose.** Adding a field to `CommandContext`
    /// stops it compiling, so whoever adds one has to decide which of the two kinds it is: filled
    /// by `command_context` (an `_`, no variation) or check-only (a variation here). The second
    /// kind must never be read by `enabled` — see `enabled_never_reads_check_only_fields`.
    ///
    /// This only forces the classification; it does not check it against the implementation. A
    /// field put in the first group must really be filled in `command_context`, with a test on the
    /// `status_ui_controller` side that reads it back from a real state (the shape of
    /// `both_contexts_report_the_pane_split` / `command_context_reports_whether_the_tree_is_visible`).
    fn check_only_variations() -> Vec<Variation> {
        let CommandContext {
            // Filled by `command_context` (they are enabling conditions, or cheap and wanted by a
            // menu that is built from the hot-path context).
            has_target: _,
            parent_dir_focused: _,
            has_items: _,
            list_focused: _,
            single_folder_target: _,
            writable: _,
            target_writable: _,
            rows_resolve_own_fs: _,
            shell_listing: _,
            synced_root_target: _,
            unrenamable_tree_target: _,
            has_parent: _,
            clipboard_has_files: _,
            clipboard_has_content: _,
            clipboard_history_nonempty: _,
            has_real_dest: _,
            local_dest: _,
            drive_ejectable: _,
            drive_is_subst: _,
            drive_is_network: _,
            in_recycle_bin: _,
            in_search_view: _,
            can_go_back: _,
            can_go_forward: _,
            tree_visible: _,
            side_pane_open: _,
            tree_locked: _,
            // #3043: it used to be check-only, and the two tab commands gated on it never
            // appeared in the palette.
            dual_pane: _,
            // Check-only: left at the default by `command_context`.
            toolbar_visible: _,
            folder_bar_visible: _,
            status_bar_visible: _,
            grid_view: _,
            icon_size: _,
            group_role: _,
            sort: _,
            show_hidden: _,
            flattened: _,
            preview_visible: _,
            info_pane_visible: _,
            preview_floating: _,
            preview_window_topmost: _,
            auto_update_paused: _,
            nav_sync_on: _,
            global_hide_suspended: _,
            filter_held: _,
            held_filter_scoped: _,
        } = CommandContext::default();

        use crate::presentation::itemviews::item_list_view::IconSize;
        let mut v: Vec<Variation> = vec![
            ("toolbar_visible", Box::new(|c| c.toolbar_visible ^= true)),
            (
                "folder_bar_visible",
                Box::new(|c| c.folder_bar_visible ^= true),
            ),
            (
                "status_bar_visible",
                Box::new(|c| c.status_bar_visible ^= true),
            ),
            ("grid_view", Box::new(|c| c.grid_view ^= true)),
            ("show_hidden", Box::new(|c| c.show_hidden ^= true)),
            ("flattened", Box::new(|c| c.flattened ^= true)),
            ("preview_visible", Box::new(|c| c.preview_visible ^= true)),
            (
                "info_pane_visible",
                Box::new(|c| c.info_pane_visible ^= true),
            ),
            ("preview_floating", Box::new(|c| c.preview_floating ^= true)),
            (
                "preview_window_topmost",
                Box::new(|c| c.preview_window_topmost ^= true),
            ),
            (
                "auto_update_paused",
                Box::new(|c| c.auto_update_paused ^= true),
            ),
            ("nav_sync_on", Box::new(|c| c.nav_sync_on ^= true)),
            (
                "global_hide_suspended",
                Box::new(|c| c.global_hide_suspended ^= true),
            ),
            ("filter_held", Box::new(|c| c.filter_held ^= true)),
            (
                "held_filter_scoped",
                Box::new(|c| c.held_filter_scoped ^= true),
            ),
            ("group_role = None", Box::new(|c| c.group_role = None)),
            ("sort = None", Box::new(|c| c.sort = None)),
        ];
        for size in [IconSize::Medium, IconSize::Large, IconSize::ExtraLarge] {
            v.push(("icon_size", Box::new(move |c| c.icon_size = size)));
        }
        for (_, role) in SORT_ROLE_RADIOS {
            let role = *role;
            v.push(("group_role", Box::new(move |c| c.group_role = Some(role))));
            for descending in [false, true] {
                v.push((
                    "sort",
                    Box::new(move |c| {
                        c.sort = Some(crate::application::item_model::SortSpec::single(
                            role, descending,
                        ))
                    }),
                ));
            }
        }
        v
    }

    /// No command's `enabled` reads a field that the hot-path `command_context` leaves at its
    /// default (#3043).
    ///
    /// The palette and command sequences judge `enabled` with `command_context`, which does not
    /// fill the check-only toggle states (#1266). A predicate that reads one of them is therefore
    /// stuck at the default there: `tree_visible` (#1468) and `dual_pane` (#3043) each made
    /// commands vanish from the palette this way, and both were found only on a real machine.
    /// Each variation is applied to both the empty and the full context, so a predicate that only
    /// looks at the field together with another condition is caught too.
    #[test]
    fn enabled_never_reads_check_only_fields() {
        for base in [CommandContext::default(), full()] {
            for (field, vary) in check_only_variations() {
                let mut varied = base;
                vary(&mut varied);
                for c in COMMANDS {
                    assert_eq!(
                        (c.enabled)(&base),
                        (c.enabled)(&varied),
                        "'{}' changes its `enabled` with `{field}`, which `command_context` leaves \
                         at the default — fill the field in `command_context` (and move it out of \
                         the check-only group here), or do not gate `enabled` on it",
                        c.name
                    );
                }
            }
        }
    }

    /// The same id is not listed twice.
    ///
    /// **A collision between the values of `IDM_*` constants cannot be detected here** (because a
    /// constant that the registry does not list, such as [`menu::IDM_EDIT_CUT`], is out of scope).
    /// Duplicates on the constants side fail in `menu_ids_are_unique` of the `menu` module, which
    /// looks at the whole of [`menu::ALL_MENU_IDS`].
    #[test]
    fn ids_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for c in COMMANDS {
            assert!(
                seen.insert(c.id),
                "command id {} is listed twice in COMMANDS",
                c.id
            );
        }
    }

    /// Every id of the registry comes from `menu.rs` (#1015).
    ///
    /// If a raw number is written without going through a constant, like `Command { id: 198, .. }`,
    /// it can collide with an existing id while slipping past the duplicate check on the `menu`
    /// side. This closes that by matching the two here.
    #[test]
    fn registry_ids_are_defined_in_menu() {
        for c in COMMANDS {
            assert!(
                menu::ALL_MENU_IDS.iter().any(|&(_, id)| id == c.id),
                "no IDM_* constant for registry id={} in menu.rs",
                c.id
            );
        }
    }

    #[test]
    fn menu_and_palette_entries_have_required_keys() {
        for c in COMMANDS {
            if let Some(mk) = c.menu_key {
                assert!(mk.starts_with("menu-"), "menu_key of {} is menu-*", c.id);
            }
            if c.in_palette {
                assert!(
                    c.name_key.starts_with("cmd-"),
                    "name_key of {} on the palette is cmd-*",
                    c.id
                );
            }
        }
    }

    // ===== Shortcut notation from the effective binding table (#2372) =====

    /// Builds the effective table from a config (without touching the global effective table).
    /// `flat` is the flat `[keybindings]`, `tree` is `[keybindings.tree]`, and `isearch_forward`
    /// is `[incremental_search] forward`.
    fn effective_table_for(
        flat: &[(&str, &str)],
        tree: &[(&str, &str)],
        isearch_forward: Option<&str>,
    ) -> Vec<binding::Binding> {
        use crate::domain::config::{AppConfig, IncrementalSearchConfig, KeybindingEntry};
        let mut map: std::collections::BTreeMap<String, KeybindingEntry> = flat
            .iter()
            .map(|(k, v)| (k.to_string(), KeybindingEntry::Command(v.to_string())))
            .collect();
        if !tree.is_empty() {
            map.insert(
                "tree".to_string(),
                KeybindingEntry::Section(
                    tree.iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                ),
            );
        }
        binding::merge::build_effective(&AppConfig {
            incremental_search: isearch_forward.map(|f| IncrementalSearchConfig {
                forward: Some(f.to_string()),
                backward: None,
                match_mode: None,
            }),
            keybindings: (!map.is_empty()).then_some(map),
            ..Default::default()
        })
        .table
    }

    /// The notation derived from the default bindings contains all of the hand-written notation
    /// before the replacement (the ja values). Guards against a regression where switching to
    /// derivation changes the default look (a key goes missing or becomes something else).
    #[test]
    fn shortcut_label_keeps_previous_default_labels() {
        let previous: &[(usize, &str)] = &[
            (menu::IDM_EDIT_COPY, "C"),
            (menu::IDM_EDIT_MOVE, "M"),
            (menu::IDM_EDIT_DELETE, "D"),
            (menu::IDM_EDIT_DELETE_PERMANENT, "Ctrl+D"),
            (menu::IDM_EDIT_RENAME, "R"),
            (menu::IDM_DIR_NEW, "K"),
            (menu::IDM_FILE_PROPERTIES, "A"),
            (menu::IDM_MARK_PATTERN, "G"),
            (menu::IDM_MARK_INVERT, "Shift+Home"),
            (menu::IDM_NAV_UP, "Backspace"),
            (menu::IDM_NAV_BACK, "Alt+←"),
            (menu::IDM_NAV_FORWARD, "Alt+→"),
            (menu::IDM_NAV_HISTORY_LIST, "Alt+↓"),
            (menu::IDM_PANE_SYNC_TO_OTHER, "O"),
            (menu::IDM_PANE_SYNC_FROM_OTHER, "Ctrl+O"),
            (menu::IDM_PANE_FOCUS_OTHER, "F6"),
            (menu::IDM_HELP_SHORTCUTS, "F1"),
            (menu::IDM_TOOLS_USER_COMMANDS, "Ctrl+U"),
        ];
        for &(id, expected) in previous {
            let label = shortcut_label_in(binding::BINDINGS, id)
                .unwrap_or_else(|| panic!("no notation derived for id {id} (expected {expected})"));
            assert!(
                label
                    .split(binding::parse::KEY_SEPARATOR)
                    .any(|k| k == expected),
                "id {id}: the old notation {expected:?} is not contained in {label:?}"
            );
        }
    }

    /// Re-binding is followed by the notation. If the old key is removed and another key is
    /// assigned, only the new key appears (with the hand-written notation the old key stayed).
    #[test]
    fn shortcut_label_follows_reassigned_key() {
        let table = effective_table_for(&[("K", ""), ("F9", "new-folder")], &[], None);
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_DIR_NEW),
            Some("F9".to_string())
        );
    }

    /// A command with no binding gives `None` (no key column is shown in the tooltip or the "…"
    /// menu). Both a default key that was unbound and a command that never had a default key.
    #[test]
    fn shortcut_label_is_none_when_unassigned() {
        let table = effective_table_for(&[("K", "")], &[], None);
        assert_eq!(shortcut_label_in(&table, menu::IDM_DIR_NEW), None);
        assert_eq!(
            shortcut_label_in(binding::BINDINGS, menu::IDM_VIEW_GRID),
            None
        );
    }

    /// A key taken by the incremental search's start modifier drops out of the notation
    /// (inherited from #1380). If the start modifier is explicitly `Ctrl`, pressing `Ctrl+D` only
    /// starts the search, so for permanent deletion `Ctrl+D` drops out of the notation, leaving
    /// `Shift+Delete` (not a letter, so it is not taken) and the `Shift+D` from before it was set
    /// aside (`LEGACY_SHIFT_FALLBACKS` restores it. #2585).
    #[test]
    fn shortcut_label_drops_keys_taken_by_isearch() {
        let table = effective_table_for(&[], &[], Some("Ctrl"));
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_EDIT_DELETE_PERMANENT),
            Some("Shift+Delete / Shift+D".to_string())
        );
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_EDIT_DELETE),
            Some("D / Delete".to_string())
        );
    }

    /// A two-stroke sequence is shown as a notation of two strokes. If `then` were dropped, only
    /// `X` would appear, which looks like a single stroke that does not actually work.
    #[test]
    fn shortcut_label_shows_sequence_as_two_strokes() {
        let table = effective_table_for(&[("X K", "new-folder")], &[], None);
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_DIR_NEW),
            Some("K / X K".to_string())
        );
    }

    /// Even when a flat binding and a scoped binding point at the same key, the notation appears
    /// only once (without the deduplication it would be `F9 / F9`).
    #[test]
    fn shortcut_label_dedupes_scoped_bindings() {
        let table = effective_table_for(&[("F9", "new-folder")], &[("F9", "new-folder")], None);
        assert_eq!(
            shortcut_label_in(&table, menu::IDM_DIR_NEW),
            Some("K / F9".to_string())
        );
    }

    /// The chords of `KEYS_OUTSIDE_TABLE` are not in the default binding table (the allow list does
    /// not go stale). Once a key gets into the binding table the entry is unnecessary — if it were
    /// left, the notation alone would keep claiming a key that the user unbound on the binding
    /// table side.
    #[test]
    fn keys_outside_table_never_shadow_the_binding_table() {
        for &(id, chord) in KEYS_OUTSIDE_TABLE {
            assert!(
                !binding::BINDINGS
                    .iter()
                    .any(|b| b.command == id && b.chord == chord),
                "{chord:?} of id {id} is now in BINDINGS. Remove the entry from KEYS_OUTSIDE_TABLE"
            );
        }
    }

    #[test]
    fn target_commands_need_a_target() {
        let ctx = CommandContext {
            has_target: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_COPY,
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_RENAME,
            menu::IDM_FILE_PROPERTIES,
        ] {
            assert!(!enabled(id, &ctx), "id={id} should be disabled");
        }
    }

    /// Commands that rewrite the target itself are enabled only in a place where that target can be
    /// written (#1328).
    ///
    /// It builds the state where an archive (a read-only FS) is open in the content pane —
    /// `command_context` passes `writable` into `target_writable` with this focus.
    ///
    /// **`in_recycle_bin` is dropped too** (#1600). The delete family became enabled in the Recycle
    /// Bin as well, so leaving the "Recycle Bin is open" of `full()` as it is would not represent
    /// the state of an archive.
    #[test]
    fn read_only_target_blocks_write_commands() {
        let ctx = CommandContext {
            writable: false,
            target_writable: false,
            in_recycle_bin: false,
            ..full()
        };
        // Those that write directly to the current location (paste of #873, new folder / file).
        assert!(!enabled(menu::IDM_DIR_NEW, &ctx));
        assert!(!enabled(menu::IDM_FILE_NEW, &ctx));
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &ctx));
        // Those that delete / rewrite the target itself.
        for id in [
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_FILE_TIMESTAMP,
            menu::IDM_FILE_UNBLOCK,
            // Move is not allowed because it involves deleting the source.
            menu::IDM_EDIT_MOVE,
        ] {
            assert!(!enabled(id, &ctx), "id={id} should be disabled");
        }
        // Operations that **take out** from a read-only place, and operations that involve no
        // writing, are not blocked.
        for id in [
            menu::IDM_EDIT_COPY,
            menu::IDM_CLIPBOARD_COPY,
            menu::IDM_FILE_PROPERTIES,
            menu::IDM_FILE_EXTRACT,
        ] {
            assert!(enabled(id, &ctx), "id={id} should stay enabled");
        }
    }

    /// With a focus where the target's FS is not settled (the tree), commands that rewrite the
    /// target are not blocked even when a read-only pane is open (#1328).
    ///
    /// `command_context` lets `target_writable` through as true in this case. The target of the
    /// tree can point at a place different from the active pane — narrowing it by `writable` here
    /// would crush even the legitimate operation of deleting a local folder in the tree while an
    /// archive stays open. The decision on the FS that is actually written to is held by the
    /// execution side (`writable_or_warn`).
    #[test]
    fn read_only_pane_keeps_write_commands_when_target_is_elsewhere() {
        let ctx = CommandContext {
            writable: false,
            target_writable: true,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_EDIT_MOVE,
        ] {
            assert!(enabled(id, &ctx), "id={id} should stay enabled");
        }
        // Those that write to the current location look at `writable`, so these stay blocked.
        assert!(!enabled(menu::IDM_DIR_NEW, &ctx));
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &ctx));
    }

    /// In the cross-FS aggregated listing (`pinned://` / `tag://{id}`), **move and delete** are
    /// enabled even when the current FS is read-only (#1644 / #1757).
    ///
    /// The items of the cross-FS aggregated listing point at real entities elsewhere, so the
    /// target's FS is not the current one (the read-only section pseudo file system) — a mismatch
    /// of the same shape as when the tree has the focus, and it gets the same treatment. If this
    /// were closed, a move across file systems could **never be pressed from the menu** (a
    /// mismatch where drag and drop works). Delete is treated the same because #1757 brought in a
    /// per-item FS container.
    ///
    /// It also pins that **the range that was loosened stays there**. Rename, batch rename,
    /// duplicate and timestamp have no route on the execution side that resolves per item, so
    /// opening them would only give "can be pressed but returns with a warning".
    #[test]
    fn move_and_delete_open_up_inside_a_cross_fs_listing() {
        let pinned = CommandContext {
            writable: false,
            target_writable: false,
            rows_resolve_own_fs: true,
            in_recycle_bin: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(
                enabled(id, &pinned),
                "id={id} stays dimmed in a cross-FS listing"
            );
        }
        for id in [
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_FILE_TIMESTAMP,
            menu::IDM_FILE_UNBLOCK,
        ] {
            assert!(
                !enabled(id, &pinned),
                "id={id} is open too in a cross-FS listing"
            );
        }
        // Without a target, all are disabled (merely having a cross-FS listing open does not make
        // them pressable).
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(
                !enabled(
                    id,
                    &CommandContext {
                        has_target: false,
                        ..pinned
                    }
                ),
                "id={id} can be pressed with no target"
            );
        }
        // Those that write to the current location (new folder, paste) still cannot be done in a
        // cross-FS aggregated listing.
        assert!(!enabled(menu::IDM_DIR_NEW, &pinned));
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &pinned));
    }

    /// The synced folder listing (`sync://`, #2440) looks up the FS per row (copy goes through),
    /// but move and delete move / delete the synced-folder root itself, so the gatekeeper refuses
    /// them. In the menu they are **not opened** — with `rows_resolve_own_fs` staying false, move
    /// and delete are dimmed for a read-only current location (so as not to create "can be
    /// pressed but refused"). Copy can be pressed if there is a target.
    ///
    /// What this test pins is only the **property of the predicates** (move and delete are dimmed
    /// when `rows_resolve_own_fs` is false and the current location is not writable, and copy can
    /// be pressed); the derivation of the material from `sync://` is not exercised. The derivation
    /// is pinned against a real current location by the test of the same name on the
    /// `status_ui_controller` side.
    ///
    /// **Fails when:** `needs_movable_target` / `needs_deletable_target` change to open with
    /// material other than `rows_resolve_own_fs` (for example `has_target` alone).
    #[test]
    fn move_and_delete_stay_closed_inside_the_synced_listing() {
        let synced = CommandContext {
            writable: false,
            target_writable: false,
            rows_resolve_own_fs: false,
            in_recycle_bin: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
        ] {
            assert!(
                !enabled(id, &synced),
                "id={id} is open in a synced folder listing"
            );
        }
        assert!(enabled(menu::IDM_EDIT_COPY, &synced), "copy can be pressed");
    }

    /// If the root of a synced folder (#2449) is selected, move, delete and cut are dimmed even
    /// when it is writable. Copy can be pressed. Setting it back to false opens everything.
    ///
    /// **Fails when:** any of the 12 predicates ignores `synced_root_target`, or catches the copy
    /// family too.
    #[test]
    fn synced_root_target_grays_out_move_delete_and_cut_even_when_target_writable() {
        let ids = [
            menu::IDM_EDIT_MOVE,
            menu::IDM_EDIT_MOVE_KEEP_FOLDERS,
            menu::IDM_EDIT_MOVE_FLATTEN,
            menu::IDM_EDIT_MOVE_AS,
            menu::IDM_EDIT_MOVE_FILTERED,
            menu::IDM_EDIT_MOVE_EXCLUDING,
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_DELETE_PERMANENT,
            menu::IDM_EDIT_DELETE_FILTERED,
            menu::IDM_CLIPBOARD_CUT,
            menu::IDM_TRANSFER_REGISTERED_MOVE,
            menu::IDM_TRANSFER_CASCADE_MOVE,
        ];
        let ctx = |synced_root_target| CommandContext {
            has_target: true,
            target_writable: true,
            rows_resolve_own_fs: true,
            synced_root_target,
            ..Default::default()
        };
        let synced = ctx(true);
        for id in ids {
            assert!(
                !enabled(id, &synced),
                "id={id} is open on a synced-folder root"
            );
        }
        for id in [
            menu::IDM_EDIT_COPY,
            menu::IDM_CLIPBOARD_COPY,
            menu::IDM_TRANSFER_REGISTERED_COPY,
        ] {
            assert!(enabled(id, &synced), "copy id={id} can be pressed");
        }
        let normal = ctx(false);
        for id in ids {
            assert!(
                enabled(id, &normal),
                "id={id} is closed for an ordinary target"
            );
        }
    }

    /// For a pseudo node of the tree that cannot be renamed (#2461), rename and batch rename are
    /// dimmed even when `target_writable` is true. Copy and delete of the same target are not
    /// caught up. Setting it back to false opens them.
    ///
    /// **Fails when:** `needs_renamable_target` ignores `unrenamable_tree_target`, or catches
    /// commands other than rename too.
    #[test]
    fn unrenamable_tree_target_grays_out_rename_and_batch_rename() {
        let ids = [menu::IDM_EDIT_RENAME, menu::IDM_BATCH_RENAME];
        let ctx = |unrenamable_tree_target| CommandContext {
            has_target: true,
            target_writable: true,
            unrenamable_tree_target,
            ..Default::default()
        };
        let pseudo = ctx(true);
        for id in ids {
            assert!(!enabled(id, &pseudo), "id={id} is open on a pseudo node");
        }
        for id in [menu::IDM_EDIT_COPY, menu::IDM_EDIT_DELETE] {
            assert!(
                enabled(id, &pseudo),
                "id={id}, not a rename, is not caught up"
            );
        }
        let normal = ctx(false);
        for id in ids {
            assert!(
                enabled(id, &normal),
                "id={id} is closed for an ordinary target"
            );
        }
    }

    /// In the Shell listing (#2414), rename, batch rename and lift can be pressed even when the
    /// current FS (`ShellFileSystem`) cannot be written to, because the execution side resolves the
    /// real paths of the rows to the local FS. That is as far as it opens: duplicate, timestamp
    /// and so on (the Shell listing has no per-item route) and those that write to the current
    /// location (new folder, paste) stay dimmed. In the cross-FS aggregated listing
    /// (`shell_listing` false) rename is not opened — pinned by
    /// `move_and_delete_open_up_inside_a_cross_fs_listing`.
    #[test]
    fn rename_and_lift_open_up_inside_a_shell_listing() {
        let shell = CommandContext {
            writable: false,
            target_writable: false,
            has_real_dest: true,
            rows_resolve_own_fs: true,
            shell_listing: true,
            in_recycle_bin: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_EDIT_LIFT_CONTENTS,
        ] {
            assert!(
                enabled(id, &shell),
                "id={id} stays dimmed in a Shell listing"
            );
            assert!(
                !enabled(
                    id,
                    &CommandContext {
                        has_target: false,
                        ..shell
                    }
                ),
                "id={id} can be pressed with no target"
            );
        }
        // Lift targets the list selection only (tree nodes are not targets, #1439).
        assert!(!enabled(
            menu::IDM_EDIT_LIFT_CONTENTS,
            &CommandContext {
                list_focused: false,
                ..shell
            }
        ));
        for id in [
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_FILE_TIMESTAMP,
            menu::IDM_DIR_NEW,
            menu::IDM_CLIPBOARD_PASTE,
        ] {
            assert!(
                !enabled(id, &shell),
                "id={id} is open too in a Shell listing"
            );
        }
    }

    /// Without a target, commands that rewrite the target are disabled even in a writable place
    /// (#1328). Pins that adding `target_writable` did not drop the `has_target` decision.
    #[test]
    fn write_commands_still_need_a_target() {
        let ctx = CommandContext {
            has_target: false,
            ..full()
        };
        for id in [
            menu::IDM_EDIT_DELETE,
            menu::IDM_EDIT_RENAME,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_EDIT_MOVE,
        ] {
            assert!(!enabled(id, &ctx), "id={id} should be disabled");
        }
    }

    #[test]
    fn new_folder_ignores_selection() {
        let ctx = CommandContext {
            has_target: false,
            has_items: false,
            ..full()
        };
        assert!(enabled(menu::IDM_DIR_NEW, &ctx));
    }

    /// "Move Selection to New Folder" (#1412) is enabled only in a **place that is writable and
    /// where the list has a selection**. The condition differs from plain new folder creation
    /// (which does not look at the selection).
    ///
    /// The case where the tree has the focus is excluded because the dialog shows no checkbox then
    /// — opening it here would give "can be pressed but ends the same as a plain creation". The
    /// same rule as `can_offer_move_into_new_dir` on the execution side.
    #[test]
    fn moving_the_selection_into_a_new_folder_needs_a_list_selection() {
        assert!(enabled(menu::IDM_DIR_NEW_WITH_SELECTION, &full()));

        for (why, ctx) in [
            (
                "there is no selection",
                CommandContext {
                    has_target: false,
                    ..full()
                },
            ),
            (
                "the tree has the focus",
                CommandContext {
                    list_focused: false,
                    ..full()
                },
            ),
            (
                "the creation destination is read-only",
                CommandContext {
                    writable: false,
                    ..full()
                },
            ),
        ] {
            assert!(
                !enabled(menu::IDM_DIR_NEW_WITH_SELECTION, &ctx),
                "should be disabled when {why}"
            );
            // Plain new folder creation is not affected by the selection or the focus (only
            // read-only matters).
            assert_eq!(
                enabled(menu::IDM_DIR_NEW, &ctx),
                ctx.writable,
                "{why}: the condition of plain new folder creation got caught up"
            );
        }
    }

    #[test]
    fn paste_history_needs_history_and_writable_real_dest() {
        let ok = CommandContext {
            clipboard_history_nonempty: true,
            writable: true,
            has_real_dest: true,
            ..full()
        };
        assert!(enabled(menu::IDM_CLIPBOARD_PASTE_HISTORY, &ok));
        let empty = CommandContext {
            clipboard_history_nonempty: false,
            ..ok
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE_HISTORY, &empty));
        let read_only = CommandContext {
            writable: false,
            ..ok
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE_HISTORY, &read_only));
        let search = CommandContext {
            has_real_dest: false,
            ..ok
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE_HISTORY, &search));
    }

    #[test]
    fn paste_needs_files_on_the_clipboard() {
        // Without files and without text / an image on the clipboard, paste is disabled (#873 /
        // #1367). Other commands are not affected.
        let ctx = CommandContext {
            clipboard_has_files: false,
            clipboard_has_content: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &ctx));
        assert!(enabled(menu::IDM_CLIPBOARD_COPY, &ctx));
        assert!(enabled(menu::IDM_DIR_NEW, &ctx));
        // Enabled when everything is in place.
        assert!(enabled(menu::IDM_CLIPBOARD_PASTE, &full()));
    }

    /// A clipboard with only text / an image (smart paste, #1367) enables paste only when the
    /// current location is a local physical folder. If there are files, as before, it works even
    /// when it is not local.
    #[test]
    fn paste_enabled_for_clipboard_content_only_on_local_dest() {
        let content_only = CommandContext {
            clipboard_has_files: false,
            clipboard_has_content: true,
            ..full()
        };
        assert!(enabled(menu::IDM_CLIPBOARD_PASTE, &content_only));
        assert!(
            !enabled(
                menu::IDM_CLIPBOARD_PASTE,
                &CommandContext {
                    local_dest: false,
                    ..content_only
                }
            ),
            "a file cannot be created from text / an image in the cloud / an archive"
        );
        assert!(
            !enabled(
                menu::IDM_CLIPBOARD_PASTE,
                &CommandContext {
                    has_real_dest: false,
                    ..content_only
                }
            ),
            "a synthetic view such as search results is not a destination"
        );
        // If there are files, as before, they can be pasted even when it is not local (#873).
        assert!(enabled(
            menu::IDM_CLIPBOARD_PASTE,
            &CommandContext {
                clipboard_has_content: false,
                local_dest: false,
                ..full()
            }
        ));
    }

    /// Paste into the selected folder (#1501) is also enabled with only text / an image (#1367).
    /// But only when the current location is a local physical folder — in the cloud / an archive
    /// it would always be refused when pressed.
    #[test]
    fn paste_into_folder_enabled_for_clipboard_content() {
        let ctx = CommandContext {
            clipboard_has_files: false,
            clipboard_has_content: true,
            ..full()
        };
        assert!(enabled(menu::IDM_PASTE_INTO_FOLDER, &ctx));
        assert!(
            !enabled(
                menu::IDM_PASTE_INTO_FOLDER,
                &CommandContext {
                    local_dest: false,
                    ..ctx
                }
            ),
            "cannot be created from text / an image into a folder of a non-local current location"
        );
        // With files, as before, it is enabled even when it is not local (#1501).
        assert!(enabled(
            menu::IDM_PASTE_INTO_FOLDER,
            &CommandContext {
                clipboard_has_content: false,
                local_dest: false,
                ..full()
            }
        ));
    }

    /// Paste into the selected folder (#1501) is enabled only when **exactly one folder** is
    /// selected in the list.
    ///
    /// The case where the tree has the focus is excluded because the user's target then is the
    /// tree node, and running it on the list selection would paste into a different place (the
    /// same reason as #1412).
    #[test]
    fn pasting_into_the_selected_folder_needs_exactly_one_folder_in_the_list() {
        assert!(enabled(menu::IDM_PASTE_INTO_FOLDER, &full()));

        for (why, ctx) in [
            (
                "the clipboard has no files and no text / image",
                CommandContext {
                    clipboard_has_files: false,
                    clipboard_has_content: false,
                    ..full()
                },
            ),
            (
                "the tree has the focus",
                CommandContext {
                    list_focused: false,
                    ..full()
                },
            ),
            (
                "the target is not exactly one folder (multiple selection, file, `..`)",
                CommandContext {
                    single_folder_target: false,
                    ..full()
                },
            ),
        ] {
            assert!(
                !enabled(menu::IDM_PASTE_INTO_FOLDER, &ctx),
                "should be disabled when {why}"
            );
        }
    }

    /// The material of the current location (`writable` / `has_real_dest`) does not bind paste into
    /// the selected folder (#1501).
    ///
    /// The destination is the selected folder, not the current location. What actually drifts is
    /// the search results: the current location has no real entity (`has_real_dest == false`), yet
    /// the folder a row points at is a real entity of the base FS, so it **can be pasted into**. If
    /// this went back to the same condition as plain paste, the route that pastes into a folder
    /// from search results could no longer be pressed.
    #[test]
    fn pasting_into_the_selected_folder_does_not_look_at_the_current_location() {
        for (why, ctx) in [
            (
                "the current location has no real entity (search results)",
                CommandContext {
                    has_real_dest: false,
                    ..full()
                },
            ),
            (
                "the current location is read-only (archive, pseudo file system)",
                CommandContext {
                    writable: false,
                    ..full()
                },
            ),
        ] {
            assert!(
                enabled(menu::IDM_PASTE_INTO_FOLDER, &ctx),
                "{why}: the destination is the selected folder, so it must not be ruled out by the current location's material"
            );
            // Control: plain paste, which pastes into the current location, stays disabled under
            // both conditions.
            assert!(
                !enabled(menu::IDM_CLIPBOARD_PASTE, &ctx),
                "{why}: the condition of plain paste got caught up"
            );
        }
    }

    /// Create shortcut (#882) is enabled only while a local physical folder is open.
    ///
    /// A `.lnk` is a shell mechanism that points at a local path, and it cannot in principle be
    /// created in the cloud / an archive / a pseudo file system. `writable` cannot reject it (the
    /// cloud is writable), so the dedicated `local_dest` is looked at.
    #[test]
    fn create_shortcut_needs_a_local_destination() {
        assert!(enabled(menu::IDM_FILE_CREATE_SHORTCUT, &full()));

        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_FILE_CREATE_SHORTCUT, &cloud));
        // Only create shortcut requires local. The others are not affected.
        assert!(enabled(menu::IDM_DIR_NEW, &cloud));
        assert!(enabled(menu::IDM_CLIPBOARD_COPY, &cloud));

        // Without a target it is disabled even when local (the same as copy / delete).
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_FILE_CREATE_SHORTCUT, &no_target));
    }

    /// Disk usage calculation (#1481) is enabled only when there is a target and the current
    /// location is local. The allocated size cannot be obtained without opening the local file
    /// with a handle. The ordinary folder size calculation (`needs_target` only) is not narrowed by
    /// the kind of FS, so it is checked side by side as a control.
    #[test]
    fn folder_size_on_disk_needs_a_target_and_a_local_destination() {
        assert!(enabled(menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK, &full()));

        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK, &cloud));
        assert!(enabled(menu::IDM_TOOLS_FOLDER_SIZE, &cloud));

        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_TOOLS_FOLDER_SIZE_ON_DISK, &no_target));
    }

    /// Create link (#1342) is **enabled if there is a target** and does not look at whether the
    /// current location is local.
    ///
    /// The destination is asked for in an input with the opposite pane as the initial value, so
    /// `local_dest` (the active pane's current location) is neither the destination nor the
    /// source. If it were the same `needs_local_dest` as create shortcut, the legitimate operation
    /// of creating a link to a local place from the pane that has the cloud open would be grayed
    /// out. The local decision for the source and the destination is held by the gatekeeper on the
    /// execution side.
    #[test]
    fn create_link_needs_a_target_only() {
        assert!(enabled(menu::IDM_FILE_CREATE_LINK, &full()));
        let cloud_current = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(enabled(menu::IDM_FILE_CREATE_LINK, &cloud_current));
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_FILE_CREATE_LINK, &no_target));
    }

    /// Open a terminal here (#877) is enabled only while a local physical folder is open.
    ///
    /// Unlike create shortcut, it **does not care whether there is a selection** (the target is the
    /// current folder). If this were shared with `needs_local_dest`, it would be grayed out when
    /// nothing is selected or when the cursor is merely on `..`.
    #[test]
    fn open_terminal_needs_a_local_folder_but_no_selection() {
        assert!(enabled(menu::IDM_TOOLS_OPEN_TERMINAL, &full()));

        // It can be opened even with no selection (because the target is the current folder).
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(enabled(menu::IDM_TOOLS_OPEN_TERMINAL, &no_target));

        // Disabled in the cloud / an archive / a pseudo file system.
        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_TOOLS_OPEN_TERMINAL, &cloud));
    }

    /// Safely removing a drive (#1495) is disabled unless the current location is on a removable
    /// drive.
    #[test]
    fn eject_drive_requires_an_ejectable_drive() {
        let cmd = COMMANDS
            .iter()
            .find(|c| c.id == menu::IDM_EJECT_DRIVE)
            .expect("eject-drive is registered");
        assert!((cmd.enabled)(&full()));
        assert!(!(cmd.enabled)(&CommandContext {
            drive_ejectable: false,
            ..full()
        }));
    }

    /// Unmount (#1414) is disabled unless the current location is on a subst drive.
    #[test]
    fn unmount_drive_requires_a_subst_drive() {
        assert!(enabled(menu::IDM_UNMOUNT_DRIVE, &full()));
        assert!(!enabled(
            menu::IDM_UNMOUNT_DRIVE,
            &CommandContext {
                drive_is_subst: false,
                ..full()
            }
        ));
    }

    /// Disconnecting a network drive (#1378) is disabled unless the current location is on a
    /// network drive. Mapping is always enabled regardless of the place (the OS dialog chooses the
    /// letter and the share).
    #[test]
    fn disconnect_network_drive_requires_a_network_drive() {
        assert!(enabled(menu::IDM_DISCONNECT_NETWORK_DRIVE, &full()));
        assert!(!enabled(
            menu::IDM_DISCONNECT_NETWORK_DRIVE,
            &CommandContext {
                drive_is_network: false,
                ..full()
            }
        ));
        assert!(enabled(
            menu::IDM_MAP_NETWORK_DRIVE,
            &CommandContext {
                drive_is_network: false,
                ..full()
            }
        ));
    }

    /// Mount (#1414) is enabled only when the current location is a local folder with a real
    /// entity, and it does not care about the selection.
    #[test]
    fn mount_as_drive_requires_a_local_folder() {
        assert!(enabled(menu::IDM_MOUNT_AS_DRIVE, &full()));
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(enabled(menu::IDM_MOUNT_AS_DRIVE, &no_target));
        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_MOUNT_AS_DRIVE, &cloud));
    }

    /// The 3 commands "open the current folder externally" (#877 / #1360) work under the **same**
    /// enabled condition.
    ///
    /// On the controller side all three go through the same `open_current_folder_with`, and share
    /// the local decision at press time in one place. If this splits, a command would creep in that
    /// "appears in the menu but gives a warning toast when pressed" — and only the split side would
    /// break silently, so instead of writing the conditions individually it pins that **the three
    /// agree**.
    ///
    /// Not narrowing the condition of the administrator version by "can it be elevated" is also
    /// intentional. Whether UAC allows it also changes by policy and is not known until you press
    /// it, so a look-ahead that grays it out would be wrong.
    #[test]
    fn every_open_current_folder_command_shares_the_same_condition() {
        const OPEN_CURRENT_FOLDER: &[usize] = &[
            menu::IDM_TOOLS_OPEN_TERMINAL,
            menu::IDM_TOOLS_OPEN_TERMINAL_ADMIN,
            menu::IDM_TOOLS_OPEN_IN_EXPLORER,
        ];

        // Whether there is a selection does not matter (the target is the current folder). If it is
        // not local, all are disabled.
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        let cloud = CommandContext {
            local_dest: false,
            ..full()
        };

        for &id in OPEN_CURRENT_FOLDER {
            assert!(enabled(id, &full()), "{id} is disabled when local");
            assert!(
                enabled(id, &no_target),
                "{id} looks at whether there is a selection"
            );
            assert!(!enabled(id, &cloud), "{id} stays enabled when non-local");
        }
    }

    #[test]
    fn writing_into_the_current_folder_needs_a_real_destination() {
        // The search results location (#482) gets writable == true from the base FS, but it has no
        // real entity to write to. It is always refused at run time, so the menu side disables it
        // too (#873 review P2 / #2256). This is not search results (`in_search_view: false`) — it
        // stands for a place with neither a real entity nor that flag, like the cross-FS
        // aggregation of tags (`tag://{id}`).
        let ctx = CommandContext {
            has_real_dest: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &ctx));
        // Split / join also output to the active pane's current location, so they are disabled
        // under the same condition (#868).
        assert!(!enabled(menu::IDM_FILE_SPLIT, &ctx));
        assert!(!enabled(menu::IDM_FILE_JOIN, &ctx));
        // New folder / new file / move the selected items together into a new folder have the
        // current location (or the same place as it) as the destination, so they are disabled under
        // the same condition (#2256).
        assert!(!enabled(menu::IDM_DIR_NEW, &ctx));
        assert!(!enabled(menu::IDM_DIR_NEW_WITH_SELECTION, &ctx));
        assert!(!enabled(menu::IDM_FILE_NEW, &ctx));
        // Duplicate is also disabled because a tag aggregation cannot build a destination (#2261).
        assert!(!enabled(menu::IDM_FILE_DUPLICATE, &ctx));
        // Copy and compress, which do not require a destination with a real entity, are not
        // affected.
        assert!(enabled(menu::IDM_CLIPBOARD_COPY, &ctx));
        assert!(enabled(menu::IDM_FILE_COMPRESS, &ctx));

        // For **search results** (`in_search_view: true`) the duplicate destination is decided as
        // each item's original parent folder, so only duplicate is enabled even when
        // `has_real_dest` is false (#2261). The creation commands have the current location itself
        // as the destination (a synthetic location that points nowhere), so they stay disabled even
        // in search results.
        let search_ctx = CommandContext {
            has_real_dest: false,
            in_search_view: true,
            ..full()
        };
        assert!(enabled(menu::IDM_FILE_DUPLICATE, &search_ctx));
        assert!(!enabled(menu::IDM_CLIPBOARD_PASTE, &search_ctx));
        assert!(!enabled(menu::IDM_DIR_NEW, &search_ctx));
        assert!(!enabled(menu::IDM_DIR_NEW_WITH_SELECTION, &search_ctx));
        assert!(!enabled(menu::IDM_FILE_NEW, &search_ctx));
    }

    /// Split / join are disabled without a target (a destination with a real entity alone is not
    /// enough).
    #[test]
    fn split_and_join_need_a_target_as_well_as_a_real_destination() {
        assert!(enabled(menu::IDM_FILE_SPLIT, &full()));
        assert!(enabled(menu::IDM_FILE_JOIN, &full()));
        let ctx = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_FILE_SPLIT, &ctx));
        assert!(!enabled(menu::IDM_FILE_JOIN, &ctx));
    }

    #[test]
    fn up_needs_a_parent() {
        assert!(enabled(menu::IDM_NAV_UP, &full()));
        let ctx = CommandContext {
            has_parent: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_NAV_UP, &ctx));
    }

    /// History back / forward (#900) are enabled only when the history has that direction. By
    /// breaking only one of them, it also pins that "back and forward are not mixed up".
    #[test]
    fn history_commands_need_history_in_that_direction() {
        assert!(enabled(menu::IDM_NAV_BACK, &full()));
        assert!(enabled(menu::IDM_NAV_FORWARD, &full()));

        let no_back = CommandContext {
            can_go_back: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_NAV_BACK, &no_back));
        assert!(enabled(menu::IDM_NAV_FORWARD, &no_back));

        let no_forward = CommandContext {
            can_go_forward: false,
            ..full()
        };
        assert!(enabled(menu::IDM_NAV_BACK, &no_forward));
        assert!(!enabled(menu::IDM_NAV_FORWARD, &no_forward));
    }

    /// The history list (#1389) is enabled if either back or forward exists. Disabled only when
    /// neither exists.
    #[test]
    fn history_list_needs_history_in_either_direction() {
        assert!(enabled(menu::IDM_NAV_HISTORY_LIST, &full()));

        let no_back = CommandContext {
            can_go_back: false,
            ..full()
        };
        assert!(enabled(menu::IDM_NAV_HISTORY_LIST, &no_back));

        let no_forward = CommandContext {
            can_go_forward: false,
            ..full()
        };
        assert!(enabled(menu::IDM_NAV_HISTORY_LIST, &no_forward));

        let neither = CommandContext {
            can_go_back: false,
            can_go_forward: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_NAV_HISTORY_LIST, &neither));
    }

    /// "Up" (moving to the parent) and history back are separate commands, and their enabled
    /// conditions are independent (#900). `IDM_NAV_UP` used to have the `back` alias, so typing
    /// `back` in the palette brought up the move to the parent.
    #[test]
    fn up_and_history_back_are_distinct() {
        let ctx = CommandContext {
            has_parent: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_NAV_UP, &ctx));
        assert!(
            enabled(menu::IDM_NAV_BACK, &ctx),
            "history can be followed even without a parent"
        );

        let up = by_id(menu::IDM_NAV_UP).expect("Up is registered");
        assert!(
            !up.aliases.contains(&"back"),
            "`back` is an alias dedicated to history back"
        );
    }

    // ===== Reflecting the check of toggle items (#1266) =====

    /// The targets of the check reflection, and the `CommandContext` rewrite that sets "only that
    /// state".
    ///
    /// So that the predicates (`Command::checked`) and the tests start from the same input, the way
    /// the state is brought in is gathered into this one table. If a separate ctx were built by
    /// hand for each item, even a mixed-up predicate (for example the grid predicate on the preview
    /// item) would turn green with a ctx where both are true. The rewrite that sets "only that
    /// state".
    type ToggleSetter = fn(&mut CommandContext);

    const CHECK_TOGGLES: &[(usize, ToggleSetter)] = &[
        (menu::IDM_VIEW_TREE, |c| c.tree_visible = true),
        (menu::IDM_VIEW_TOOLBAR, |c| c.toolbar_visible = true),
        (menu::IDM_VIEW_FOLDER_BAR, |c| c.folder_bar_visible = true),
        (menu::IDM_VIEW_STATUS_BAR, |c| c.status_bar_visible = true),
        (menu::IDM_VIEW_GRID, |c| c.grid_view = true),
        (menu::IDM_VIEW_SHOW_HIDDEN, |c| c.show_hidden = true),
        (menu::IDM_VIEW_FLATTEN_SUBFOLDERS, |c| c.flattened = true),
        (menu::IDM_VIEW_PREVIEW, |c| c.preview_visible = true),
        (menu::IDM_VIEW_INFO_PANE, |c| c.info_pane_visible = true),
        (menu::IDM_VIEW_PREVIEW_WINDOW, |c| c.preview_floating = true),
        (menu::IDM_VIEW_PREVIEW_WINDOW_TOPMOST, |c| {
            c.preview_window_topmost = true
        }),
        (menu::IDM_VIEW_AUTO_UPDATE, |c| c.auto_update_paused = true),
        (menu::IDM_VIEW_NAV_SYNC, |c| c.nav_sync_on = true),
        (menu::IDM_TREE_LOCK, |c| c.tree_locked = true),
        (menu::IDM_VIEW_SUSPEND_GLOBAL_HIDE, |c| {
            c.global_hide_suspended = true
        }),
        (menu::IDM_FILTER_HOLD, |c| c.filter_held = true),
        (menu::IDM_FILTER_HOLD_SCOPE, |c| c.held_filter_scoped = true),
    ];

    /// The 4 toggles of the View menu have a `checked` predicate and look at **only their own
    /// state** (#1266).
    ///
    /// It builds a ctx with only one item ON, evaluates the predicates of all items, and checks
    /// that only the item turned ON becomes true. This makes a mixed-up predicate (one that looks
    /// at another item's state) fail.
    #[test]
    fn view_toggles_check_only_their_own_state() {
        for (id, set) in CHECK_TOGGLES {
            let mut ctx = CommandContext::default();
            set(&mut ctx);
            for (other, _) in CHECK_TOGGLES {
                let c = by_id(*other).expect("the toggle item is registered");
                let checked = c
                    .checked
                    .unwrap_or_else(|| panic!("id {other} must have a checked predicate"));
                assert_eq!(
                    checked(&ctx),
                    other == id,
                    "checked of id {other} must look at only its own state (id {id} was turned ON)"
                );
            }
        }
    }

    /// In an all-OFF context no toggle is checked (#1266). Makes fail a predicate that is always
    /// true because it is dragged along by `Default` (a typo such as `|_| true`).
    #[test]
    fn view_toggles_are_unchecked_by_default() {
        let ctx = CommandContext::default();
        for (id, _) in CHECK_TOGGLES {
            let c = by_id(*id).expect("the toggle item is registered");
            let checked = c.checked.expect("it has a checked predicate");
            assert!(
                !checked(&ctx),
                "id {id} is not checked by default (all OFF)"
            );
        }
    }

    /// The check targets of the icon size tier (#883). They are not toggles (independent ON/OFF)
    /// but a **radio**: in any context exactly one of the three is checked. The way the state is
    /// held differs from [`CHECK_TOGGLES`] (one value rather than a bool), so the tables are
    /// separate.
    const CHECK_RADIOS: &[(
        usize,
        crate::presentation::itemviews::item_list_view::IconSize,
    )] = &[
        (
            menu::IDM_VIEW_ICON_SIZE_MEDIUM,
            crate::presentation::itemviews::item_list_view::IconSize::Medium,
        ),
        (
            menu::IDM_VIEW_ICON_SIZE_LARGE,
            crate::presentation::itemviews::item_list_view::IconSize::Large,
        ),
        (
            menu::IDM_VIEW_ICON_SIZE_EXTRA_LARGE,
            crate::presentation::itemviews::item_list_view::IconSize::ExtraLarge,
        ),
    ];

    /// The icon size tier (#883) is checked **exactly one at a time** whichever tier is current.
    ///
    /// Makes fail the states where a mixed-up predicate lights two (both Medium and Large checked
    /// although Large was chosen) or none (the current tier cannot be told). It is needed apart
    /// from the test on the `CHECK_TOGGLES` side — that one assumes "nothing is checked when all
    /// are OFF", whereas for a radio it is correct that one is always lit.
    #[test]
    fn icon_size_radios_check_exactly_the_current_step() {
        for (_, size) in CHECK_RADIOS {
            let ctx = CommandContext {
                icon_size: *size,
                ..CommandContext::default()
            };
            let checked_ids: Vec<usize> = CHECK_RADIOS
                .iter()
                .filter(|(id, _)| {
                    let c = by_id(*id).expect("the icon size item is registered");
                    let checked = c
                        .checked
                        .unwrap_or_else(|| panic!("id {id} must have a checked predicate"));
                    checked(&ctx)
                })
                .map(|(id, _)| *id)
                .collect();
            let expected: Vec<usize> = CHECK_RADIOS
                .iter()
                .filter(|(_, s)| s == size)
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(checked_ids, expected, "the check targets for {size:?}");
        }
    }

    /// The check targets of the pane split (#1496). Like the icon size tier it is a radio: in any
    /// context exactly one of the two is checked.
    ///
    /// **It cannot go into [`CHECK_TOGGLES`].** That table is built on the premise that "nothing is
    /// checked in the all-OFF default", but the single-pane side is `dual_pane == false` — that is,
    /// it is correct for it to be checked by default. Two exclusive items are derived from one
    /// bool, so the tables are separate.
    const CHECK_PANE_RADIOS: &[(usize, bool)] = &[
        (menu::IDM_VIEW_SINGLE_PANE, false),
        (menu::IDM_VIEW_DUAL_PANE, true),
    ];

    /// The pane split (#1496) is checked **exactly one at a time** in either state.
    ///
    /// If two are lit you cannot tell which is current, and if none is lit the menu says nothing
    /// about the current split state. If you forget to write the single-pane predicate as the
    /// negation of `dual_pane` (both look at `ctx.dual_pane`), **neither gets a check** in
    /// single-pane view — this fails here.
    #[test]
    fn pane_radios_check_exactly_the_current_mode() {
        for (_, dual) in CHECK_PANE_RADIOS {
            let ctx = CommandContext {
                dual_pane: *dual,
                ..CommandContext::default()
            };
            let checked_ids: Vec<usize> = CHECK_PANE_RADIOS
                .iter()
                .filter(|(id, _)| {
                    let c = by_id(*id).expect("the pane split item is registered");
                    let checked = c
                        .checked
                        .unwrap_or_else(|| panic!("id {id} must have a checked predicate"));
                    checked(&ctx)
                })
                .map(|(id, _)| *id)
                .collect();
            let expected: Vec<usize> = CHECK_PANE_RADIOS
                .iter()
                .filter(|(_, d)| d == dual)
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(
                checked_ids, expected,
                "the check targets for dual_pane={dual}"
            );
        }
    }

    /// The check targets of the grouping criterion (#880 / #1500). Like the icon size tier it is a
    /// radio: in any context exactly one of the 12 is checked ("No Grouping" is also one state).
    const CHECK_GROUP_RADIOS: &[(usize, Option<crate::application::item_model::SortRole>)] = &[
        (menu::IDM_VIEW_GROUP_NONE, None),
        (
            menu::IDM_VIEW_GROUP_NAME,
            Some(crate::application::item_model::SortRole::Name),
        ),
        (
            menu::IDM_VIEW_GROUP_TYPE,
            Some(crate::application::item_model::SortRole::Type),
        ),
        (
            menu::IDM_VIEW_GROUP_MODIFIED,
            Some(crate::application::item_model::SortRole::ModifiedTime),
        ),
        (
            menu::IDM_VIEW_GROUP_CREATED,
            Some(crate::application::item_model::SortRole::CreatedTime),
        ),
        (
            menu::IDM_VIEW_GROUP_SIZE,
            Some(crate::application::item_model::SortRole::Size),
        ),
        (
            menu::IDM_VIEW_GROUP_DATE_TAKEN,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::DateTaken,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_DIMENSIONS,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Dimensions,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_TITLE,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Title,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_ARTIST,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_ALBUM,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Album,
            )),
        ),
        (
            menu::IDM_VIEW_GROUP_PAGES,
            Some(crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::PageCount,
            )),
        ),
    ];

    /// Every [`SortRole`](crate::application::item_model::SortRole) (including the 6 metadata
    /// ones) is in the radio table [`CHECK_GROUP_RADIOS`], and its command is registered in the
    /// registry (#1500 / #2570). The listing in the popup (`group_menu`) is watched by
    /// `group_menu::tests::every_sort_role_has_an_entry_in_the_group_popup`, which has an
    /// exhaustive `match`.
    #[test]
    fn every_sort_role_has_a_group_menu_command() {
        use crate::application::item_model::SortRole;
        for role in [
            SortRole::Name,
            SortRole::Type,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
            SortRole::Size,
        ]
        .into_iter()
        .chain(
            crate::domain::item_metadata::MetadataField::ALL
                .into_iter()
                .map(SortRole::Metadata),
        ) {
            let listed = CHECK_GROUP_RADIOS
                .iter()
                .find(|(_, r)| *r == Some(role))
                .unwrap_or_else(|| panic!("{role:?} is not in the grouping radio table"))
                .0;
            let command = by_id(listed)
                .unwrap_or_else(|| panic!("no grouping command for {role:?} in the registry"));
            assert!(
                command.menu_key.is_none(),
                "{role:?}: the criterion goes in the popup, not on the menu bar"
            );
        }
    }

    /// The correspondence table of the secondary-key commands (#1462). It is an exhaustive
    /// `match`, so adding a new role makes this a compile error (preventing a then-by command from
    /// being left unlisted).
    fn then_command_for(role: crate::application::item_model::SortRole) -> usize {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        match role {
            SortRole::Name => menu::IDM_VIEW_SORT_THEN_NAME,
            SortRole::Size => menu::IDM_VIEW_SORT_THEN_SIZE,
            SortRole::ModifiedTime => menu::IDM_VIEW_SORT_THEN_MODIFIED,
            SortRole::CreatedTime => menu::IDM_VIEW_SORT_THEN_CREATED,
            SortRole::Type => menu::IDM_VIEW_SORT_THEN_TYPE,
            SortRole::Metadata(MetadataField::DateTaken) => menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
            SortRole::Metadata(MetadataField::Dimensions) => menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
            SortRole::Metadata(MetadataField::Title) => menu::IDM_VIEW_SORT_THEN_TITLE,
            SortRole::Metadata(MetadataField::Artist) => menu::IDM_VIEW_SORT_THEN_ARTIST,
            SortRole::Metadata(MetadataField::Album) => menu::IDM_VIEW_SORT_THEN_ALBUM,
            SortRole::Metadata(MetadataField::PageCount) => menu::IDM_VIEW_SORT_THEN_PAGES,
        }
    }

    /// The correspondence table of the primary-key commands (#1480 / #2571). It is an exhaustive
    /// `match`, so adding a new role makes this a compile error.
    fn sort_command_for(role: crate::application::item_model::SortRole) -> usize {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        match role {
            SortRole::Name => menu::IDM_VIEW_SORT_NAME,
            SortRole::Size => menu::IDM_VIEW_SORT_SIZE,
            SortRole::ModifiedTime => menu::IDM_VIEW_SORT_MODIFIED,
            SortRole::CreatedTime => menu::IDM_VIEW_SORT_CREATED,
            SortRole::Type => menu::IDM_VIEW_SORT_TYPE,
            SortRole::Metadata(MetadataField::DateTaken) => menu::IDM_VIEW_SORT_DATE_TAKEN,
            SortRole::Metadata(MetadataField::Dimensions) => menu::IDM_VIEW_SORT_DIMENSIONS,
            SortRole::Metadata(MetadataField::Title) => menu::IDM_VIEW_SORT_TITLE,
            SortRole::Metadata(MetadataField::Artist) => menu::IDM_VIEW_SORT_ARTIST,
            SortRole::Metadata(MetadataField::Album) => menu::IDM_VIEW_SORT_ALBUM,
            SortRole::Metadata(MetadataField::PageCount) => menu::IDM_VIEW_SORT_PAGES,
        }
    }

    /// Every `SortRole` has a "Then Sort by …" command, and it is checked only when the secondary
    /// keys contain that criterion (false for the same criterion as the primary key).
    #[test]
    fn every_sort_role_has_a_then_by_command() {
        use crate::application::item_model::{SortRole, SortSpec};
        use crate::domain::item_metadata::MetadataField;
        let all: Vec<SortRole> = [
            SortRole::Name,
            SortRole::Size,
            SortRole::ModifiedTime,
            SortRole::CreatedTime,
            SortRole::Type,
        ]
        .into_iter()
        .chain(MetadataField::ALL.map(SortRole::Metadata))
        .collect();
        for &role in &all {
            let id = then_command_for(role);
            let command = by_id(id).unwrap_or_else(|| panic!("no then-by for {role:?}"));
            let checked = command.checked.expect("then-by has checked");
            let ctx = |sort| CommandContext {
                sort: Some(sort),
                ..Default::default()
            };
            assert!(
                !checked(&ctx(SortSpec::single(role, false))),
                "false with the primary key alone"
            );
            assert!(
                !checked(&CommandContext::default()),
                "false for an uninitialized view"
            );
            let other = all.iter().copied().find(|r| *r != role).unwrap();
            let with_secondary = SortSpec::single(other, true).toggled_secondary(role);
            assert!(
                checked(&ctx(with_secondary)),
                "true if contained in the secondary keys"
            );
            // When the same criterion is the primary key (not in the secondary keys), it is false.
            let primary_is_role = SortSpec::single(role, false).toggled_secondary(other);
            assert!(
                !checked(&ctx(primary_is_role)),
                "false if {role:?} is the primary key"
            );
        }
        assert!(
            by_id(menu::IDM_VIEW_SORT_CLEAR_SECONDARY).is_some_and(|c| c.checked.is_none()),
            "the clear command has no checked"
        );
    }

    /// The grouping criterion (#880) is checked **exactly one at a time** whichever criterion is
    /// current.
    ///
    /// The 12 items, including "No Grouping", are exclusive. If two are lit here the current
    /// criterion cannot be read, and if none is lit the menu cannot tell "is it grouped now".
    #[test]
    fn group_role_radios_check_exactly_the_current_role() {
        for (_, role) in CHECK_GROUP_RADIOS {
            let ctx = CommandContext {
                group_role: *role,
                ..CommandContext::default()
            };
            let checked_ids: Vec<usize> = CHECK_GROUP_RADIOS
                .iter()
                .filter(|(id, _)| {
                    let c = by_id(*id).expect("the group item is registered");
                    let checked = c
                        .checked
                        .unwrap_or_else(|| panic!("id {id} must have a checked predicate"));
                    checked(&ctx)
                })
                .map(|(id, _)| *id)
                .collect();
            let expected: Vec<usize> = CHECK_GROUP_RADIOS
                .iter()
                .filter(|(_, r)| r == role)
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(checked_ids, expected, "the check targets for {role:?}");
        }
    }

    const SORT_ROLE_RADIOS: &[(usize, crate::application::item_model::SortRole)] = &[
        (
            menu::IDM_VIEW_SORT_NAME,
            crate::application::item_model::SortRole::Name,
        ),
        (
            menu::IDM_VIEW_SORT_SIZE,
            crate::application::item_model::SortRole::Size,
        ),
        (
            menu::IDM_VIEW_SORT_MODIFIED,
            crate::application::item_model::SortRole::ModifiedTime,
        ),
        (
            menu::IDM_VIEW_SORT_CREATED,
            crate::application::item_model::SortRole::CreatedTime,
        ),
        (
            menu::IDM_VIEW_SORT_TYPE,
            crate::application::item_model::SortRole::Type,
        ),
        (
            menu::IDM_VIEW_SORT_DATE_TAKEN,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::DateTaken,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_DIMENSIONS,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Dimensions,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_TITLE,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Title,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_ARTIST,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_ALBUM,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Album,
            ),
        ),
        (
            menu::IDM_VIEW_SORT_PAGES,
            crate::application::item_model::SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::PageCount,
            ),
        ),
    ];

    /// The id of each row of the table matches `sort_command_for`, the exhaustive `match`, and the
    /// 11 criteria are listed without duplicates.
    #[test]
    fn sort_role_radios_match_the_exhaustive_mapping() {
        use crate::application::item_model::SortRole;
        use crate::domain::item_metadata::MetadataField;
        for (id, role) in SORT_ROLE_RADIOS {
            assert_eq!(*id, sort_command_for(*role), "{role:?}");
        }
        assert_eq!(SORT_ROLE_RADIOS.len(), 5 + MetadataField::ALL.len());
        for field in MetadataField::ALL {
            let role = SortRole::Metadata(field);
            assert!(
                SORT_ROLE_RADIOS.iter().any(|(_, r)| *r == role),
                "{role:?} is not in the radio table"
            );
        }
    }

    fn sort_checked(id: usize, ctx: &CommandContext) -> bool {
        let c = by_id(id).expect("the sort item is registered");
        let checked = c
            .checked
            .unwrap_or_else(|| panic!("id {id} must have a checked predicate"));
        checked(ctx)
    }

    /// The sort criterion (#1480) is checked **exactly one at a time** for any criterion and any
    /// direction. If two are lit the current criterion cannot be read, and if none is lit the menu
    /// cannot tell the current order.
    #[test]
    fn sort_role_radios_check_exactly_the_current_role() {
        for (_, role) in SORT_ROLE_RADIOS {
            for descending in [false, true] {
                let ctx = CommandContext {
                    sort: Some(crate::application::item_model::SortSpec::single(
                        *role, descending,
                    )),
                    ..CommandContext::default()
                };
                let checked_ids: Vec<usize> = SORT_ROLE_RADIOS
                    .iter()
                    .filter(|(id, _)| sort_checked(*id, &ctx))
                    .map(|(id, _)| *id)
                    .collect();
                let expected: Vec<usize> = SORT_ROLE_RADIOS
                    .iter()
                    .filter(|(_, r)| r == role)
                    .map(|(id, _)| *id)
                    .collect();
                assert_eq!(checked_ids, expected, "{role:?} / descending={descending}");
            }
        }
    }

    /// Ascending and descending (#1480) are checked **exactly one of the two** regardless of the
    /// criterion.
    #[test]
    fn sort_direction_radios_check_exactly_one() {
        for (_, role) in SORT_ROLE_RADIOS {
            for descending in [false, true] {
                let ctx = CommandContext {
                    sort: Some(crate::application::item_model::SortSpec::single(
                        *role, descending,
                    )),
                    ..CommandContext::default()
                };
                let asc = sort_checked(menu::IDM_VIEW_SORT_ASCENDING, &ctx);
                let desc = sort_checked(menu::IDM_VIEW_SORT_DESCENDING, &ctx);
                assert_eq!(
                    asc, !descending,
                    "ascending / {role:?} descending={descending}"
                );
                assert_eq!(
                    desc, descending,
                    "descending / {role:?} descending={descending}"
                );
            }
        }
    }

    /// For an uninitialized view (`sort: None`) none of the 7 radios gets a check.
    #[test]
    fn sort_radios_are_unchecked_without_a_view() {
        let ctx = CommandContext {
            sort: None,
            ..CommandContext::default()
        };
        let ids = SORT_ROLE_RADIOS.iter().map(|(id, _)| *id).chain([
            menu::IDM_VIEW_SORT_ASCENDING,
            menu::IDM_VIEW_SORT_DESCENDING,
        ]);
        for id in ids {
            assert!(!sort_checked(id, &ctx), "id {id} should have no check");
        }
    }

    /// By default (no grouping) "No Grouping" gets the check (#880). If this became empty, the
    /// initial state when the menu is opened would look as if no radio is lit.
    #[test]
    fn group_role_defaults_to_the_no_grouping_radio() {
        let ctx = CommandContext::default();
        let none = by_id(menu::IDM_VIEW_GROUP_NONE).expect("registered");
        assert!((none.checked.expect("checked predicate"))(&ctx));
    }

    /// The icon size check is independent of the view mode toggle (#883). The tier is kept even in
    /// the Details view, so "it is not a grid, so the tier's check disappears too" is wrong.
    #[test]
    fn icon_size_check_does_not_depend_on_the_view_mode() {
        for grid_view in [false, true] {
            let ctx = CommandContext {
                icon_size: crate::presentation::itemviews::item_list_view::IconSize::Large,
                grid_view,
                ..CommandContext::default()
            };
            let large = by_id(menu::IDM_VIEW_ICON_SIZE_LARGE).expect("registered");
            assert!(
                (large.checked.expect("checked predicate"))(&ctx),
                "the current tier gets the check even with grid_view={grid_view}"
            );
        }
    }

    /// Only the toggles of the View menu, the icon size tiers, the grouping criteria and the two
    /// choices of the pane split have `checked` (#1266 / #883 / #880 / #1496). If it were attached
    /// to another command by mistake, a check would keep showing on an item whose state does not
    /// change when pressed.
    #[test]
    fn only_view_toggles_have_check_predicates() {
        let mut actual: Vec<usize> = COMMANDS
            .iter()
            .filter(|c| c.checked.is_some())
            .map(|c| c.id)
            .collect();
        actual.sort_unstable();
        let mut expected: Vec<usize> = CHECK_TOGGLES
            .iter()
            .map(|(id, _)| *id)
            .chain(CHECK_RADIOS.iter().map(|(id, _)| *id))
            .chain(CHECK_GROUP_RADIOS.iter().map(|(id, _)| *id))
            .chain(CHECK_PANE_RADIOS.iter().map(|(id, _)| *id))
            // The 5 sort criteria and the 2 directions (#1480).
            .chain(SORT_ROLE_RADIOS.iter().map(|(id, _)| *id))
            .chain([
                menu::IDM_VIEW_SORT_ASCENDING,
                menu::IDM_VIEW_SORT_DESCENDING,
                // The 5 secondary keys (#1462).
                menu::IDM_VIEW_SORT_THEN_NAME,
                menu::IDM_VIEW_SORT_THEN_SIZE,
                menu::IDM_VIEW_SORT_THEN_MODIFIED,
                menu::IDM_VIEW_SORT_THEN_CREATED,
                menu::IDM_VIEW_SORT_THEN_TYPE,
                // The 6 metadata secondary keys (#2571). The 6 primary keys come via
                // SORT_ROLE_RADIOS.
                menu::IDM_VIEW_SORT_THEN_DATE_TAKEN,
                menu::IDM_VIEW_SORT_THEN_DIMENSIONS,
                menu::IDM_VIEW_SORT_THEN_TITLE,
                menu::IDM_VIEW_SORT_THEN_ARTIST,
                menu::IDM_VIEW_SORT_THEN_ALBUM,
                menu::IDM_VIEW_SORT_THEN_PAGES,
            ])
            .collect();
        expected.sort_unstable();
        assert_eq!(
            actual, expected,
            "only the total of the 5 tables has checked"
        );
    }

    /// Applied to a real `HMENU`, `apply_menu_check` can set and clear checks (#1266).
    ///
    /// The unit tests of the predicates alone stay green even if the id specification of
    /// `CheckMenuItem` (`MF_BYCOMMAND`) or the construction of the flags is wrong and **all items
    /// are no-ops**. This test reads back the actual state on the menu side with `GetMenuState`.
    #[test]
    fn apply_menu_check_toggles_real_menu_items() {
        use windows::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, DestroyMenu, GetMenuState, MF_STRING,
        };

        unsafe {
            let hmenu = CreatePopupMenu().expect("the popup menu can be created");
            for (id, _) in CHECK_TOGGLES {
                AppendMenuW(hmenu, MF_STRING, *id, windows::core::w!("item"))
                    .expect("the item can be added");
            }

            let is_checked = |id: usize| -> bool {
                let s = GetMenuState(hmenu, id as u32, MF_BYCOMMAND);
                assert_ne!(s, u32::MAX, "id {id} exists in the menu");
                s & MF_CHECKED.0 != 0
            };

            // All OFF → nothing is checked.
            apply_menu_check(hmenu, &CommandContext::default());
            for (id, _) in CHECK_TOGGLES {
                assert!(
                    !is_checked(*id),
                    "id {id} is unchecked in the all-OFF context"
                );
            }

            // Turn them ON one at a time, and only that item is checked (= the previous check is
            // cleared too).
            for (id, set) in CHECK_TOGGLES {
                let mut ctx = CommandContext::default();
                set(&mut ctx);
                apply_menu_check(hmenu, &ctx);
                for (other, _) in CHECK_TOGGLES {
                    assert_eq!(
                        is_checked(*other),
                        other == id,
                        "with only id {id} turned ON, the check state of id {other} is wrong"
                    );
                }
            }

            let _ = DestroyMenu(hmenu);
        }
    }

    #[test]
    fn select_all_needs_items() {
        let ctx = CommandContext {
            has_items: false,
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_EDIT_SELECT_ALL, &ctx));
        assert!(enabled(menu::IDM_EDIT_SELECT_ALL, &full()));
    }

    #[test]
    fn wired_select_all_is_in_the_palette() {
        // "Select All" is already wired by `FileOpsHandler` (#677), so it is listed on the palette.
        // It also pins that it appears as a candidate only in a context with items (`needs_items`).
        let c = by_id(menu::IDM_EDIT_SELECT_ALL).expect("select-all is registered");
        assert!(c.in_palette, "the wired \"Select All\" is on the palette");
        assert!(
            c.aliases.iter().any(|a| a.is_ascii() && !a.is_empty()),
            "it has an alphabetic alias for palette filtering"
        );
        assert!(enabled(menu::IDM_EDIT_SELECT_ALL, &full()));
        assert!(!enabled(
            menu::IDM_EDIT_SELECT_ALL,
            &CommandContext::default()
        ));
    }

    #[test]
    fn view_toggles_are_always_enabled() {
        // The toggles of the view mode (#535) and the hidden file display (#835) can be switched
        // even in an empty folder.
        assert!(enabled(menu::IDM_VIEW_GRID, &CommandContext::default()));
        assert!(enabled(
            menu::IDM_VIEW_SHOW_HIDDEN,
            &CommandContext::default()
        ));
    }

    #[test]
    fn empty_context_disables_every_context_dependent_command() {
        let ctx = CommandContext::default();
        let gated = context_gated();
        assert!(
            !gated.is_empty(),
            "at least one context-dependent command exists"
        );
        for c in gated {
            assert!(
                !enabled(c.id, &ctx),
                "{} is disabled in an empty context",
                c.id
            );
        }
    }

    #[test]
    fn unknown_id_stays_enabled() {
        assert!(enabled(usize::MAX, &CommandContext::default()));
    }

    // ===== Fuzzy matching =====

    #[test]
    fn empty_query_matches_all() {
        assert_eq!(fuzzy_score("", "コピー"), Some(0));
    }

    #[test]
    fn no_match_returns_none() {
        assert_eq!(fuzzy_score("xyz", "コピー"), None);
    }

    #[test]
    fn prefix_beats_substring_beats_subsequence() {
        let prefix = fuzzy_score("set", "settings").unwrap();
        let substring = fuzzy_score("tin", "settings").unwrap();
        let subseq = fuzzy_score("stg", "settings").unwrap();
        assert!(
            prefix > substring,
            "prefix({prefix}) > substring({substring})"
        );
        assert!(
            substring > subseq,
            "substring({substring}) > subsequence({subseq})"
        );
    }

    #[test]
    fn shorter_target_scores_higher_on_prefix() {
        let short = fuzzy_score("co", "copy").unwrap();
        let long = fuzzy_score("co", "copy files here").unwrap();
        assert!(short > long);
    }

    #[test]
    fn case_insensitive() {
        assert!(fuzzy_score("COPY", "copy").is_some());
        assert!(fuzzy_score("copy", "COPY").is_some());
    }

    #[test]
    fn best_score_matches_via_alias() {
        assert!(best_score("cp", "コピー", "copy", &["cp"]).is_some());
        assert!(best_score("config", "設定", "settings", &["config"]).is_some());
        assert_eq!(best_score("zzz", "コピー", "copy", &["cp"]), None);
    }

    #[test]
    fn best_score_takes_the_maximum() {
        // A query that falls short of an exact match gets the maximum of the feature name / command
        // name / aliases.
        let via_name = best_score("set", "設定", "settings", &[]).unwrap();
        assert_eq!(via_name, fuzzy_score("set", "settings").unwrap());
    }

    // ===== The 3-layer structure of command names / aliases (#1355) =====

    /// The word form convention is shared with user-defined commands (#1344)
    /// ([`is_well_formed_word`]).
    use super::is_well_formed_word as is_well_formed;

    #[test]
    fn command_names_are_well_formed() {
        for c in COMMANDS {
            assert!(
                is_well_formed(c.name),
                "command name '{}' violates the word form convention ({})",
                c.name,
                c.name_key
            );
            for a in c.aliases {
                assert!(
                    is_well_formed(a),
                    "alias '{a}' violates the word form convention ({})",
                    c.name_key
                );
            }
        }
    }

    /// No two commands read the same in any catalog (#2985).
    ///
    /// The key bindings panel lists every command by this name, so two commands with one name are
    /// two rows that nobody can tell apart. Key parity cannot see it: both keys exist. A language
    /// can merge two English words into one (`place` and `location`), so every catalog is read.
    /// Case and the access key are ignored, because they do not tell two rows apart for a reader.
    #[test]
    fn no_two_commands_share_a_name_in_any_catalog() {
        use crate::presentation::dialogs::layout_constants::ftl_message;
        use std::collections::BTreeMap;

        let catalogs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/i18n");
        let locales: Vec<String> = std::fs::read_dir(&catalogs)
            .expect("reading the catalog directory")
            .map(|entry| {
                let entry = entry.expect("reading a catalog entry");
                entry.file_name().to_string_lossy().into_owned()
            })
            .collect();
        // Guard against vacuity: the check says nothing without catalogs and commands to compare.
        assert!(locales.len() >= 2, "only these catalogs: {locales:?}");
        assert!(COMMANDS.len() >= 200, "only {} commands", COMMANDS.len());

        for locale in &locales {
            let mut owners: BTreeMap<String, Vec<&str>> = BTreeMap::new();
            for c in COMMANDS {
                let text = ftl_message(locale, c.name_key);
                let name = text.split("(&").next().unwrap_or_default();
                let name = name.replace('&', "").trim().to_lowercase();
                owners.entry(name).or_default().push(c.name_key);
            }
            owners.retain(|_, keys| keys.len() > 1);
            assert!(owners.is_empty(), "shared names in {locale}: {owners:?}");
        }
    }

    /// The word space made of command names and aliases together is **unique overall** (#1355 /
    /// #1325).
    ///
    /// The comparison is done in the form with the hyphens dropped. As long as matching
    /// ([`best_score`]) treats `copy-path` and `copypath` as the same word, uniqueness must be
    /// guaranteed in that form too, or "something meant as another name that is actually the same
    /// word" would be missed. Commands not listed on the palette are looked at too, in order to
    /// reserve the namespace without gaps (it becomes the assignment target of user-defined
    /// commands, #1344).
    #[test]
    fn aliases_are_globally_unique() {
        let mut owner: std::collections::HashMap<String, (&str, &str)> =
            std::collections::HashMap::new();
        for c in COMMANDS {
            for word in std::iter::once(c.name).chain(c.aliases.iter().copied()) {
                let key = normalize_word(word);
                if let Some((prev_word, prev_key)) = owner.insert(key, (word, c.name_key)) {
                    panic!(
                        "word '{word}' ({}) collides with '{prev_word}' ({prev_key})",
                        c.name_key
                    );
                }
            }
        }
    }

    /// An alias can also be looked up with [`by_name`] (#1528).
    ///
    /// The lookup of `[keybindings]` goes through here. The built-in aliases are held as reserved
    /// words on the user-defined command side (`builtin_words` of `user_entries`), so if this
    /// looked only at names they would become "words that nobody can use".
    #[test]
    fn by_name_resolves_aliases() {
        for c in COMMANDS {
            for a in c.aliases {
                assert_eq!(
                    by_name(a).map(|hit| hit.id),
                    Some(c.id),
                    "alias '{a}' ({}) cannot be looked up",
                    c.name_key
                );
            }
        }
    }

    /// "Reopen closed tab" (#1343) reaches the same command by name or by alias.
    ///
    /// While [`by_name_resolves_aliases`] checks all aliases of all commands together, this command
    /// has no default key, like the 15 of #1428, so here it pins by name that both the palette name
    /// and the alias `undo-close-tab` (browser convention) can actually be looked up.
    #[test]
    fn reopen_closed_tab_is_reachable_by_name_and_alias() {
        let by_display_name = by_name("reopen-closed-tab").map(|c| c.id);
        let by_alias = by_name("undo-close-tab").map(|c| c.id);
        assert_eq!(by_display_name, Some(menu::IDM_TAB_REOPEN_CLOSED));
        assert_eq!(by_alias, Some(menu::IDM_TAB_REOPEN_CLOSED));
    }

    /// This command has no binding in the default binding table (`BINDINGS`).
    fn has_no_default_binding(id: usize) -> bool {
        binding::BINDINGS.iter().all(|b| b.command != id)
    }

    /// "Lock Tab" (`toggle-tab-lock`, #1395) **has no default key** and appears on the palette. It
    /// has no `checked` (`IDM_TAB_*` is not on the menu bar. The check is looked up by the tab's
    /// right-click menu from the clicked tab).
    #[test]
    fn toggle_tab_lock_command_is_registered() {
        let command = by_name("toggle-tab-lock").expect("'toggle-tab-lock' is not registered");
        assert_eq!(command.id, menu::IDM_TAB_TOGGLE_LOCK);
        assert!(
            has_no_default_binding(command.id),
            "should have no default key"
        );
        assert!(
            command.checked.is_none(),
            "not on the menu bar, so it has no predicate"
        );
        assert!(command.in_palette, "should appear on the command palette");
        assert!(
            command.menu_key.is_some(),
            "should have a label for the right-click menu"
        );
    }

    /// "Rename tab" (`tab-rename`, #1437) has the same form as `toggle-tab-lock` — no default key,
    /// it appears on the palette, and it also has a label for the right-click menu.
    #[test]
    fn tab_rename_command_is_registered() {
        let command = by_name("tab-rename").expect("'tab-rename' is not registered");
        assert_eq!(command.id, menu::IDM_TAB_RENAME);
        assert!(
            has_no_default_binding(command.id),
            "should have no default key"
        );
        assert!(command.in_palette, "should appear on the command palette");
        assert!(
            command.menu_key.is_some(),
            "should have a label for the right-click menu"
        );
    }

    /// The 4 tab set commands (#1396) have no default key and appear on the palette. "Save" and
    /// "Open" are also lined up in the tab's right-click menu, so they have a `menu_key`, but
    /// "Append" and "Delete" are on neither the menu bar nor the right-click menu (command palette
    /// only), so they have none.
    #[test]
    fn tab_set_commands_are_registered() {
        for (name, id, has_menu_key) in [
            ("tab-set-save", menu::IDM_TAB_SET_SAVE, true),
            ("tab-set-open", menu::IDM_TAB_SET_OPEN, true),
            ("tab-set-append", menu::IDM_TAB_SET_APPEND, false),
            ("tab-set-delete", menu::IDM_TAB_SET_DELETE, false),
        ] {
            let command = by_name(name).unwrap_or_else(|| panic!("'{name}' is not registered"));
            assert_eq!(command.id, id);
            assert!(
                has_no_default_binding(command.id),
                "'{name}' should have no default key"
            );
            assert!(
                command.in_palette,
                "'{name}' should appear on the command palette"
            );
            assert!(command.checked.is_none(), "'{name}' is not on the menu bar");
            assert_eq!(
                command.menu_key.is_some(),
                has_menu_key,
                "the presence of menu_key for '{name}' differs from the expectation"
            );
        }
    }

    /// A command name beats an alias (#1528).
    ///
    /// The word space is unique ([`aliases_are_globally_unique`]), so at present the two never
    /// conflict, but unless [`by_name`] keeps the tiers of matching separate, the moment one alias
    /// with the same spelling as a name is added, the existing name is swallowed by another
    /// command. It is pinned by having every command resolve to itself.
    #[test]
    fn by_name_prefers_names_over_aliases() {
        for c in COMMANDS {
            assert_eq!(
                by_name(c.name).map(|hit| hit.id),
                Some(c.id),
                "command name '{}' does not resolve to itself",
                c.name
            );
        }
    }

    /// The command names of `A` / `I` match their actual behavior (#1528).
    ///
    /// `A` is NextFiler's own **attribute change dialog**, and `I` is the **shell property sheet**.
    /// Formerly the former was `properties` and the latter `shell-properties`, so the behavior one
    /// would associate with the name was reversed. The `properties` family of spellings is an alias
    /// on the `I` side, and the test also checks that it **does not point at `A`**.
    #[test]
    fn attribute_and_information_names_match_their_behavior() {
        assert_eq!(
            by_name("attributes").map(|c| c.id),
            Some(menu::IDM_FILE_PROPERTIES)
        );
        assert_eq!(
            by_name("information").map(|c| c.id),
            Some(menu::IDM_FILE_INFO)
        );
        for word in ["properties", "prop", "property", "shell-properties"] {
            assert_eq!(
                by_name(word).map(|c| c.id),
                Some(menu::IDM_FILE_INFO),
                "'{word}' does not point at the shell properties"
            );
        }
        // The tree versions are aligned to the same spelling. The old names can be looked up as
        // aliases.
        assert_eq!(
            by_name("folder-information").map(|c| c.id),
            Some(menu::IDM_TREE_INFO)
        );
        assert_eq!(
            by_name("folder-info").map(|c| c.id),
            Some(menu::IDM_TREE_INFO)
        );
    }

    #[test]
    fn exact_name_beats_exact_alias_beats_prefix() {
        let exact_name = best_score("copy", "コピー", "copy", &[]).unwrap();
        let exact_alias = best_score("cp", "コピー", "copy", &["cp"]).unwrap();
        let prefix = best_score("cop", "コピー", "copy", &[]).unwrap();
        assert!(exact_name > exact_alias, "{exact_name} > {exact_alias}");
        assert!(exact_alias > prefix, "{exact_alias} > {prefix}");
    }

    /// Typing the name run together without hyphens is also treated as an exact match.
    #[test]
    fn exact_match_ignores_hyphens() {
        let hyphenated = best_score("copy-path", "フルパスのコピー", "copy-path", &[]);
        let squashed = best_score("copypath", "フルパスのコピー", "copy-path", &[]);
        assert_eq!(hyphenated, squashed);
        assert_eq!(squashed, Some(SCORE_EXACT_NAME));
    }

    #[test]
    fn every_palette_command_has_an_ascii_name() {
        // Every palette command can be reached with an alphabetic query (the command name).
        for c in COMMANDS.iter().filter(|c| c.in_palette) {
            assert!(
                c.name.is_ascii() && !c.name.is_empty(),
                "{} has no alphabetic command name",
                c.name_key
            );
        }
    }

    // ===== The order of the palette (#1355) =====
    //
    // The sorting is held by [`palette_candidates`]. The UI side (`omnibar_controller`) only calls
    // it, so the order checked here is, as it is, the order of the dropdown on a real machine.

    /// A palette with only built-ins, without user-defined commands (#1344).
    fn palette(query: &str, ctx: &CommandContext) -> Vec<PaletteEntry> {
        palette_candidates(query, ctx, &[])
    }

    /// The id of the built-in command a candidate points at (`None` for a user-defined command).
    fn builtin_id(entry: &PaletteEntry) -> Option<usize> {
        match entry.target {
            PaletteTarget::Builtin(id) => Some(id),
            PaletteTarget::UserCommand(_) => None,
        }
    }

    /// Regression of #1325. `duplicate` / `dup` put "Duplicate" at the top, and `duplicates` puts
    /// "Find duplicate files" at the top. In the days of the alias collision the former were taken
    /// by "Find duplicate files".
    #[test]
    fn duplicate_queries_resolve_to_the_intended_command() {
        let ctx = full();
        for q in ["duplicate", "dup"] {
            let top = palette(q, &ctx);
            assert_eq!(
                top.first().and_then(builtin_id),
                Some(menu::IDM_FILE_DUPLICATE),
                "the top of '{q}' is not \"Duplicate\""
            );
        }
        let top = palette("duplicates", &ctx);
        assert_eq!(
            top.first().and_then(builtin_id),
            Some(menu::IDM_TOOLS_FIND_DUPLICATES),
            "the top of 'duplicates' is not \"Find duplicate files\""
        );
    }

    /// Typing a command name always puts that command first (a consequence of the word space being
    /// unique).
    #[test]
    fn typing_a_command_name_puts_that_command_first() {
        let ctx = full();
        for c in COMMANDS.iter().filter(|c| c.in_palette) {
            let candidates = palette(c.name, &ctx);
            assert_eq!(
                candidates.first().and_then(builtin_id),
                Some(c.id),
                "the top of '{}' is not {}",
                c.name,
                c.name_key
            );
        }
    }

    /// Commands that cannot run do not appear as candidates (the filtering of #876 is carried by
    /// `palette_candidates`).
    #[test]
    fn palette_candidates_exclude_disabled_commands() {
        let empty = CommandContext::default();
        assert!(
            !palette("copy", &empty)
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_EDIT_COPY)),
            "Copy appears as a candidate in a context with no target"
        );
        assert!(
            palette("copy", &full())
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_EDIT_COPY))
        );
    }

    /// **`scope` is not a condition for being listed on the palette** (found by the in-app
    /// verification of #1479).
    ///
    /// The placement-family commands of `Scope::List` appear as candidates even in a context where
    /// the tree has the focus (`list_focused: false`) if there is a target — because what
    /// `palette_candidates` looks at is only `in_palette` and `enabled`, and what reads `scope` is
    /// the key binding table (`keyboard::binding`).
    ///
    /// The comments and the specification long said "do not show them on the palette while the
    /// tree has the focus", but **there was not a single test that checked it**. The description
    /// was corrected to match the measurement, so the actual listing condition is pinned here.
    ///
    /// As a control it also checks that a command that really does look at `list_focused` (#1412)
    /// vanishes in the same context — **merely having everything appear because the listing
    /// condition itself is broken** would not be evidence that "`scope` has no effect".
    #[test]
    fn placement_commands_are_listed_even_when_the_tree_has_focus() {
        let tree = CommandContext {
            list_focused: false,
            ..full()
        };
        for (query, id) in [
            ("copy-keep-folders", menu::IDM_EDIT_COPY_KEEP_FOLDERS),
            ("move-keep-folders", menu::IDM_EDIT_MOVE_KEEP_FOLDERS),
            ("copy-flatten", menu::IDM_EDIT_COPY_FLATTEN),
            ("move-flatten", menu::IDM_EDIT_MOVE_FLATTEN),
            ("copy-as", menu::IDM_EDIT_COPY_AS),
            ("move-as", menu::IDM_EDIT_MOVE_AS),
        ] {
            assert!(
                palette(query, &tree)
                    .iter()
                    .any(|c| builtin_id(c) == Some(id)),
                "{query} appears as a candidate even when the tree has the focus (scope is not a listing condition)"
            );
        }
        assert!(
            !palette("new-folder-with-selection", &tree)
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_DIR_NEW_WITH_SELECTION)),
            "control: a command that looks at `list_focused` vanishes in this context (the listing condition is alive)"
        );
        assert!(
            !palette("lift-contents", &tree)
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_EDIT_LIFT_CONTENTS)),
            "lift (#1439) also looks at `list_focused`, so it vanishes in this context"
        );
    }

    /// "Lift Folder Contents" (#1439) is enabled only in a **place that is writable and where the
    /// list has a selection**. The destination is fixed to the current location, so it follows the
    /// same rule as moving the selected items into a new folder (#1412)
    /// (`needs_writable_and_list_target`).
    #[test]
    fn lift_contents_needs_a_list_selection() {
        assert!(enabled(menu::IDM_EDIT_LIFT_CONTENTS, &full()));

        for (why, ctx) in [
            (
                "there is no selection",
                CommandContext {
                    has_target: false,
                    ..full()
                },
            ),
            (
                "the tree has the focus",
                CommandContext {
                    list_focused: false,
                    ..full()
                },
            ),
            (
                "the current location is read-only",
                CommandContext {
                    writable: false,
                    ..full()
                },
            ),
        ] {
            assert!(
                !enabled(menu::IDM_EDIT_LIFT_CONTENTS, &ctx),
                "should be disabled when {why}"
            );
        }
    }

    /// Regression of #1326. In a context where the Recycle Bin is not open, restore is not on the
    /// palette.
    ///
    /// It used to be `enabled: always`, so it appeared as a candidate in an ordinary folder too,
    /// and running it ended in an unreachable command: a modal saying "no items to restore were
    /// found in the Recycle Bin" (if there was a target), or no reaction if there was no target.
    /// **The `full()` side is checked as well** — merely making the enabled condition stricter,
    /// so that it no longer appears inside the Recycle Bin either, would not count as a fix.
    #[test]
    fn restore_commands_appear_only_inside_the_recycle_bin() {
        let outside = CommandContext {
            in_recycle_bin: false,
            ..full()
        };
        for (query, id) in [
            ("restore", menu::IDM_EDIT_RESTORE),
            ("restore-all", menu::IDM_EDIT_RESTORE_ALL),
        ] {
            assert!(
                !palette(query, &outside)
                    .iter()
                    .any(|c| builtin_id(c) == Some(id)),
                "'{}' appears as a candidate outside the Recycle Bin",
                query
            );
            assert!(
                palette(query, &full())
                    .iter()
                    .any(|c| builtin_id(c) == Some(id)),
                "'{}' does not appear as a candidate inside the Recycle Bin",
                query
            );
        }
    }

    /// Restore all does not depend on the selection (the target is the contents of the Recycle Bin
    /// itself). Restore needs a selection.
    #[test]
    fn restore_all_ignores_the_selection_but_restore_does_not() {
        let no_target = CommandContext {
            has_target: false,
            ..full()
        };
        assert!(!enabled(menu::IDM_EDIT_RESTORE, &no_target));
        assert!(enabled(menu::IDM_EDIT_RESTORE_ALL, &no_target));
    }

    /// Inside the Recycle Bin, **only the delete family** is enabled even though the target is not
    /// in a writable place (#1600).
    ///
    /// It builds the actual context when the Recycle Bin is open — `ShellFileSystem` has no
    /// `as_writable()`, so `command_context` passes false into `writable` / `target_writable`. If
    /// delete and permanent delete could not be pressed in this state, "Empty Recycle Bin" =
    /// everything at once would be the only means left (this Issue).
    ///
    /// **The rename side is checked as well.** Recycle Bin items have no `rename` verb, so opening
    /// that far would create "can be pressed but has no effect". It pins that the range where the
    /// enabled condition was loosened stays at delete.
    #[test]
    fn delete_commands_are_enabled_inside_the_recycle_bin() {
        let bin = CommandContext {
            writable: false,
            target_writable: false,
            in_recycle_bin: true,
            ..full()
        };
        for id in [menu::IDM_EDIT_DELETE, menu::IDM_EDIT_DELETE_PERMANENT] {
            assert!(enabled(id, &bin), "id={id} stays dimmed in the Recycle Bin");
        }
        for id in [
            menu::IDM_EDIT_RENAME,
            menu::IDM_BATCH_RENAME,
            menu::IDM_EDIT_MOVE,
            menu::IDM_FILE_DUPLICATE,
            menu::IDM_FILE_TIMESTAMP,
            menu::IDM_FILE_UNBLOCK,
        ] {
            assert!(!enabled(id, &bin), "id={id} is open too in the Recycle Bin");
        }
        // Without a target the delete family is disabled too (merely having the Recycle Bin open
        // does not make it pressable).
        assert!(!enabled(
            menu::IDM_EDIT_DELETE,
            &CommandContext {
                has_target: false,
                ..bin
            }
        ));
    }

    /// Emptying the Recycle Bin can be run even when the Recycle Bin is not open (because the
    /// target is the Recycle Bin itself, not the current location. The same as Explorer).
    #[test]
    fn empty_recycle_bin_is_reachable_from_anywhere() {
        assert!(enabled(
            menu::IDM_EDIT_EMPTY_RECYCLE_BIN,
            &CommandContext::default()
        ));
        assert!(
            palette("empty-recycle-bin", &CommandContext::default())
                .iter()
                .any(|c| builtin_id(c) == Some(menu::IDM_EDIT_EMPTY_RECYCLE_BIN))
        );
    }

    /// The command that opens the Virtual Trash can be run from anywhere, and it appears on the
    /// palette by its aliases too (#1434).
    #[test]
    fn open_virtual_trash_is_reachable_from_anywhere() {
        assert!(enabled(
            menu::IDM_GO_VIRTUAL_TRASH,
            &CommandContext::default()
        ));
        for query in ["open-virtual-trash", "vtrash", "virtual-trash"] {
            assert!(
                palette(query, &CommandContext::default())
                    .iter()
                    .any(|c| builtin_id(c) == Some(menu::IDM_GO_VIRTUAL_TRASH)),
                "{query} does not appear on the palette"
            );
        }
    }

    /// With an empty query every palette command that can run appears (the list right after
    /// opening).
    #[test]
    fn empty_query_lists_every_enabled_palette_command() {
        let ctx = full();
        let expected = COMMANDS
            .iter()
            .filter(|c| c.in_palette && (c.enabled)(&ctx))
            .count();
        assert_eq!(palette("", &ctx).len(), expected);
    }

    /// A dropdown row shows the command name next to the feature name.
    #[test]
    fn palette_label_always_appends_the_command_name() {
        let row = palette("onedrive-login", &full())
            .into_iter()
            .find(|e| builtin_id(e) == Some(menu::IDM_NET_ODP_LOGIN))
            .expect("onedrive-login is not among the candidates");
        assert!(row.label.ends_with("  —  onedrive-login"), "{}", row.label);
    }

    // ===== Listing of user-defined commands (#1344) =====

    /// One user-defined command that can be named.
    fn user(alias: &str, display: &str, index: usize) -> user_entries::UserEntry {
        user_entries::UserEntry {
            index,
            alias: alias.to_string(),
            display: display.to_string(),
        }
    }

    /// The alias of the user-defined command a candidate points at (`None` for a built-in).
    fn user_alias(entry: &PaletteEntry) -> Option<&str> {
        match &entry.target {
            PaletteTarget::UserCommand(alias) => Some(alias),
            PaletteTarget::Builtin(_) => None,
        }
    }

    /// The exact match of an alias comes first at the same top tier as built-in commands.
    ///
    /// If it were dropped to a tier below the built-ins, typing `winmerge` would line up the
    /// built-in commands that match partially first, and the requirement of #1344 that they "line
    /// up as first-class" could not be met.
    #[test]
    fn a_user_command_alias_matches_at_the_top_tier() {
        let entries = [user("winmerge", "差分を取る", 0)];
        let top = palette_candidates("winmerge", &full(), &entries);

        assert_eq!(top.first().and_then(user_alias), Some("winmerge"));
        assert!(top[0].label.ends_with("  —  winmerge"), "{}", top[0].label);
    }

    /// **A candidate carries the alias, not the position index** (PR #1534 review P2).
    ///
    /// If it carried the index, and the config were edited externally between showing the
    /// candidates and choosing one so that a different registration took the same position, an
    /// external process different from the one chosen on screen would be started. The alias
    /// represents the identity of the registration, so even when looked up again at execution time
    /// the target does not drift.
    #[test]
    fn a_user_command_candidate_carries_its_alias_not_its_position() {
        // Two snapshots that differ only in position. With the same alias they give the same
        // execution target.
        let first = palette_candidates("winmerge", &full(), &[user("winmerge", "差分", 0)]);
        let moved = palette_candidates("winmerge", &full(), &[user("winmerge", "差分", 7)]);
        assert_eq!(first[0].target, moved[0].target);
        assert_eq!(
            first[0].target,
            PaletteTarget::UserCommand("winmerge".to_string())
        );
    }

    /// It can be looked up by the display name (Japanese) too. The advantage of being typeable with
    /// an IME is the same as the built-in feature names.
    #[test]
    fn a_user_command_is_reachable_by_its_display_name() {
        let entries = [user("winmerge", "差分を取る", 0)];
        assert!(
            palette_candidates("差分", &full(), &entries)
                .iter()
                .any(|e| user_alias(e) == Some("winmerge"))
        );
    }

    /// Even in a context that removes built-in commands by filtering, user-defined commands stay as
    /// candidates.
    ///
    /// Whether it can run is decided by whether the values of the argument macros are available,
    /// which [`CommandContext`] cannot express. If it were dropped here, "even a registration that
    /// uses only `$D` would vanish just by switching to single-pane view".
    #[test]
    fn user_commands_ignore_the_command_context() {
        let entries = [user("winmerge", "差分を取る", 0)];
        let empty = CommandContext::default();
        assert!(
            palette_candidates("winmerge", &empty, &entries)
                .iter()
                .any(|e| user_alias(e) == Some("winmerge"))
        );
    }

    /// With an empty query everything lines up together with the built-ins (built-ins first,
    /// user-defined after).
    #[test]
    fn an_empty_query_lists_user_commands_after_the_builtins() {
        let ctx = full();
        let entries = [user("winmerge", "差分を取る", 0), user("term", "端末", 1)];
        let all = palette_candidates("", &ctx, &entries);

        assert_eq!(all.len(), palette("", &ctx).len() + entries.len());
        assert_eq!(
            all.iter()
                .rev()
                .take(2)
                .filter_map(user_alias)
                .collect::<Vec<_>>(),
            vec!["term", "winmerge"]
        );
    }

    /// Focusing the address bar can be started from the palette (#1526).
    ///
    /// It is the entry point in place of giving up the default key `4`, so if `in_palette` were
    /// taken back, the only way to reach it from the keyboard would be `Tab` cycling (#1532). That
    /// the binding was removed is watched by `focus_address_bar_has_no_default_binding` in
    /// binding.rs.
    #[test]
    fn focus_address_bar_is_in_the_palette() {
        let c = by_name("focus-address-bar").expect("focus-address-bar cannot be looked up");
        assert!(c.in_palette, "it has been taken off the palette");
        // It is checked as far as actually appearing among the candidates (even if `in_palette` is
        // set, it does not appear if `enabled` narrows it out). The subject is **the order of the
        // palette**, not the lookup, so `by_name` cannot stand in for it.
        for query in ["focus-address-bar", "address"] {
            assert_eq!(
                palette(query, &full()).first().and_then(builtin_id),
                Some(c.id),
                "'{query}' does not put the address bar as the top candidate"
            );
        }
    }

    /// The naming convention and all command names are in the documentation (work item 6 of
    /// #1355).
    ///
    /// As long as the table is synced by hand, drift will surely occur. It reads the catalog
    /// directly and matches against it (the same method as
    /// `every_message_key_is_translated_in_both_locales` of `cheat_sheet`).
    #[test]
    fn command_names_are_documented() {
        const DOC: &str = include_str!("../../docs/dev/specs/operations/commands.md");
        for c in COMMANDS {
            assert!(
                DOC.contains(&format!("`{}`", c.name)),
                "command name '{}' is not in commands.md ({})",
                c.name,
                c.name_key
            );
        }
    }

    /// Commands that are given no glyph because it makes little sense to put them on the command
    /// bar (#2606).
    ///
    /// Commands with `in_palette = false` (`WM_COMMAND` not wired = pressing them from the bar does
    /// not work) are treated as out of scope even if they are not written here.
    const NOT_FOR_COMMAND_BAR: &[&str] = &[
        // Depend on the context of the cursor, the focus and key operation.
        "prev-drive",
        "next-drive",
        "focus-other-pane",
        "focus-left-pane",
        "focus-right-pane",
        "mark-to-end",
        "mark-to-start",
        "mark-range-from-last",
        "cursor-first",
        "cursor-last",
        "extend-to-first",
        "extend-to-last",
        "focus-address-bar",
        "move-tab-left",
        "move-tab-right",
        "switch-side-pane-tab",
        // Rare operations such as toggling the display of the bar itself and settings import /
        // export.
        "exit",
        "tab-set-append",
        "tab-set-delete",
        "toggle-toolbar",
        "toggle-folder-bar",
        "toggle-status-bar",
        "toggle-held-filter-scope",
        "reset-view-props",
        "settings-export",
        "settings-import",
        "center-window",
        // Only for the right-click menus of tabs, the preview and archives.
        "duplicate-tab",
        "move-tab-to-other-pane",
        "copy-tab-to-other-pane",
        "close-other-tabs",
        "close-left-tabs",
        "close-right-tabs",
        "tab-rename",
        "toggle-preview-window-topmost",
        "preview-encoding",
        "preview-load-full",
        "preview-load-excluded",
        "preview-rotate-left",
        "preview-rotate-right",
        "preview-flip-horizontal",
        "preview-flip-vertical",
        "preview-actual-size",
        "preview-fit",
        "preview-copy-image",
        "preview-copy-text",
        "preview-next",
        "preview-prev",
        "preview-slideshow",
        "archive-encoding",
        "archive-password",
        // Individual items of a family. The entry-point menu commands (sort-menu / group-menu /
        // toggle-grid) are enough.
        "icon-size-medium",
        "icon-size-large",
        "icon-size-extra-large",
        "sort-by-name",
        "sort-by-size",
        "sort-by-modified",
        "sort-by-created",
        "sort-by-type",
        "sort-by-date-taken",
        "sort-by-dimensions",
        "sort-by-title",
        "sort-by-artist",
        "sort-by-album",
        "sort-by-pages",
        "sort-ascending",
        "sort-descending",
        "sort-next-role",
        "sort-prev-role",
        "sort-then-by-name",
        "sort-then-by-size",
        "sort-then-by-modified",
        "sort-then-by-created",
        "sort-then-by-type",
        "sort-then-by-date-taken",
        "sort-then-by-dimensions",
        "sort-then-by-title",
        "sort-then-by-artist",
        "sort-then-by-album",
        "sort-then-by-pages",
        "sort-clear-secondary",
        "group-none",
        "group-by-name",
        "group-by-type",
        "group-by-modified",
        "group-by-created",
        "group-by-size",
        "group-by-date-taken",
        "group-by-dimensions",
        "group-by-title",
        "group-by-artist",
        "group-by-album",
        "group-by-pages",
        // Account operations and new connections per destination (reachable from connection
        // management).
        "smb-connect",
        "sftp-connect",
        "ftp-connect",
        "webdav-connect",
        "s3-connect",
        "seafile-connect",
        "mega-connect",
        "m365-login",
        "m365-logout",
        "onedrive-login",
        "onedrive-logout",
        "google-drive-login",
        "google-drive-logout",
        "dropbox-login",
        "dropbox-logout",
        "box-login",
        "box-logout",
        "pcloud-login",
        "pcloud-logout",
    ];

    /// A wired command falls into exactly one of "has a glyph" and "out of scope" (#2606).
    ///
    /// It fails if a command is added with neither a glyph nor an out-of-scope classification (put
    /// on the bar it would silently get a stand-in picture). If a Fluent glyph cannot express it,
    /// add a custom icon (#2607, `glyph_icon::CUSTOM_ICONS`). It also fails if an out-of-scope
    /// command is given a glyph, or if the list becomes a no-op because a name was changed.
    #[test]
    fn command_bar_glyph_inventory_is_complete() {
        for name in NOT_FOR_COMMAND_BAR {
            assert!(
                COMMANDS.iter().any(|c| c.name == *name),
                "{name} of the classification list is not in the registry"
            );
        }
        for c in COMMANDS {
            let excluded = NOT_FOR_COMMAND_BAR.contains(&c.name) || !c.in_palette;
            assert_ne!(
                c.glyph.is_some(),
                excluded,
                "{} falls into exactly one of has-glyph / out-of-scope (glyph={:?}, excluded={excluded})",
                c.name,
                c.glyph
            );
        }
    }

    /// Each custom icon (#2607) is used by exactly one command, and everything in the table is used
    /// somewhere.
    ///
    /// A custom icon is drawn one by one for a command that a Fluent glyph cannot express (or whose
    /// picture would overlap an existing one), and if two commands shared one, they could not be
    /// told apart by the picture. A picture that is not used is something that was forgotten to be
    /// deleted.
    #[test]
    fn custom_icons_are_each_used_once() {
        use crate::presentation::glyph_icon::CUSTOM_ICONS;
        for (cp, _) in CUSTOM_ICONS {
            let users: Vec<_> = COMMANDS
                .iter()
                .filter(|c| c.glyph == Some(*cp))
                .map(|c| c.name)
                .collect();
            assert_eq!(
                users.len(),
                1,
                "users of the custom icon U+{cp:04X}: {users:?}"
            );
        }
    }

    /// If a glyph of the registry falls in the reserved band of custom icons (#2607), it must be a
    /// custom icon that is in the table.
    ///
    /// A number in the band that is not in the table is not in the font either, so it becomes blank
    /// by any route.
    #[test]
    fn registry_glyphs_in_custom_range_are_custom_icons() {
        use crate::presentation::glyph_icon::{CUSTOM_RANGE, is_custom};
        for c in COMMANDS {
            let Some(g) = c.glyph else { continue };
            if CUSTOM_RANGE.contains(&g) {
                assert!(
                    is_custom(g),
                    "the glyph U+{g:04X} of {} is not in the custom icon table",
                    c.name
                );
            }
        }
    }

    /// No command has the "…" (overflow) glyph as its glyph (#2606).
    ///
    /// `MORE` is the fallback for buttons without a glyph and the picture of the "…" button itself.
    /// If it were put on a command as a stand-in, it could not be told apart from the "…" button
    /// (select-all / attributes used to be like that).
    #[test]
    fn no_command_uses_the_overflow_glyph() {
        for c in COMMANDS {
            assert_ne!(c.glyph, Some(glyph::MORE), "{} has the \"…\" glyph", c.name);
        }
    }

    /// The glyphs of the registry exist in both of the installed icon fonts (#2606).
    ///
    /// Windows 10 falls back to Segoe MDL2 Assets, so a glyph that exists only in Fluent becomes
    /// blank there. A font that is not installed cannot be measured, so it is skipped (if neither
    /// is installed, the test is a no-op). Custom icons (#2607) are drawn without going through a
    /// font, so they are out of scope.
    #[test]
    fn registry_glyphs_exist_in_both_icon_fonts() {
        use crate::presentation::glyph_icon::{FLUENT_FACE, MDL2_FACE, face_has_glyph, is_custom};
        for face in [FLUENT_FACE, MDL2_FACE] {
            for c in COMMANDS {
                let Some(g) = c.glyph.filter(|&g| !is_custom(g)) else {
                    continue;
                };
                if let Some(present) = face_has_glyph(face, g) {
                    assert!(
                        present,
                        "the glyph U+{g:04X} of {} is not in {face}",
                        c.name
                    );
                }
            }
        }
    }
}
