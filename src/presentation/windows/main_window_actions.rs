use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::itemviews::shell_context_menu::ShellContextMenu;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::popup_host::{self, PopupRequest};
use crate::presentation::windows::window_state::{
    ArchiveEncodingController, ArchivePasswordController, DriveMountController,
    FileOperationController, WindowState,
};
use crate::presentation::windows::window_state::{
    MacroTarget, MenuTarget, NavigationController, PaneLifecycleController, StatusUiController,
    TreeController, UserCommandController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};

use windows::Win32::UI::WindowsAndMessaging::{DestroyMenu, GetCursorPos};

/// Whether a tree node is the root of a cloud service, where the node menu offers *Manage Cloud
/// Connections*. Looked up in the scheme registry, so every cloud root qualifies — the hand-written
/// list it replaces covered only SharePoint, OneDrive and Google Drive, and took any one-level
/// Google Drive path (a flat list item too) for the root (#2948).
fn is_cloud_root_vpath(vpath: &VirtualPath) -> bool {
    use crate::application::navigator::{SchemeKind, descriptor_for_vpath};
    descriptor_for_vpath(vpath).is_some_and(|d| d.kind == SchemeKind::Cloud)
}

/// Builds the "Copy Path" submenu (#863 / #1413) of the context menu.
///
/// The upper part has 3 items: full path / name / folder path (what to output); the lower part,
/// after a separator, has 5 items for the format variants of the full path (how to spell it,
/// #1413). The format variants are **not placed in the "Edit" menu of the menu bar**, so they are
/// listed only here, in the command palette and in `[keybindings]`.
///
/// `icon_style` is passed the same as for the parent menu (`None` = no icons for high contrast,
/// #1110), and the ownership of the icons moves to the parent at `add_submenu`. When allocating
/// the `HMENU` fails it is `None` (the caller omits the whole submenu).
///
/// Each item is grayed out by the registry's availability in `ctx` (#3106), the same decision the
/// menu bar's copy of this layout gets through `apply_menu_enable`. With only `..` under the
/// cursor there is nothing to copy the path of, so all but the directory tree (which works on the
/// current folder) gray out.
fn copy_path_submenu(
    icon_style: Option<crate::presentation::components::menu_builder::MenuIconStyle>,
    ctx: &crate::presentation::command_registry::CommandContext,
) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
    use crate::infrastructure::i18n::tr;
    use crate::presentation::command_registry;
    use crate::presentation::components::menu::MenuNode;
    use crate::presentation::components::menu_builder::MenuBuilder;

    let mut builder = MenuBuilder::new_popup().ok()?.with_icon_style(icon_style);
    for node in menu::COPY_PATH_SUBMENU {
        builder = match node {
            // Both the label and the glyph are taken from the registry (the same way as the menu
            // bar's construction `menu::create_menu`). If they were copied here, changing the
            // glyph on the registry side would leave only this submenu stale.
            MenuNode::Item(id) => match command_registry::by_id(*id) {
                Some(command) => {
                    let label = command.menu_key.map(tr).unwrap_or_default();
                    add_by_registry(builder, ctx, *id, &label, command.glyph)
                }
                None => builder,
            },
            MenuNode::Separator => builder.add_separator(),
            // The layout is flat (`the_copy_path_submenu_is_built_from_the_declared_layout`
            // rejects a nested submenu), and it is also shown inside the menu bar, which allows
            // only one level (#3016).
            MenuNode::Submenu { .. } => builder,
        };
    }
    Some(builder)
}

/// Where the item menu (the list's right-click menu on a row) is opened: the facts about the
/// **place** that decide which entries of [`item_operation_items`] are listed at all.
///
/// The caller takes them from `WindowState`, so the band itself can be built and read in a test
/// without one.
#[derive(Debug, Clone, Copy, Default)]
struct ItemMenuSite {
    in_recycle_bin: bool,
    in_archive: bool,
    /// The pressed row is a folder (Lift Contents, #1439).
    selected_is_dir: bool,
    /// `FileOperationController::local_physical_dest_ok`: the current location is a local folder.
    local_dest_ok: bool,
    /// `FileOperationController::local_physical_source_ok`: the listed items have an OS path.
    local_source_ok: bool,
}

/// Adds `id` enabled when the registry enables it in `ctx`, grayed out otherwise.
///
/// The decision is the same `command_registry::enabled` that the menu bar (`apply_menu_enable`),
/// the command bar and the palette use, so the right-click menu cannot disagree with them (#3106).
/// This menu does not go through `WM_INITMENUPOPUP`, which is why it asks on its own.
fn add_by_registry(
    builder: crate::presentation::components::menu_builder::MenuBuilder,
    ctx: &crate::presentation::command_registry::CommandContext,
    id: usize,
    label: &str,
    glyph: Option<u16>,
) -> crate::presentation::components::menu_builder::MenuBuilder {
    if !crate::presentation::command_registry::enabled(id, ctx) {
        return builder.add_disabled_item(id, label);
    }
    match glyph {
        Some(glyph) => builder.add_icon_item(id, label, glyph),
        None => builder.add_item(id, label),
    }
}

/// Builds the operation band of the item menu: copy / move / clipboard / paste into / lift / copy
/// path / shortcut / link / extract (or Restore in the Recycle Bin), then delete / rename,
/// properties and unblock.
///
/// An entry is held back in one of 2 ways, and they answer different questions:
///
/// - **Not listed**: what the **place** structurally cannot do (a shortcut outside a local
///   folder, a link or unblock without an OS path, extract outside an archive). The flags of
///   [`ItemMenuSite`] decide it.
/// - **Grayed out**: what depends on the **target** or on writability. Every entry that needs a
///   target goes through [`add_by_registry`]. With only `..` under the cursor there is no target
///   (#3049), so all of them in this band gray out together (#3106); the directory tree copy,
///   which works on the current folder, stays enabled.
///
/// Two entries are deliberate exceptions to the second rule: Paste into Folder (#1501) and Lift
/// Contents (#1439) depend on the target, but they are situational offers that appear only when
/// they apply, so they are not listed rather than grayed out. A new entry follows the 2 rules
/// above unless it is the same kind of offer.
///
/// `ctx` is the one context the caller fetched for the whole menu. Fetching it per entry would
/// rerun the clipboard format query and could let the decisions drift apart within one menu.
fn item_operation_items(
    builder: crate::presentation::components::menu_builder::MenuBuilder,
    ctx: &crate::presentation::command_registry::CommandContext,
    site: ItemMenuSite,
    icon_style: Option<crate::presentation::components::menu_builder::MenuIconStyle>,
) -> crate::presentation::components::menu_builder::MenuBuilder {
    use crate::presentation::command_registry::enabled;
    use crate::presentation::glyph_icon::glyph;

    let builder = if site.in_recycle_bin {
        add_by_registry(
            builder,
            ctx,
            menu::IDM_EDIT_RESTORE,
            &crate::fl!("menu-edit-restore"),
            Some(glyph::RESTORE),
        )
        .add_separator()
    } else {
        let builder = add_by_registry(
            builder,
            ctx,
            menu::IDM_EDIT_COPY,
            &crate::fl!("menu-edit-copy"),
            Some(glyph::COPY),
        );
        // Move is grayed out by the registry's availability, like delete and rename (below)
        // (#2440). The item's id is `IDM_EDIT_CUT` (dispatched to the same handling as
        // `IDM_EDIT_MOVE`), but the availability is registered only for `IDM_EDIT_MOVE`, so it is
        // looked up there. If it were always shown enabled, it could be pressed in a read-only
        // place or a `sync://` list and be refused.
        let move_label = crate::fl!("menu-edit-move");
        let builder = if enabled(menu::IDM_EDIT_MOVE, ctx) {
            builder.add_icon_item(menu::IDM_EDIT_CUT, &move_label, glyph::MOVE)
        } else {
            builder.add_disabled_item(menu::IDM_EDIT_CUT, &move_label)
        };
        // Copy / cut to the (OS) clipboard (#872). A different behavior from the 2 items above,
        // which transfer between panes: this hands over to other apps such as Explorer. Cut is
        // grayed out like move (#2449): a row of a `sync://` list (a sync root) is refused by the
        // gatekeeper.
        let builder = add_by_registry(
            builder,
            ctx,
            menu::IDM_CLIPBOARD_COPY,
            &crate::fl!("menu-clipboard-copy"),
            Some(glyph::COPY),
        );
        let builder = add_by_registry(
            builder,
            ctx,
            menu::IDM_CLIPBOARD_CUT,
            &crate::fl!("menu-clipboard-cut"),
            Some(glyph::CUT),
        );
        // Pasting directly into the selected folder (#1501). **The item is shown** only when
        // there are files on the clipboard and the target is exactly 1 folder (not listed rather
        // than grayed out; the same treatment as terminal and create shortcut). The decision is
        // taken from the same registry as the menu bar and the palette.
        let builder = if enabled(menu::IDM_PASTE_INTO_FOLDER, ctx) {
            builder.add_icon_item(
                menu::IDM_PASTE_INTO_FOLDER,
                &crate::fl!("menu-paste-into-folder"),
                glyph::PASTE,
            )
        } else {
            builder
        };
        // Lifting the contents of a folder (#1439). The item is shown only when the pressed row is
        // a folder and the registry's availability (the current location is writable and the list
        // has a target) holds (the same not-listed approach as #1501).
        let builder = if site.selected_is_dir && enabled(menu::IDM_EDIT_LIFT_CONTENTS, ctx) {
            builder.add_icon_item(
                menu::IDM_EDIT_LIFT_CONTENTS,
                &crate::fl!("menu-lift-contents"),
                glyph::MOVE,
            )
        } else {
            builder
        };
        // Copying the path string (#863). There are several kinds, so they are gathered into a
        // submenu to keep the context menu from growing taller. If allocating the HMENU fails, it
        // is silently omitted (the other items remain usable as usual).
        let builder = match copy_path_submenu(icon_style, ctx) {
            Some(submenu) => builder.add_submenu(submenu, &crate::fl!("menu-copy-path-submenu")),
            None => builder,
        };
        // Creating a shortcut (`.lnk`) (#882). It cannot be created anywhere but a local current
        // location, so there the item is not listed at all. Where it is listed, the target decides
        // whether it is enabled.
        let builder = if site.local_dest_ok {
            add_by_registry(
                builder,
                ctx,
                menu::IDM_FILE_CREATE_SHORTCUT,
                &crate::fl!("menu-create-shortcut"),
                Some(glyph::LINK),
            )
        } else {
            builder
        };
        // Creating a link (symbolic link / hard link / junction) (#1342). It cannot be created
        // unless the source is a local real entity, so otherwise the item is not listed at all.
        // Whether the destination (the opposite pane) is usable is looked at after the input is
        // received.
        let builder = if site.local_source_ok {
            add_by_registry(
                builder,
                ctx,
                menu::IDM_FILE_CREATE_LINK,
                &crate::fl!("menu-create-link"),
                Some(glyph::LINK),
            )
        } else {
            builder
        };
        // Extracting the selected items from an archive (#1364). The command itself is also valid
        // outside an archive, but **it is listed only inside an archive**.
        let builder = if site.in_archive {
            add_by_registry(
                builder,
                ctx,
                menu::IDM_FILE_EXTRACT,
                &crate::fl!("menu-file-extract"),
                Some(glyph::EXTRACT),
            )
        } else {
            builder
        };
        builder.add_separator()
    };
    // Delete and rename (#1328). They cannot be executed on a read-only FS such as an archive, so
    // they are grayed out.
    //
    // **In the Recycle Bin, "Delete Permanently" is shown** (#1600). Deleting an item in the
    // Recycle Bin is a permanent deletion with either command, so showing "Delete" would make it
    // look like an operation that can be undone. Rename stays grayed out because Recycle Bin items
    // have no `rename` verb.
    let (delete_id, delete_label) = if site.in_recycle_bin {
        (
            menu::IDM_EDIT_DELETE_PERMANENT,
            crate::fl!("menu-edit-delete-permanent"),
        )
    } else {
        (menu::IDM_EDIT_DELETE, crate::fl!("menu-edit-delete"))
    };
    let builder = add_by_registry(builder, ctx, delete_id, &delete_label, Some(glyph::DELETE));
    let builder = add_by_registry(
        builder,
        ctx,
        menu::IDM_EDIT_RENAME,
        &crate::fl!("menu-edit-rename"),
        Some(glyph::RENAME),
    );
    let builder = add_by_registry(
        builder.add_separator(),
        ctx,
        menu::IDM_FILE_PROPERTIES,
        &crate::fl!("menu-file-properties"),
        Some(glyph::PROPERTIES),
    );
    // Unblock (#1373). `Zone.Identifier` is an NTFS ADS, so it is listed only when the list item
    // has an OS path. Items in the Recycle Bin are meant to go back to their original place, so it
    // is not listed for them.
    if site.local_source_ok && !site.in_recycle_bin {
        add_by_registry(
            builder,
            ctx,
            menu::IDM_FILE_UNBLOCK,
            &crate::fl!("menu-file-unblock"),
            None,
        )
    } else {
        builder
    }
}

/// Builds the "New" submenu (#884) of the context menu.
///
/// Its contents are "Folder", "Empty file" and the shell's templates (`ShellNew`, `.docx` /
/// `.zip` …). The templates write the real entity directly to local storage, so they are not
/// listed when the current location is not a local physical folder (`local_ok` is false).
///
/// `writable` is whether the current location can be written to (#1328). When false (a read-only
/// FS such as an archive), the folder / empty file items are grayed out — this menu does not go
/// through `apply_menu_enable`, so the same decision as the menu bar's is applied here on its
/// own. The templates are folded into `local_ok`, and a read-only location is never a local
/// physical folder, so they disappear along with it.
///
/// Ids are assigned as `SHELLNEW_CMD_FIRST + index` from the order of
/// [`shell_new::templates`](crate::infrastructure::shell_new::templates). **The executing side
/// looks up the same function by index too**, so there is no need to note a correspondence table
/// anywhere (that list is an immutable `OnceLock` cache within the process). Entries that do not
/// fit in the band (256 slots) are not listed.
///
/// When allocating the `HMENU` fails it is `None` (the caller falls back to a flat "New" item).
fn new_item_submenu(
    icon_style: Option<crate::presentation::components::menu_builder::MenuIconStyle>,
    local_ok: bool,
    writable: bool,
) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
    use crate::presentation::components::menu_builder::MenuBuilder;
    use crate::presentation::glyph_icon::glyph;

    let folder_label = crate::fl!("menu-new-folder-item");
    let file_label = crate::fl!("menu-new-file-item");
    let mut builder = MenuBuilder::new_popup().ok()?.with_icon_style(icon_style);
    builder = if writable {
        builder
            .add_icon_item(menu::IDM_DIR_NEW, &folder_label, glyph::NEW_FOLDER)
            .add_item(menu::IDM_FILE_NEW, &file_label)
    } else {
        builder
            .add_disabled_item(menu::IDM_DIR_NEW, &folder_label)
            .add_disabled_item(menu::IDM_FILE_NEW, &file_label)
    };

    if local_ok {
        let templates = crate::infrastructure::shell_new::templates();
        let shown = templates.len().min(menu::SHELLNEW_CMD_CAPACITY);
        if shown > 0 {
            builder = builder.add_separator();
            for (index, t) in templates[..shown].iter().enumerate() {
                builder = builder.add_item(menu::SHELLNEW_CMD_FIRST + index, &t.display_name);
            }
        }
        // Bulk file creation (#2678). It picks the kind from the same template list, so it goes
        // after the templates (empty files can be created in bulk even with 0 templates).
        builder = builder
            .add_separator()
            .add_item(menu::IDM_FILE_BULK_CREATE, &crate::fl!("menu-bulk-create"));
    }
    Some(builder)
}

/// Builds the "Tags" submenu (#1317) of the context menu.
///
/// Lists the registered tags and checks **only the tags that are on the whole selection** (see
/// the doc of `TagController` for the rule that makes the result of a press match the visible
/// state). The management dialog and the entry to the automatic assignment rules are placed at
/// the end, so the submenu is meaningful even with 0 tags.
///
/// Ids are assigned as `TAG_CMD_FIRST + index` from the order of [`TagController::tags`]. **The
/// executing side looks up the same function by index too**, so there is no need to note a
/// correspondence table anywhere (the same practice as #884 / #867). Entries that do not fit in
/// the band (1024 slots) are not listed, and the count is shown with a disabled item (#2251).
///
/// When allocating the `HMENU` fails it is `None` (the caller omits the whole submenu).
fn tags_submenu(
    state: &WindowState,
    icon_style: Option<crate::presentation::components::menu_builder::MenuIconStyle>,
) -> Option<crate::presentation::components::menu_builder::MenuBuilder> {
    use crate::presentation::components::menu_builder::MenuBuilder;
    use crate::presentation::windows::window_state::TagController;

    let builder = MenuBuilder::new_popup().ok()?.with_icon_style(icon_style);
    // The keys of the selected items are computed **only once, here**. Computing them again for
    // each tag makes the derivation (selection count) x (tag count), which visibly freezes when
    // everything in a large folder is selected and right-clicked.
    let targets = TagController::selected_targets(state);
    // The tag items (including the display of zero tags and of the overflow past the band) are
    // queued by the same function as the quick-assign popup (#1455 / #2251).
    let builder = TagController::add_tag_items(builder, state, &targets);
    // Whether "Group into New Temporary Tag" / "Remove All Tags" are available goes through the
    // same decision as the quick-assign popup (#1769 / #1410).
    let builder = TagController::add_temporary_item(builder.add_separator(), &targets);
    let builder = TagController::add_clear_item(builder, state, &targets);
    Some(
        builder
            .add_item(menu::IDM_TAGS_MANAGE, &crate::fl!("menu-tags-manage"))
            .add_item(menu::IDM_TAGS_RULES, &crate::fl!("menu-tags-rules"))
            .add_item(menu::IDM_TAGS_SWEEP, &crate::fl!("menu-tags-sweep")),
    )
}

/// The values that the list's right-click menu carries over until the selection is settled (the
/// `data` of `PopupRequest`).
struct ListMenuData {
    /// The user commands that were listed (#1440).
    entries: crate::presentation::windows::window_state::MenuEntries,
    /// Only when the "Mount as Drive Letter" submenu (#1414) was listed: the folder to mount and
    /// **the free letters that were listed**. The ids of the band mirror the letter itself, so
    /// even if the free letters change after it opens nothing is mixed up, and a letter that is
    /// not in the carried list does nothing.
    mount: Option<(std::path::PathBuf, Vec<char>)>,
}

pub struct MainWindowActions;

/// Where the right click happened (#1725).
///
/// The decision is made by borrowing `WindowState`, but the menu is opened after the borrow is
/// closed — the popup is a modal loop, and during it `wnd_proc` borrows the same `WindowState`
/// again.
enum ContextMenuSite {
    /// The column header band of the details view (#836). Shows the "Columns to show" menu.
    ///
    /// It comes **only from the mouse** ([`context_menu_on_header`]), so the point is settled.
    Header { pane_index: usize, point: POINT },
    /// The contents of the list (both over an item and in the blank area).
    ///
    /// It carries the origin, not a point (#1753). The hit test that decides the target row and
    /// the screen coordinates at which the menu opens are **different things when it comes from
    /// the keyboard** — the former falls to the focused row because there is no place that was
    /// pressed, and the latter falls to the cursor because the menu cannot open at `(-1, -1)`.
    List {
        pane_index: usize,
        origin: ContextMenuOrigin,
    },
    /// The tab bar (#1734). Shows a menu that targets the tab that was pressed.
    ///
    /// **Neither the pane nor the tab is activated.** The menu explicitly carries the target (the
    /// pane number and the display index), so the state does not need to be moved to open it —
    /// the list activates the pane on a right click because the items of its menu act on the
    /// "active pane".
    TabBar {
        pane_index: usize,
        origin: ContextMenuOrigin,
    },
}

/// The origin of `WM_CONTEXTMENU` (#1742).
///
/// When it comes from the mouse, `lparam` carries the point that was pressed (screen
/// coordinates). When it comes from the keyboard (`Shift+F10`;
/// [`key_event_filter`](crate::presentation::key_event_filter) leaves the unassigned
/// `WM_SYSKEYDOWN` to the default handling, and `DefWindowProc` produces it) it is `(-1, -1)`,
/// and **there is no place that was pressed**. Mixing the two makes it impossible to open the
/// menu from the keyboard as soon as the target is decided by a hit test (where the cursor is
/// has nothing to do with the keystroke).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ContextMenuOrigin {
    /// From the mouse. The screen coordinates of the point that was pressed.
    Mouse(i32, i32),
    /// From the keyboard. There is no place that was pressed, so the target falls to the
    /// selection and the position to the cursor.
    Keyboard,
}

impl ContextMenuOrigin {
    /// Tells the `lparam` of `WM_CONTEXTMENU` apart. From the keyboard, both words are `-1`.
    fn from_lparam(lparam: LPARAM) -> Self {
        let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
        if x == -1 && y == -1 {
            Self::Keyboard
        } else {
            Self::Mouse(x, y)
        }
    }

    /// The screen coordinates at which the menu opens. From the keyboard it falls to the current
    /// cursor position (the menu cannot open at `(-1, -1)`).
    ///
    /// # Safety
    ///
    /// Unsafe because it calls `GetCursorPos`. Call it from the UI thread.
    unsafe fn popup_point(self) -> POINT {
        match self {
            Self::Mouse(x, y) => POINT { x, y },
            Self::Keyboard => {
                let mut pt = POINT::default();
                let _ = unsafe { GetCursorPos(&mut pt) };
                pt
            }
        }
    }
}

/// The row / node that the right-click menu targets (#1742 tree, #1753 list). `None` means "there
/// is no target" — the tree does not show a menu at all, and the list shows the menu for the
/// blank area (New, Paste).
///
/// **From the mouse, it is decided only by the hit test of the point that was pressed.** The
/// current target (the selected node of the tree, the focused row of the list) cannot stand in
/// for it — a right click moves the selection only when the hit test hits, so right-clicking the
/// blank area does not move the current target. In the tree, a menu for the "selected node in a
/// distant place" would open and the user command of #1735 would **launch an external process on
/// a folder that was not pressed**, and in the list it would always be the menu for an item, so
/// "New" could not be reached (#884. Both were confirmed on a real machine).
///
/// **Only from the keyboard does it fall to the current target.** A keystroke has nothing to do
/// with the cursor position, so aligning this with the hit test would open another hole: "while
/// the cursor happens to be in the blank area, `Shift+F10` has no effect". Conversely, bringing
/// the real cursor into the hit-test side would make the kind of menu depend on **where the mouse
/// was when the key was struck** (the list was in this state in #1753).
///
/// It is **one single place** for the tree and the list because the rules are of the same shape,
/// and splitting it would leave room for fixing only one of them. The reason for each place (what
/// to show in the blank area) is held by the caller.
fn context_menu_target(
    origin: ContextMenuOrigin,
    target_at_point: &dyn Fn(i32, i32) -> Option<usize>,
    current_target: &dyn Fn() -> Option<usize>,
) -> Option<usize> {
    match origin {
        ContextMenuOrigin::Mouse(x, y) => target_at_point(x, y),
        ContextMenuOrigin::Keyboard => current_target(),
    }
}

/// Whether the list's right click is on the column header band (#836 / #1753).
///
/// **It is not decided from the keyboard.** There is no place that was pressed, so the question
/// of inside or outside the band does not hold, and substituting the real cursor gives "while the
/// mouse is over the header, `Shift+F10` shows the column menu" — a state in which the list's
/// menu cannot be opened even though the list is being operated (#1753).
fn context_menu_on_header(
    origin: ContextMenuOrigin,
    point_in_header: &dyn Fn(i32, i32) -> bool,
) -> bool {
    match origin {
        ContextMenuOrigin::Mouse(x, y) => point_in_header(x, y),
        ContextMenuOrigin::Keyboard => false,
    }
}

/// The action that the tab's right-click menu hangs on one item (#1734).
///
/// **It is not passed on to `WM_COMMAND`; the destination is decided here.** `WM_COMMAND` can
/// carry only an id, and every existing entry point of
/// [`tab_ops`](crate::presentation::keyboard::tab_ops) takes the "active tab" as its reference.
/// The tab that was pressed is not necessarily the active one, so the moment it were passed on,
/// **the neighbor of a tab the user is not pointing at** would be closed (the same form as what
/// was closed off for the user commands of #1440).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabMenuEffect {
    /// Opens a new tab in that pane. The only item that **does not depend on the pressed tab**.
    NewTab,
    /// Opens the same location as the pressed tab in a new tab.
    Duplicate,
    /// Closes the pressed tab. The same route as a middle click on the band (if it is the last
    /// one, the pane is closed together with it).
    Close,
    /// Toggles the lock of the pressed tab (#1395). A check item — the current check state is
    /// taken by [`is_checked`](Self::is_checked) from the `attrs.locked` of the pressed tab.
    ToggleLock,
    /// Closes tabs in bulk by range, with the pressed tab as the reference.
    CloseRange(crate::presentation::keyboard::tab_ops::CloseRange),
    /// Reopens the most recently closed tab in that pane (#1343). Like "New Tab", it **does not
    /// depend on the pressed tab**, so it is also listed in the margin menu.
    ReopenClosed,
    /// Saves the current tab layout of both panes as a tab set (#1396). It **does not depend on
    /// the pressed tab**, so it is also listed in the margin menu — what is saved is the tab
    /// layout of the whole window, not the one tab that was pressed.
    SaveTabSet,
    /// Picks a saved tab set and opens it (**replace**, #1396). Like "Save Tab Set", it does not
    /// depend on the pressed tab.
    OpenTabSet,
    /// Moves / duplicates the pressed tab to the other pane ([`tab_ops::transfer_tab`], #1417).
    ///
    /// [`tab_ops::transfer_tab`]: crate::presentation::keyboard::tab_ops::transfer_tab
    Transfer(crate::presentation::keyboard::tab_ops::TransferMode),
    /// Changes the custom name of the pressed tab (#1437). The dialog is not opened directly
    /// here but posted to [`ModalDialogKind::TabRename`] (#1940).
    ///
    /// [`ModalDialogKind::TabRename`]:
    ///     crate::presentation::windows::main_window::app_message::ModalDialogKind::TabRename
    Rename,
}

impl TabMenuEffect {
    /// Whether the pressed tab is needed. **Only the items for which this is false may be listed
    /// in the menu of a blank area that has no tab**, and the listing side narrows by this
    /// predicate — if a separate flag such as `on_blank` were kept, the two could disagree after
    /// an item is added (the tree's blank area, #1752, watches the invariant with a check, but
    /// here the side that looks up the table uses the predicate itself, so a violation cannot be
    /// made).
    fn needs_tab(self) -> bool {
        !matches!(
            self,
            TabMenuEffect::NewTab
                | TabMenuEffect::ReopenClosed
                | TabMenuEffect::SaveTabSet
                | TabMenuEffect::OpenTabSet
        )
    }

    /// Whether this item can be pressed. **The decision to gray it out and the targets that are
    /// actually closed are taken from the same function** ([`close_range_targets`]) — if they
    /// were written separately, "not grayed out but nothing happens when pressed" (or the
    /// reverse) would quietly appear. This menu does not go through `WM_INITMENUPOPUP`, so the
    /// graying out can only be settled here.
    ///
    /// "Close" can be pressed even with only one tab (the pane is closed together with it), but
    /// **it is grayed out when the pressed tab is locked (#1395)** — a row where executing it
    /// would only be refused by `PaneLifecycleController::close_tab` is not shown. "Duplicate
    /// Tab" and "New Tab" can always be pressed. "Reopen Closed Tab" (#1343) is grayed out when the
    /// record of closed tabs (`closed_tabs` = `PaneManager::closed_tabs().len()`) has no entry —
    /// the same condition as the executing side (`reopen_closed_tab`) doing nothing when it is
    /// empty, so a row that can be pressed but does nothing is not shown.
    ///
    /// `locked` is the lock state per display index (the same form as [`close_range_targets`]).
    ///
    /// **The graying out of `Transfer` (#1417) is delegated to
    /// [`tab_ops::transfer_availability`]** — the condition that rejects a move with a single
    /// pane or with only one tab in the source pane must be taken from one function by both the
    /// listing side and the executing side, otherwise "not grayed out but nothing happens when
    /// pressed" (or the reverse) would quietly appear.
    ///
    /// [`close_range_targets`]: crate::presentation::keyboard::tab_ops::close_range_targets
    /// [`tab_ops::transfer_availability`]: crate::presentation::keyboard::tab_ops::transfer_availability
    fn is_enabled(
        self,
        tab_count: usize,
        tab_index: Option<usize>,
        closed_tabs: usize,
        locked: &[bool],
        pane_count: usize,
    ) -> bool {
        match (self, tab_index) {
            (TabMenuEffect::Close, Some(index)) => !locked.get(index).copied().unwrap_or(false),
            (TabMenuEffect::CloseRange(range), Some(index)) => {
                !crate::presentation::keyboard::tab_ops::close_range_targets(
                    range, tab_count, index, locked,
                )
                .is_empty()
            }
            (TabMenuEffect::CloseRange(_), None) => false,
            (TabMenuEffect::ReopenClosed, _) => closed_tabs > 0,
            (TabMenuEffect::Transfer(mode), Some(_)) => {
                crate::presentation::keyboard::tab_ops::transfer_availability(
                    pane_count, tab_count, mode,
                )
            }
            (TabMenuEffect::Transfer(_), None) => false,
            _ => true,
        }
    }

    /// If this item is a check item, returns the current check state (#1395). An item that is
    /// not a check item gives `None` — the caller uses this to separate `add_check_item` from
    /// `add_item`/`add_disabled_item`.
    ///
    /// The check looks at the `locked` of the **pressed tab** (not the active tab). If there is
    /// no pressed tab it is `false` (the margin menu does not list it when `needs_tab` is
    /// false, so this does not normally happen).
    fn is_checked(self, tab_index: Option<usize>, locked: &[bool]) -> Option<bool> {
        match self {
            TabMenuEffect::ToggleLock => {
                Some(tab_index.is_some_and(|index| locked.get(index).copied().unwrap_or(false)))
            }
            _ => None,
        }
    }

    /// The message to send when pressed. For an item that needs the pressed tab, it is `None` if
    /// there is no `tab_index` (they are not listed in the margin menu, so this does not
    /// normally happen).
    fn message(
        self,
        pane_index: usize,
        tab_index: Option<usize>,
    ) -> Option<crate::presentation::windows::main_window::app_message::AppMessage> {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, ModalDialogKind, PopupMenuKind, TabMenuAction,
        };
        use crate::presentation::windows::window_state::tab_set_menu::TabSetPurpose;

        match self {
            TabMenuEffect::NewTab => Some(AppMessage::NewTab { pane_index }),
            TabMenuEffect::Duplicate => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::Duplicate,
            }),
            TabMenuEffect::Close => Some(AppMessage::CloseTab {
                pane_index,
                tab_index: tab_index?,
            }),
            TabMenuEffect::CloseRange(range) => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::Close(range),
            }),
            TabMenuEffect::ToggleLock => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::ToggleLock,
            }),
            TabMenuEffect::ReopenClosed => Some(AppMessage::ReopenClosedTab { pane_index }),
            TabMenuEffect::SaveTabSet => {
                Some(AppMessage::ShowModalDialog(ModalDialogKind::TabSetSave))
            }
            TabMenuEffect::OpenTabSet => Some(AppMessage::ShowPopupMenu(PopupMenuKind::TabSet(
                TabSetPurpose::Open,
            ))),
            TabMenuEffect::Transfer(mode) => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::Transfer(mode),
            }),
            TabMenuEffect::Rename => Some(AppMessage::TabMenuCommand {
                pane_index,
                tab_index: tab_index?,
                action: TabMenuAction::Rename,
            }),
        }
    }
}

/// One item of the tab's right-click menu (#1734).
pub(crate) struct TabMenuItem {
    /// The command id. **The label is taken from the `menu_key` of the registry**, so no wording
    /// is written here (if it were, the name shown in the palette and the name in the menu would
    /// split).
    pub(crate) command: usize,
    /// The destination when pressed.
    effect: TabMenuEffect,
    /// Whether to put a separator line just before. Not put when it comes first.
    separator_before: bool,
}

/// The items listed in the tab's right-click menu (#1734). **The order, the graying out and the
/// destination are all taken from this one table.** If listing and execution were written
/// separately, an item whose id was added but that lands nowhere could appear (#1197).
///
/// In a blank area with no tab (including beside the + button and the scroll buttons), only the
/// items for which [`TabMenuEffect::needs_tab`] is false are listed — the same line as the
/// tree's blank area (#1752): an item that takes the "pressed tab" is not shown where there is
/// no pressed tab. The band of user commands is not listed in the blank area either (there is
/// no tab to be the target, and substituting the active tab would run an external process on a
/// place that was not pressed).
pub(crate) const TAB_MENU_ITEMS: &[TabMenuItem] = &[
    TabMenuItem {
        command: menu::IDM_TAB_NEW,
        effect: TabMenuEffect::NewTab,
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_DUPLICATE,
        effect: TabMenuEffect::Duplicate,
        separator_before: false,
    },
    // Move / duplicate between panes (#1417). A single pane, or moving the last tab, is grayed
    // out (`transfer_availability`).
    TabMenuItem {
        command: menu::IDM_TAB_MOVE_TO_OTHER_PANE,
        effect: TabMenuEffect::Transfer(crate::presentation::keyboard::tab_ops::TransferMode::Move),
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_COPY_TO_OTHER_PANE,
        effect: TabMenuEffect::Transfer(crate::presentation::keyboard::tab_ops::TransferMode::Copy),
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_TOGGLE_LOCK,
        effect: TabMenuEffect::ToggleLock,
        separator_before: false,
    },
    // Renaming the tab (#1437). The "Tab Color" submenu is built right after this (it is not put
    // in `TAB_MENU_ITEMS`; `show_tab_context_menu` adds it by hand only when there is a pressed
    // tab).
    TabMenuItem {
        command: menu::IDM_TAB_RENAME,
        effect: TabMenuEffect::Rename,
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_CLOSE,
        effect: TabMenuEffect::Close,
        separator_before: true,
    },
    TabMenuItem {
        command: menu::IDM_TAB_CLOSE_OTHERS,
        effect: TabMenuEffect::CloseRange(
            crate::presentation::keyboard::tab_ops::CloseRange::Others,
        ),
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_CLOSE_LEFT,
        effect: TabMenuEffect::CloseRange(crate::presentation::keyboard::tab_ops::CloseRange::Left),
        separator_before: false,
    },
    TabMenuItem {
        command: menu::IDM_TAB_CLOSE_RIGHT,
        effect: TabMenuEffect::CloseRange(
            crate::presentation::keyboard::tab_ops::CloseRange::Right,
        ),
        separator_before: false,
    },
    // Placed below the close group, with a separator (#1343). It is the same order as a
    // browser's tab menu, so "Reopen" comes where the eyes are right after pressing "Close".
    TabMenuItem {
        command: menu::IDM_TAB_REOPEN_CLOSED,
        effect: TabMenuEffect::ReopenClosed,
        separator_before: true,
    },
    // Tab sets (#1396). Separated from the existing close / reopen group.
    TabMenuItem {
        command: menu::IDM_TAB_SET_SAVE,
        effect: TabMenuEffect::SaveTabSet,
        separator_before: true,
    },
    TabMenuItem {
        command: menu::IDM_TAB_SET_OPEN,
        effect: TabMenuEffect::OpenTabSet,
        separator_before: false,
    },
];

/// Decides the items that actually appear in the menu (#1734). It returns a 4-tuple of "item,
/// whether to put a separator line just before, whether it can be pressed, check state (`None`
/// if it is not a check item)".
///
/// **It is a pure function cut out of the construction.** The popup opens only on a real machine
/// (even if `WM_CONTEXTMENU` is thrown from outside, the self-drawn window does not appear — the
/// measurement of `the_copy_path_submenu_*`), so a form that lets the order and the graying out
/// be checked from a foothold is needed here.
///
/// A separator line is **not put first**. In the margin menu the first half disappears
/// entirely, so passing `separator_before` through as is would make a menu that starts with a
/// separator line.
///
/// `closed_tabs` is the number of records of closed tabs (#1343). It is used only for graying
/// out "Reopen closed tab".
///
/// `locked` is the lock state per display index (#1395). It is used for graying out "Close" and
/// "Close others / left / right", and for the check state of "Lock tab".
///
/// `pane_count` is the number of panes in the whole window (#1417). It is used only for graying
/// out the move / duplicate between panes ([`TabMenuEffect::Transfer`]).
fn tab_menu_layout(
    tab_count: usize,
    tab_index: Option<usize>,
    closed_tabs: usize,
    locked: &[bool],
    pane_count: usize,
) -> Vec<(&'static TabMenuItem, bool, bool, Option<bool>)> {
    let mut placed = false;
    TAB_MENU_ITEMS
        .iter()
        .filter(|item| tab_index.is_some() || !item.effect.needs_tab())
        .map(|item| {
            let separator = item.separator_before && placed;
            placed = true;
            (
                item,
                separator,
                item.effect
                    .is_enabled(tab_count, tab_index, closed_tabs, locked, pane_count),
                item.effect.is_checked(tab_index, locked),
            )
        })
        .collect()
}

/// The items of the tab color band submenu (#1437) — an id and the color it stands for (`None` is
/// "None"). **Both the listing ([`show_tab_context_menu`]) and the lookup of the selection
/// ([`tab_menu_message`]) draw from here.** If the table were split, a color could be added but
/// only one side updated, leaving an item that does nothing when chosen (the same reason as
/// [`TAB_MENU_ITEMS`]).
pub(crate) const TAB_COLOR_ITEMS: &[(usize, Option<crate::domain::tag::TagColor>)] = &[
    (menu::IDM_TAB_COLOR_NONE, None),
    (
        menu::IDM_TAB_COLOR_RED,
        Some(crate::domain::tag::TagColor::Red),
    ),
    (
        menu::IDM_TAB_COLOR_ORANGE,
        Some(crate::domain::tag::TagColor::Orange),
    ),
    (
        menu::IDM_TAB_COLOR_YELLOW,
        Some(crate::domain::tag::TagColor::Yellow),
    ),
    (
        menu::IDM_TAB_COLOR_GREEN,
        Some(crate::domain::tag::TagColor::Green),
    ),
    (
        menu::IDM_TAB_COLOR_BLUE,
        Some(crate::domain::tag::TagColor::Blue),
    ),
    (
        menu::IDM_TAB_COLOR_PURPLE,
        Some(crate::domain::tag::TagColor::Purple),
    ),
    (
        menu::IDM_TAB_COLOR_GRAY,
        Some(crate::domain::tag::TagColor::Gray),
    ),
];

/// Decides the items of the tab color band submenu (#1437). It returns a 3-tuple of "id, color,
/// whether to check". The check is set on only the one item that matches `current` (the current
/// color of the pressed tab) — if it is `None`, "None" is checked.
fn tab_color_menu_layout(
    current: Option<crate::domain::tag::TagColor>,
) -> Vec<(usize, Option<crate::domain::tag::TagColor>, bool)> {
    TAB_COLOR_ITEMS
        .iter()
        .map(|&(id, color)| (id, color, color == current))
        .collect()
}

/// Looks up the **current** display index again from the identity of the pressed tab
/// (`Tab::view_id`) (#1734).
///
/// It is `None` if the tab was closed while the menu was open. The automatic close of #1991
/// (`DirWatcherController::apply_fallback` → `close_gone_tab`) starts from the asynchronous
/// results of watch events and existence checks, and the popup's modal loop delivers them, so
/// **the display index at the time of opening can point at a different tab by the time of
/// closing**.
///
/// If `view_id` is `None` (the margin menu with no tab), `None` is returned as it is.
fn tab_index_of(
    state: &WindowState,
    pane_index: usize,
    view_id: Option<crate::application::roles_updater::ViewId>,
) -> Option<usize> {
    let view_id = view_id?;
    state
        .ui
        .pane_manager
        .panes
        .get(pane_index)?
        .tabs
        .iter()
        .position(|tab| tab.view_id == view_id)
}

/// After the tab's right-click menu closes, looks up the chosen id to its destination (#1734).
///
/// It draws from the same table as the listing ([`TAB_MENU_ITEMS`]). Band ids (user commands)
/// do not come here.
fn tab_menu_message(
    cmd: usize,
    pane_index: usize,
    tab_index: Option<usize>,
) -> Option<crate::presentation::windows::main_window::app_message::AppMessage> {
    use crate::presentation::windows::main_window::app_message::{AppMessage, TabMenuAction};

    if let Some(item) = TAB_MENU_ITEMS.iter().find(|item| item.command == cmd) {
        return item.effect.message(pane_index, tab_index);
    }
    let &(_, color) = TAB_COLOR_ITEMS.iter().find(|&&(id, _)| id == cmd)?;
    Some(AppMessage::TabMenuCommand {
        pane_index,
        tab_index: tab_index?,
        action: TabMenuAction::SetColor(color),
    })
}

/// If the vpath of a tree node is the root of a drive (`E:\`), returns its letter (uppercase)
/// (#1414).
///
/// The structural decision of whether it is directly under the drive section is made by the
/// caller. A subfolder such as `E:\Sub` is out of scope.
fn tree_drive_root_letter(vpath: &VirtualPath) -> Option<char> {
    let VirtualPath::Physical(p) = vpath else {
        return None;
    };
    if p.parent().is_some() {
        return None;
    }
    crate::application::removable_drives::drive_letter_of_path(p).map(|c| c.to_ascii_uppercase())
}

/// If the vpath of a tree node is the root of a drive set up by `subst`, returns its letter
/// (#1414).
///
/// `QueryDosDeviceW` returns immediately, so it may be queried on every right click.
fn tree_subst_drive_letter(vpath: &VirtualPath) -> Option<char> {
    let letter = tree_drive_root_letter(vpath)?;
    crate::infrastructure::dos_device::subst_target(letter).map(|_| letter)
}

/// If the vpath of a tree node is the root of a network drive (connected, or a persistent
/// assignment that is not connected), returns its letter (#1378).
///
/// `WNetGetConnectionW` only looks up the connection information (for the measurement, see the
/// doc of `network_drive::drive_connection`), so it may be queried on every right click.
fn tree_network_drive_letter(vpath: &VirtualPath) -> Option<char> {
    let letter = tree_drive_root_letter(vpath)?;
    crate::infrastructure::network_drive::drive_connection(letter)
        .is_network()
        .then_some(letter)
}

/// If the vpath of a tree node is the root of a removable drive (`E:\`), returns that root
/// (#1495).
///
/// Whether it can be removed is read from the cache only (no I/O). The structural decision of
/// whether it is directly under the drive section is made by the caller
/// ([`TreeController::is_drives_section_node`]).
fn tree_ejectable_drive_root(vpath: &VirtualPath) -> Option<std::path::PathBuf> {
    let VirtualPath::Physical(p) = vpath else {
        return None;
    };
    // Only the drive root itself (a subfolder such as `E:\Sub` is out of scope).
    if p.parent().is_some() {
        return None;
    }
    let letter = crate::application::removable_drives::drive_letter_of_path(p)?;
    crate::application::removable_drives::is_ejectable_drive(letter)
        .then(|| std::path::PathBuf::from(format!("{letter}:\\")))
}

/// The items listed when the **blank area** of the tree (a place with no node) is right-clicked
/// (#1752).
///
/// Only **items that do not depend on a location** are placed. The blank area has no target
/// node, so no item that takes a node (Open in New Tab / Remove Pin / Manage Cloud
/// Connections) makes sense — targeting a place that was not pressed is the hole closed in
/// #1742, and this line keeps the same hole from being opened the other way around. The
/// invariant is watched by `tree_blank_menu_items_do_not_depend_on_a_node`.
///
/// **Every one of them is registered in the command registry.** If this menu were their only
/// source, they would be items that can never be opened when the tree is filled with rows and
/// there is no blank area (the same form as #1530). Once registered, they are reachable from the
/// command palette and from `[keybindings]` too.
///
/// The band of `[[user_commands]]` is not listed here. If "tree background" were added to
/// `context_menus`, there would be no node to be the target of a macro, so it could only point
/// at the active pane (= a place other than the one pressed), and `$F` / `$D` would launch an
/// external process while pointing at a folder that was not pressed. The `background` scope of
/// the list has a natural target, the current folder, so it cannot be treated the same way.
pub(crate) const TREE_BLANK_MENU_COMMANDS: &[usize] = &[
    menu::IDM_TREE_REVEAL_CURRENT,
    menu::IDM_TREE_COLLAPSE_ALL,
    menu::IDM_TREE_COLLAPSE_OTHERS,
    menu::IDM_TREE_FILTER,
    menu::IDM_TREE_LOCK,
];

impl MainWindowActions {
    /// Decides where the right click happened and opens the menu that fits it.
    ///
    /// It does not take `WindowState` as an argument because every menu runs a modal loop
    /// (#1725). The splitting of the borrow into sections is held by [`popup_host::with_state`]
    /// and [`Self::prepare_context_menu`].
    ///
    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 context menu messages and raw pointer operations.
    pub unsafe fn handle_wm_context_menu(window: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            let hwnd_target = HWND(wparam.0 as *mut _);
            // The origin is read **only once, before any branch** (#1753). If it were not read
            // here and `GetCursorPos` were called inside a branch, the menu from the keyboard
            // would be decided by "where the mouse was when the key was struck".
            let origin = ContextMenuOrigin::from_lparam(lparam);
            let Some(state) = popup_host::state_of(window) else {
                return LRESULT(0);
            };
            let site = Self::prepare_context_menu(state, window, hwnd_target, origin);

            // From here on, no borrow is held.
            match site {
                Some(ContextMenuSite::Header { pane_index, point }) => {
                    Self::show_column_menu(window, hwnd_target, pane_index, point);
                }
                Some(ContextMenuSite::List { pane_index, origin }) => {
                    Self::show_list_context_menu(window, hwnd_target, pane_index, origin);
                }
                Some(ContextMenuSite::TabBar { pane_index, origin }) => {
                    Self::show_tab_context_menu(window, hwnd_target, pane_index, origin);
                }
                None => Self::show_tree_context_menu(window, hwnd_target, origin),
            }
            LRESULT(0)
        }
    }

    /// Decides where the right click happened and, if it is on a list, **activates that pane**.
    ///
    /// The activation and `PanelHost::url_changed` are side effects finished before the menu is
    /// opened, and this is as far as `WindowState` is touched (#1725). If it is not on the list of
    /// any pane it is `None` — the caller passes it on to the tree-side decision.
    ///
    /// # Safety
    ///
    /// Unsafe because it walks the Win32 window hierarchy. Call it from the UI thread.
    unsafe fn prepare_context_menu(
        state: &mut WindowState,
        window: HWND,
        hwnd_target: HWND,
        origin: ContextMenuOrigin,
    ) -> Option<ContextMenuSite> {
        unsafe {
            // The tab bar is a separate child window that is neither the parent nor a child of the
            // list, so it is matched **first** (#1734). If this were placed after the search for
            // the list, the upward search would go as far as the parent (the main window) and
            // miss, then fall to the tree-side decision and show nothing.
            //
            // The tab bar produces `WM_RBUTTONUP` → `WM_CONTEXTMENU` through the default handling
            // of `DefWindowProc` and forwards that to its parent (the bar itself does not handle
            // `WM_CONTEXTMENU`). The bar is a direct child of the main window
            // (`main_window_initializer`), so it arrives here with `hwnd_target` = the bar.
            //
            // **The pane is not activated.** The list side (below) does it because the items of
            // that menu act on the active pane. The tab's menu carries the target explicitly, so
            // there is no reason to move the visible state just by opening it.
            if let Some(pane_index) = state.ui.pane_manager.panes.iter().position(|pane| {
                pane.tab_control
                    .as_ref()
                    .is_some_and(|tc| tc.get_handle() == hwnd_target)
            }) {
                return Some(ContextMenuSite::TabBar { pane_index, origin });
            }

            // Identify the list view's pane (search upward through the parents)
            let mut active_pane_idx = None;
            let mut current_hwnd = hwnd_target;
            while !current_hwnd.0.is_null() {
                for (i, pane) in state.ui.pane_manager.panes.iter().enumerate() {
                    if let Some(lv) = &pane.active_tab().list_view
                        && lv.get_handle() == current_hwnd
                    {
                        active_pane_idx = Some(i);
                        break;
                    }
                }
                if active_pane_idx.is_some() {
                    break;
                }
                current_hwnd = windows::Win32::UI::WindowsAndMessaging::GetParent(current_hwnd)
                    .unwrap_or(HWND(std::ptr::null_mut()));
            }

            let idx = active_pane_idx?;
            state.ui.pane_manager.set_active_pane_index(idx);
            // Switching panes is also a change of the active URL. Notify all Panels (address
            // bar / tree).
            PanelHost::url_changed(state, window);

            // #836: A right click on the column header shows the "Columns to show" menu and does
            // not proceed to the ordinary file list context menu. It reacts only on the header
            // band in details (List) mode.
            //
            // What is fed to the decision is **the point that `WM_CONTEXTMENU` carried**, not the
            // real cursor (#1753). From the keyboard, the band decision is not made at all
            // ([`context_menu_on_header`]).
            let on_header = context_menu_on_header(origin, &|x, y| {
                state.ui.pane_manager.panes[idx]
                    .active_tab()
                    .list_view
                    .as_ref()
                    .is_some_and(|lv| lv.point_in_header(x, y))
            });
            Some(if on_header {
                ContextMenuSite::Header {
                    pane_index: idx,
                    point: origin.popup_point(),
                }
            } else {
                ContextMenuSite::List {
                    pane_index: idx,
                    origin,
                }
            })
        }
    }

    /// Opens the list's right-click menu and executes the chosen item.
    ///
    /// # Safety
    ///
    /// `window` is the main window; call it from the UI thread.
    unsafe fn show_list_context_menu(
        window: HWND,
        hwnd_target: HWND,
        idx: usize,
        origin: ContextMenuOrigin,
    ) {
        unsafe {
            popup_host::with_state(
                window,
                |state| Self::build_list_context_menu(state, window, hwnd_target, idx, origin),
                |state,
                 cmd,
                 ListMenuData {
                     entries: user_entries,
                     mount,
                 }| {
                    // Shell items (#797) are executed with `IContextMenu::InvokeCommand`. The
                    // attachment is released here, and **the execution happens after the borrow
                    // is closed** — `InvokeCommand` may show a dialog, i.e. it re-enters
                    // `wnd_proc` again (#1725).
                    let is_shell = cmd != 0 && ShellContextMenu::contains(cmd as u32);
                    let shell = is_shell
                        .then(|| state.ui.active_shell_menu.take())
                        .flatten();
                    // The menu is closed, so release the shell menu (cleanup of the message
                    // forwarding destination).
                    state.ui.active_shell_menu = None;

                    // A user-defined external command (#1440) decides what to launch from **the
                    // settings at the time the menu was built**. If it were passed on to
                    // `WM_COMMAND`, the receiver would reread the config, and if the settings were
                    // reordered while the menu was open, a different registration would launch
                    // (PR #1733 review P2). Since it is a band id, there is no other
                    // interpretation beyond it, so it is not passed on to `WM_COMMAND` even when
                    // it cannot be looked up. **It is fine to execute here** because
                    // `CreateProcessW` does not re-enter `wnd_proc` (unlike shell items and
                    // `WM_COMMAND`).
                    let is_user_command = !is_shell && menu::user_cmd_index(cmd).is_some();
                    if is_user_command && let Some(entry) = user_entries.entry_for_command_id(cmd) {
                        UserCommandController::run_entry(
                            state,
                            entry,
                            MacroTarget::ActivePane,
                            window,
                        );
                    }

                    // The letter to mount at (#1414). A band id is not passed on to `WM_COMMAND`
                    // (the receiver does not know the folder). It is not passed on even when it
                    // cannot be looked up.
                    let mount_letter = menu::mount_letter_of_cmd(cmd);

                    move || {
                        match shell {
                        Some(scm) => scm.invoke(cmd as u32, window),
                        // A shell id is not in our own dispatch table. If the attachment was
                        // detached, **do nothing** (passing it on to `WM_COMMAND` would turn it
                        // into an unrelated command). User commands have already been executed
                        // above.
                        None if is_shell || is_user_command => {}
                        None if mount_letter.is_some() => {
                            if let Some((folder, letters)) = mount
                                && let Some(letter) =
                                    crate::presentation::windows::window_state::drive_mount_controller::chosen_mount_letter(cmd, &letters)
                            {
                                crate::presentation::windows::main_window::app_message::post_app_message(
                                    window,
                                    crate::presentation::windows::main_window::app_message::AppMessage::MountFolderRequested { folder, letter },
                                );
                            }
                        }
                        // Our own item: pass it on to `WM_COMMAND` as before.
                        None => popup_host::forward_as_command(window, cmd),
                    }
                    }
                },
            );
        }
    }

    /// Builds the list's right-click menu. This is as far as `WindowState` is touched; showing and
    /// executing are done outside the borrow by [`popup_host::with_state`] (#1725).
    ///
    /// # Safety
    ///
    /// Unsafe because it handles the Win32 menu API and raw pointers. Call it from the UI thread.
    unsafe fn build_list_context_menu(
        state: &mut WindowState,
        window: HWND,
        hwnd_target: HWND,
        idx: usize,
        origin: ContextMenuOrigin,
    ) -> Option<PopupRequest<ListMenuData>> {
        unsafe {
            // The screen coordinates at which the menu opens. **This is a different thing from the
            // hit test that decides the target row** (#1753) — from the keyboard there is no
            // place that was pressed, so only the position falls to the cursor.
            let point = origin.popup_point();

            // Whether it is the menu for an item or the menu for the folder (New, Paste).
            //
            // For the mouse, the decision is **whether there is a row under the point that was
            // pressed** (#884). The presence of a focused row cannot stand in for it: the list
            // always has a focused row from right after enumeration, and it does not move even
            // when the blank area is right-clicked, so it was always the menu for an item and
            // "New" could not be reached (confirmed on a real machine). As in Explorer, a right
            // click on the blank area shows the menu for the folder. For a right click on a row,
            // `WM_RBUTTONDOWN` / `WM_RBUTTONUP` have already selected that row alone.
            //
            // **Only from the keyboard (`Shift+F10`) is it the focused row** (#1753). There is no
            // place that was pressed, and if the real cursor were queried instead, the menu would
            // be decided by "where the mouse was when the key was struck". Targeting the focused
            // row also matches the executing side — when the selection is empty,
            // `Pane::get_selected_file_items` falls back to the one focused row (#1274). If there
            // is no focused row it is `None` = the menu for the folder.
            let target = state.ui.pane_manager.panes[idx]
                .active_tab()
                .list_view
                .as_ref()
                .and_then(|lv| {
                    context_menu_target(origin, &|x, y| lv.index_at_point(x, y), &|| {
                        lv.get_focused_item_index()
                            .and_then(|i| usize::try_from(i).ok())
                    })
                });

            let mut has_selection = false;
            let mut selected_is_dir = false;
            // The OS path when the pressed row is a folder (the mount target, #1414).
            let mut selected_dir_path: Option<std::path::PathBuf> = None;
            let mut selected_is_registered = false;
            let mut selected_is_pinned = false;
            // The display name of the pressed row (#1358). It is used to narrow the listing of
            // user commands that wrote `patterns`. `..` is not a target — for the same reason it
            // is dropped from the macro targets, there is no point in showing registrations
            // differently to match `..`.
            let mut target_name: Option<String> = None;
            if let Some(index) = target {
                has_selection = true;
                if let Some(lv) = &state.ui.pane_manager.panes[idx].active_tab().list_view
                    && let Some(item) = lv.item_at(index)
                {
                    if item.file_type == crate::domain::FileType::Directory {
                        selected_is_dir = true;
                        selected_dir_path = Some(item.path.clone());
                    }
                    if item.file_type != crate::domain::FileType::ParentDir {
                        target_name = Some(item.name.clone());
                    }
                }
            }
            // The canonical URL of the focused item (ID correspondence for the pinned:// list and
            // the GD/Box lists, #657 review). It is the same derivation as the toggle handlers
            // (pin.rs / folder_registration.rs), so the menu label matches the actual behavior.
            if selected_is_dir
                && let Some(item_path) = NavigationController::focused_dir_canonical_url(state, idx)
            {
                selected_is_registered = state
                    .services
                    .registered_folder_manager
                    .get()
                    .iter()
                    .any(|f| f.path == item_path);
                selected_is_pinned = state
                    .services
                    .cloud_fs
                    .pinned_folder_manager()
                    .is_some_and(|m| m.contains(&item_path));
            }

            // Check whether it is inside the Recycle Bin
            let is_in_recycle_bin = state.ui.pane_manager.panes[idx]
                .get_current_path()
                .is_recycle_bin();
            // Whether an archive is open (#1364). If true, add "Extract..." that takes the
            // selected items out. The menu bar has no extract and `U` is limited to the list, so
            // inside an archive **this is the main entry point**. It is not shown outside an
            // archive — extraction there is the operation of "choosing an archive file", and
            // nothing happens when the selection is not an archive.
            let is_in_archive = state.ui.pane_manager.panes[idx]
                .get_current_path()
                .is_in_archive();

            // Create the popup menu
            use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
            use crate::presentation::components::popup_menu::MenuPopupStyle;
            use crate::presentation::glyph_icon::glyph;
            // The icons (#678) are drawn in the theme-following color (text_primary), 16px scaled
            // by DPI. In high contrast it is `None` (no icons, #1110). The menu is rebuilt every
            // time it opens, so a theme switch is reflected naturally the next time it opens.
            let icon_style = MenuIconStyle::from_tokens(
                state.ui.theme_state.theme.colors(),
                state.ui.theme_state.theme.scale(16),
            );
            // The target of "Mount as Drive Letter" and the free letters (#1414). `Some` only when
            // it was listed.
            let mut mount_target: Option<(std::path::PathBuf, Vec<char>)> = None;
            {
                let builder = MenuBuilder::new_popup().ok()?;
                // Shown in the Windows 11-style custom popup (#853). Submenus inherit the
                // parent's style, so giving it here alone is enough.
                let builder = builder
                    .with_icon_style(icon_style)
                    .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme));
                let mut builder = if has_selection {
                    // With a selection: the file operation menu
                    let builder = builder.add_icon_item(
                        menu::IDM_FILE_OPEN,
                        &crate::fl!("menu-file-open"),
                        glyph::OPEN,
                    );
                    // "Open in New Tab" (#1418) and "Open in Other Pane" (#1496) are placed right
                    // after "Open". They are **2 items that open the same row somewhere else**, so
                    // both the listing and the resolution of the target are taken from one decision
                    // (`focused_new_tab_target`, the one place shared with the command and the
                    // middle click). For anything other than a folder, and for synthetic listings,
                    // **the item is not shown at all** — this menu does not go through
                    // `apply_menu_enable` (via `WM_INITMENUPOPUP`), so it is aligned by not
                    // listing rather than by graying out (the same treatment as terminal and
                    // create shortcut).
                    //
                    // It is shown even with a single pane. The command side creates the place to
                    // open into (#1496), so it does not become an item that "does nothing when
                    // pressed".
                    let can_open_folder_elsewhere =
                            crate::presentation::windows::listview_notify_handler::
                                focused_new_tab_target(state, idx)
                                .is_some();
                    let builder = if can_open_folder_elsewhere {
                        builder
                            .add_icon_item(
                                menu::IDM_TAB_OPEN_IN_NEW_TAB,
                                &crate::fl!("menu-open-in-new-tab"),
                                glyph::FOLDER,
                            )
                            .add_icon_item(
                                menu::IDM_PANE_OPEN_IN_OTHER,
                                &crate::fl!("menu-open-in-other-pane"),
                                glyph::DUAL_PANE,
                            )
                    } else {
                        builder
                    };
                    let builder = builder.add_separator();
                    // Every availability decision of this menu is taken from this one context (the
                    // same reason as the no-selection side). Fetching it again would run the
                    // clipboard format query for every item, and if the contents changed in
                    // between, the decisions would drift apart within the same menu.
                    let write_ctx = StatusUiController::command_context(state);
                    let builder = item_operation_items(
                        builder,
                        &write_ctx,
                        ItemMenuSite {
                            in_recycle_bin: is_in_recycle_bin,
                            in_archive: is_in_archive,
                            selected_is_dir,
                            local_dest_ok: FileOperationController::local_physical_dest_ok(
                                state, idx,
                            ),
                            local_source_ok: FileOperationController::local_physical_source_ok(
                                state, idx,
                            ),
                        },
                        icon_style,
                    );
                    // Tags (#1317). Items in the Recycle Bin are meant to go back to their original
                    // place, and a tag put on the current path would not survive the restore, so
                    // it is not shown. It is not shown either when the setting is off or in high
                    // contrast (a tag put on would not be visible).
                    let builder = if !is_in_recycle_bin && state.ui.tags.is_active() {
                        match tags_submenu(state, icon_style) {
                            Some(submenu) => builder
                                .add_separator()
                                .add_submenu(submenu, &crate::fl!("menu-tags-submenu")),
                            None => builder,
                        }
                    } else {
                        builder
                    };
                    if selected_is_dir && !is_in_recycle_bin {
                        let reg_label = if selected_is_registered {
                            crate::fl!("menu-unregister-folder")
                        } else {
                            crate::fl!("menu-register-folder")
                        };
                        let pin_label = if selected_is_pinned {
                            crate::fl!("menu-pin-remove")
                        } else {
                            crate::fl!("menu-pin-add")
                        };
                        let builder = builder
                            .add_separator()
                            .add_icon_item(
                                menu::IDM_TOGGLE_REGISTERED_FOLDER_ITEM,
                                &reg_label,
                                glyph::FAVORITE_FOLDER,
                            )
                            .add_icon_item(menu::IDM_TOGGLE_PINNED_ITEM, &pin_label, glyph::PIN);
                        // Mount as drive letter (#1414). Only for a folder that is a local real
                        // entity (including search results). The target is **this row**. The free
                        // letters are taken only once, here.
                        match selected_dir_path.as_ref().filter(|_| {
                            FileOperationController::local_physical_source_ok(state, idx)
                        }) {
                            Some(folder) => {
                                let letters =
                                    crate::infrastructure::dos_device::free_drive_letters();
                                match DriveMountController::letter_submenu(icon_style, &letters) {
                                    Some(submenu) => {
                                        mount_target = Some((folder.clone(), letters));
                                        builder.add_submenu(
                                            submenu,
                                            &crate::fl!("menu-mount-as-drive-submenu"),
                                        )
                                    }
                                    None => builder,
                                }
                            }
                            None => builder,
                        }
                    } else {
                        builder
                    }
                } else {
                    // Without a selection: the New / Refresh menu
                    //
                    // "New" is a submenu (#884). In addition to folder / empty file, for a local
                    // location it lists the shell's templates (`ShellNew`) (if allocating the
                    // `HMENU` fails, it falls back to the flat conventional item).
                    let local_ok = FileOperationController::local_physical_dest_ok(state, idx);
                    // Every availability decision of this menu is taken from this one context.
                    // Fetching it again would run the clipboard format query for every item, and
                    // if the contents changed in between, the decisions would drift apart within
                    // the same menu.
                    let ctx = StatusUiController::command_context(state);
                    // It cannot be created in a read-only location (an archive, etc.), so it is
                    // grayed out (#1328). The decision is taken from the same registry as the menu
                    // bar and the command bar.
                    let can_create =
                        crate::presentation::command_registry::enabled(menu::IDM_DIR_NEW, &ctx);
                    let new_label = crate::fl!("menu-dir-new");
                    let builder = match new_item_submenu(icon_style, local_ok, can_create) {
                        Some(submenu) => {
                            builder.add_submenu(submenu, &crate::fl!("menu-new-submenu"))
                        }
                        None if can_create => {
                            builder.add_icon_item(menu::IDM_DIR_NEW, &new_label, glyph::NEW_FOLDER)
                        }
                        None => builder.add_disabled_item(menu::IDM_DIR_NEW, &new_label),
                    };
                    let builder = builder.add_separator().add_icon_item(
                        menu::IDM_VIEW_REFRESH,
                        &crate::fl!("menu-view-refresh-context"),
                        glyph::REFRESH,
                    );
                    // Apply the current folder's view settings to the whole subtree (#485). Outside
                    // a real directory tree (search results, section pseudo roots such as
                    // pinned/drives/cloud, the Recycle Bin, This PC, etc., #2298) the scan breaks
                    // down, so it is not shown (#485 review P1. The trigger side has a guard too).
                    let applicable = crate::presentation::utils::supports_apply_view_props(
                        state.ui.pane_manager.panes[idx].get_current_path(),
                    );
                    let builder = if applicable {
                        builder.add_item(
                            menu::IDM_VIEW_APPLY_VIEWPROPS,
                            &crate::fl!("menu-view-apply-viewprops"),
                        )
                    } else {
                        builder
                    };
                    // Paste from the clipboard (#873). This context menu does not go through
                    // `apply_menu_enable` (via WM_INITMENUPOPUP), so, as in Explorer, "always show
                    // it, and gray it out if it is not possible" is done on its own. The
                    // availability is taken from the same registry decision as the menu bar and
                    // the command bar, so the conditions do not drift apart (`command_context` is
                    // based on the active pane; `idx` was activated above).
                    let paste_label = crate::fl!("menu-clipboard-paste");
                    let can_paste = crate::presentation::command_registry::enabled(
                        menu::IDM_CLIPBOARD_PASTE,
                        &ctx,
                    );
                    let builder = builder.add_separator();
                    let builder = if can_paste {
                        builder.add_icon_item(menu::IDM_CLIPBOARD_PASTE, &paste_label, glyph::PASTE)
                    } else {
                        builder.add_disabled_item(menu::IDM_CLIPBOARD_PASTE, &paste_label)
                    };
                    // Paste from the clipboard history (#1433). Likewise, the availability is taken
                    // from the registry's decision.
                    let history_label = crate::fl!("menu-clipboard-paste-history");
                    let builder = if crate::presentation::command_registry::enabled(
                        menu::IDM_CLIPBOARD_PASTE_HISTORY,
                        &ctx,
                    ) {
                        builder.add_icon_item(
                            menu::IDM_CLIPBOARD_PASTE_HISTORY,
                            &history_label,
                            glyph::PASTE,
                        )
                    } else {
                        builder.add_disabled_item(menu::IDM_CLIPBOARD_PASTE_HISTORY, &history_label)
                    };
                    // Open a terminal here (#877). It has the same standing as Explorer's
                    // blank-area right click. A terminal can be opened only at a local current
                    // location, so elsewhere the item is not shown at all (the same treatment as
                    // create shortcut; the decision shares the same one place too).
                    // "Open in File Explorer" (#1360) is placed in the same band. The
                    // administrator terminal is not put here — Explorer's margin menu does not
                    // have it either, and making an operation that involves UAC a permanent item
                    // right under the right click makes a mistaken operation costly (it is
                    // launched from the Tools menu and the command palette).
                    let builder = if local_ok {
                        let builder = builder
                            .add_separator()
                            .add_icon_item(
                                menu::IDM_TOOLS_OPEN_TERMINAL,
                                &crate::fl!("menu-open-terminal"),
                                glyph::TERMINAL,
                            )
                            .add_icon_item(
                                menu::IDM_TOOLS_OPEN_IN_EXPLORER,
                                &crate::fl!("menu-open-in-explorer"),
                                glyph::FOLDER,
                            );
                        // Mount as drive letter (#1414). The target is the current folder (the same
                        // boundary path as `DriveMountController::mount_current_folder`).
                        let letters = crate::infrastructure::dos_device::free_drive_letters();
                        match DriveMountController::letter_submenu(icon_style, &letters) {
                            Some(submenu) => {
                                mount_target = Some((
                                    state.ui.pane_manager.panes[idx]
                                        .get_current_path()
                                        .fs_boundary_path(),
                                    letters,
                                ));
                                builder.add_submenu(
                                    submenu,
                                    &crate::fl!("menu-mount-as-drive-submenu"),
                                )
                            }
                            None => builder,
                        }
                    } else {
                        builder
                    };
                    // The blank area of the Recycle Bin (#1326). As in Explorer, "Restore All" and
                    // "Empty Recycle Bin" are reachable even without a selection. In the Recycle
                    // Bin, none of New, Paste and Terminal above can be used, so this is
                    // effectively the whole content of the margin menu.
                    let builder = if is_in_recycle_bin {
                        builder
                            .add_separator()
                            .add_icon_item(
                                menu::IDM_EDIT_RESTORE_ALL,
                                &crate::fl!("menu-edit-restore-all"),
                                glyph::RESTORE,
                            )
                            .add_icon_item(
                                menu::IDM_EDIT_EMPTY_RECYCLE_BIN,
                                &crate::fl!("menu-edit-empty-recycle-bin"),
                                glyph::DELETE,
                            )
                    } else {
                        builder
                    };
                    builder
                        .add_separator()
                        .add_disabled_item(0, &crate::fl!("menu-file-properties"))
                };

                // Listing user-defined external commands (#1440). The registrations are listed flat
                // at the end of the menu of the scope written in `context_menus` of
                // `[[user_commands]]` (folding them into a submenu would take the same number of
                // steps as the `Ctrl+U` launcher and weaken the point of putting them on the right
                // click).
                //
                // **This is placed at the merge point after the branch between the menu for an
                // item and the menu for the folder.** The listing condition is only "which menu it
                // is", so writing it in the 2 branches above would split the same decision into 2
                // places (so as not to make a miss of the same form as #1718).
                //
                // Whether it can be shown (non-local, a missing macro value) is **not looked at
                // here**. The other items (terminal, create shortcut) are aligned by not listing
                // them because they "structurally cannot hold at that place", but this is a
                // registration that the user explicitly wrote to show in this menu. Silently
                // removing it would become "I set it but it does not appear", so it is shown and
                // the existing toast gives the reason at execution time (the decision stays in
                // the one place of `run_action`).
                let scope = if has_selection {
                    crate::domain::user_command::ContextMenuScope::Item
                } else {
                    crate::domain::user_command::ContextMenuScope::Background
                };
                // The settings have no cache (reading `config.toml` and parsing the TOML run).
                // They are read only once per right click, and **the listed registrations
                // themselves are carried until the selection is settled** (PR #1733 review P2 /
                // PR #1923 review P3). The carrier is the `data` of `PopupRequest` — a slot that
                // holds only values that do not borrow `WindowState`, which is exactly what is
                // needed here. If they were reread, then when the registrations are reordered and
                // saved in an external editor while the menu is open, a registration other than
                // the name that was seen and clicked would launch (a band id merely mirrors the
                // position in the order, so even a range check cannot prevent it as long as it
                // stays within the range). What is carried is `MenuEntries`, so that mix-up
                // cannot happen by type.
                //
                // **Only `patterns` (#1358) and `when` (#1736) are looked at when listing.** The
                // "not looked at when listing" above is about **environment-side** circumstances
                // such as "it cannot be executed at that place", whereas these are things the user
                // explicitly wrote as "show it only for this name / under this condition". In the
                // blank area (no target), a registration that wrote `patterns` / `when` is not
                // shown.
                let user_command_config = UserCommandController::config(state);
                let get_selected =
                    || state.ui.pane_manager.panes[idx].get_selected_file_items_with_metadata();
                let menu_target = if has_selection {
                    MenuTarget::selection(target_name.clone(), &get_selected)
                } else {
                    MenuTarget::none()
                };
                let user_entries = UserCommandController::context_menu_entries(
                    &user_command_config,
                    scope,
                    &menu_target,
                );
                if !user_entries.is_empty() {
                    builder = builder.add_separator();
                    for (id, name) in &user_entries.items() {
                        builder = builder.add_item(*id, name);
                    }
                }

                // Rotating the image file itself (#2016). Shown only when an image that can be
                // rotated is selected and the place allows it (a local real folder) — this menu
                // does not go through `apply_menu_enable`, so it is aligned by not listing rather
                // than by graying out (the same treatment as the archive encoding). The decision
                // shares the same one place as the command body, `ImageRotateController::targets`.
                if has_selection
                    && crate::presentation::windows::window_state::ImageRotateController::targets(
                        state, idx,
                    )
                    .is_ok()
                {
                    builder = builder
                        .add_separator()
                        .add_item(
                            menu::IDM_TOOLS_ROTATE_IMAGE_LEFT,
                            &crate::fl!("menu-rotate-image-left"),
                        )
                        .add_item(
                            menu::IDM_TOOLS_ROTATE_IMAGE_RIGHT,
                            &crate::fl!("menu-rotate-image-right"),
                        );
                }

                // Specifying the archive file name encoding (#1502). The route the Issue names is
                // here (a right click inside an archive), and a right click with an archive
                // selected reaches the same item too. In a place where the target is not decided
                // (an ordinary folder with no selection, cloud, etc.) or for a format that does not
                // use code pages, **the item is not shown at all** — this menu does not go through
                // `apply_menu_enable` (via `WM_INITMENUPOPUP`), so it is aligned by not listing
                // rather than by graying out (the same treatment as terminal and create shortcut).
                // The decision shares the same one place as the command body.
                // The archive password (#2177). The same judgment as the encoding (this menu does
                // not go through `apply_menu_enable`, so it is aligned by not listing) is placed
                // in the same band. Both decisions are taken first, and if either is true, a
                // separator is added only once before the items are listed.
                let show_archive_encoding =
                    ArchiveEncodingController::resolve_target(state).is_ok();
                let show_archive_password =
                    ArchivePasswordController::resolve_target(state).is_ok();
                if show_archive_encoding || show_archive_password {
                    builder = builder.add_separator();
                    if show_archive_encoding {
                        builder = builder.add_item(
                            menu::IDM_ARCHIVE_ENCODING,
                            &crate::fl!("menu-archive-encoding"),
                        );
                    }
                    if show_archive_password {
                        builder = builder.add_item(
                            menu::IDM_ARCHIVE_PASSWORD,
                            &crate::fl!("menu-archive-password"),
                        );
                    }
                }

                // If the selection is local / SMB, the shell's context menu (Open with / Send to /
                // shell extensions) is merged into the "More" submenu (#797). For cloud /
                // archives / pseudo file systems `drag_source_local_paths` returns `None`, so only
                // our own menu remains.
                //
                // The pinned:// list is treated as an exception, however: `drag_source_local_paths`
                // passes the absolute path of the real entity of each pin, but pins can be in
                // different parent folders. This shell menu assumes a single parent, so the
                // pinned:// list, a pseudo file system, keeps the conventional menu (in line with
                // the Issue's "pseudo file systems are left as they are").
                // The sync:// list (#2440) is excluded too: its rows are the roots of the sync
                // client, and the delete, cut and rename verbs of the shell menu can move a sync
                // root by bypassing the gatekeeper of move and delete.
                let rows_are_protected_listing = {
                    let current = state.ui.pane_manager.panes[idx].get_current_path();
                    crate::presentation::utils::is_pinned_root(current)
                        || crate::presentation::utils::is_synced_root(current)
                };
                if has_selection
                        && !rows_are_protected_listing
                        && let Some(paths) = FileOperationController::drag_source_local_paths(state)
                        // What the shell fills directly into the `HMENU` has no item model, so only
                        // this submenu is opened as a standard menu (#853 / #797).
                        && let Ok(sub) = MenuBuilder::new_popup().map(MenuBuilder::mark_os_populated)
                {
                    if let Some(scm) = ShellContextMenu::query(&paths, sub.h_menu, 0) {
                        builder = builder
                            .add_separator()
                            .add_submenu(sub, &crate::fl!("menu-shell-more"));
                        state.ui.active_shell_menu = Some(scm);
                    } else {
                        let _ = DestroyMenu(sub.build());
                    }
                }

                // When the shell menu is attached, the owner is the main window so that menu
                // messages (`WM_INITMENUPOPUP`, etc.) can be forwarded. When it is not attached,
                // the list view is the owner as before.
                let owner = if state.ui.active_shell_menu.is_some() {
                    window
                } else {
                    hwnd_target
                };

                // **The listed registrations themselves**, used to decide what to launch, are
                // carried until the selection is settled (#1440 / PR #1923 review P3).
                Some(
                    PopupRequest::new(builder, owner, (point.x, point.y)).with_data(ListMenuData {
                        entries: user_entries,
                        mount: mount_target,
                    }),
                )
            }
        }
    }

    /// Opens the tree view's right-click menu. It shows "Open in New Tab" (#1418) for every
    /// node, adds "Remove Pin" for a pin node and "Manage Cloud Connections" for a cloud root.
    /// At the end come the user commands that wrote `context_menus = ["tree"]` (#1735).
    ///
    /// **The target is the node that was pressed, and what decides it is
    /// [`context_menu_target`]** (#1742. The one place shared with the list, #1753). For a blank
    /// area with no node, a **different menu** is shown ([`TREE_BLANK_MENU_COMMANDS`], #1752) —
    /// none of the 3 items above can hold in the blank area because all of them depend on a node,
    /// so it is replaced by contents that list only items that do not depend on a location.
    ///
    /// # Safety
    ///
    /// `window` is the main window; call it from the UI thread.
    unsafe fn show_tree_context_menu(window: HWND, hwnd_target: HWND, origin: ContextMenuOrigin) {
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::popup_menu::MenuPopupStyle;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // A carried target left by a previous menu whose command never took it must not
                    // reach a later command (#3044).
                    state.ui.tree_view_state.menu_target = None;
                    let tv = state.ui.tree_view_state.view.as_ref()?;
                    if tv.get_handle() != hwnd_target {
                        return None;
                    }
                    let node = context_menu_target(origin, &|x, y| tv.node_at_point(x, y), &|| {
                        tv.selected_node()
                    });

                    let screen_pt = origin.popup_point();

                    // No node = the blank area (#1752). No node-dependent item can be shown, so it
                    // is split off into a separate menu of only items that do not depend on a
                    // location (the same split as Explorer's navigation pane).
                    let Some(node) = node else {
                        let builder = MenuBuilder::new_popup()
                            .ok()?
                            .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme));
                        // For the state of the checked item (the lock of #1898). The hot-path
                        // context is enough (it does not read the config), so it is made only once.
                        let ctx = StatusUiController::command_context(state);
                        let builder = TREE_BLANK_MENU_COMMANDS.iter().fold(builder, |b, &cmd| {
                            // The label is taken from the `menu_key` of the command registry. If
                            // the wording were written directly here, the name shown in the palette
                            // and the name in the margin menu would split.
                            let command = crate::presentation::command_registry::by_id(cmd);
                            let label = command
                                .and_then(|c| c.menu_key)
                                .map(crate::infrastructure::i18n::tr)
                                .unwrap_or_default();
                            match command.and_then(|c| c.checked) {
                                Some(pred) => b.add_check_item(cmd, &label, pred(&ctx), true),
                                None => b.add_item(cmd, &label),
                            }
                        });
                        // The data is `None`. No band is listed in the blank area, so **there is no
                        // need to read the settings either** (`UserCommandController::config`
                        // involves reading `config.toml` and parsing the TOML. It is not run on
                        // every right click for a list that is not shown).
                        return Some(
                            PopupRequest::new(builder, hwnd_target, (screen_pt.x, screen_pt.y))
                                .with_data(None),
                        );
                    };

                    let vpath = state.ui.tree_view_state.item_map.get(&node).cloned()?;

                    // The pin node decision is made by structure, not by vpath (even if the vpaths
                    // collide when a cloud service root is pinned, it is distinguished by whether
                    // it is directly under the pinned:// section). It shares the same predicate as
                    // deletion (#1755) (#1753).
                    let is_pin_node = TreeController::is_pinned_section_node(state, node);

                    // The additional item decided by the kind of node. Unlike "Open in New Tab",
                    // the condition for showing it depends on the node structure, so it is resolved
                    // here.
                    let node_specific: Option<(usize, String)> = if is_pin_node {
                        Some((menu::IDM_UNPIN, crate::fl!("menu-pin-remove")))
                    } else if is_cloud_root_vpath(&vpath) {
                        Some((menu::IDM_CLOUD_MANAGE, crate::fl!("menu-cloud-manage")))
                    } else if tree_subst_drive_letter(&vpath).is_some()
                        && TreeController::is_drives_section_node(state, node)
                    {
                        // Unmount (#1414). For a subst drive, safe removal is not shown even if the
                        // real-entity side is removable (this is placed before the removal
                        // decision).
                        Some((menu::IDM_UNMOUNT_DRIVE, crate::fl!("menu-unmount-drive")))
                    } else if tree_network_drive_letter(&vpath).is_some()
                        && TreeController::is_drives_section_node(state, node)
                    {
                        // Disconnecting a network drive (#1378). A network drive is not a target of
                        // safe removal, so this is exclusive with removal.
                        Some((
                            menu::IDM_DISCONNECT_NETWORK_DRIVE,
                            crate::fl!("menu-disconnect-network-drive"),
                        ))
                    } else if tree_ejectable_drive_root(&vpath).is_some()
                        && TreeController::is_drives_section_node(state, node)
                    {
                        // Safe removal (#1495). Only for a row directly under the drive section
                        // (decided by structure. A pinned `E:\` is not shown).
                        Some((menu::IDM_EJECT_DRIVE, crate::fl!("menu-eject-drive")))
                    } else {
                        None
                    };

                    // "Open in New Tab" is shown regardless of the kind (#1418). The tree holds a
                    // settled `VirtualPath` in `item_map`, and the same place that a left click
                    // navigates to can be made a new tab as it is — unlike the list side, there is
                    // no step that derives it by joining an item name, so there is no kind that
                    // cannot be shown.
                    //
                    // The target at execution time is chosen by `last_focused_pane` (the handler of
                    // `IDM_TAB_OPEN_IN_NEW_TAB`). That is, **this item alone acts on the tree's
                    // menu target (`menu_target_node`), not on `node`**, but the two agree
                    // (#1742):
                    //
                    // - From the mouse: the tree's `WM_CONTEXTMENU` makes **the node hit-tested
                    //   at the pressed point** the menu target, and highlights it, for as long as
                    //   this menu is open — without selecting it: the selection stays on the
                    //   current location and comes back as the highlight when the menu closes
                    //   (#3044 — selecting it navigated the current pane there before the menu
                    //   opened). `node` is looked up from the same point, so it is the same node. The route through the right-drag hold carried the
                    //   release position, which was review P2, and it was aligned to the pressed
                    //   point — without that, this menu's contents would follow the release
                    //   position and this item would follow the pressed row.
                    // - From the keyboard: `node` is the selected node itself, and so is the menu
                    //   target.
                    //
                    // **When they do not agree, the menu is not shown** (the blank area), so no
                    // route where "a place that was not pressed opens" is left here.
                    // "Open in Other Pane" (#1496) is listed with the same treatment. The target is
                    // resolved in the one place shared with "Open in New Tab"
                    // (`focused_folder_target`), so the agreement above (pressed node == menu
                    // target) holds for it as it is, and so does "Remove Pin".
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme))
                        .add_item(
                            menu::IDM_TAB_OPEN_IN_NEW_TAB,
                            &crate::fl!("menu-open-in-new-tab"),
                        )
                        .add_item(
                            menu::IDM_PANE_OPEN_IN_OTHER,
                            &crate::fl!("menu-open-in-other-pane"),
                        );
                    let mut builder = match node_specific {
                        Some((cmd_id, label)) => builder.add_separator().add_item(cmd_id, &label),
                        None => builder,
                    };

                    // Listing user-defined external commands (#1735). The same convention as the
                    // list side (#1440) — a separator + flat at the end, whether it can be launched
                    // is not looked at when listing (for a non-local node the toast at execution
                    // time gives the reason), and the id is a dynamic band that mirrors **the
                    // position in the listed order**. The settings are read only once per right
                    // click, and **the listed registrations and the pressed node** are carried
                    // until the selection is settled (the `data` of `PopupRequest`). If they were
                    // reread, a different external process would launch when the settings are
                    // reordered while the menu is open.
                    //
                    // The target of narrowing (#1358 / #1736) is **the place that the pressed node
                    // points at**. The name is `None` for a node whose name cannot be taken, such
                    // as a drive root (a registration that wrote `patterns` is not shown — it is a
                    // field for showing things differently by file name, so there is no point in
                    // matching it against a place with no name). `when` (#1736) is checked against
                    // an item synthesized as a place (a folder), so a condition that includes size
                    // / date / attr is not shown.
                    let user_command_config = UserCommandController::config(state);
                    let node_name = vpath.file_name();
                    let menu_target = MenuTarget::place(node_name.clone());
                    let user_entries = UserCommandController::context_menu_entries(
                        &user_command_config,
                        crate::domain::user_command::ContextMenuScope::Tree,
                        &menu_target,
                    );
                    if !user_entries.is_empty() {
                        builder = builder.add_separator();
                        for (id, name) in &user_entries.items() {
                            builder = builder.add_item(*id, name);
                        }
                    }

                    Some(
                        PopupRequest::new(builder, hwnd_target, (screen_pt.x, screen_pt.y))
                            .with_data(Some((user_entries, vpath))),
                    )
                },
                |state, cmd, data| {
                    // The band of user commands is launched here and not passed on to `WM_COMMAND`
                    // (the same reason as the list side. `WM_COMMAND` can carry only an id, and the
                    // receiver would have to reread the settings). The macro's target is **this
                    // node**, not the list of the active pane (#1735). It is fine to execute here
                    // because `CreateProcessW` does not re-enter `wnd_proc`. The margin menu
                    // (#1752) lists no band, so its data is `None` and it passes straight through
                    // here to `WM_COMMAND`.
                    let is_user_command = menu::user_cmd_index(cmd).is_some();
                    // The items that act on "the node" carry the place captured when this menu was
                    // built (#3044). The node handle may be gone by now — a settings change or a
                    // watch refresh during the menu's modal loop rebuilds nodes — and re-resolving
                    // it would act on nothing or on the re-synced current location. The handlers
                    // take it, and the next tree menu clears anything left over.
                    state.ui.tree_view_state.menu_target = matches!(
                        cmd,
                        menu::IDM_TAB_OPEN_IN_NEW_TAB
                            | menu::IDM_PANE_OPEN_IN_OTHER
                            | menu::IDM_UNPIN
                    )
                    .then(|| data.as_ref().map(|(_, vpath)| vpath.clone()))
                    .flatten();
                    // Safe removal (#1495) carries the pressed node's drive in an `AppMessage`.
                    // `WM_COMMAND` can carry only an id, and the target would become the current
                    // drive of the active pane.
                    let eject_drive = (cmd == menu::IDM_EJECT_DRIVE)
                        .then(|| {
                            data.as_ref()
                                .and_then(|(_, vpath)| tree_ejectable_drive_root(vpath))
                        })
                        .flatten();
                    // Unmounting (#1414) is also carried with the pressed node's letter (passing it
                    // on to `WM_COMMAND` would make the active pane's drive the target).
                    let unmount_letter = (cmd == menu::IDM_UNMOUNT_DRIVE)
                        .then(|| {
                            data.as_ref()
                                .and_then(|(_, vpath)| tree_drive_root_letter(vpath))
                        })
                        .flatten();
                    // Disconnecting a network drive (#1378) is likewise carried with the pressed
                    // node's letter.
                    let disconnect_letter = (cmd == menu::IDM_DISCONNECT_NETWORK_DRIVE)
                        .then(|| {
                            data.as_ref()
                                .and_then(|(_, vpath)| tree_drive_root_letter(vpath))
                        })
                        .flatten();
                    if is_user_command
                        && let Some((user_entries, vpath)) = data
                        && let Some(entry) = user_entries.entry_for_command_id(cmd)
                    {
                        UserCommandController::run_entry(
                            state,
                            entry,
                            MacroTarget::TreeNode(vpath),
                            window,
                        );
                    }
                    move || {
                        if cmd == menu::IDM_UNMOUNT_DRIVE {
                            if let Some(letter) = unmount_letter {
                                crate::presentation::windows::main_window::app_message::post_app_message(
                                    window,
                                    crate::presentation::windows::main_window::app_message::AppMessage::UnmountDriveRequested { letter },
                                );
                            }
                            return;
                        }
                        if cmd == menu::IDM_DISCONNECT_NETWORK_DRIVE {
                            if let Some(letter) = disconnect_letter {
                                crate::presentation::windows::main_window::app_message::post_app_message(
                                    window,
                                    crate::presentation::windows::main_window::app_message::AppMessage::DisconnectNetworkDriveRequested { letter, force: false, expected: None },
                                );
                            }
                            return;
                        }
                        if cmd == menu::IDM_EJECT_DRIVE {
                            // If the target cannot be obtained, do nothing (do not let it turn into
                            // the active pane's drive).
                            if let Some(drive) = eject_drive {
                                crate::presentation::windows::main_window::app_message::post_app_message(
                                    window,
                                    crate::presentation::windows::main_window::app_message::AppMessage::EjectDriveRequested { drive },
                                );
                            }
                            return;
                        }
                        // Since it is a band id, there is no other interpretation beyond it, so it
                        // is not passed on to `WM_COMMAND` even when it cannot be looked up (it
                        // would turn into an unrelated command).
                        if !is_user_command {
                            popup_host::forward_as_command(window, cmd);
                        }
                    }
                },
            );
        }
    }

    /// Opens the tab bar's right-click menu (#1734). For the pressed tab, it lists duplicate,
    /// close, and close others / left / right, followed at the end by the user commands that
    /// wrote `context_menus = ["tab"]`. The order, the graying out and the destination are all
    /// taken from [`TAB_MENU_ITEMS`].
    ///
    /// **The target is the pressed tab, and the active tab is not substituted for it**
    /// ([`context_menu_target`] is shared with the list and the tree). In a place with no tab
    /// it becomes a separate menu of only the `on_blank` items.
    ///
    /// # Keyboard origin (`Shift+F10`) does not reach here for now
    ///
    /// The tab bar has an implementation of `TabControlOperation::set_focus`, but **it has no
    /// caller at all** (the same reason `tab_control::retarget_wheel` redirects the wheel). A
    /// window that cannot take focus is not the keyboard-origin destination of `WM_CONTEXTMENU`,
    /// so there is currently no route that arrives here as [`ContextMenuOrigin::Keyboard`]. So
    /// that it does not silently break when focus is given in the future, only the form of
    /// passing the active tab to the shared [`context_menu_target`] is aligned (the same as the
    /// convention of #1753 that avoids the target being decided by "where the mouse was when the
    /// key was struck").
    ///
    /// # Safety
    ///
    /// `window` is the main window; call it from the UI thread.
    unsafe fn show_tab_context_menu(
        window: HWND,
        hwnd_target: HWND,
        pane_index: usize,
        origin: ContextMenuOrigin,
    ) {
        use crate::infrastructure::i18n::tr;
        use crate::presentation::command_registry;
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use windows::Win32::Graphics::Gdi::ScreenToClient;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    let closed_tabs = state.ui.pane_manager.closed_tabs().len();
                    let pane = state.ui.pane_manager.panes.get(pane_index)?;
                    let tab_control = pane.tab_control.as_ref()?;
                    let tab_count = pane.tabs.len();

                    // The hit test is left to the band (`tab_at`). With a plain rectangle scan, an
                    // invisible tab that has scrolled out of the window would become a target of
                    // "Close" (#1257).
                    //
                    // # What is carried is the **identity** (`Tab::view_id`), not the display index
                    //
                    // For the same reason that a press on the band (`forget_press`) and a dwell
                    // (#1498) discard the index. Here the target is carried over while the menu is
                    // open — that is, while the modal loop re-enters `AppMessage` — so if the order
                    // moves in the meantime, the index points at a different tab.
                    //
                    // **#1991 added "close the tab when the displayed folder disappears", and tabs
                    // now decrease without any user input** (`DirWatcherController::apply_fallback`
                    // → `close_gone_tab`. They start from the asynchronous results of watch events
                    // and existence checks, and the popup's modal loop delivers both). Before that,
                    // "every route that removes or reorders starts from user input, and the input
                    // is held by the menu" held, but it no longer does.
                    //
                    // If it cannot be looked up after the close, **do nothing** — since the pressed
                    // tab is gone, abandoning is more correct than targeting a different tab.
                    let tab_index = context_menu_target(
                        origin,
                        &|x, y| {
                            let mut pt = POINT { x, y };
                            ScreenToClient(hwnd_target, &mut pt)
                                .as_bool()
                                .then(|| tab_control.hit_test(pt))
                                .flatten()
                        },
                        &|| Some(pane.active_tab_index()),
                    );
                    // The identity of the pressed tab. The lookup after closing is done with this
                    // (the borrow of `pane` is finished here so that `set_menu_target` below can
                    // borrow mutably).
                    let tab_view_id = tab_index
                        .and_then(|index| pane.tabs.get(index))
                        .map(|tab| tab.view_id);
                    let locked: Vec<bool> = pane.tabs.iter().map(|tab| tab.attrs.locked).collect();
                    let pane_count = state.ui.pane_manager.panes.len();
                    let screen_pt = origin.popup_point();

                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme));
                    for (item, separator, enabled, checked) in
                        tab_menu_layout(tab_count, tab_index, closed_tabs, &locked, pane_count)
                    {
                        if separator {
                            builder = builder.add_separator();
                        }
                        let label = command_registry::by_id(item.command)
                            .and_then(|command| command.menu_key)
                            .map(tr)
                            .unwrap_or_default();
                        builder = match checked {
                            Some(checked) => {
                                builder.add_check_item(item.command, &label, checked, enabled)
                            }
                            None if enabled => builder.add_item(item.command, &label),
                            None => builder.add_disabled_item(item.command, &label),
                        };

                        // The tab color (#1437). Built right after "Rename Tab…", only when there
                        // is a pressed tab — the margin menu has no target color. The listing
                        // draws from `TAB_COLOR_ITEMS` as one table, and the lookup of the
                        // selection (`tab_menu_message`) draws from the same table, so forgetting
                        // to add a color and updating only one side cannot structurally happen.
                        if item.command == menu::IDM_TAB_RENAME
                            && let Some(index) = tab_index
                        {
                            let current_color = pane.tabs.get(index).and_then(|tab| {
                                let key = tab.navigator.get_current_path().to_canonical_url();
                                pane.tab_decorations
                                    .get(&key)
                                    .and_then(|decoration| decoration.color)
                            });
                            if let Ok(mut submenu) = MenuBuilder::new_popup() {
                                for (id, color, checked) in tab_color_menu_layout(current_color) {
                                    let label = match color {
                                        None => crate::fl!("menu-tab-color-none"),
                                        Some(c) => tr(c.label_key()),
                                    };
                                    submenu = submenu.add_check_item(id, &label, checked, true);
                                    if color.is_none() {
                                        submenu = submenu.add_separator();
                                    }
                                }
                                builder =
                                    builder.add_submenu(submenu, &crate::fl!("menu-tab-color"));
                            }
                        }
                    }

                    // Listing user-defined external commands (#1734). The same convention as the
                    // list (#1440) and the tree (#1735) — a separator + flat at the end, whether it
                    // can be launched is not looked at when listing (for a non-local tab the toast
                    // at execution time gives the reason), and the id is a dynamic band that
                    // mirrors **the position in the listed order**. The settings are read only once
                    // per right click, and **the listed registrations and the location of the
                    // pressed tab** are carried until the selection is settled (the `data` of
                    // `PopupRequest`). If they were reread, a different external process would
                    // launch when the settings are reordered while the menu is open.
                    //
                    // The target of narrowing (#1358 / #1736) is **the folder of the pressed tab
                    // itself**. The name is `None` for a place whose name cannot be taken, such as
                    // a drive root (a registration that wrote `patterns` is not shown). `when` is
                    // checked against an item synthesized as a place.
                    //
                    // In the blank area (no `tab_index`) the settings are not read — the reading of
                    // `config.toml` and the TOML parsing are not run on every right click for a
                    // menu that lists nothing (the same as the tree's blank area, #1752).
                    let path = tab_index
                        .and_then(|index| pane.tabs.get(index))
                        .map(|tab| tab.navigator.get_current_path().clone());
                    let user_entries = match &path {
                        Some(path) => {
                            let config = UserCommandController::config(state);
                            let menu_target = MenuTarget::place(path.file_name());
                            let entries = UserCommandController::context_menu_entries(
                                &config,
                                crate::domain::user_command::ContextMenuScope::Tab,
                                &menu_target,
                            );
                            if !entries.is_empty() {
                                builder = builder.add_separator();
                                for (id, name) in &entries.items() {
                                    builder = builder.add_item(*id, name);
                                }
                            }
                            Some(entries)
                        }
                        None => None,
                    };

                    // Put a mark on the target tab (#1734). The menu takes the pressed tab as its
                    // target but neither selects nor activates it, so this is the **only** clue to
                    // "which one is about to be used as the reference for closing" — the pointer
                    // hover disappears with `WM_MOUSELEAVE` the moment the popup takes the capture.
                    // It is a display so that a destructive item (close others / left / right) is
                    // not pressed with the target unknown, and it is always lowered right after
                    // closing (`act` below, which is called even when the menu closes without a
                    // choice).
                    if let Some(tab_control) = state
                        .ui
                        .pane_manager
                        .panes
                        .get_mut(pane_index)
                        .and_then(|pane| pane.tab_control.as_mut())
                    {
                        tab_control.set_menu_target(tab_index);
                    }

                    Some(
                        PopupRequest::new(builder, hwnd_target, (screen_pt.x, screen_pt.y))
                            .with_data((tab_view_id, path, user_entries)),
                    )
                },
                |state, cmd, (tab_view_id, path, user_entries)| {
                    // Lower the mark. **`act` is called even when nothing is chosen**, so it does
                    // not remain after closing with `Esc`. It is lowered before the user command is
                    // launched because the launch may go through `MessageBoxW` (the count
                    // confirmation, #1345), and this avoids a screen where the mark remains while
                    // only the menu has disappeared.
                    if let Some(tab_control) = state
                        .ui
                        .pane_manager
                        .panes
                        .get_mut(pane_index)
                        .and_then(|pane| pane.tab_control.as_mut())
                    {
                        tab_control.set_menu_target(None);
                    }

                    // The band of user commands is launched here and not passed on to `WM_COMMAND`
                    // (the same reason as the list and the tree). The macro's target is **the
                    // pressed tab**, neither the active tab nor the active pane's list. It is fine
                    // to execute here because `CreateProcessW` does not re-enter `wnd_proc`.
                    let is_user_command = menu::user_cmd_index(cmd).is_some();
                    if is_user_command
                        && let (Some(entries), Some(path)) = (user_entries, path)
                        && let Some(entry) = entries.entry_for_command_id(cmd)
                    {
                        UserCommandController::run_entry(
                            state,
                            entry,
                            MacroTarget::Tab { pane_index, path },
                            window,
                        );
                    }

                    // **Look up the pressed tab again from its identity.** If the automatic close
                    // of
                    // #1991 reduced the tabs of that pane while the menu was open, the display index
                    // at the time of opening points at a different tab. If it cannot be looked up
                    // it is `None`, and `message` below becomes `None`, so nothing happens (the
                    // margin menu takes the same route, where it is `None` from the start).
                    let tab_index = tab_index_of(state, pane_index, tab_view_id);

                    move || {
                        // Tab operations are thrown **after the borrow is closed**
                        // (`send_app_message` is synchronous, i.e. the receiver borrows the same
                        // `WindowState` again, #1725). It is not passed on to `WM_COMMAND` because
                        // an id cannot carry the pressed tab, and the destination is taken from the
                        // same table as the listing.
                        if !is_user_command
                            && let Some(message) = tab_menu_message(cmd, pane_index, tab_index)
                        {
                            crate::presentation::windows::main_window::app_message::send_app_message(
                                window, message,
                            );
                        }
                    }
                },
            );
        }
    }

    /// Shows the "Columns to show" menu (#836) of a right click on the column header, and passes
    /// the chosen column item on to the parent as `WM_COMMAND`. It lists each basic column of the
    /// details (List) mode (Name/Size/Type/Modified) as check items, and shows Name as disabled
    /// (checked, cannot be toggled) because it is required. The real handling of the column
    /// choice (toggling and persisting) is done by [`ViewSettingsController::toggle_column`] via
    /// [`ViewHandler`](crate::presentation::command_handler). `point` is in screen coordinates.
    ///
    /// # Safety
    /// Unsafe because it handles the Win32 menu API and raw pointers (HWND). It does not take
    /// `WindowState` as an argument because it spans a modal loop (#1725).
    unsafe fn show_column_menu(window: HWND, hwnd_target: HWND, pane_index: usize, point: POINT) {
        use crate::presentation::components::menu_builder::MenuBuilder;
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::itemviews::columns::{self, ColumnId};

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // Get the current effective visible columns (canonical order, including Name)
                    // to decide the check state.
                    let visible = state.ui.pane_manager.panes[pane_index]
                        .active_tab()
                        .list_view
                        .as_ref()
                        .map(|lv| lv.visible_columns())
                        .unwrap_or_default();
                    let has = |c: ColumnId| visible.contains(&c);

                    // The column choice menu is built by scanning the registry
                    // (`columns::toggleable_columns`) (#1317). Previously the items were listed by
                    // hand per column, so adding a `toggleable: true` column and forgetting to fix
                    // this place produced a "column that is defined but can never be shown". The
                    // label is resolved by a dynamic key (`tr`), and `columns::toggle_command_id`
                    // is the single source of the command id.
                    //
                    // Only the branching side (`command_handler::view`) stays per column because
                    // `dispatch_commands!` requires literal ids, but a gap there is caught by
                    // `every_command_id_reaches_a_handler`.
                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_style(MenuPopupStyle::from_theme(&state.ui.theme_state.theme));
                    for id in columns::toggleable_columns() {
                        let Some(cmd) = columns::toggle_command_id(id) else {
                            continue;
                        };
                        let label = columns::column_def(id)
                            .map(|d| crate::infrastructure::i18n::tr(d.label_key))
                            .unwrap_or_default();
                        // The name column is required (to prevent zero columns). Checked and
                        // disabled to show that it "cannot be removed".
                        let required = id == columns::NAME;
                        builder =
                            builder.add_check_item(cmd, &label, required || has(id), !required);
                    }
                    // Column width autofit (#1499). The pressed column is looked up by a stable ID
                    // from **the coordinates at this moment** and carried across the menu as a
                    // payload (a command id cannot carry it; see the declaration of
                    // `IDM_VIEW_COL_AUTOFIT`). Opening outside the header band is rejected by
                    // `prepare_context_menu`, but if the column cannot be looked up, the one-column
                    // version is not shown.
                    let clicked = state.ui.pane_manager.panes[pane_index]
                        .active_tab()
                        .list_view
                        .as_ref()
                        .and_then(|lv| lv.column_at_point(point.x, point.y));
                    builder = builder.add_separator();
                    if clicked.is_some() {
                        builder = builder.add_item(
                            menu::IDM_VIEW_COL_AUTOFIT,
                            &crate::fl!("menu-view-col-autofit"),
                        );
                    }
                    builder = builder.add_item(
                        menu::IDM_VIEW_COL_AUTOFIT_ALL,
                        &crate::fl!("menu-view-col-autofit-all"),
                    );
                    Some(
                        PopupRequest::new(builder, hwnd_target, (point.x, point.y))
                            .with_data(clicked),
                    )
                },
                |state, cmd, clicked: Option<ColumnId>| {
                    // Only autofit is executed here. Passing it on to `WM_COMMAND` could not carry
                    // the target column (#1440), and throwing a synchronous notification to the
                    // parent would re-enter while `WindowState` is borrowed (#1725). Once the width
                    // is settled, it is saved to the config through the same intake as a column
                    // drag.
                    //
                    // When the pressed column could not be looked up in the one-column version,
                    // **do nothing**. If it were written as `Some(clicked)`, `clicked == None`
                    // would mean "all columns" as it is, and an operation meant for one column
                    // would rewrite every displayed column (the menu construction side already
                    // rejects it, but a form in which two intents collapse into the same value is
                    // not left).
                    let is_autofit = matches!(
                        cmd,
                        menu::IDM_VIEW_COL_AUTOFIT | menu::IDM_VIEW_COL_AUTOFIT_ALL
                    );
                    let autofit = match cmd {
                        menu::IDM_VIEW_COL_AUTOFIT => clicked.map(Some),
                        menu::IDM_VIEW_COL_AUTOFIT_ALL => Some(None),
                        _ => None,
                    };
                    if let Some(target) = autofit {
                        let fitted = state.ui.pane_manager.panes[pane_index]
                            .active_tab()
                            .list_view
                            .as_ref()
                            .is_some_and(|lv| lv.autofit_columns(target));
                        if fitted {
                            crate::presentation::windows::listview_notify_handler::handle_column_resized(
                                state, pane_index,
                            );
                        }
                    }
                    move || {
                        if !is_autofit {
                            popup_host::forward_as_command(window, cmd);
                        }
                    }
                },
            );
        }
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 notifications and raw pointer operations.
    pub unsafe fn handle_wm_notify(
        state: &mut WindowState,
        window: HWND,
        lparam: LPARAM,
    ) -> LRESULT {
        if lparam.0 != 0 {
            let nmhdr = unsafe { &*(lparam.0 as *const windows::Win32::UI::Controls::NMHDR) };
            let code = nmhdr.code;

            // Save the state when focus is gained (a centralized save point)
            // Moved to each pane's handler (listview_notify_handler / treeview_notify_handler)

            // Check TreeView
            if let Some(tv) = &state.ui.tree_view_state.view
                && nmhdr.hwndFrom == tv.get_handle()
                && let Some(result) = unsafe {
                    super::treeview_notify_handler::handle(state, window, lparam, nmhdr, code)
                }
            {
                return result;
            }

            // Check HomeView (#681)
            if let Some(result) =
                unsafe { super::home_view_notify_handler::handle(state, window, lparam, code) }
            {
                return result;
            }

            // Check ListView
            if let Some(result) = unsafe {
                super::listview_notify_handler::handle(state, window, lparam, nmhdr, code)
            } {
                return result;
            }
        }
        LRESULT(0)
    }

    /// # Safety
    ///
    /// This function is unsafe because it handles Win32 mouse messages and raw pointer operations.
    pub unsafe fn handle_wm_mbutton_up(
        state: &mut WindowState,
        window: HWND,
        lparam: LPARAM,
    ) -> LRESULT {
        use windows::Win32::Graphics::Gdi::{ClientToScreen, PtInRect, ScreenToClient};

        let x = (lparam.0 & 0xFFFF) as i32;
        let y = ((lparam.0 >> 16) & 0xFFFF) as i32;
        let pt = POINT { x, y };

        // lparam is relative to the window that received the message (MainWindow)
        // We need to check if it's over a TabControl
        for (idx, pane) in state.ui.pane_manager.panes.iter_mut().enumerate() {
            if let Some(tc) = &pane.tab_control {
                let tc_hwnd = tc.get_handle();
                let mut tc_rect = windows::Win32::Foundation::RECT::default();
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(
                        tc_hwnd,
                        &mut tc_rect,
                    );
                }

                // Convert MainWindow client pt to Screen pt
                let mut screen_pt = pt;
                unsafe {
                    let _ = ClientToScreen(window, &mut screen_pt);
                }

                if unsafe { PtInRect(&tc_rect, screen_pt).as_bool() } {
                    // It's inside this TabControl. Convert screen_pt to tc client pt.
                    let mut tc_client_pt = screen_pt;
                    unsafe {
                        let _ = ScreenToClient(tc_hwnd, &mut tc_client_pt);
                    }

                    if let Some(close_tab_idx) = tc.hit_test(tc_client_pt) {
                        // Consolidate tab closing logic to WindowState::close_tab
                        PaneLifecycleController::close_tab(
                            state,
                            window,
                            idx,
                            LPARAM(close_tab_idx as isize),
                        );
                        return LRESULT(0);
                    }
                }
            }
        }

        LRESULT(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// *Manage Cloud Connections* is on the node menu of every cloud root, whether the node holds
    /// the registry's canonical root or the root parsed back from its path (#2948: Dropbox, Box
    /// and pCloud lacked it), and not on a folder below one.
    #[test]
    fn cloud_manage_on_every_cloud_root() {
        use crate::application::navigator::{SchemeKind, scheme_descriptors};
        let clouds: Vec<_> = scheme_descriptors()
            .into_iter()
            .filter(|d| d.kind == SchemeKind::Cloud)
            .collect();
        assert_eq!(
            clouds.len(),
            6,
            "SharePoint, OneDrive, GD, Dropbox, Box, pCloud"
        );
        for d in clouds {
            let canonical = (d.root_vpath.expect("a cloud root has root_vpath"))();
            assert!(is_cloud_root_vpath(&canonical), "{}", d.root_path);
            assert!(
                is_cloud_root_vpath(&VirtualPath::from_string(d.root_path)),
                "{}",
                d.root_path
            );
        }
        for not_root in [
            "gdrive://abc123",
            "gdrive://root/abc123",
            "box://12345",
            "pcloud://d42",
            "https://www.dropbox.com/home/Work",
            r"C:\",
            "cloud://",
        ] {
            assert!(
                !is_cloud_root_vpath(&VirtualPath::from_string(not_root)),
                "{not_root}"
            );
        }
    }

    /// Only a drive root gives a letter (a subfolder or a non-Physical path gives `None`).
    /// In extracting the letter to unmount, this guarantees that a right click on `E:\Sub` does
    /// not turn into an unmount of `E:`.
    #[test]
    fn tree_drive_root_letter_only_for_drive_roots() {
        let physical = |s: &str| VirtualPath::Physical(std::path::PathBuf::from(s));
        assert_eq!(tree_drive_root_letter(&physical("e:\\")), Some('E'));
        assert_eq!(tree_drive_root_letter(&physical("E:\\")), Some('E'));
        assert_eq!(tree_drive_root_letter(&physical("E:\\Sub")), None);
        assert_eq!(
            tree_drive_root_letter(&VirtualPath::Shell("shell:Desktop".to_string())),
            None
        );
    }

    /// The "Copy Path" submenu is built exactly as [`menu::COPY_PATH_SUBMENU`] declares (#1413).
    ///
    /// # Why read a real `HMENU`
    ///
    /// The Edit menu of the menu bar also lists these items (#3016), but through
    /// [`menu::COPY_PATH_SUBMENU`] directly, so the checks that look at `MENUBAR` never cover
    /// *this* function, a separate builder that assembles the context menu. Even if the command
    /// definition, the registry registration and the dispatch are all in place, forgetting to list
    /// one in this function leaves a "can be run from the palette but does not appear in the
    /// context menu" state green (the same way of breaking as `IDM_HELP_ABOUT` in #1183).
    ///
    /// The context menu on a real machine is self-drawn, and throwing `WM_CONTEXTMENU` from
    /// outside does not open it (measured 2026-08-28: no popup window appears at all). There is
    /// **no way to photograph the opened menu**, so the output of the construction itself is read.
    #[test]
    fn the_copy_path_submenu_is_built_from_the_declared_layout() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenuItemCount, GetMenuItemID, GetMenuState, MENU_ITEM_FLAGS, MF_BYPOSITION,
            MF_SEPARATOR,
        };

        // Build it without icons (equivalent to high contrast). Not creating an HBITMAP makes
        // the test lighter, and that is enough because what is looked at is the order of ids.
        let builder = copy_path_submenu(
            None,
            &crate::presentation::command_registry::CommandContext::default(),
        )
        .expect("the HMENU must be allocated");
        let h_menu = builder.h_menu;

        // SAFETY: h_menu is valid while builder is alive.
        let count = unsafe { GetMenuItemCount(Some(h_menu)) };
        assert_eq!(
            count as usize,
            menu::COPY_PATH_SUBMENU.len(),
            "the item count must match the declared layout"
        );

        for (index, node) in menu::COPY_PATH_SUBMENU.iter().enumerate() {
            let pos = index as u32;
            // SAFETY: reads a position within the range counted above.
            let state = unsafe { GetMenuState(h_menu, pos, MF_BYPOSITION) };
            let is_separator = MENU_ITEM_FLAGS(state) & MF_SEPARATOR != MENU_ITEM_FLAGS(0);
            match node {
                menu::MenuNode::Separator => {
                    assert!(is_separator, "position {index}: must be a separator");
                }
                menu::MenuNode::Item(id) => {
                    assert!(!is_separator, "position {index}: must be an item");
                    // SAFETY: same as above.
                    let actual = unsafe { GetMenuItemID(h_menu, index as i32) };
                    assert_eq!(actual as usize, *id, "position {index}: command id");
                }
                menu::MenuNode::Submenu { title_key, .. } => {
                    panic!("position {index}: the Copy Path submenu nests {title_key}")
                }
            }
        }

        // The 5 format variants must be listed here (they are pinned by name so that shrinking the
        // layout is noticed).
        for id in [
            menu::IDM_COPY_PATH_QUOTED,
            menu::IDM_COPY_PATH_FORWARD_SLASH,
            menu::IDM_COPY_PATH_DOUBLE_BACKSLASH,
            menu::IDM_COPY_PATH_EXTENDED,
            menu::IDM_COPY_PATH_SHORT,
        ] {
            assert!(
                menu::COPY_PATH_SUBMENU
                    .iter()
                    .any(|n| matches!(n, menu::MenuNode::Item(i) if *i == id)),
                "id {id} is not in the \"Copy Path\" submenu (the layout this builder must follow)"
            );
        }
    }

    /// The context of a list showing an ordinary local folder, with the cursor on a file row.
    fn context_on_a_file_row() -> crate::presentation::command_registry::CommandContext {
        crate::presentation::command_registry::CommandContext {
            has_target: true,
            has_items: true,
            list_focused: true,
            writable: true,
            target_writable: true,
            has_real_dest: true,
            local_dest: true,
            ..Default::default()
        }
    }

    /// The same list with the cursor on `..` and nothing marked (#3049): no target, and only
    /// Execute is kept alive through `parent_dir_focused`.
    fn context_on_parent_dir() -> crate::presentation::command_registry::CommandContext {
        crate::presentation::command_registry::CommandContext {
            has_target: false,
            parent_dir_focused: true,
            ..context_on_a_file_row()
        }
    }

    /// A place where every conditionally listed entry of the operation band is listed, so that
    /// the tests below see all of them.
    const EVERY_ENTRY_LISTED: ItemMenuSite = ItemMenuSite {
        in_recycle_bin: false,
        in_archive: true,
        selected_is_dir: false,
        local_dest_ok: true,
        local_source_ok: true,
    };

    /// The entries of the item menu's operation band that act on the target. All of them do
    /// nothing on `..` (`Pane::get_selected_file_items` drops it), so all of them must gray out
    /// there together (#3106).
    const TARGET_ENTRIES: &[usize] = &[
        menu::IDM_EDIT_COPY,
        menu::IDM_EDIT_CUT,
        menu::IDM_CLIPBOARD_COPY,
        menu::IDM_CLIPBOARD_CUT,
        menu::IDM_COPY_PATH,
        menu::IDM_COPY_NAME,
        menu::IDM_COPY_PARENT_PATH,
        menu::IDM_COPY_PATH_QUOTED,
        menu::IDM_COPY_PATH_FORWARD_SLASH,
        menu::IDM_COPY_PATH_DOUBLE_BACKSLASH,
        menu::IDM_COPY_PATH_EXTENDED,
        menu::IDM_COPY_PATH_SHORT,
        menu::IDM_FILE_CREATE_SHORTCUT,
        menu::IDM_FILE_CREATE_LINK,
        menu::IDM_FILE_EXTRACT,
        menu::IDM_EDIT_DELETE,
        menu::IDM_EDIT_RENAME,
        menu::IDM_FILE_PROPERTIES,
        menu::IDM_FILE_UNBLOCK,
    ];

    /// Reads whether `id` is grayed out in `h_menu` (submenus included). Panics when the entry is
    /// not in the menu at all, so a test cannot pass by an entry silently disappearing.
    fn is_grayed(h_menu: windows::Win32::UI::WindowsAndMessaging::HMENU, id: usize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenuState, MENU_ITEM_FLAGS, MF_BYCOMMAND, MF_GRAYED,
        };
        // SAFETY: h_menu is alive for the caller's builder; MF_BYCOMMAND also searches submenus.
        let state = unsafe { GetMenuState(h_menu, id as u32, MF_BYCOMMAND) };
        assert_ne!(state, u32::MAX, "id {id} is not in the menu");
        MENU_ITEM_FLAGS(state) & MF_GRAYED != MENU_ITEM_FLAGS(0)
    }

    fn build_operation_band(
        ctx: &crate::presentation::command_registry::CommandContext,
        site: ItemMenuSite,
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        let builder = crate::presentation::components::menu_builder::MenuBuilder::new_popup()
            .expect("the HMENU must be allocated");
        item_operation_items(builder, ctx, site, None)
    }

    /// With only `..` under the cursor, every target entry of the item menu is grayed out, the
    /// same as on the menu bar, the command bar and the palette (#3106). Copy, Copy to Clipboard,
    /// the Copy Path submenu, Properties, Create Shortcut / Link, Extract and Unblock used to be
    /// added unconditionally (or gated by the place alone), so they stayed enabled and did nothing.
    /// The directory tree copy works on the current folder and stays enabled.
    #[test]
    fn item_menu_grays_target_entries_on_parent_dir() {
        let builder = build_operation_band(&context_on_parent_dir(), EVERY_ENTRY_LISTED);
        for &id in TARGET_ENTRIES {
            assert!(
                is_grayed(builder.h_menu, id),
                "id {id} is enabled on `..`, where it has no target"
            );
        }
        assert!(
            !is_grayed(builder.h_menu, menu::IDM_COPY_DIR_TREE),
            "the directory tree copy works on the current folder and must stay enabled on `..`"
        );
    }

    /// The reverse direction of the test above: on a file row of a writable local folder, the
    /// same entries are all enabled. It fails if an entry is grayed out by a condition other than
    /// the missing target. (Marked items with the cursor on `..` reach the band as this same
    /// context; that `has_target` counts the marks there is pinned on the `command_context` side,
    /// `marks_count_even_with_the_cursor_on_the_parent_dir`.)
    #[test]
    fn item_menu_keeps_target_entries_enabled_on_a_file() {
        let builder = build_operation_band(&context_on_a_file_row(), EVERY_ENTRY_LISTED);
        for &id in TARGET_ENTRIES {
            assert!(
                !is_grayed(builder.h_menu, id),
                "id {id} is grayed out on a file row"
            );
        }
    }

    /// The Recycle Bin branch of the band: Restore and Delete Permanently go through the registry
    /// too. Restore used to be added always enabled, so on `..` it did nothing when pressed.
    #[test]
    fn recycle_bin_entries_follow_the_target() {
        let site = ItemMenuSite {
            in_recycle_bin: true,
            ..EVERY_ENTRY_LISTED
        };
        let entries = [
            menu::IDM_EDIT_RESTORE,
            menu::IDM_EDIT_DELETE_PERMANENT,
            menu::IDM_FILE_PROPERTIES,
        ];
        let in_bin = |ctx: crate::presentation::command_registry::CommandContext| {
            crate::presentation::command_registry::CommandContext {
                in_recycle_bin: true,
                ..ctx
            }
        };

        let on_parent_dir = build_operation_band(&in_bin(context_on_parent_dir()), site);
        for id in entries {
            assert!(
                is_grayed(on_parent_dir.h_menu, id),
                "id {id} is enabled on `..` in the Recycle Bin, where it has no target"
            );
        }
        let on_a_file = build_operation_band(&in_bin(context_on_a_file_row()), site);
        for id in entries {
            assert!(
                !is_grayed(on_a_file.h_menu, id),
                "id {id} is grayed out on a Recycle Bin item"
            );
        }
    }

    /// Every item of the Copy Path submenu follows the registry, in both directions: the menu
    /// bar's copy of the same layout is enabled through `apply_menu_enable`, and the two must not
    /// disagree.
    #[test]
    fn copy_path_submenu_follows_the_registry() {
        use crate::presentation::command_registry::enabled;

        for ctx in [context_on_a_file_row(), context_on_parent_dir()] {
            let builder = copy_path_submenu(None, &ctx).expect("the HMENU must be allocated");
            for node in menu::COPY_PATH_SUBMENU {
                if let menu::MenuNode::Item(id) = node {
                    assert_eq!(
                        is_grayed(builder.h_menu, *id),
                        !enabled(*id, &ctx),
                        "id {id}: the submenu disagrees with the registry (has_target = {})",
                        ctx.has_target
                    );
                }
            }
        }
    }

    /// From the mouse, the target is **the row / node at the pressed point**. The current target
    /// (selection, focus) is not consulted.
    #[test]
    fn mouse_context_menu_targets_the_node_under_the_cursor() {
        let hit_calls = Cell::new(0usize);
        let current_calls = Cell::new(0usize);
        let node = context_menu_target(
            ContextMenuOrigin::Mouse(120, 240),
            &|_, _| {
                hit_calls.set(hit_calls.get() + 1);
                Some(7)
            },
            &|| {
                current_calls.set(current_calls.get() + 1);
                Some(3)
            },
        );
        assert_eq!(node, Some(7));
        assert_eq!(hit_calls.get(), 1);
        // The moment the current target is consulted, it is a regression to "a node different from
        // the place that was pressed" (#1742).
        assert_eq!(current_calls.get(), 0);
    }

    /// **There is no target in the blank area (a position where the hit test misses).**
    ///
    /// It is `None` even if there is a current target. If it fell back here, in the tree the route
    /// by which the user command added in #1735 launches an external process on a folder that was
    /// not pressed would come back, and in the list "New" could no longer be reached even by right
    /// clicking the blank area (#884).
    ///
    /// `None` does not mean "do not show a menu" but "**an item that takes a node cannot be
    /// shown**" — the caller receives it and branches to the margin menu (#884 for the list,
    /// #1752 for the tree).
    #[test]
    fn mouse_context_menu_over_blank_has_no_target() {
        let current_calls = Cell::new(0usize);
        let node = context_menu_target(ContextMenuOrigin::Mouse(120, 4000), &|_, _| None, &|| {
            current_calls.set(current_calls.get() + 1);
            Some(3)
        });
        assert_eq!(node, None);
        assert_eq!(current_calls.get(), 0);
    }

    /// From the keyboard (`Shift+F10`), the target is the current target (the tree's selected
    /// node / the list's focused row). It can open wherever the cursor is.
    #[test]
    fn keyboard_context_menu_targets_the_selected_node() {
        let hit_calls = Cell::new(0usize);
        let node = context_menu_target(
            ContextMenuOrigin::Keyboard,
            &|_, _| {
                hit_calls.set(hit_calls.get() + 1);
                None
            },
            &|| Some(3),
        );
        assert_eq!(node, Some(3));
        // A keystroke has nothing to do with the cursor position, so the hit test is not
        // consulted. **This being consulted was #1753** — the list decided its menu by the row
        // under the real cursor.
        assert_eq!(hit_calls.get(), 0);
    }

    /// From the keyboard, it is `None` when there is no current target.
    ///
    /// Both show the margin menu (#1752 for the tree; for the list, New and Paste for the
    /// folder, #884).
    #[test]
    fn keyboard_context_menu_without_selection_has_no_target() {
        let node = context_menu_target(ContextMenuOrigin::Keyboard, &|_, _| Some(7), &|| None);
        assert_eq!(node, None);
    }

    /// What is listed in the margin menu is **only items that do not depend on a location**
    /// (#1752).
    ///
    /// "Does not depend on a node" is reduced to a form that can be measured mechanically: the
    /// item must not intersect the item set of the node menu, and must be enabled in **a context
    /// where the tree is merely visible** (no selection, no items, no history). An item whose
    /// enabled / disabled state changes with the presence of a selection or items has `enabled`
    /// false in this context and is rejected.
    #[test]
    fn tree_blank_menu_items_do_not_depend_on_a_node() {
        use crate::presentation::command_registry::{CommandContext, enabled};

        // The items that the node menu (the body of `show_tree_context_menu`) shows. The blank
        // area is "a place with no node", so if even one overlaps with these, it would act on a
        // target that was not pressed.
        const NODE_ITEMS: &[usize] = &[
            menu::IDM_TAB_OPEN_IN_NEW_TAB,
            menu::IDM_PANE_OPEN_IN_OTHER,
            menu::IDM_UNPIN,
            menu::IDM_CLOUD_MANAGE,
        ];

        // A context where the tree is merely visible. The selection, items, history and
        // clipboard are all empty.
        let ctx = CommandContext {
            tree_visible: true,
            ..CommandContext::default()
        };

        for &cmd in TREE_BLANK_MENU_COMMANDS {
            assert!(
                !NODE_ITEMS.contains(&cmd),
                "id={cmd} is an item of the node menu. It cannot be placed in the blank area (#1742 / #1752)"
            );
            let c = crate::presentation::command_registry::by_id(cmd).unwrap_or_else(|| {
                panic!(
                    "id={cmd} is not in the command registry. It would become an item that can \
                     never be opened when the tree is filled with rows and there is no blank \
                     area (#1530)"
                )
            });
            assert!(
                c.in_palette,
                "'{}' is not listed in the palette. Reachability is lost when there is no blank area",
                c.name
            );
            assert!(
                enabled(cmd, &ctx),
                "'{}' is disabled in a context where only the tree is visible. An item that depends \
                 on a selection or items cannot be placed in the blank area",
                c.name
            );
        }
    }

    /// The items of the tab menu **have a label** (#1734).
    ///
    /// The label is taken from the `menu_key` of the registry, and if there is none, it becomes
    /// an **empty string** through `unwrap_or_default()`. The 5 commands of #1428 originally had
    /// `menu_key: None`, so without watching here it would go unnoticed until "empty rows line up
    /// in the menu" (passing an empty string to `DrawTextW` crashes, which was #1073).
    #[test]
    fn every_tab_menu_item_has_a_label() {
        use crate::infrastructure::i18n::tr;

        crate::tests::i18n::init_i18n();
        for item in TAB_MENU_ITEMS {
            let command = crate::presentation::command_registry::by_id(item.command)
                .unwrap_or_else(|| panic!("id={} is not in the command registry", item.command));
            let key = command
                .menu_key
                .unwrap_or_else(|| panic!("'{}' has no menu_key", command.name));
            assert!(
                !tr(key).is_empty(),
                "the label ({key}) of '{}' is empty. Empty rows would line up in the menu",
                command.name
            );
        }
    }

    /// **Listing and dispatch are taken from the same table** (the same form as #1197). Every
    /// listed id has a destination, and an id that is not in the table gives `None` (= it is not
    /// passed on to `WM_COMMAND` either).
    #[test]
    fn every_listed_tab_command_has_a_destination() {
        for item in TAB_MENU_ITEMS {
            assert!(
                tab_menu_message(item.command, 0, Some(0)).is_some(),
                "id={} is listed but has no destination",
                item.command
            );
        }
        assert!(
            tab_menu_message(menu::IDM_TAB_PREV, 0, Some(0)).is_none(),
            "an id that is not in the table must not be looked up"
        );
    }

    /// The menu of the blank area (no pressed tab) **does not list an item that takes the pressed
    /// tab** (#1734).
    ///
    /// The same line as the tree's blank area (#1752). Every listed item has its destination
    /// decided without `tab_index` — if one that is not decided were mixed in, it would be a row
    /// that does nothing when pressed.
    #[test]
    fn tab_blank_menu_items_do_not_depend_on_a_tab() {
        // Give it one record of a closed tab — "Reopen" is grayed out without a record, so to
        // measure "the blank-area items can be pressed" it is looked at in a state where the
        // target exists (the empty case is measured by `reopen_is_grayed_out_without_closed_tabs`
        // below).
        let layout = tab_menu_layout(3, None, 1, &[false; 3], 2);
        assert!(
            !layout.is_empty(),
            "the menu is shown even in the blank area"
        );
        for (item, _, enabled, _) in &layout {
            assert!(
                !item.effect.needs_tab(),
                "id={} is an item that takes the pressed tab. It cannot be placed in the blank area",
                item.command
            );
            assert!(
                tab_menu_message(item.command, 1, None).is_some(),
                "id={} has no destination in the blank area",
                item.command
            );
            assert!(
                enabled,
                "blank-area items can be pressed (only those that do not depend on a target)"
            );
        }
        // A separator line is not put first. In the blank area the first half (the duplicate /
        // close group) disappears entirely, so passing `separator_before` through as is would make
        // a menu that starts with the separator line of "Reopen Closed Tab" (#1343). The separator
        // lines from the second on (New Tab | Reopen) remain.
        assert!(
            !layout[0].1,
            "the margin menu must not start with a separator line"
        );

        // A combination that is not listed **falls to the safe side (cannot be pressed)**. Even if
        // the narrowing on the listing side broke, "Close Other Tabs", whose target is not decided,
        // would not become pressable.
        assert!(
            !TabMenuEffect::CloseRange(crate::presentation::keyboard::tab_ops::CloseRange::Others)
                .is_enabled(3, None, 1, &[false; 3], 2)
        );
    }

    /// "Reopen Closed Tab" (#1343) is **grayed out when there is no record**, with the same
    /// condition in the blank area and over a tab — it mirrors as it is the condition under which
    /// the executing side `reopen_closed_tab` does nothing when empty. The destination of a press
    /// carries **only the pane** (the same as "New Tab").
    #[test]
    fn reopen_is_grayed_out_without_closed_tabs() {
        use crate::presentation::windows::main_window::app_message::AppMessage;

        let reopen_enabled = |tab_index: Option<usize>, closed_tabs: usize| {
            tab_menu_layout(3, tab_index, closed_tabs, &[false; 3], 2)
                .into_iter()
                .find(|(item, _, _, _)| item.command == menu::IDM_TAB_REOPEN_CLOSED)
                .map(|(_, _, enabled, _)| enabled)
                .expect("\"Reopen Closed Tab\" is not listed")
        };
        for tab_index in [None, Some(1)] {
            assert!(
                !reopen_enabled(tab_index, 0),
                "grayed out when there is no record ({tab_index:?})"
            );
            assert!(
                reopen_enabled(tab_index, 1),
                "can be pressed when there is a record ({tab_index:?})"
            );
        }
        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_REOPEN_CLOSED, 1, None),
            Some(AppMessage::ReopenClosedTab { pane_index: 1 })
        ));
    }

    /// **The graying out and "the targets that would actually be closed" are taken from the same
    /// function** (#1734).
    ///
    /// If they were written separately, "not grayed out but nothing happens when pressed" (or the
    /// reverse) would quietly appear. This menu does not go through `WM_INITMENUPOPUP`, so there
    /// is no room for the enabled / disabled state to be corrected after a press.
    #[test]
    fn graying_matches_what_would_actually_close() {
        use crate::presentation::keyboard::tab_ops::close_range_targets;

        for tab_count in 1..=4 {
            let locked = vec![false; tab_count];
            for tab_index in 0..tab_count {
                for (item, _, enabled, _) in
                    tab_menu_layout(tab_count, Some(tab_index), 1, &locked, 2)
                {
                    match item.effect {
                        TabMenuEffect::CloseRange(range) => {
                            assert_eq!(
                                enabled,
                                !close_range_targets(range, tab_count, tab_index, &locked)
                                    .is_empty(),
                                "{range:?} / {tab_count} tabs / the {tab_index}th was pressed"
                            );
                        }
                        // The graying out of move / duplicate between panes (#1417) is held by a
                        // separate function (`transfer_availability`), so it is checked separately
                        // here (`tab_menu_grays_move_for_the_last_tab` and others). This generic
                        // test treats it separately so as not to break the premise "always
                        // pressable".
                        TabMenuEffect::Transfer(mode) => {
                            assert_eq!(
                                enabled,
                                crate::presentation::keyboard::tab_ops::transfer_availability(
                                    2, tab_count, mode,
                                ),
                                "{mode:?} / {tab_count} tabs / the {tab_index}th was pressed"
                            );
                        }
                        _ => {
                            assert!(
                                enabled,
                                "everything other than the range-closing items can always be pressed (given a record)"
                            );
                        }
                    }
                }
            }
        }
    }

    /// For a locked tab (#1395), "Close Tab" of the right-click menu is grayed out. This is so
    /// that a row that the executing side (`PaneLifecycleController::close_tab`) would merely
    /// refuse is not shown.
    #[test]
    fn tab_menu_close_disabled_for_locked() {
        let locked = vec![false, true, false];
        let layout = tab_menu_layout(3, Some(1), 0, &locked, 2);
        let (_, _, close_enabled, _) = layout
            .iter()
            .find(|(item, _, _, _)| item.effect == TabMenuEffect::Close)
            .expect("\"Close Tab\" is not listed");
        assert!(!close_enabled, "grayed out for a locked tab");

        // Control: an unlocked tab can be pressed.
        let layout = tab_menu_layout(3, Some(0), 0, &locked, 2);
        let (_, _, close_enabled, _) = layout
            .iter()
            .find(|(item, _, _, _)| item.effect == TabMenuEffect::Close)
            .expect("\"Close Tab\" is not listed");
        assert!(close_enabled, "an unlocked tab can be pressed");
    }

    /// Move / duplicate between panes (#1417) are **both grayed out with a single pane**
    /// (`transfer_availability`).
    #[test]
    fn tab_menu_grays_transfer_in_single_pane() {
        let locked = vec![false, false, false];
        let layout = tab_menu_layout(3, Some(1), 0, &locked, 1);
        let move_enabled = layout
            .iter()
            .find(|(item, _, _, _)| {
                item.effect
                    == TabMenuEffect::Transfer(
                        crate::presentation::keyboard::tab_ops::TransferMode::Move,
                    )
            })
            .map(|(_, _, enabled, _)| *enabled)
            .expect("\"Move Tab to Other Pane\" is not listed");
        let copy_enabled = layout
            .iter()
            .find(|(item, _, _, _)| {
                item.effect
                    == TabMenuEffect::Transfer(
                        crate::presentation::keyboard::tab_ops::TransferMode::Copy,
                    )
            })
            .map(|(_, _, enabled, _)| *enabled)
            .expect("\"Copy Tab to Other Pane\" is not listed");
        assert!(!move_enabled, "move is grayed out with a single pane");
        assert!(
            !copy_enabled,
            "duplicate is also grayed out with a single pane"
        );
    }

    /// Even with two panes, if the source pane has only one tab, **only move** is grayed out (the
    /// last tab cannot be moved). Duplicate can be executed even with one tab.
    #[test]
    fn tab_menu_grays_move_for_the_last_tab() {
        let locked = vec![false];
        let layout = tab_menu_layout(1, Some(0), 0, &locked, 2);
        let move_enabled = layout
            .iter()
            .find(|(item, _, _, _)| {
                item.effect
                    == TabMenuEffect::Transfer(
                        crate::presentation::keyboard::tab_ops::TransferMode::Move,
                    )
            })
            .map(|(_, _, enabled, _)| *enabled)
            .expect("\"Move Tab to Other Pane\" is not listed");
        let copy_enabled = layout
            .iter()
            .find(|(item, _, _, _)| {
                item.effect
                    == TabMenuEffect::Transfer(
                        crate::presentation::keyboard::tab_ops::TransferMode::Copy,
                    )
            })
            .map(|(_, _, enabled, _)| *enabled)
            .expect("\"Copy Tab to Other Pane\" is not listed");
        assert!(
            !move_enabled,
            "move is grayed out if the source pane has only one tab"
        );
        assert!(copy_enabled, "duplicate can be pressed even with one tab");
    }

    /// The 2 items of move / duplicate between panes come right after "Duplicate Tab" (the order
    /// is pinned).
    #[test]
    fn tab_menu_transfer_items_follow_duplicate() {
        use crate::presentation::keyboard::tab_ops::TransferMode;

        let positions: Vec<TabMenuEffect> = TAB_MENU_ITEMS.iter().map(|item| item.effect).collect();
        let duplicate_pos = positions
            .iter()
            .position(|effect| *effect == TabMenuEffect::Duplicate)
            .expect("\"Duplicate Tab\" is missing");
        assert_eq!(
            positions[duplicate_pos + 1],
            TabMenuEffect::Transfer(TransferMode::Move),
            "move comes right after duplicate"
        );
        assert_eq!(
            positions[duplicate_pos + 2],
            TabMenuEffect::Transfer(TransferMode::Copy),
            "copy comes right after move"
        );
    }

    /// The menu id `IDM_TAB_MOVE_TO_OTHER_PANE` lands on `TabMenuAction::Transfer(Move)`
    /// (#1417).
    #[test]
    fn tab_menu_move_to_other_pane_message() {
        use crate::presentation::keyboard::tab_ops::TransferMode;
        use crate::presentation::windows::main_window::app_message::{AppMessage, TabMenuAction};

        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_MOVE_TO_OTHER_PANE, 1, Some(2)),
            Some(AppMessage::TabMenuCommand {
                pane_index: 1,
                tab_index: 2,
                action: TabMenuAction::Transfer(TransferMode::Move)
            })
        ));
    }

    /// **The destination carries the pressed tab** (#1734). Passing it on to `WM_COMMAND` can
    /// carry only an id, and the receiver has no choice but to look at the active tab — if a
    /// different tab was pressed, the target is switched there.
    #[test]
    fn tab_menu_messages_carry_the_clicked_tab() {
        use crate::presentation::keyboard::tab_ops::CloseRange;
        use crate::presentation::windows::main_window::app_message::{AppMessage, TabMenuAction};

        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_CLOSE, 1, Some(2)),
            Some(AppMessage::CloseTab {
                pane_index: 1,
                tab_index: 2
            })
        ));
        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_DUPLICATE, 1, Some(2)),
            Some(AppMessage::TabMenuCommand {
                pane_index: 1,
                tab_index: 2,
                action: TabMenuAction::Duplicate
            })
        ));
        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_CLOSE_LEFT, 0, Some(3)),
            Some(AppMessage::TabMenuCommand {
                pane_index: 0,
                tab_index: 3,
                action: TabMenuAction::Close(CloseRange::Left)
            })
        ));
        // Only "New Tab" does not depend on the pressed tab, but it **carries the pane** — when
        // the band on the inactive side is pressed, a tab must not be added to the active pane.
        assert!(matches!(
            tab_menu_message(menu::IDM_TAB_NEW, 1, None),
            Some(AppMessage::NewTab { pane_index: 1 })
        ));
    }

    /// **The pressed tab is looked up again by identity** (#1734).
    ///
    /// If the automatic close of #1991 (`DirWatcherController::apply_fallback` →
    /// `close_gone_tab`. It starts from the asynchronous results of watch events and existence
    /// checks, and the popup's modal loop delivers them) reduces the tabs of that pane while the
    /// menu is open, the display index at the time of opening points at a **different tab**. When
    /// the display index was carried over, "Close Other Tabs" hit a tab that was not pressed there.
    ///
    /// A tab that has disappeared falls to `None` — abandoning is more correct than targeting a
    /// different tab.
    #[test]
    fn the_clicked_tab_is_resolved_by_identity() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].tab_control = Some(Box::new(MockTabControl::new()));
        state.ui.pane_manager.panes[0].sync_tabs();
        for name in ["D:\\one", "D:\\two"] {
            state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(name.into()));
        }
        // The 2nd one was pressed.
        let clicked = state.ui.pane_manager.panes[0].tabs[1].view_id;
        assert_eq!(tab_index_of(&state, 0, Some(clicked)), Some(1));

        // The tab in front was automatically closed while the menu was open.
        state.ui.pane_manager.panes[0].remove_tab(0);
        assert_eq!(
            tab_index_of(&state, 0, Some(clicked)),
            Some(0),
            "the pressed tab is found at its moved-up position (carrying the display index would point at a different tab)"
        );

        // If the pressed tab itself is closed, there is no target.
        state.ui.pane_manager.panes[0].remove_tab(0);
        assert_eq!(tab_index_of(&state, 0, Some(clicked)), None);

        // The margin menu has no target from the start.
        assert_eq!(tab_index_of(&state, 0, None), None);
    }

    /// Toggling the tab lock (#1395) targets **the pressed tab** (the index looked up again by
    /// `view_id`). Even if the order changes while the menu is open, the pressed tab itself is
    /// toggled and the other tabs are not touched. If the pressed tab has disappeared, nothing
    /// changes.
    #[test]
    fn toggle_lock_targets_clicked_tab_by_view_id() {
        use crate::presentation::keyboard::tab_ops;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::ui_mock::MockTabControl;

        let mut state = create_test_state();
        state.ui.pane_manager.panes[0].tab_control = Some(Box::new(MockTabControl::new()));
        state.ui.pane_manager.panes[0].sync_tabs();
        for name in ["D:\\one", "D:\\two"] {
            state.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical(name.into()));
        }
        // The 2nd one (D:\one) was pressed.
        let clicked = state.ui.pane_manager.panes[0].tabs[1].view_id;

        // The order changed while the menu was open (the first tab was automatically closed).
        state.ui.pane_manager.panes[0].remove_tab(0);
        let resolved =
            tab_index_of(&state, 0, Some(clicked)).expect("the pressed tab must still exist");
        tab_ops::toggle_tab_lock(&mut state, 0, resolved);

        let locked_tabs: Vec<bool> = state.ui.pane_manager.panes[0]
            .tabs
            .iter()
            .map(|t| t.attrs.locked)
            .collect();
        assert_eq!(
            locked_tabs,
            vec![true, false],
            "only the pressed tab (D:\\one) is locked, and the other tabs are not touched"
        );

        // If the pressed tab itself has disappeared, do nothing.
        let mut state2 = create_test_state();
        state2.ui.pane_manager.panes[0].tab_control = Some(Box::new(MockTabControl::new()));
        state2.ui.pane_manager.panes[0].sync_tabs();
        state2.ui.pane_manager.panes[0].add_tab(VirtualPath::from_physical("D:\\one".into()));
        let gone = state2.ui.pane_manager.panes[0].tabs[1].view_id;
        state2.ui.pane_manager.panes[0].remove_tab(1);
        assert_eq!(tab_index_of(&state2, 0, Some(gone)), None);
        // Nothing is sent to a `None` target on the executing side (`tab_menu_message` rejects it
        // with `tab_index?`).
        assert!(tab_menu_message(menu::IDM_TAB_TOGGLE_LOCK, 0, None).is_none());
    }

    /// "Lock Tab" of the tab's right-click menu is a check item and mirrors the `attrs.locked` of
    /// the pressed tab as it is (#1395). It does not appear in the margin menu
    /// (`tab_index: None`) because `needs_tab` is true.
    #[test]
    fn tab_menu_lock_item_checked_state() {
        let locked = vec![false, true, false];

        let layout = tab_menu_layout(3, Some(1), 0, &locked, 2);
        let (_, _, _, checked) = layout
            .iter()
            .find(|(item, _, _, _)| item.effect == TabMenuEffect::ToggleLock)
            .expect("\"Lock Tab\" is not listed");
        assert_eq!(*checked, Some(true), "checked for a locked tab");

        let layout = tab_menu_layout(3, Some(0), 0, &locked, 2);
        let (_, _, _, checked) = layout
            .iter()
            .find(|(item, _, _, _)| item.effect == TabMenuEffect::ToggleLock)
            .expect("\"Lock Tab\" is not listed");
        assert_eq!(*checked, Some(false), "not checked for an unlocked tab");

        let blank_layout = tab_menu_layout(3, None, 0, &locked, 2);
        assert!(
            !blank_layout
                .iter()
                .any(|(item, _, _, _)| item.effect == TabMenuEffect::ToggleLock),
            "\"Lock Tab\" must not be shown in the margin menu"
        );
    }

    /// "Rename Tab…" comes right after "Lock Tab" and does not appear in the margin menu
    /// (#1437).
    #[test]
    fn tab_menu_lists_rename_after_lock() {
        let layout = tab_menu_layout(3, Some(0), 0, &[false; 3], 1);
        let lock_pos = layout
            .iter()
            .position(|(item, ..)| item.command == menu::IDM_TAB_TOGGLE_LOCK)
            .expect("\"Lock Tab\" is not listed");
        let rename_pos = layout
            .iter()
            .position(|(item, ..)| item.command == menu::IDM_TAB_RENAME)
            .expect("\"Rename Tab…\" is not listed");
        assert_eq!(
            rename_pos,
            lock_pos + 1,
            "\"Rename Tab…\" must come right after \"Lock Tab\""
        );

        let blank = tab_menu_layout(3, None, 0, &[false; 3], 1);
        assert!(
            !blank
                .iter()
                .any(|(item, ..)| item.command == menu::IDM_TAB_RENAME),
            "\"Rename Tab…\" must not be shown in the margin menu"
        );
    }

    /// The tab color band submenu (#1437) checks only the current color of the pressed tab. If it
    /// is `None`, "None" is checked.
    #[test]
    fn tab_color_menu_checks_current_color() {
        use crate::domain::tag::TagColor;

        let layout = tab_color_menu_layout(Some(TagColor::Blue));
        let checked: Vec<usize> = layout
            .iter()
            .filter(|&&(_, _, checked)| checked)
            .map(|&(id, _, _)| id)
            .collect();
        assert_eq!(
            checked,
            vec![menu::IDM_TAB_COLOR_BLUE],
            "only the current color (blue) must be checked"
        );

        let none_layout = tab_color_menu_layout(None);
        let checked_none: Vec<usize> = none_layout
            .iter()
            .filter(|&&(_, _, checked)| checked)
            .map(|&(id, _, _)| id)
            .collect();
        assert_eq!(
            checked_none,
            vec![menu::IDM_TAB_COLOR_NONE],
            "\"None\" must be checked when there is no color"
        );
    }

    /// Every id of `TAB_COLOR_ITEMS` becomes `TabMenuAction::SetColor` (the expected color) in
    /// `tab_menu_message` (#1437). Without `tab_index` it is `None` (it does not appear in the
    /// margin menu).
    #[test]
    fn color_ids_map_to_set_color() {
        use crate::presentation::windows::main_window::app_message::{AppMessage, TabMenuAction};

        for &(id, color) in TAB_COLOR_ITEMS {
            let message = tab_menu_message(id, 0, Some(2))
                .unwrap_or_else(|| panic!("id={id} has no destination"));
            match message {
                AppMessage::TabMenuCommand {
                    pane_index,
                    tab_index,
                    action,
                } => {
                    assert_eq!(pane_index, 0);
                    assert_eq!(tab_index, 2);
                    assert_eq!(
                        action,
                        TabMenuAction::SetColor(color),
                        "id={id} must be a SetColor to the color {color:?}"
                    );
                }
                _ => panic!("id={id} must be TabMenuCommand::SetColor"),
            }

            assert!(
                tab_menu_message(id, 0, None).is_none(),
                "id={id} must be None without tab_index"
            );
        }
    }

    /// The column header band is decided **only for the mouse origin** (#1753).
    ///
    /// If this were consulted from the keyboard, while the mouse is over the header `Shift+F10`
    /// would show the "Columns to show" menu, and the list's menu could not be reached.
    #[test]
    fn header_is_only_judged_for_mouse_origin() {
        let header_calls = Cell::new(0usize);
        let count = |x: i32, y: i32| {
            header_calls.set(header_calls.get() + 1);
            // A query that always makes the inside of the band true. From the keyboard, it is
            // never called.
            let _ = (x, y);
            true
        };
        assert!(context_menu_on_header(
            ContextMenuOrigin::Mouse(120, 8),
            &count
        ));
        assert_eq!(header_calls.get(), 1);

        assert!(!context_menu_on_header(ContextMenuOrigin::Keyboard, &count));
        assert_eq!(header_calls.get(), 1);
    }

    /// Even from the mouse, it is false outside the band (as before, the answer of
    /// `point_in_header` is used as it is).
    #[test]
    fn header_follows_the_hit_test_for_mouse_origin() {
        assert!(!context_menu_on_header(
            ContextMenuOrigin::Mouse(120, 400),
            &|_, _| false
        ));
    }

    /// Telling the `lparam` apart. From the keyboard, both words are `-1`.
    #[test]
    fn context_menu_origin_reads_lparam() {
        assert_eq!(
            ContextMenuOrigin::from_lparam(LPARAM(-1isize)),
            ContextMenuOrigin::Keyboard
        );
        // Each coordinate is a signed 16 bits. **It becomes negative with multiple monitors**, so
        // dropping the sign makes a right click on a secondary display miss the hit test and turn
        // into the "blank area".
        let packed =
            |x: i32, y: i32| LPARAM((((y as u16 as u32) << 16) | x as u16 as u32) as isize);
        assert_eq!(
            ContextMenuOrigin::from_lparam(packed(120, 240)),
            ContextMenuOrigin::Mouse(120, 240)
        );
        assert_eq!(
            ContextMenuOrigin::from_lparam(packed(-1920, -100)),
            ContextMenuOrigin::Mouse(-1920, -100)
        );
        // Only one word being `-1` is not from the keyboard (a click on the column at x = -1).
        assert_eq!(
            ContextMenuOrigin::from_lparam(packed(-1, 240)),
            ContextMenuOrigin::Mouse(-1, 240)
        );
    }
}
