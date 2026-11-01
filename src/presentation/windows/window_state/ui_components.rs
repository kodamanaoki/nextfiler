use crate::application::roles_updater::ViewId;
use crate::presentation::components::breadcrumb_bar::BreadcrumbBar;
use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
use crate::presentation::components::omnibar::OmnibarMode;
use crate::presentation::components::pane::PaneId;
use crate::presentation::components::preview_host::PreviewHost;
use crate::presentation::components::specs::{
    AddressBarOperation, FolderBarOperation, ToolbarOperation,
};
use crate::presentation::components::status_bar::StatusBar;

#[derive(Default)]
pub struct UIComponents {
    /// The Omnibar itself (#644). Handles path input / filter etc. in a single COMBOBOX. The
    /// implementation is [`AddressBar`](crate::presentation::components::address_bar::AddressBar),
    /// and in tests `MockAddressBar`. It is a trait object for the same reason as `toolbar` (as a
    /// concrete type, only the real one, which needs an HWND, could be placed, and the
    /// address bar / drive bar sync of `refresh_address_drive_bar` could not be pinned by a
    /// regression test; #983).
    pub address_bar: Option<Box<dyn AddressBarOperation>>,
    /// The text that `refresh_address_drive_bar` wrote into the COMBOBOX and the location it points
    /// to (#2420).
    ///
    /// A display name (the shell's "Desktop", the localized name of a section, OneDrive, etc.) does
    /// not return to the original location with `VirtualPath::from_string`, so an Enter that does
    /// not change the text returns to the location through this. Text written by other `set_path`
    /// calls (a matching word, history nav, empty) falls to `from_string` if it disagrees with the
    /// note, and if it agrees (such as `C:\foo` of history nav) it points to the same location.
    pub address_text_origin: Option<(String, crate::domain::virtual_path::VirtualPath)>,
    /// The breadcrumb bar (#676). It overlaps the same rectangle as `address_bar`, and is visible
    /// only in [`OmnibarMode::Breadcrumb`] (it is swapped with the COMBOBOX while editing).
    pub breadcrumb_bar: Option<BreadcrumbBar>,
    /// The current mode of the Omnibar (#644). Switches the meaning, the notifications and whether
    /// background updates are allowed for `address_bar`.
    pub omnibar_mode: OmnibarMode,
    /// **Which list** a temporary input mode (Filter / Search / Mark) was started on (#644 /
    /// #2216).
    ///
    /// There is one mode per window, and [`omnibar_mode`](Self::omnibar_mode) is `Some` only during
    /// Filter / Search / Mark. Applying, releasing and confirming a matching word, and the
    /// keep-after-rebuild decision, are all done against this origin list (not the then-active
    /// pane). Even if the user moves to another pane and then presses `Esc`, it is the origin side
    /// where the narrowing is applied that is released. Command / Tabs are not tied to a pane, so
    /// they have no origin.
    pub omnibar_origin: Option<OmnibarOrigin>,
    /// Whether "Up" during the instant filter first releases the filter (#1442). The runtime value
    /// mirrored from `[filter] clear_on_go_up` of `config.toml` at startup and on
    /// `SettingsChanged`.
    ///
    /// Held here so that `ConfigRepository::load` (reading and parsing TOML) is not run on every
    /// keystroke (a cache of the same type as `services.jump_list_recent_enabled`). The default is
    /// `false`.
    pub filter_clear_on_go_up: bool,
    /// Whether, in a list with groups hidden, ← in the left pane / → in the right pane moves to the
    /// parent folder (#1482). The runtime value mirrored from `[navigation] side_arrow_go_up` at
    /// startup and on `SettingsChanged` (a cache of the same type as `filter_clear_on_go_up`). The
    /// default is `false`.
    pub side_arrow_go_up: bool,
    /// Whether Backspace moves to `drives://` at a place with no parent (#1482). The runtime value
    /// mirrored from `[navigation] root_backspace_drives` (a cache of the same type). The default
    /// is `false`.
    pub root_backspace_drives: bool,
    /// The mark pattern confirmed most recently (#860). `mark-pattern-toggle` (the toggle) uses it
    /// to decide the target, and when entering the mode with `G` it is restored into the input
    /// field (the memory is put in a visible place, the input field, so that "what would happen if
    /// the toggle were run now" can be checked).
    ///
    /// It is not discarded when moving folders. The toggle means "apply the remembered pattern to
    /// the current list", so being able to reuse the same mask in another folder is more useful,
    /// and it does not go stale.
    pub omnibar_mark_pattern: Option<String>,
    /// The folder comparison condition chosen most recently (#861). Used as the initial value of
    /// the check boxes the next time `compare-mark` is run. If `None` (never used yet), it opens
    /// with [`CompareCriteria::default`].
    ///
    /// Like `omnibar_mark_pattern`, it is not discarded when moving folders (because the main use
    /// is to compare other folders under the same condition). It is not persisted to the config and
    /// is remembered only within the session.
    ///
    /// [`CompareCriteria::default`]: crate::application::folder_compare::CompareCriteria::default
    pub compare_criteria: Option<crate::application::folder_compare::CompareCriteria>,
    /// The search method and the narrowing string confirmed most recently in the duplicate search
    /// options (#1466). Used as the initial value of the next dialog. Handled like
    /// `compare_criteria`: within the session only, not persisted to the config. If `None` (never
    /// used yet), it opens with all duplicates and no narrowing.
    pub duplicate_options: Option<(crate::application::duplicate_finder::DuplicateMode, String)>,
    /// The sync mode chosen most recently in the preview (#940). Used as the initial selection the
    /// next time the preview is opened.
    ///
    /// Handled like `compare_criteria`: it is not discarded when moving folders and is not
    /// persisted to the config. If `None` (never used yet), it opens with
    /// [`SyncMode::default`](crate::application::folder_sync::SyncMode::default), which involves no
    /// deletion.
    pub sync_mode: Option<crate::application::folder_sync::SyncMode>,
    /// The sync decision options chosen most recently in the preview (#1383). `compare_content` is
    /// used for the next **scan**, and `ignore_date` as the initial value of the next preview.
    /// Handled like `sync_mode` (within the session only). If `None`, it compares by date and does
    /// not read the content.
    pub sync_options: Option<crate::application::folder_sync::SyncOptions>,
    /// The breadcrumb flyout waiting for retrieval (#825). `Some` only from when the chevron is
    /// pressed until the child list arrives. Held to check whether an arrived result belongs to
    /// this request, and to discard a stale result.
    pub breadcrumb_flyout: Option<BreadcrumbFlyoutPending>,
    /// Subfolder completion during path editing (#1377). `Some` only while the parent of the
    /// segment being typed is being listed, and while candidates are shown from the listed
    /// children. `OmnibarController::set_mode` discards it when leaving `Edit` mode.
    pub path_completion: Option<PathCompletionState>,
    /// The one listing being fetched for the subfolder completion (#2317) of the move-destination /
    /// destination dialogs.
    ///
    /// The input field being completed is in a dialog that is modal, and it does not hold the main
    /// window's state. Submitting the listing and receiving its completion is the main window's
    /// job, so which dialog the completion is forwarded to, and as the spelling of which parent, is
    /// noted here. Only one modal exists at a time, so one is enough.
    pub dialog_path_completion: Option<DialogPathCompletionSlot>,
    /// A note held while the cascading destination menu (#1359) is shown. The listing of child
    /// folders is submitted and received outside the popup's modal loop (on the main window), so
    /// which node of which menu it is for is held here. Only one menu exists at a time, so one.
    pub cascade_dest: Option<super::cascade_dest_menu::CascadeDestSlot>,
    /// The sequence of execution targets (in display order) currently lined up in the dropdown of
    /// the command palette (#42). Held to look up the execution target from the list position of
    /// the COMBOBOX (`CB_GETCURSEL`). To avoid reinterpreting an itemdata pointer, the
    /// correspondence is made with this parallel Vec.
    ///
    /// User-defined commands (#1344) are held by alias — holding them by sort-order index would,
    /// when the config is edited externally between showing the candidates and choosing one, launch
    /// a different registration from the one chosen on screen.
    pub omnibar_command_results: Vec<crate::presentation::command_registry::PaletteTarget>,
    /// The nameable user-defined commands (#1344) that the command palette (#42) mixes into the
    /// candidates.
    ///
    /// Resolved from the settings and placed **only once, when the palette is opened**. Resolving
    /// again on every keystroke would make `ConfigRepository::load` read config.toml and parse the
    /// TOML each time (it has no cache) — file I/O on the UI thread would run on every keystroke.
    /// Holding a snapshot is the same practice as the launcher's popup, and it also has the benefit
    /// that the order does not move even if the settings change while it is open.
    pub omnibar_user_commands: Vec<crate::presentation::command_registry::user_entries::UserEntry>,
    /// What the rows currently lined up in the dropdown of the tab list mode (#1392) point to (in
    /// display order). Like `omnibar_command_results`, a parallel Vec looked up from the COMBOBOX
    /// list position.
    ///
    /// Rows are held by identity (`PaneId` / `ViewId`) rather than by index, so that even if a tab
    /// disappears due to an `AppMessage` that arrives while it is open (the automatic close of
    /// #1991 etc.), it does not jump to a different tab.
    pub omnibar_tab_results: Vec<crate::presentation::windows::window_state::tab_list::TabTarget>,
    /// All the rows **at the time the tab list mode (#1392) was opened**. The narrowing on each
    /// keystroke is applied to this sequence.
    ///
    /// It is not rebuilt on every keystroke because the name of a row goes through `Tab::get_name`
    /// → the FS's display name resolution (the shell FS is a COM call) — the same practice as the
    /// command palette resolving user-defined commands only once when opened
    /// (`omnibar_user_commands`). Rows are held by identity and looked up again at confirmation, so
    /// even if tabs increase or decrease while it is open, it does not jump to a different tab.
    pub omnibar_tab_rows: Vec<crate::presentation::windows::window_state::tab_list::TabRow>,
    /// What the rows currently lined up in the dropdown of the go-to-location mode (#1425) point to
    /// (in display order). Like `omnibar_tab_results`, a parallel Vec looked up from the COMBOBOX
    /// list position.
    pub omnibar_go_results: Vec<crate::presentation::windows::window_state::goto_list::GotoTarget>,
    /// All the rows **at the time the go-to-location mode (#1425) was opened**. The narrowing on
    /// each keystroke is applied to this sequence.
    ///
    /// It is not rebuilt on every keystroke because collecting the candidate sources involves
    /// resolving known folders and enumerating drives (the same practice as `omnibar_tab_rows`).
    pub omnibar_go_rows: Vec<crate::presentation::windows::window_state::goto_list::GotoRow>,
    /// The command bar (#677). Held as a trait object, like the tree/list. The implementation is
    /// [`Toolbar`](crate::presentation::components::toolbar::Toolbar), and in tests `MockToolbar`.
    /// As a concrete type, only the real one, which needs an HWND, could be placed, and a
    /// regression test could not pin that the buttons' enabled state follows focus transitions.
    pub toolbar: Option<Box<dyn ToolbarOperation>>,
    /// The permanent registered-folder bar (#1431). Below the command bar row of the header band. A
    /// trait object for the same reason as `toolbar` (`MockFolderBar` in tests). Its contents are
    /// re-attached by `FolderBarController::sync`.
    pub folder_bar: Option<Box<dyn FolderBarOperation>>,
    pub status_bar: Option<StatusBar>,
    pub cloud_status_icons: Option<CloudStatusIcons>,
    /// The floating preview window (#1443). A container into which `preview_host` is re-parented
    /// and shown, and `Some` only while shown. **It is dropped before the host** (field declaration
    /// order. When the window is destroyed by the drop, `WM_DESTROY` returns the host to the main
    /// window, so if the host were destroyed first there would be nothing to return it to).
    pub preview_window: Option<crate::presentation::components::preview_window::PreviewWindow>,
    /// The preview drawing host (#795). Created when `preview_visible` is ON, and draws the content
    /// of the selected file in the right pane. `None` by `Default` (created lazily on the first
    /// toggle).
    pub preview_host: Option<PreviewHost>,
}

/// A breadcrumb flyout request being fetched (#825).
///
/// The child list is I/O to the FS, so the user can move elsewhere between pressing and the
/// arrival. Showing the arrived result as it is would open "a list of a place the user does not
/// remember pressing", so **the submitted job, the submitting tab and the target at submission**
/// are remembered and checked. All three are needed:
///
/// - `job_id` … identifies which request the result belongs to.
/// - `view_id` … identifies the **tab** that was pressed. The breadcrumb is a single band that
///   always shows the active tab, so the tab or pane can be switched while waiting for the listing.
/// - `target` … detects the case where the same segment number comes to point to a different
///   folder.
///
/// `target` alone is not enough. If the user presses the chevron of `C:\Users` on `C:\Users\A` and,
/// before completion, switches to another tab / another pane at `C:\Users\B`, the same index still
/// points to the same ancestor and the check passes, so the flyout suddenly opens at the place
/// switched to and the selection is also applied there.
pub struct BreadcrumbFlyoutPending {
    /// The listing job that was submitted. Identifies whether the arrived completion notification
    /// belongs to this request.
    pub job_id: crate::application::job_manager::JobId,
    /// The submitting tab (`Tab::view_id` is a unique ID issued when the tab is created, so this
    /// one alone identifies both the pane and the tab).
    pub view_id: crate::application::roles_updater::ViewId,
    /// The absolute index of the target segment whose children are shown.
    pub segment_index: usize,
    /// The target path at submission. If, on arrival, the same segment points to a different place,
    /// it is discarded.
    pub target: crate::domain::virtual_path::VirtualPath,
    /// The screen coordinates at which the menu opens (the bottom left of the chevron that was
    /// pressed).
    pub anchor: (i32, i32),
}

impl BreadcrumbFlyoutPending {
    /// Whether it is still the same tab and the same place as when pressed (used after confirming
    /// that `job_id` matches).
    ///
    /// Both arguments are **current** values, and `None` (the active tab cannot be obtained / the
    /// segment vanished) is treated as a mismatch.
    pub fn still_targets(
        &self,
        view_id: Option<crate::application::roles_updater::ViewId>,
        segment_target: Option<&crate::domain::virtual_path::VirtualPath>,
    ) -> bool {
        view_id == Some(self.view_id) && segment_target == Some(&self.target)
    }
}

/// The state of input completion during path editing. Subfolder completion (#1377) and scheme input
/// assistance (#1493) share the same dropdown and the same meaning of keys.
///
/// The list of children is fetched **only once per parent spelling**, and typing against the same
/// parent merely narrows this list again (listing on every keystroke would let the result fall
/// behind the input on a slow share or cloud).
pub struct PathCompletionState {
    /// The spelling of the parent being listed (as the user typed it; including the last
    /// separator). The arrived result is checked against the current input, and it is also the base
    /// from which the candidate strings are built. The scheme candidates ([`PathListing::Schemes`])
    /// have no parent, so it is empty.
    pub parent_text: String,
    /// The source of the candidates and the fetch status.
    pub listing: PathListing,
    /// The candidates currently lined up in the dropdown (in display order). If empty, no
    /// candidates are shown (the dropdown's content stays the history and registered folders).
    pub shown: Vec<CompletionRow>,
}

/// One completion candidate row lined up in the dropdown.
///
/// The row's string and the string written on confirmation are held separately. A COMBOBOX row is
/// copied to the EDIT as it is when chosen with the arrow keys, so a scheme row (`sftp://  —
/// description`) cannot be opened as the copied string (#1493).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionRow {
    /// The string of the dropdown row (= the string copied to the EDIT when chosen with the arrow
    /// keys).
    pub row: String,
    /// The string written to the EDIT on confirmation (`Tab` or a click, and `Enter` too for a
    /// scheme row).
    pub accept: String,
}

/// The note of [`UIComponents::dialog_path_completion`] (#2317).
pub struct DialogPathCompletionSlot {
    /// The dialog to forward the result to.
    pub dialog: windows::Win32::Foundation::HWND,
    /// The spelling of the parent being listed (as the dialog typed it). The dialog side checks it
    /// against its current input.
    pub parent_text: String,
    /// The listing job that was submitted. Used to check the completion and to cancel.
    pub job_id: crate::application::job_manager::JobId,
}

/// The fetch status of [`PathCompletionState::listing`].
pub enum PathListing {
    /// Waiting for the completion of the listing job.
    Pending(crate::application::job_manager::JobId),
    /// The child folder names that were fetched. A parent whose listing failed is also held empty
    /// (the same parent is not listed again on every keystroke).
    Ready(Vec<String>),
    /// Scheme input assistance (#1493). It is narrowed synchronously on every keystroke from the
    /// table (`REMOTE_SCHEMES`), so there is no fetch.
    Schemes,
}

/// The origin of a temporary input mode (#2216).
///
/// The criterion of "keep it across a refresh of the same directory (file operation completion,
/// watching), and fold it on navigation to a different directory" (#644), plus **which tab of which
/// pane**. A pane number or tab number is not an identity (when the left pane is folded, the right
/// is promoted to 0; see the documentation of [`PaneId`]), so it is held by `PaneId` / `ViewId`,
/// and the current `(pane_index, tab_index)` is looked up again by
/// [`tab_list::resolve_open`](super::tab_list::resolve_open).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OmnibarOrigin {
    /// The pane that started the mode.
    pub pane_id: PaneId,
    /// The tab that pane was showing when the mode started. The list (`list_view`) is held by the
    /// tab, so the list the matching word is applied to is this tab's list.
    pub view_id: ViewId,
    /// The directory when it started (canonical URL). If the origin tab opens a place different
    /// from this, it is regarded as navigation and folded.
    pub canonical: String,
}

impl UIComponents {
    /// Mirrors the 3 cursor-movement toggles (#1482, `[navigation]`) to runtime values. Both
    /// startup (the initialization of `WindowState`) and `SettingsChanged` go through here — unless
    /// the mirroring route is made a single one, forgetting to add to only one side still
    /// type-checks, and it becomes "it does not take effect without a restart" or "it does not take
    /// effect right after startup".
    ///
    /// The edge loop is a process-wide flag that the view (`ItemListView`, which has no config)
    /// reads on every keystroke, and the other 2 are per-window caches (of the same type as
    /// `filter_clear_on_go_up`).
    pub fn apply_cursor_navigation(&mut self, config: &crate::domain::config::AppConfig) {
        crate::presentation::itemviews::item_list_view::set_cursor_wrap(config.wrap_cursor());
        self.side_arrow_go_up = config.side_arrow_goes_up();
        self.root_backspace_drives = config.root_backspace_opens_drives();
    }
}

#[cfg(test)]
mod tests {
    use super::BreadcrumbFlyoutPending;
    use crate::application::job_manager::JobId;
    use crate::application::roles_updater::ViewId;
    use crate::domain::virtual_path::VirtualPath;

    fn users() -> VirtualPath {
        VirtualPath::from_string(r"C:\Users")
    }

    /// The state in which the chevron of `C:\Users` was pressed on the tab of `C:\Users\A`.
    fn pending() -> BreadcrumbFlyoutPending {
        BreadcrumbFlyoutPending {
            job_id: JobId::from_raw(7),
            view_id: ViewId(1),
            segment_index: 2,
            target: users(),
            anchor: (10, 20),
        }
    }

    /// The 3 toggles (#1482) are mirrored exactly as the config values (in an on → off round trip,
    /// it fails if any one of them is forgotten).
    #[test]
    fn apply_cursor_navigation_mirrors_the_three_toggles() {
        use super::UIComponents;
        use crate::domain::config::{AppConfig, NavigationConfig};
        use crate::presentation::itemviews::item_list_view::{
            CursorWrapGuard, cursor_wrap_enabled,
        };

        let _guard = CursorWrapGuard::set(false);
        let on = AppConfig {
            navigation: Some(NavigationConfig {
                wrap_cursor: Some(true),
                side_arrow_go_up: Some(true),
                root_backspace_drives: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut ui = UIComponents::default();
        ui.apply_cursor_navigation(&on);
        assert!(cursor_wrap_enabled());
        assert!(ui.side_arrow_go_up);
        assert!(ui.root_backspace_drives);

        ui.apply_cursor_navigation(&AppConfig::default());
        assert!(!cursor_wrap_enabled());
        assert!(!ui.side_arrow_go_up);
        assert!(!ui.root_backspace_drives);
    }

    #[test]
    fn the_same_tab_at_the_same_place_is_accepted() {
        assert!(pending().still_targets(Some(ViewId(1)), Some(&users())));
    }

    #[test]
    fn switching_to_a_tab_that_shares_the_ancestor_is_rejected() {
        // The case where it was pressed on `C:\Users\A` and, before completion, switched to another
        // tab / another pane at `C:\Users\B`. The same index still points to the same ancestor
        // (`C:\Users`), so **a check by path alone would let it through**. If let through, a flyout
        // the user does not remember pressing opens at the place switched to, and the selection is
        // also applied there.
        assert!(!pending().still_targets(Some(ViewId(2)), Some(&users())));
    }

    #[test]
    fn navigating_the_same_tab_elsewhere_is_rejected() {
        // The case where the same tab moved to another level and that index came to point to a
        // different place.
        let other = VirtualPath::from_string(r"C:\Windows");
        assert!(!pending().still_targets(Some(ViewId(1)), Some(&other)));
    }

    #[test]
    fn a_missing_tab_or_segment_is_rejected() {
        // When the active tab cannot be obtained / the segment overflowed and vanished, it is not
        // adopted.
        assert!(!pending().still_targets(None, Some(&users())));
        assert!(!pending().still_targets(Some(ViewId(1)), None));
    }
}
