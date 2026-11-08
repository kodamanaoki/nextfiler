//! The category definitions of the settings dialog (#791) and the right-pane panel of each
//! category (`category/panel_*.rs`).
//!
//! The tree structure of the left pane, the creation of the right-pane panels and the panel index
//! (the `lParam` of a tree node) are all derived from the one place, [`CATEGORIES`]. Inserting the
//! tree nodes, wiring parents and children, expanding, and building the panel `Vec` are done by the
//! common scan in `settings_dialog.rs`.
//!
//! Previously the index was scattered over four places — the category count (`PANEL_COUNT`), the
//! i18n key table (`CATEGORY_KEYS`), the hand-written insertion of the tree nodes and the panel
//! `Vec` — and the non-contiguous indexes and the parent-child relations had to be matched by
//! hand. The design follows the descriptor table of `application::navigator::scheme_registry`.
//!
//! # When adding a category
//!
//! 1. Create `settings_dialog/category/panel_xxx.rs` (a [`SettingsPanel`] implementation +
//!    `create`).
//! 2. Add `pub mod panel_xxx;` and one entry of [`CATEGORIES`] to **this file**. Put it under an
//!    existing group (no panel directly under the root, no third level; see "Shape and order" of
//!    [`CATEGORIES`]).
//!
//! The `pub mod` declarations of the panels are placed here, with the panel bodies under
//! `category/`, so that **the files edited for registering a category are confined to this one**
//! (#1315). Previously the declaration was in `settings_dialog.rs`, and a registration spanned two
//! files. A grouping category that has no panel needs only an entry of [`CATEGORIES`].
//!
//! **The position on the tree, the panel index, the expanding and the scan order of
//! `write_to_config` are decided by [`CATEGORIES`] alone** — these used to be hand-written in
//! several places, and even when they disagreed **it still compiled** (a tree node opening another
//! panel, and so on); resolving that was the point of #791.

use std::sync::Arc;

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

use crate::application::registered_folder_manager::RegisteredFolderManager;
use crate::domain::config::AppConfig;

use super::panel::SettingsPanel;

pub mod config_catalog;
pub(crate) mod executable_prefix;
pub mod panel_attention;
pub mod panel_bookmark;
pub mod panel_box;
pub mod panel_cloud;
pub mod panel_command_bar;
pub mod panel_config_list;
pub mod panel_confirm_before;
pub mod panel_diff;
pub mod panel_editor;
pub mod panel_explorer_integration;
pub mod panel_file_operations;
pub mod panel_font;
pub mod panel_global_hide;
pub mod panel_google_drive;
pub mod panel_icons;
pub mod panel_keybindings;
pub mod panel_language;
pub mod panel_layout;
pub mod panel_list;
pub mod panel_mark_presets;
pub mod panel_migemo;
pub mod panel_navigation;
pub mod panel_open;
pub mod panel_parallel;
pub mod panel_preview;
pub mod panel_saved_filters;
pub mod panel_search;
pub mod panel_settings_transfer;
pub mod panel_startup;
pub mod panel_tab;
pub mod panel_theme;
pub mod panel_timestamps;
pub mod panel_unattended;
pub mod panel_unmarked;
pub mod panel_user_commands;
pub mod panel_verify;
pub mod panel_viewer;
pub mod panel_virtual_trash;
pub mod panel_watch;

/// The set of dependencies that creating a panel needs.
///
/// What each panel needs differs (most need only `config`; the bookmarks panel needs
/// `RegisteredFolderManager`), so they are passed together as a catcher that keeps the signature
/// of [`MakePanel`] to a single form.
pub struct PanelDeps<'a> {
    pub config: &'a AppConfig,
    pub registered_folder_manager: &'a Arc<RegisteredFolderManager>,
    /// The loading state of the migemo dictionary (#864). Used so that a panel can show "set but
    /// not taking effect". The dictionary is not loaded here — panels are created on the UI thread
    /// (the loading happens on a background thread).
    pub migemo: &'a crate::presentation::windows::window_state::MigemoState,
}

/// The function that creates the panel of a category. The arguments are (container HWND, font,
/// DPI, dependencies).
pub type MakePanel = fn(HWND, HFONT, u32, &PanelDeps<'_>) -> anyhow::Result<Box<dyn SettingsPanel>>;

/// One category of the settings dialog. An element of [`CATEGORIES`].
pub struct CategorySpec {
    /// A stable key used for parent references. Independent of the i18n key (so that changing a
    /// display name does not break the parent-child wiring).
    pub id: &'static str,
    /// The i18n key of the tree display name. `fl!` requires a literal, so it is resolved with
    /// `i18n::tr`.
    pub i18n_key: &'static str,
    /// The [`id`](Self::id) of the parent category. `None` is directly under the root.
    /// The parent must be defined **before** the child (because the tree insertion resolves the
    /// parent `HTREEITEM` in one pass; guaranteed by `parent_ids_exist_and_precede_children`).
    pub parent: Option<&'static str>,
    /// Creates the right-pane panel. `None` is a grouping parent category that has no controls,
    /// and becomes an `EmptyPanel` (a container that receives show/hide).
    pub make_panel: Option<MakePanel>,
}

/// All categories of the settings dialog. **The only source of definition.**
///
/// The order is as it stands the "display order of the tree", the "panel index (the `lParam` of the
/// tree node)" and also the "scan order of `write_to_config` at OK". So that the scan order carries
/// no meaning, the convention is that panels touching the same config section do
/// clone-modify-write (see the documentation of [`SettingsPanel::write_to_config`]).
///
/// # Shape and order (the proposal of #2588, implemented in #2589)
///
/// - **Directly under the root are only groups that have no panel**, and the depth is fixed to two
///   levels, "group › leaf" (bound by `the_tree_is_groups_then_leaves`).
/// - Groups are divided by meaning, and one leaf = one topic. The granularity is aligned by topic,
///   not by the number of items — the panel area is short, and an item with a long
///   description uses up a whole leaf with one or two of them.
/// - The order follows the convention of Windows option dialogs (first "General", then "View"), and
///   then the order of the menu bar (Directory → Network → Edit → Tools → Settings). Topics that
///   are not in the menus (Appearance, Filter, Search) are placed right after "View", which is
///   close in meaning.
/// - Items are placed in the place of their topic. The four items that had been moved to another
///   panel for lack of room (the folder bar, remembering the drive switch, "Up" while filtering,
///   and the behavior when nothing is marked) were returned to the place of their topic in #2589.
///   None of the config keys was changed.
pub const CATEGORIES: &[CategorySpec] = &[
    // ── General ─────────────────────────────────────────────────
    CategorySpec {
        id: "general",
        i18n_key: "dialog-settings-category-general",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "language",
        i18n_key: "dialog-settings-category-language",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_language::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Startup (#1472). Where to open at startup, launching at sign-in, and resident operation.
    CategorySpec {
        id: "startup",
        i18n_key: "dialog-settings-category-startup",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_startup::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Explorer integration (#1398). "Open with NextFiler" in Explorer's context menu; the state is
    // the HKCU registration, not config.
    CategorySpec {
        id: "explorer-integration",
        i18n_key: "dialog-settings-category-explorer-integration",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, _deps| {
            panel_explorer_integration::create(hwnd, font, dpi)
        }),
    },
    // Backup (#1504; exporting / importing the whole set of settings). It is an operation executed
    // on the spot rather than a value being edited, but to fit the rule of putting no panel
    // directly under the root it is placed at the end of "General".
    CategorySpec {
        id: "settings-transfer",
        i18n_key: "dialog-settings-category-settings-transfer",
        parent: Some("general"),
        make_panel: Some(|hwnd, font, dpi, _deps| panel_settings_transfer::create(hwnd, font, dpi)),
    },
    // ── View (the "assembly of the screen" and the "look of the list" of the View menu) ─────────
    CategorySpec {
        id: "view",
        i18n_key: "dialog-settings-category-view",
        parent: None,
        make_panel: None,
    },
    // Layout (#2589). Dual pane, tree, toolbar, status bar and folder bar.
    CategorySpec {
        id: "layout",
        i18n_key: "dialog-settings-category-layout",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_layout::create(hwnd, font, dpi, deps.config)
        }),
    },
    // File list (#2589). Dimming, alternate-row color, natural order, and automatic adjustment /
    // automatic hiding of column widths.
    CategorySpec {
        id: "list",
        i18n_key: "dialog-settings-category-list",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_list::create(hwnd, font, dpi, deps.config)),
    },
    // Icons (#1374). The trade-off between fetch speed and quality (simple mode, extension
    // specification, timeout).
    CategorySpec {
        id: "icons",
        i18n_key: "dialog-settings-category-icons",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_icons::create(hwnd, font, dpi, deps.config)),
    },
    // Preview (#1471). File advance (#1408), the slideshow interval (#2015) and the exclusion
    // patterns of automatic loading.
    CategorySpec {
        id: "preview",
        i18n_key: "dialog-settings-category-preview",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_preview::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Auto Update (#1375). How directory watching behaves (debounce window, item-count threshold,
    // excluded paths). Pausing is per session, so it is not shown here (it is toggled from the
    // View menu).
    CategorySpec {
        id: "watch",
        i18n_key: "dialog-settings-category-watch",
        parent: Some("view"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_watch::create(hwnd, font, dpi, deps.config)),
    },
    // ── Appearance ──────────────────────────────────────────────
    CategorySpec {
        id: "appearance",
        i18n_key: "dialog-settings-category-appearance",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "theme",
        i18n_key: "dialog-settings-category-theme",
        parent: Some("appearance"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_theme::create(hwnd, font, dpi, deps.config)),
    },
    CategorySpec {
        id: "font",
        i18n_key: "dialog-settings-category-font",
        parent: Some("appearance"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_font::create(hwnd, font, dpi, deps.config)),
    },
    // ── Filter (what to show; a different meaning from the View of "how to show it") ─────────
    CategorySpec {
        id: "filter",
        i18n_key: "dialog-settings-category-filter",
        parent: None,
        make_panel: None,
    },
    // Always-hidden patterns (#1457). Where the names that are removed from the list and the tree
    // in every folder are registered.
    CategorySpec {
        id: "global-hide",
        i18n_key: "dialog-settings-category-global-hide",
        parent: Some("filter"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_global_hide::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Filter presets (#1451). Where a name is given to the condition expression of an instant
    // filter / search and registered. The callers are the "filter by preset" popup, the Omnibar's
    // `search-saved-filter`, and `copy-filtered` / `move-filtered` / `delete-filtered`.
    CategorySpec {
        id: "saved-filters",
        i18n_key: "dialog-settings-category-saved-filters",
        parent: Some("filter"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_saved_filters::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── Search ──────────────────────────────────────────────────
    CategorySpec {
        id: "find",
        i18n_key: "dialog-settings-category-find",
        parent: None,
        make_panel: None,
    },
    // Incremental search with migemo support (#864). The dictionary is not bundled, so the setting
    // that points to where it is and the display of the loading state are needed here.
    CategorySpec {
        id: "migemo",
        i18n_key: "dialog-settings-category-migemo",
        parent: Some("find"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_migemo::create(hwnd, font, dpi, deps.config, deps.migemo)
        }),
    },
    // Index (Everything, the external index of `search://`, #651). Whether to use the index, and
    // the display of whether it is running resident.
    CategorySpec {
        id: "search",
        i18n_key: "dialog-settings-category-search",
        parent: Some("find"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_search::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── Navigation (Directory menu) ─────────────────────────────
    CategorySpec {
        id: "movement",
        i18n_key: "dialog-settings-category-movement",
        parent: None,
        make_panel: None,
    },
    // Cursor (#1482). The default behavior of movement by the cursor and the mouse (wrap-around at
    // the ends, ←→ for the parent, Backspace at the root, double-click on the margin), plus
    // remembering the drive switch and "Up" while filtering.
    CategorySpec {
        id: "navigation",
        i18n_key: "dialog-settings-category-navigation",
        parent: Some("movement"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_navigation::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Tabs (#1992). The defaults for when a tab is opened and after it is closed.
    CategorySpec {
        id: "tab",
        i18n_key: "dialog-settings-category-tab",
        parent: Some("movement"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_tab::create(hwnd, font, dpi, deps.config)),
    },
    CategorySpec {
        id: "bookmarks",
        i18n_key: "dialog-settings-category-bookmarks",
        parent: Some("movement"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_bookmark::create(hwnd, font, dpi, deps.registered_folder_manager.clone())
        }),
    },
    // ── Network (Network menu: sign-in and cloud management) ──────────
    //
    // "Services" (enabled / disabled) is placed before Google Drive / Box. Both do
    // clone-modify-write on the same section, so they do not depend on the scan order (the top of
    // `panel_cloud.rs`).
    CategorySpec {
        id: "cloud",
        i18n_key: "dialog-settings-category-cloud",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "cloud-general",
        i18n_key: "dialog-settings-category-cloud-general",
        parent: Some("cloud"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_cloud::create(hwnd, font, dpi, deps.config)),
    },
    CategorySpec {
        id: "google-drive",
        i18n_key: "dialog-settings-category-google-drive",
        parent: Some("cloud"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_google_drive::create(hwnd, font, dpi, deps.config)
        }),
    },
    CategorySpec {
        id: "box",
        i18n_key: "dialog-settings-category-box",
        parent: Some("cloud"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_box::create(hwnd, font, dpi, deps.config)),
    },
    // ── Marks (Edit menu: mark by pattern, presets) ─────────────
    CategorySpec {
        id: "mark",
        i18n_key: "dialog-settings-category-mark",
        parent: None,
        make_panel: None,
    },
    // Presets for pattern marking (#1487). Where the named presets that are lined up in the
    // drop-down of `G` are registered. The call is on the Omnibar side; this is only a place to
    // register.
    CategorySpec {
        id: "mark-presets",
        i18n_key: "dialog-settings-category-mark-presets",
        parent: Some("mark"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_mark_presets::create(hwnd, font, dpi, deps.config)
        }),
    },
    // When unmarked (a part of #1484, split off in #2589). What happens when an operation key is
    // pressed without marking anything. It is a topic of marks, not of confirmation, so it was
    // moved from "Confirmations › Before acting". It writes `[confirmations]` together with the
    // Before acting panel, but both do clone-modify-write.
    CategorySpec {
        id: "unmarked",
        i18n_key: "dialog-settings-category-unmarked",
        parent: Some("mark"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_unmarked::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── File operations (the effect on files: what to keep when carrying them) ──────────────
    //
    // The four panels below and the two panels of "Jobs" touch the same `[file_operations]`. Every
    // write-back is clone-modify-write, so none depends on the scan order.
    CategorySpec {
        id: "file-operations",
        i18n_key: "dialog-settings-category-file-operations",
        parent: None,
        make_panel: None,
    },
    // Verification (#1387). The default for whether to read back and check after a copy.
    CategorySpec {
        id: "file-operations-verify",
        i18n_key: "dialog-settings-category-file-operations-verify",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_verify::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Permissions (#1583). How to treat the ACL of the copy / move destination.
    CategorySpec {
        id: "file-operations-acl",
        i18n_key: "dialog-settings-category-file-operations-acl",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_file_operations::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Timestamps (#1486 / #1485). Whether to keep the modification time of the folders carried, and
    // how far apart modification times may be and still be regarded as "the same time" in a
    // comparison.
    CategorySpec {
        id: "file-operations-timestamps",
        i18n_key: "dialog-settings-category-file-operations-timestamps",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_timestamps::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Virtual Trash (#1434 / #2715). The retention days of items deleted on a storage location
    // that has no Recycle Bin, and the upper limit of the set-aside size.
    CategorySpec {
        id: "file-operations-virtual-trash",
        i18n_key: "dialog-settings-category-file-operations-virtual-trash",
        parent: Some("file-operations"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_virtual_trash::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── Confirmations (whether to stop partway; right after File operations) ────────────────
    //
    // The side that **adds** confirmations (Before acting, #1484) and the side that **removes**
    // them (Unattended, #1448) are placed next to each other in the same group — as #1448 put it,
    // "if the setting that adds and the setting that removes are in different places, the user can
    // find only one of them". They are not fitted on one panel because the height is not enough
    // (Unattended alone takes 378px).
    CategorySpec {
        id: "confirm-automation",
        i18n_key: "dialog-settings-category-confirm-automation",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "confirm-before",
        i18n_key: "dialog-settings-category-confirm-before",
        parent: Some("confirm-automation"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_confirm_before::create(hwnd, font, dpi, deps.config)
        }),
    },
    CategorySpec {
        id: "confirm-unattended",
        i18n_key: "dialog-settings-category-confirm-unattended",
        parent: Some("confirm-automation"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_unattended::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── Jobs (how jobs run; the job list is in the Tools menu, but it continues File operations)
    // ──
    CategorySpec {
        id: "jobs",
        i18n_key: "dialog-settings-category-jobs",
        parent: None,
        make_panel: None,
    },
    // Parallel execution (#1475). Whether to run jobs with unrelated destinations in parallel.
    CategorySpec {
        id: "file-operations-parallel",
        i18n_key: "dialog-settings-category-file-operations-parallel",
        parent: Some("jobs"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_parallel::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Attention (#2669). Flashing the taskbar and restoring from minimized when a job completes or
    // waits for input.
    CategorySpec {
        id: "file-operations-attention",
        i18n_key: "dialog-settings-category-file-operations-attention",
        parent: Some("jobs"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_attention::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── External apps (Tools menu: register and launch external programs) ──────────
    CategorySpec {
        id: "external-apps",
        i18n_key: "dialog-settings-category-external-apps",
        parent: None,
        make_panel: None,
    },
    // Open with (#1358). The dispatch by extension of `X` / Enter. Lined up with the editor (`E`)
    // and the viewer (`V`) as the three that decide "which application opens it".
    CategorySpec {
        id: "open",
        i18n_key: "dialog-settings-category-open",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_open::create(hwnd, font, dpi, deps.config)),
    },
    // The editor (#1490) is placed before the viewer (#855) because `E` and `V` are siblings with
    // the same convention — side by side, there is no need to go looking for "a setting that
    // exists in only one of them".
    CategorySpec {
        id: "editor",
        i18n_key: "dialog-settings-category-editor",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_editor::create(hwnd, font, dpi, deps.config)
        }),
    },
    CategorySpec {
        id: "viewer",
        i18n_key: "dialog-settings-category-viewer",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_viewer::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Diff tool (#1382). The launch command of "Compare with diff tool".
    CategorySpec {
        id: "diff",
        i18n_key: "dialog-settings-category-diff",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| panel_diff::create(hwnd, font, dpi, deps.config)),
    },
    // User commands (#867). They can have a key through an alias (#1344), but that is a relation
    // looked up from the key bindings side, so the placement is here, with the meaning of
    // "register and launch an external program".
    CategorySpec {
        id: "user-commands",
        i18n_key: "dialog-settings-category-user-commands",
        parent: Some("external-apps"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_user_commands::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── Customize (Settings menu) ───────────────────────────────
    CategorySpec {
        id: "customize",
        i18n_key: "dialog-settings-category-customize",
        parent: None,
        make_panel: None,
    },
    // Key bindings (#1409). Viewing and editing `[keybindings]`. The list is built from the
    // registrations at the moment the dialog was opened, so a registration whose alias was added or
    // changed on a user command in the same dialog does not appear here until OK is pressed once
    // and the dialog is reopened (the top of `panel_keybindings.rs`).
    CategorySpec {
        id: "keybindings",
        i18n_key: "dialog-settings-category-keybindings",
        parent: Some("customize"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_keybindings::create(hwnd, font, dpi, deps.config)
        }),
    },
    // Command bar (#2605). Editing the order of `[command_bar]` (#2604). It is about how the band
    // looks, but like the key bindings it is a place that decides "from where a command can be
    // called", so it is placed here.
    CategorySpec {
        id: "command-bar",
        i18n_key: "dialog-settings-category-command-bar",
        parent: Some("customize"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_command_bar::create(hwnd, font, dpi, deps.config)
        }),
    },
    // ── Advanced (#2809; in the proposal of #2588 the last one is "Advanced") ─────────────
    //
    // An about:config-style list that edits, one by one, the config keys that have no dedicated
    // panel. Keys that have a dedicated panel are read-only, and [Open panel] jumps to the
    // dedicated panel. It is the catcher for all the other panels, so it is placed at the end. It
    // does not write the keys of the dedicated panels, so it does not depend on the scan order.
    CategorySpec {
        id: "advanced",
        i18n_key: "dialog-settings-category-advanced",
        parent: None,
        make_panel: None,
    },
    CategorySpec {
        id: "config-list",
        i18n_key: "dialog-settings-category-config-list",
        parent: Some("advanced"),
        make_panel: Some(|hwnd, font, dpi, deps| {
            panel_config_list::create(hwnd, font, dpi, deps.config)
        }),
    },
];

/// Whether the category `id` has children. Used only for the check that a group is not a dead end.
#[cfg(test)]
fn has_children(id: &str) -> bool {
    CATEGORIES.iter().any(|c| c.parent == Some(id))
}

/// The index of the root group that the node at `index` belongs to (`index` itself if it is a
/// root).
///
/// The tree "expands only the selected group" (#2589). Opening every group makes more rows than fit
/// in a tree of the panel height (the counts are in `configuration.md` §3.1). Every time the selection
/// changes, this function looks up the root, and the other roots are collapsed. An `index` out of range is
/// returned as is.
pub fn root_of(index: usize) -> usize {
    let mut current = index;
    while let Some(parent) = CATEGORIES.get(current).and_then(|c| c.parent) {
        match CATEGORIES.iter().position(|c| c.id == parent) {
            Some(pos) => current = pos,
            None => break,
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The visible controls of every panel, as (class, left, top, right, bottom) in panel
    /// coordinates at `dpi`, created by the panel's own factory on a real container.
    ///
    /// It sees the panel as created with the default config: a row that a panel shows only in
    /// some state, or moves in `reposition`, is outside what it measures.
    fn panel_control_rects(
        make_panel: MakePanel,
        dpi: u32,
        deps: &PanelDeps,
    ) -> Vec<(String, i32, i32, i32, i32)> {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use windows::Win32::Foundation::{POINT, RECT};
        use windows::Win32::Graphics::Gdi::MapWindowPoints;
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_STYLE, GetClassNameW, GetWindowLongW, GetWindowRect, WS_VISIBLE,
        };

        let host = PanelHost::visible();
        make_panel(host.container(), HFONT::default(), dpi, deps)
            .unwrap_or_else(|e| panic!("cannot create a panel: {e}"));
        let mut out = Vec::new();
        for control in host.controls() {
            // The host window itself is never shown, so `IsWindowVisible` is false for every
            // child; the control's own style says whether the panel shows it.
            let style = unsafe { GetWindowLongW(control, GWL_STYLE) } as u32;
            if style & WS_VISIBLE.0 == 0 {
                continue;
            }
            let mut rc = RECT::default();
            unsafe {
                let _ = GetWindowRect(control, &mut rc);
            }
            let mut points = [
                POINT {
                    x: rc.left,
                    y: rc.top,
                },
                POINT {
                    x: rc.right,
                    y: rc.bottom,
                },
            ];
            unsafe {
                MapWindowPoints(None, Some(host.container()), &mut points);
            }
            let mut class = [0u16; 64];
            let len = unsafe { GetClassNameW(control, &mut class) };
            out.push((
                String::from_utf16_lossy(&class[..len as usize]),
                points[0].x,
                points[0].y,
                points[1].x,
                points[1].y,
            ));
        }
        out
    }

    /// Every panel starts at the same top-left and stays inside the content frame (#3004).
    ///
    /// The frame of the dialog gives the content one outer margin only if every panel starts its
    /// first row at [`PANEL_TOP`] and its controls at [`CONTENT_X`] — before #3004 the tops were
    /// 10, 12 and 16 depending on the panel. It goes through `CATEGORIES`, so a panel added later
    /// is held to the same frame. The bottom is [`CONTENT_BOTTOM`], [`BUTTON_MARGIN`] above the
    /// button band; measured at 96 and 144 DPI so that a rounding of the scaled rows cannot push the
    /// last one into the band.
    ///
    /// [`PANEL_TOP`]: crate::presentation::dialogs::settings_dialog::layout::PANEL_TOP
    /// [`CONTENT_X`]: crate::presentation::dialogs::settings_dialog::layout::CONTENT_X
    /// [`CONTENT_BOTTOM`]: crate::presentation::dialogs::settings_dialog::layout::CONTENT_BOTTOM
    /// [`BUTTON_MARGIN`]: crate::presentation::dialogs::settings_dialog::layout::BUTTON_MARGIN
    #[test]
    fn every_panel_sits_inside_the_content_frame() {
        use crate::presentation::dialogs::settings_dialog::layout::{
            CONTENT_BOTTOM, CONTENT_RIGHT, CONTENT_X, PANEL_TOP, scale_to_dpi as s,
        };
        use crate::presentation::windows::window_state::MigemoState;

        let config = AppConfig::default();
        let manager = Arc::new(RegisteredFolderManager::new());
        let migemo = MigemoState::default();
        let deps = PanelDeps {
            config: &config,
            registered_folder_manager: &manager,
            migemo: &migemo,
        };

        let mut wrong = Vec::new();
        for dpi in [96, 144] {
            for category in CATEGORIES {
                let Some(make_panel) = category.make_panel else {
                    continue;
                };
                let rects = panel_control_rects(make_panel, dpi, &deps);
                let left = rects.iter().map(|r| r.1).min().unwrap_or_default();
                let top = rects.iter().map(|r| r.2).min().unwrap_or_default();
                let right = rects.iter().map(|r| r.3).max().unwrap_or_default();
                let lowest = rects.iter().max_by_key(|r| r.4);
                let id = category.id;
                if left != s(CONTENT_X, dpi) {
                    wrong.push(format!(
                        "{dpi} dpi '{id}': left {left} != {}",
                        s(CONTENT_X, dpi)
                    ));
                }
                if top != s(PANEL_TOP, dpi) {
                    wrong.push(format!(
                        "{dpi} dpi '{id}': top {top} != {}",
                        s(PANEL_TOP, dpi)
                    ));
                }
                if right > s(CONTENT_RIGHT, dpi) {
                    wrong.push(format!(
                        "{dpi} dpi '{id}': right {right} > {}",
                        s(CONTENT_RIGHT, dpi)
                    ));
                }
                if let Some((class, .., bottom)) = lowest
                    && *bottom > s(CONTENT_BOTTOM, dpi)
                {
                    wrong.push(format!(
                        "{dpi} dpi '{id}': bottom {bottom} ({class}) > {}",
                        s(CONTENT_BOTTOM, dpi)
                    ));
                }
            }
        }
        assert!(
            wrong.is_empty(),
            "panels outside the content frame:\n{}",
            wrong.join("\n")
        );
    }

    /// Every tree label fits on one line in the left pane, in every catalog, at every common DPI
    /// and with every font the dialog uses (#2601). A tree item does not wrap: the end of a long
    /// label is simply cut off.
    #[test]
    fn settings_tree_labels_fit_in_every_catalog() {
        use crate::presentation::dialogs::layout_constants as lc;
        use crate::presentation::dialogs::settings_dialog::layout::LEFT_PANE_WIDTH;

        // At 96 DPI: the frame 2 + the vertical scroll bar 17 + the text margin 4, plus the indent
        // of each level (18 for a parent, 36 for a child).
        const FIXED_CHROME: i32 = 2 + 17 + 4;
        const INDENT: i32 = 18;
        let depth_of = |spec: &CategorySpec| {
            let mut depth = 0;
            let mut parent = spec.parent;
            while let Some(id) = parent {
                depth += 1;
                parent = CATEGORIES
                    .iter()
                    .find(|c| c.id == id)
                    .and_then(|c| c.parent);
            }
            depth
        };
        for spec in CATEGORIES {
            let chrome = FIXED_CHROME + INDENT * (1 + depth_of(spec));
            lc::assert_line_fits_in_every_catalog(spec.i18n_key, LEFT_PANE_WIDTH, chrome);
        }
    }

    /// (language name, whole ftl text) for each locale. `include_str!` is resolved at compile time
    /// by a path relative to this source.
    fn catalogs() -> [(&'static str, &'static str); 2] {
        [
            (
                "ja",
                include_str!("../../../../assets/i18n/ja/nextfiler.ftl"),
            ),
            (
                "en",
                include_str!("../../../../assets/i18n/en/nextfiler.ftl"),
            ),
        ]
    }

    fn ftl_has_key(src: &str, key: &str) -> bool {
        src.lines()
            .any(|l| l.strip_prefix(key).is_some_and(|r| r.starts_with(" = ")))
    }

    /// The parent `id` exists and is defined **before** the child.
    ///
    /// The tree insertion runs from the top in one pass and looks up the parent's `HTREEITEM`
    /// among those already seen. With a forward reference the parent is not yet inserted and is
    /// treated as `TVI_ROOT`, and the hierarchy silently breaks. This rule also rules out circular
    /// references at the same time.
    #[test]
    fn parent_ids_exist_and_precede_children() {
        for (i, c) in CATEGORIES.iter().enumerate() {
            let Some(parent) = c.parent else { continue };
            let pos = CATEGORIES.iter().position(|p| p.id == parent);
            let pos = pos.unwrap_or_else(|| panic!("parent '{parent}' of '{}' not found", c.id));
            assert!(
                pos < i,
                "parent '{parent}' of '{}' is defined later (a forward reference breaks the tree)",
                c.id
            );
        }
    }

    /// Both the `id` and the i18n key are unique.
    ///
    /// If an `id` is duplicated, which one a parent reference points to becomes undefined, and a
    /// duplicated i18n key puts nodes with the same name side by side in the tree (= one of the
    /// categories is effectively unreachable).
    #[test]
    fn ids_and_i18n_keys_are_unique() {
        for (i, c) in CATEGORIES.iter().enumerate() {
            for other in &CATEGORIES[i + 1..] {
                assert_ne!(c.id, other.id, "id '{}' is duplicated", c.id);
                assert_ne!(
                    c.i18n_key, other.i18n_key,
                    "i18n key '{}' is duplicated",
                    c.i18n_key
                );
            }
        }
    }

    /// The i18n keys of all categories exist in both ja and en.
    ///
    /// Even when one is missing, `tr` returns no error, so the build and the tests pass, and **only
    /// on the screen** a node named `No localization for id: "..."` appears (the same failure form
    /// as #1288).
    #[test]
    fn category_keys_exist_in_both_catalogs() {
        for c in CATEGORIES {
            assert!(
                c.i18n_key.starts_with("dialog-settings-category-"),
                "the i18n key '{}' of '{}' must be dialog-settings-category-*",
                c.id,
                c.i18n_key
            );
            for (lang, src) in catalogs() {
                assert!(
                    ftl_has_key(src, c.i18n_key),
                    "i18n key '{}' (id={}) is missing from the {lang} catalog. tr() does not fail, \
                     so 'No localization for id: \"{}\"' appears in the tree as is",
                    c.i18n_key,
                    c.id,
                    c.i18n_key
                );
            }
        }
    }

    /// The arrow-key cycle does not leave the panel (#1697).
    ///
    /// Since `WS_EX_CONTROLPARENT` was added (#1681), the dialog manager treats the children of a
    /// panel as **a sequence continuous with the children of the dialog**. A group extends to the
    /// next control that has `WS_GROUP`, so without a boundary it gets out past the container to
    /// OK / Cancel / the category tree (the measurement in the Issue: from "Add" of the bookmarks,
    /// six presses of the Down arrow reached the tree).
    ///
    /// What it measures is the same `GetNextDlgGroupItem` that `IsDialogMessageW` uses for the
    /// arrow keys. **It names no particular panel** — it goes through `CATEGORIES`, so a panel
    /// added later is covered as is. Labels and descriptions (STATIC) are also members of a group,
    /// so they are measured too (unlike Tab's `GetNextDlgTabItem`, `GetNextDlgGroupItem` does not
    /// look at `WS_TABSTOP`).
    #[test]
    fn the_arrow_key_cycle_never_leaves_a_panel() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use crate::presentation::windows::window_state::MigemoState;

        let config = AppConfig::default();
        let manager = Arc::new(RegisteredFolderManager::new());
        let migemo = MigemoState::default();
        let deps = PanelDeps {
            config: &config,
            registered_folder_manager: &manager,
            migemo: &migemo,
        };

        for category in CATEGORIES {
            let Some(make_panel) = category.make_panel else {
                continue;
            };
            let host = PanelHost::visible();
            make_panel(host.container(), HFONT::default(), 96, &deps)
                .unwrap_or_else(|e| panic!("cannot create the panel of '{}': {e}", category.id));

            let controls = host.controls();
            assert!(
                !controls.is_empty(),
                "the panel of '{}' has no controls at all",
                category.id
            );
            for (index, control) in controls.iter().enumerate() {
                for (arrow, next) in [
                    ("Down", host.next_group_item(*control)),
                    ("Up", host.previous_group_item(*control)),
                ] {
                    assert!(
                        host.is_inside_panel(next),
                        "the {arrow} arrow from control {index} of '{}' goes outside the panel \
                         (out to OK / Cancel / the category tree)",
                        category.id
                    );
                }
            }
        }
    }

    /// No panel touches the shared bookmarks before the dialog saves (#3002): the pending-input
    /// confirmation and `write_to_config` leave the main window's manager as it was.
    #[test]
    fn no_panel_mutates_the_shared_bookmarks_before_save() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use crate::presentation::windows::window_state::MigemoState;

        let config = AppConfig::default();
        let manager = Arc::new(RegisteredFolderManager::new());
        manager.add("C:/a".to_string());
        manager.add("C:/b".to_string());
        let (before, generation) = (manager.get(), manager.generation());
        let migemo = MigemoState::default();
        let deps = PanelDeps {
            config: &config,
            registered_folder_manager: &manager,
            migemo: &migemo,
        };

        for category in CATEGORIES {
            let Some(make_panel) = category.make_panel else {
                continue;
            };
            let host = PanelHost::visible();
            let panel = make_panel(host.container(), HFONT::default(), 96, &deps)
                .unwrap_or_else(|e| panic!("cannot create the panel of '{}': {e}", category.id));
            let mut written = config.clone();
            panel.commit_pending();
            panel.write_to_config(&mut written);
            assert_eq!(
                manager.generation(),
                generation,
                "the panel of '{}' changed the shared bookmarks before the save",
                category.id
            );
        }
        assert_eq!(manager.get(), before);
    }

    /// An untouched panel reports no change (#3003): what it writes is the same every time, and it
    /// has nothing unsaved outside the config. A panel that failed either would leave Apply
    /// enabled from the moment the dialog opens.
    #[test]
    fn untouched_panels_report_no_change() {
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use crate::presentation::windows::window_state::MigemoState;

        let config = AppConfig::default();
        let manager = Arc::new(RegisteredFolderManager::new());
        manager.add("C:/a".to_string());
        let migemo = MigemoState::default();
        let deps = PanelDeps {
            config: &config,
            registered_folder_manager: &manager,
            migemo: &migemo,
        };

        let written = |panel: &dyn SettingsPanel| {
            let mut out = config.clone();
            panel.write_to_config(&mut out);
            serde_json::to_value(&out).expect("the config does not serialize")
        };
        for category in CATEGORIES {
            let Some(make_panel) = category.make_panel else {
                continue;
            };
            let host = PanelHost::visible();
            let panel = make_panel(host.container(), HFONT::default(), 96, &deps)
                .unwrap_or_else(|e| panic!("cannot create the panel of '{}': {e}", category.id));
            assert_eq!(
                written(panel.as_ref()),
                written(panel.as_ref()),
                "the panel of '{}' writes something different each time",
                category.id
            );
            assert!(
                !panel.has_unsaved_changes(),
                "the panel of '{}' has an unsaved change before any edit",
                category.id
            );
        }
    }

    /// No control inside a panel uses an id of the button row (#3003). A panel's `WM_COMMAND`
    /// reaches the dialog with the control's own id, so a shared id would press OK, Cancel or
    /// Apply.
    #[test]
    fn no_panel_control_uses_the_button_row_ids() {
        use crate::presentation::constants::id;
        use crate::presentation::dialogs::settings_dialog::layout::ID_SETTINGS_APPLY;
        use crate::presentation::dialogs::settings_dialog::panel::test_support::PanelHost;
        use crate::presentation::windows::window_state::MigemoState;
        use windows::Win32::UI::WindowsAndMessaging::GetDlgCtrlID;

        let config = AppConfig::default();
        let manager = Arc::new(RegisteredFolderManager::new());
        let migemo = MigemoState::default();
        let deps = PanelDeps {
            config: &config,
            registered_folder_manager: &manager,
            migemo: &migemo,
        };
        let reserved = [id::ID_OK, id::ID_CANCEL, ID_SETTINGS_APPLY];

        for category in CATEGORIES {
            let Some(make_panel) = category.make_panel else {
                continue;
            };
            let host = PanelHost::visible();
            make_panel(host.container(), HFONT::default(), 96, &deps)
                .unwrap_or_else(|e| panic!("cannot create the panel of '{}': {e}", category.id));
            for control in host.controls() {
                let ctrl_id = unsafe { GetDlgCtrlID(control) };
                assert!(
                    !reserved.contains(&ctrl_id),
                    "a control of '{}' uses the button row id {ctrl_id}",
                    category.id
                );
            }
        }
    }

    /// A category that has no panel (`EmptyPanel`) always has children.
    ///
    /// A `make_panel: None` without children becomes a "dead-end node that shows nothing when
    /// clicked".
    #[test]
    fn grouping_categories_have_children() {
        for c in CATEGORIES {
            if c.make_panel.is_none() {
                assert!(
                    has_children(c.id),
                    "'{}' has neither a panel nor children (stays empty when clicked)",
                    c.id
                );
            }
        }
    }

    /// Directly under the root are only groups that have no panel, and leaves exist only one level
    /// below them (#2589).
    ///
    /// Putting a panel on a root brings back catchers other than "General", and making a third
    /// level hides the grandchildren in the initial expansion (only the selected group is open).
    #[test]
    fn the_tree_is_groups_then_leaves() {
        for c in CATEGORIES {
            match c.parent {
                None => assert!(
                    c.make_panel.is_none(),
                    "'{}' is directly under the root but has a panel (roots are groups only)",
                    c.id
                ),
                Some(parent) => {
                    let parent = CATEGORIES
                        .iter()
                        .find(|p| p.id == parent)
                        .expect("parent_ids_exist_and_precede_children checks the parent exists");
                    assert!(
                        parent.parent.is_none(),
                        "'{}' is on the third level (its parent '{}' is also a leaf)",
                        c.id,
                        parent.id
                    );
                    assert!(
                        c.make_panel.is_some(),
                        "'{}' is on the second level but has no panel",
                        c.id
                    );
                }
            }
        }
    }

    /// The shape and order of the tree are as in the proposal approved in #2588 (the canon of
    /// #2589).
    ///
    /// The order is also the panel index, so a swap moves even the in-app verification items. If
    /// the canon is to change, agree on it in an Issue first and then fix this table.
    #[test]
    fn the_tree_matches_the_approved_layout() {
        let expected: &[(&str, &[&str])] = &[
            (
                "general",
                &[
                    "language",
                    "startup",
                    "explorer-integration",
                    "settings-transfer",
                ],
            ),
            ("view", &["layout", "list", "icons", "preview", "watch"]),
            ("appearance", &["theme", "font"]),
            ("filter", &["global-hide", "saved-filters"]),
            ("find", &["migemo", "search"]),
            ("movement", &["navigation", "tab", "bookmarks"]),
            ("cloud", &["cloud-general", "google-drive", "box"]),
            ("mark", &["mark-presets", "unmarked"]),
            (
                "file-operations",
                &[
                    "file-operations-verify",
                    "file-operations-acl",
                    "file-operations-timestamps",
                    "file-operations-virtual-trash",
                ],
            ),
            (
                "confirm-automation",
                &["confirm-before", "confirm-unattended"],
            ),
            (
                "jobs",
                &["file-operations-parallel", "file-operations-attention"],
            ),
            (
                "external-apps",
                &["open", "editor", "viewer", "diff", "user-commands"],
            ),
            ("customize", &["keybindings", "command-bar"]),
            ("advanced", &["config-list"]),
        ];
        let actual: Vec<(&str, Option<&str>)> =
            CATEGORIES.iter().map(|c| (c.id, c.parent)).collect();
        let wanted: Vec<(&str, Option<&str>)> = expected
            .iter()
            .flat_map(|(group, leaves)| {
                std::iter::once((*group, None))
                    .chain(leaves.iter().map(|leaf| (*leaf, Some(*group))))
            })
            .collect();
        assert_eq!(actual, wanted);
    }

    /// The expansion decision: a leaf resolves to its group, and a group resolves to itself
    /// (#2589).
    ///
    /// If they were mixed up, selecting a leaf would collapse its group and the selected row would
    /// vanish from the tree.
    #[test]
    fn root_of_returns_the_top_level_group() {
        for (i, c) in CATEGORIES.iter().enumerate() {
            let root = root_of(i);
            assert!(
                CATEGORIES[root].parent.is_none(),
                "the root of '{}' is not a root",
                c.id
            );
            match c.parent {
                None => assert_eq!(root, i, "group '{}' resolves to itself", c.id),
                Some(parent) => assert_eq!(CATEGORIES[root].id, parent, "'{}'", c.id),
            }
        }
        assert_eq!(
            root_of(CATEGORIES.len()),
            CATEGORIES.len(),
            "out of range is returned as is"
        );
    }
}
