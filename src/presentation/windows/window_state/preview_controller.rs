//! Control of the preview pane (#795 Phase B).
//!
//! Mediates between the selected file → asynchronous preview generation
//! ([`crate::application::preview`]) → host rendering
//! ([`crate::presentation::components::preview_host::PreviewHost`]). Every time the selection
//! changes it advances the generation, cancels the old job and discards late-arriving results (a
//! simplification, for a single target, of the same staleness strategy as the thumbnails'
//! `ViewportRolesUpdater`).
//!
//! The display surface is the right docked pane. The width and ON/OFF are persisted to
//! `WindowConfig` (#796), and when a single file is selected the detail information
//! (name/type/size/modified time/attributes) is shown alongside, below the content preview.
//! Multiple marks and no selection show the digest/folder information.
//!
//! ## The display surface is only the right pane (#1531)
//!
//! There used to be a second container, the Quick Look popup (#40), and while it was open the
//! content was drawn there and the right pane was put to rest ([`PreviewContent`] owns an image's
//! DIB handle and the IPreviewHandler's temporary-directory guard and cannot be duplicated, so it
//! cannot be handed to two surfaces at once). **Even with two containers the source that generates
//! the content was only this one place, and the only difference was the container**, so #1531
//! unified it into the right pane. The switching of the drawing target, the refusal while resting
//! and the restore handling all went away together, and the destination of the generated content
//! is now solely `ui_components.preview_host`.
//!
//! ## Two containers, one host (#1443)
//!
//! Besides the right dock, it can be shown in a floating window ([`floating`]). Unlike #40, it
//! **does not add hosts**; the same `preview_host` is re-parented to the floating window with
//! `SetParent`. The destination remains solely `preview_host`, and the content generation route
//! (from [`Self::show_file`] on) does not know which container it is drawing into.

mod floating;

use crate::application::preview::{
    self, DecodeOptions, MetaReason, PreviewRequest, PreviewResult, PreviewText,
    TEXT_PREVIEW_FULL_LIMIT_BYTES, TEXT_PREVIEW_LIMIT_BYTES, TextEncoding,
};
use crate::domain::FileType;
use crate::domain::config::SidePaneTab;
use crate::domain::file_system::FileItem;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::components::menu;
use crate::presentation::components::preview_host::{
    ImageOp, InfoRow, InfoTag, InfoTagSection, InfoView, PreviewColors, PreviewContent,
    PreviewDetails, PreviewHost,
};
use crate::presentation::utils::{SelectionSummary, format_size};
use crate::presentation::windows::window_state::WindowState;
use crate::presentation::windows::window_state::layout_state::{
    InfoKey, InfoShape, InfoShown, PreviewShown, PreviewTextSource,
};
use crate::presentation::windows::window_state::popup_host::{self, PopupRequest};
use windows::Win32::Foundation::HWND;

/// A guard that shows the hourglass cursor and restores the original when dropped (#2002).
///
/// It is used in a stretch that blocks the UI thread for hundreds of ms (`SetWindowTextW` of a
/// body that loaded the full text). **While it is blocked, `WM_SETCURSOR` is not processed**, so
/// the cursor's appearance stays only for that stretch — conversely, using it in a stretch that
/// does not block would make it disappear the moment the mouse moves.
///
/// `SetCursor(None)` would erase the cursor, so a handle that could not be obtained is not passed
/// (the same treatment as `menu_builder`).
struct WaitCursor {
    previous: Option<windows::Win32::UI::WindowsAndMessaging::HCURSOR>,
}

impl WaitCursor {
    fn show() -> Self {
        use windows::Win32::UI::WindowsAndMessaging::{IDC_WAIT, LoadCursorW, SetCursor};
        // SAFETY: Only loads and sets a system cursor. Called from the UI thread.
        let previous = unsafe {
            LoadCursorW(None, IDC_WAIT)
                .ok()
                .map(|wait| SetCursor(Some(wait)))
                // When there is no previous cursor (nobody has set one), null is returned.
                .filter(|prev| !prev.is_invalid())
        };
        Self { previous }
    }
}

impl Drop for WaitCursor {
    fn drop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::{IDC_ARROW, LoadCursorW, SetCursor};
        // SAFETY: Same as `show`.
        unsafe {
            // If the previous cursor could not be obtained, return to the arrow (do not leave the
            // hourglass).
            let restore = self.previous.or_else(|| LoadCursorW(None, IDC_ARROW).ok());
            if let Some(cursor) = restore {
                SetCursor(Some(cursor));
            }
        }
    }
}

/// The command that opens/closes the side pane (#1507). `F3` is [`Preview`](Self::Preview), and
/// the Details pane command is [`Details`](Self::Details).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidePaneCmd {
    Preview,
    Details,
}

/// A pure function that decides opening/closing the side pane (#1507). From
/// `(whether it is open, the tab shown)` it returns the next `(whether it is open, the tab
/// shown)`.
///
/// There is one rule: **if it is open and showing the command's tab right now, close it** (the tab
/// is kept — it comes up on the same tab when reopened). Otherwise (closed, or showing another
/// tab) it opens on the command's tab.
pub fn side_pane_command(visible: bool, tab: SidePaneTab, cmd: SidePaneCmd) -> (bool, SidePaneTab) {
    let cmd_tab = match cmd {
        SidePaneCmd::Preview => SidePaneTab::Preview,
        SidePaneCmd::Details => SidePaneTab::Details,
    };
    if visible && tab == cmd_tab {
        (false, tab)
    } else {
        (true, cmd_tab)
    }
}

/// The target of the Details tab (the input of [`PreviewController::build_info`]).
enum InfoTarget<'a> {
    /// The one item on the cursor row. `location` is the display string of the location.
    Item {
        item: &'a FileItem,
        location: String,
    },
    /// Two or more marks (the same summary as the status bar).
    Multi(SelectionSummary),
    /// Nothing selected, or `..`. The current folder.
    Folder { name: String, location: String },
}

pub struct PreviewController;

impl PreviewController {
    /// Toggles showing/hiding the preview pane (`IDM_VIEW_PREVIEW`).
    ///
    /// Turning it ON creates the host (if not yet created), lays out again and submits the first
    /// generation for the current selection. Turning it OFF cancels the in-flight job and hides
    /// the host in the layout. While the Details tab is shown, it switches to the Preview tab
    /// without closing ([`side_pane_command`]).
    pub fn toggle(state: &mut WindowState, window: HWND) {
        Self::apply_side_pane_cmd(state, window, SidePaneCmd::Preview);
    }

    /// Toggles showing/hiding the Details pane (`IDM_VIEW_INFO_PANE`, #1507).
    pub fn toggle_info_pane(state: &mut WindowState, window: HWND) {
        Self::apply_side_pane_cmd(state, window, SidePaneCmd::Details);
    }

    /// The common body of `F3` and the Details pane command. Opening/closing and the tab shown are
    /// decided by [`side_pane_command`].
    fn apply_side_pane_cmd(state: &mut WindowState, window: HWND, cmd: SidePaneCmd) {
        let (now_on, tab) = side_pane_command(
            state.ui.layout_state.preview_visible,
            state.ui.layout_state.side_pane_tab,
            cmd,
        );
        if now_on {
            Self::show(state, window, tab);
        } else {
            Self::hide(state, window);
        }
    }

    /// Opens the side pane on `tab` (whether in the right dock or a floating window is decided by
    /// `preview_floating`, #1443).
    fn show(state: &mut WindowState, window: HWND, tab: SidePaneTab) {
        state.ui.layout_state.preview_visible = true;
        Self::ensure_host(state, window);
        Self::apply_tab(state, tab);
        Self::sync_window(state, window);
        Self::relayout(state, window);
        Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
    }

    /// Closes the side pane. If it was shown in a floating window, the floating window is closed
    /// too (#1443).
    fn hide(state: &mut WindowState, window: HWND) {
        state.ui.layout_state.preview_visible = false;
        // Stop the slideshow (#2015) **on the spot when closing**. Leaving it to the next tick
        // would, when the interval is long, let the original timer silently resume on its own just
        // by closing and reopening (the right-click check also stays as running). The user closed
        // it themselves, so it is silent.
        super::SlideshowController::stop(state, super::StopReason::Silent);
        Self::cancel_in_flight(state);
        // The Details tab's metadata read likewise (#1507).
        Self::cancel_info(state);
        Self::clear_info_links(state);
        // Closing during generation discards the job and leaves "Loading…" in the host. While it is
        // closed we cannot claim "what is being shown", so the identity is dropped too (#1569). If
        // it were left, then on reopening it would be rejected as the same target and not
        // resubmitted, and would stay stuck on "Loading…" until the selection moves.
        state.ui.layout_state.preview_shown = None;
        // The Details tab's identity is dropped too (so that it is not rejected as the same target
        // on reopening).
        state.ui.layout_state.info_shown = None;
        // Release the derived caches (the search's matching table #2002 and a rotated image's DIB
        // #1488). **Closing does not go through `set_content`**, so unless they are dropped here
        // they remain when it is closed with `F3` without pressing `Esc` (for an 8MiB body the
        // table is 64MB, and a rotated image is the same size as the original image). They are not
        // released until it is opened next and content goes in.
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.release_derived_caches();
        }
        Self::sync_window(state, window);
        Self::relayout(state, window);
    }

    /// A click on the tab strip (`AppMessage::InfoPaneAction`, #1507). Only while it is open, it
    /// switches to the different tab and re-shows for the current selection.
    pub fn select_tab(state: &mut WindowState, window: HWND, tab: SidePaneTab) {
        if !Self::is_active(state) || state.ui.layout_state.side_pane_tab == tab {
            return;
        }
        Self::ensure_host(state, window);
        Self::apply_tab(state, tab);
        Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
    }

    /// Swaps the tab of the open side pane (`IDM_VIEW_SWITCH_SIDE_PANE_TAB`, #2611). It does not
    /// open or close — if it is closed, [`select_tab`](Self::select_tab) does nothing.
    pub fn switch_tab(state: &mut WindowState, window: HWND) {
        let other = match state.ui.layout_state.side_pane_tab {
            SidePaneTab::Details => SidePaneTab::Preview,
            SidePaneTab::Preview => SidePaneTab::Details,
        };
        Self::select_tab(state, window, other);
    }

    /// Switches the tab shown (both the state and the host). Re-showing (`update_for_selection`)
    /// is up to the caller.
    ///
    /// - **To Details**: cancels the preview job (also advancing the generation to discard
    ///   late-arriving results), stops the slideshow, and releases the content the host was
    ///   holding (the IPreviewHandler holder, the body's EDIT, the search bar, the image) — so
    ///   that it does not remain overlaid on Details. `set_content` `Unload`s the old handler,
    ///   closes the search and hides the EDIT.
    /// - **To Preview**: drops the identity so that even the same file is shown again (no job is
    ///   submitted while on Details, so if it were left it would be rejected as the "same target"
    ///   and stay empty).
    pub(crate) fn apply_tab(state: &mut WindowState, tab: SidePaneTab) {
        state.ui.layout_state.side_pane_tab = tab;
        state.ui.layout_state.preview_shown = None;
        // Force Details to be rebuilt (because the host's contents are gone after reopening or a
        // tab switch).
        state.ui.layout_state.info_shown = None;
        // A tab switch returns the details to the top (#3382). The host drops its own position; the
        // one set aside during a listing in parts must not bring the old one back.
        state.ui.layout_state.info_scroll_parked = None;
        match tab {
            SidePaneTab::Details => {
                super::SlideshowController::stop(state, super::StopReason::Silent);
                Self::invalidate(state);
                // A request deferred by exclusion is not allowed to load while on Details.
                state.ui.layout_state.preview_deferred = None;
                if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
                    host.set_details(None);
                    host.set_content(PreviewContent::Message(String::new()));
                    host.release_derived_caches();
                    host.set_tab(SidePaneTab::Details);
                }
            }
            SidePaneTab::Preview => {
                // Leaving Details, so cancel the metadata read and advance the generation to
                // discard late-arriving results (#1507).
                Self::cancel_info(state);
                Self::clear_info_links(state);
                state.ui.layout_state.info_metadata = None;
                if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
                    host.set_info(None, 0);
                    host.set_tab(SidePaneTab::Preview);
                }
                state.ui.layout_state.info_view = None;
            }
        }
    }

    /// On a locale switch (#1667), re-applies the tab headings and the Details rows. Both work by
    /// **placing** strings, so if left alone the old language remains.
    pub fn reapply_locale(state: &mut WindowState) {
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_tab_labels(
                crate::fl!("info-tab-details"),
                crate::fl!("info-tab-preview"),
            );
        }
        Self::refresh_info(state);
    }

    /// Called at the landing point of the preview advance (#1408) and the slideshow (#2015). It
    /// shows the cursor row, and while the cursor is on that row it does not return to the digest
    /// even if there are two or more marks (#2430).
    ///
    /// The advance "moves only the cursor and does not touch the check set", so if it stayed on
    /// the mark-based digest the display would not change when advancing, and the slideshow would
    /// advance to the end and finish without anything being visible. The mark
    /// (`preview_advanced_to`) is put in the state so that the landing row is kept even when the
    /// `ILVN_COMMAND_TARGET_CHANGED` that arrives late after the advance calls the ordinary
    /// [`update_for_selection`](Self::update_for_selection).
    pub fn follow_cursor(state: &mut WindowState, pane_index: usize) {
        if pane_index >= state.ui.pane_manager.panes.len() {
            return;
        }
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        let view_id = tab.view_id;
        state.ui.layout_state.preview_advanced_to = tab
            .list_view
            .as_ref()
            .and_then(|lv| {
                lv.get_focused_item_index()
                    .and_then(|index| lv.item_at(index as usize))
            })
            .map(|it| (view_id, it.path));
        Self::update_for_selection(state, pane_index);
    }

    /// Called when the selection or the list changes. While the preview is shown, it switches the
    /// display according to the selection state (#796):
    /// - Two or more marks (checks) → the "N selected, total size" digest.
    /// - 0 to 1 marks and the cursor is on a file → the content preview (asynchronous) plus the
    ///   detail information (synchronous).
    /// - The cursor is on a folder / there is no target → the folder information (icon + name +
    ///   item count).
    ///
    /// ## The digest is built from the same summary as the status bar (#2430)
    ///
    /// The count and total size use [`selection_summary`] as it is. They are the same values as the
    /// status bar's "N selected" (the marks if there are any, otherwise the cursor row; `..` is
    /// not counted = the same set as the target of the operation, #2424), so the two criteria do
    /// not diverge. Previously it collected the highlight selection
    /// (`get_selected_item_indices`), and since the highlight is effectively the one cursor row,
    /// the digest never appeared however many rows were marked. The summary is cached per
    /// generation of marks on the real view, so calling it on every cursor move does not scan the
    /// total item count of the list.
    ///
    /// When there is one mark, it does not make the digest but shows the **cursor row**. If it were
    /// fixed on the marked row, then after marking one item the preview would stop following even
    /// when the cursor moves.
    ///
    /// **A test through the mock cannot distinguish the highlight from the marks**
    /// (`MockListView`'s `get_selected_item_indices` returns the check set). The tests pin down
    /// where the set comes from by reading `selection_summary`.
    ///
    /// The exception is **the landing row of the preview advance / slideshow**: while the cursor
    /// is there, that row is shown even if marks remain ([`follow_cursor`](Self::follow_cursor)).
    ///
    /// [`selection_summary`]: crate::presentation::components::specs::ListViewOperation::selection_summary
    ///
    /// ## There are two kinds of callers (#1569)
    ///
    /// 1. **Moving the selection**: `ILVN_COMMAND_TARGET_CHANGED` / `ILVN_GOT_FOCUS`.
    /// 2. **Replacing the list**: the commit point of a folder navigation
    ///    (`DirectoryListingController`).
    ///
    /// 2 is needed because the notification of 1 is sent only on a **difference** in
    /// `CommandTargetSummary`, and that summary holds only the display index = **it does not hold
    /// which list is being viewed**. When the cursor index is the same before and after a
    /// navigation, as with `IDM_NAV_UP`, the summary does not change, and the notification is
    /// never sent, so **the preview of the file from before the move remains** (#1569; reproduced
    /// 2 out of 2 times on a real machine).
    ///
    /// Since there are two entrances, it **redraws only when what is shown changes** (comparison
    /// of [`PreviewShown`]). Because the job is not thrown again on a re-listing of the same target
    /// (F5 / file watching), no "Loading…" is interposed, and the manual character-encoding choice
    /// (#1361) also survives.
    pub fn update_for_selection(state: &mut WindowState, pane_index: usize) {
        if !Self::is_active(state) {
            return;
        }
        if pane_index >= state.ui.pane_manager.panes.len() {
            return;
        }
        // The Details tab (#1507) does not build a preview. **The route that submits a job exists
        // only beyond this point**, so branching in this one place sends all callers (selection
        // move, folder move, re-listing, after password entry) to Details. Details is built only
        // from values the list holds (no I/O). If the same thing is already shown, `show_info` does
        // nothing (by the `InfoShown` comparison).
        if state.ui.layout_state.side_pane_tab == SidePaneTab::Details {
            Self::show_info(state, pane_index);
            return;
        }

        // Fix the summary of the operation target and the focus (shared with the Details tab; the
        // handling of the advance's landing row is also here).
        let (summary, focused) = Self::selection_target(state, pane_index);

        // Fix what should be shown now as a single value, and do nothing if it is the same as what
        // was shown just before (#1569).
        let shown = Self::desired_content(state, pane_index, summary, focused.as_ref());
        if state.ui.layout_state.preview_shown.as_ref() == Some(&shown) {
            return;
        }
        state.ui.layout_state.preview_shown = Some(shown);
        // What is shown changed = restart counting the slideshow's interval from here (#2015).
        // Manual advance, arrow keys and the landing of a crossing all pass through here.
        super::SlideshowController::on_preview_changed(state);

        // Two or more marks → the digest. Invalidate the old request to prevent a late-arriving
        // result from getting mixed in.
        if summary.count >= 2 {
            Self::invalidate(state);
            Self::show_multi_digest(state, summary);
            return;
        }

        // With 0 to 1 marks, the focused item is the target.
        match focused {
            // A single file: show the content + details.
            Some(item) if !item.file_type.is_dir() => {
                Self::show_file(state, pane_index, item);
            }
            // A folder or no target → the folder information. Invalidate the old request before
            // replacing (to prevent the previous file's job completion from overwriting with old
            // content).
            other => {
                Self::invalidate(state);
                Self::show_folder_info(state, pane_index, other);
            }
        }
    }

    /// The identity of the content that should be shown for this selection state (#1569). The
    /// branches are traced in the **same order** as the drawing side of `update_for_selection`
    /// (two or more marks → a single file → a folder / no target).
    fn desired_content(
        state: &WindowState,
        pane_index: usize,
        summary: SelectionSummary,
        focused: Option<&FileItem>,
    ) -> PreviewShown {
        if summary.count >= 2 {
            return PreviewShown::Multi {
                count: summary.count,
                total_size: summary.size,
            };
        }
        // Which list is being viewed is also included in the key. With the item's `path` alone, on
        // an FS that holds no connection information (the remote absolute path of SFTP/FTP) it
        // would collide with a file of the same name and size on another host.
        let pane = &state.ui.pane_manager.panes[pane_index];
        let folder_url = pane.get_current_path().to_canonical_url();
        match focused {
            Some(item) if !item.file_type.is_dir() => PreviewShown::File {
                folder_url,
                path: item.path.clone(),
                name: item.name.clone(),
                size: item.size,
                modified: item.last_modified,
                attributes: item.attributes,
            },
            Some(dir) => PreviewShown::Folder {
                folder_url,
                path: dir.path.clone(),
                name: dir.name.clone(),
                modified: dir.last_modified,
            },
            None => PreviewShown::CurrentFolder {
                url: folder_url,
                item_count: Self::current_folder_item_count(pane),
            },
        }
    }

    /// The item count of the current folder (excluding `..`). If `..` exists it is always at the
    /// head, so only the head one is subtracted from the total (O(1)). The single source so that
    /// the display ([`show_folder_info`](Self::show_folder_info)) and the identity
    /// ([`desired_content`](Self::desired_content)) use the same value.
    fn current_folder_item_count(pane: &crate::presentation::components::pane::Pane) -> usize {
        pane.active_tab()
            .list_view
            .as_ref()
            .map(|lv| {
                let n = lv.get_item_count().max(0) as usize;
                let has_parent = lv
                    .item_at(0)
                    .map(|it| it.file_type == FileType::ParentDir)
                    .unwrap_or(false);
                n.saturating_sub(has_parent as usize)
            })
            .unwrap_or(0)
    }

    /// Restoration at startup (#796). If it was ON in the config, it creates the host, lays out
    /// again and submits the first content for the current selection (the same procedure as the
    /// ON branch of `toggle`; the visibility flag has already been restored).
    pub fn restore_after_init(state: &mut WindowState, window: HWND) {
        if !state.ui.layout_state.preview_visible {
            return;
        }
        Self::ensure_host(state, window);
        Self::sync_window(state, window);
        Self::relayout(state, window);
        Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
    }

    /// A single file: shows the detail information synchronously and generates the content
    /// preview asynchronously (the submission route of #795).
    fn show_file(state: &mut WindowState, pane_index: usize, item: FileItem) {
        // The detail information can be built immediately from the selected item (no UI blocking).
        // It is shown independently of the content.
        let details = Self::build_details(&item);
        Self::set_window_title(state, safe_title(item.name.clone()));
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(Some(details));
        }

        let fs = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .navigator
            .get_current_fs();
        let is_virtual = Self::path_is_virtual(&item.path);

        let request = PreviewRequest {
            fs,
            path: item.path.clone(),
            display_name: item.name.clone(),
            file_type: item.file_type,
            size: item.size,
            is_virtual,
            // This is a route paid on every selection move, so it reads with the default limit
            // (#2002). The full text only when the user explicitly asks
            // ([`load_full_text`](Self::load_full_text)).
            text_limit: TEXT_PREVIEW_LIMIT_BYTES,
        };

        // If it matches an exclusion pattern (#1471), do not throw it but defer it. The details
        // have already been shown above (built only from values the list holds, so there is no
        // I/O). **Invalidating the old request is needed just as when throwing** — to prevent the
        // previous file's job, arriving later, from overwriting the guidance text with the old
        // body.
        let folder = state.ui.pane_manager.panes[pane_index].get_current_path();
        if Self::holds_back(
            &state.ui.layout_state.preview_exclusion,
            folder,
            &item.path,
            &item.name,
        ) {
            Self::invalidate(state);
            state.ui.layout_state.preview_deferred = Some(request);
            Self::show_message(state, crate::fl!("preview-excluded"));
            return;
        }

        // The manual character-encoding choice (#1361) is released the moment the displayed target
        // changes — the choice is a rescue for "re-reading this file that is garbled right now",
        // not a setting to apply to all later files. So the first submission is thrown without
        // carrying it over (`None`).
        Self::submit_preview(state, request, None);
    }

    /// Whether `exclusion` stops the automatic loading of the file (`path` / `name`) listed in
    /// `folder` (#1471).
    ///
    /// **Inside an archive, it is also checked against the location of the archive file.** An
    /// archive entry's `path` is a relative path inside the archive (`inner/a.png`), so with that
    /// alone it would not match a location pattern like `L:\*` — selecting a file inside would go
    /// and open and extract an archive on the NAS whose whole drive was supposed to be excluded.
    /// A nested archive is also checked against the outermost real-entity file.
    ///
    /// **A connection file system (SFTP / FTP / WebDAV / S3) is also checked against the row's
    /// URL (#2435).** The row's `path` is an absolute path on the server (`/home/alice/a.txt`) and
    /// does not include the connection target, so with that alone a per-server pattern such as
    /// `sftp://*@nas.local:*` could not be written. The location is built from the current
    /// location (the base for search results) with [`row_location_of`], and the check uses the
    /// decoded form that the address bar and "Copy Path" show (`address_bar_path`) — the canonical
    /// URL is percent-encoded, so a `/写真` that the user wrote as they saw it would not match.
    ///
    /// [`row_location_of`]: crate::application::navigator::row_location_of
    fn holds_back(
        exclusion: &crate::application::preview_exclusion::PreviewExclusion,
        folder: &VirtualPath,
        path: &std::path::Path,
        name: &str,
    ) -> bool {
        let base = match folder {
            VirtualPath::Search { base, .. } => base.as_ref(),
            _ => folder,
        };
        exclusion.excludes_file(path, name)
            || (folder.is_in_archive()
                && folder
                    .outermost_physical_path()
                    .is_some_and(|archive| exclusion.excludes_place(archive)))
            || (base.is_connection() && {
                let url =
                    crate::application::navigator::row_location_of(folder, path).address_bar_path();
                exclusion.excludes_place(std::path::Path::new(&url))
            })
    }

    /// Loads a file that was stopped by an exclusion pattern (#1471) (`IDM_PREVIEW_LOAD_EXCLUDED`).
    ///
    /// Throws the deferred request as it is. When nothing was stopped (it does not match an
    /// exclusion, or the pane is closed) it returns with a toast — not blocking it with
    /// `Command::enabled` is for the same reason as #2002, so as not to bring the preview's
    /// internal state into `CommandContext`.
    pub fn load_excluded(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        let deferred = Self::is_active(state)
            .then(|| state.ui.layout_state.preview_deferred.take())
            .flatten();
        let Some(request) = deferred else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-load-excluded-unavailable"
                )));
            }
            return;
        };
        Self::submit_preview(state, request, None);
    }

    /// Takes in the exclusion patterns (#1471) on a settings change (`on_settings_changed`).
    ///
    /// It re-shows only when the decision for the file currently shown changes. The identity
    /// ([`PreviewShown`]) does not include whether it is excluded, so unless it is dropped it is
    /// rejected as the "same target" and stays on the old decision (not loaded / left loaded)
    /// until it is selected again.
    ///
    /// **If the decision does not change, it does not re-show.** Having the manual
    /// character-encoding choice (#1361), the full-text load (#2002) and a body opened with "Load
    /// this file" vanish just because an unrelated pattern (`*.iso`) was added would be, from the
    /// user's side, a reset unrelated to the setting. What is compared is **the decisions** of the
    /// old exclusion and the new exclusion, not whether it is deferred (a file loaded by hand is
    /// not deferred, but it also matched the old exclusion).
    pub fn apply_config(state: &mut WindowState, config: &crate::domain::config::AppConfig) {
        let next = crate::application::preview_exclusion::PreviewExclusion::from_config(config);
        if next == state.ui.layout_state.preview_exclusion {
            return;
        }
        // Take the material for the decision from the **identity of the target being shown**. The
        // request (`preview_request`) is erased by `forget_text_source` when a non-text result
        // such as an image or a PDF arrives, so looking at it would treat a file whose display has
        // finished as "no file shown", and it would vanish on an unrelated change.
        let layout = &state.ui.layout_state;
        let shown_file = match layout.preview_shown.as_ref() {
            Some(PreviewShown::File { path, name, .. }) => Some((path.clone(), name.clone())),
            _ => None,
        };
        let changed = match shown_file {
            Some((path, name)) => {
                let pane_index = state.ui.pane_manager.active_pane_index();
                let folder = state.ui.pane_manager.panes[pane_index].get_current_path();
                Self::holds_back(&layout.preview_exclusion, folder, &path, &name)
                    != Self::holds_back(&next, folder, &path, &name)
            }
            // No file is shown (folder information, multiple selection). Re-showing does not throw
            // a job, so redraw without comparing the decisions (whether the folder's icon is
            // looked up can change).
            None => true,
        };
        state.ui.layout_state.preview_exclusion = next;
        if changed {
            state.ui.layout_state.preview_shown = None;
            Self::update_for_selection(state, state.ui.pane_manager.active_pane_index());
        }
    }

    /// Submits a preview generation job (the common part of the submission route of #795).
    ///
    /// It advances the generation, cancels the old job and forgets the decoding source before
    /// throwing. **The full-text load (#2002) also goes through here** — the only differences
    /// between the selection-driven first submission and the full-text re-read are the limit the
    /// request holds and carrying over the character encoding; the steps of generation,
    /// cancellation and the "Loading…" display do not change at all.
    ///
    /// `pending_encoding` is the character-encoding choice to restore when the result arrives
    /// (only the full-text load passes it). **It is received as an argument to avoid an
    /// ordering accident** — `forget_text_source` discards the current choice, so if the caller
    /// stored it beforehand, the stored value would vanish with it.
    fn submit_preview(
        state: &mut WindowState,
        request: PreviewRequest,
        pending_encoding: Option<TextEncoding>,
    ) {
        let target = Self::bump_generation(state);
        Self::cancel_in_flight(state);
        Self::forget_text_source(state);
        // Remember the submitted request itself so that the full-text load can throw the same
        // request again (#2002). Place it **after** `forget_text_source` (that one also forgets
        // the request, so placing it before would erase it).
        state.ui.layout_state.preview_request = Some(request.clone());
        state.ui.layout_state.preview_pending_encoding = pending_encoding;
        if let Some(jm) = state.services.job_manager.as_ref() {
            let job_id =
                jm.request_preview(target, request, state.services.preview_resolver.clone());
            state.ui.layout_state.preview_in_flight = Some(job_id);
        }
        // While generating, show "Loading…" (to fill the perceived delay of images/text). The
        // details are kept.
        Self::show_message(state, crate::fl!("preview-loading"));
    }

    /// "Load the Whole Text" (`IDM_PREVIEW_LOAD_FULL`, #2002).
    ///
    /// Re-reads the file currently shown with [`TEXT_PREVIEW_FULL_LIMIT_BYTES`]. When the text is
    /// not truncated, or something other than text is shown, it returns with a toast — not
    /// blocking it with `Command::enabled` is for the same reason as #1361, so as not to bring the
    /// preview's internal state into `CommandContext` (in the right-click menu the item itself is
    /// disabled).
    ///
    /// **The manual character-encoding choice is carried over.** It is a re-read of the same file,
    /// so returning to automatic detection just by reading the full text right after choosing
    /// Shift_JIS would look like the choice being reset.
    pub fn load_full_text(state: &mut WindowState) {
        use crate::presentation::components::toast_notification::ToastOptions;

        // It is meaningful only while truncated text is shown. When there is no decoding source
        // (something other than text / nothing shown) or everything has already been read, do
        // nothing.
        let truncated = Self::is_active(state)
            && state
                .ui
                .layout_state
                .preview_text_source
                .as_ref()
                .is_some_and(|s| s.truncated);
        if !truncated {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-load-full-unavailable"
                )));
            }
            return;
        }
        let Some(mut request) = state.ui.layout_state.preview_request.clone() else {
            return;
        };
        // If it was already read as the full text and still truncated (= a file that also exceeds
        // the full-text limit), re-reading would cut at the same place. It would pay the cost of
        // the re-read for no change, so guide the user to an external viewer.
        if request.text_limit >= TEXT_PREVIEW_FULL_LIMIT_BYTES {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-load-full-limit"
                )));
            }
            return;
        }
        request.text_limit = TEXT_PREVIEW_FULL_LIMIT_BYTES;
        let keep_encoding = state.ui.layout_state.preview_encoding_override;
        Self::submit_preview(state, request, keep_encoding);
    }

    /// Shows the digest of multiple marks (count + total size) in the center. The details strip is
    /// cleared. The total size is for files only (a folder has no size;
    /// [`SelectionSummary::size`]).
    fn show_multi_digest(state: &mut WindowState, summary: SelectionSummary) {
        let msg = crate::fl!(
            "preview-multi",
            count = summary.count,
            size = format_size(summary.size)
        );
        Self::set_window_title(state, msg.clone());
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(None);
            host.set_content(PreviewContent::Message(msg));
        }
    }

    /// Shows the folder information (the target folder or the current folder) as meta. The details
    /// strip is cleared.
    fn show_folder_info(state: &mut WindowState, pane_index: usize, folder: Option<FileItem>) {
        let (title, icon_path, lines) = Self::folder_info(state, pane_index, folder);
        Self::set_window_title(state, title.clone());
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_details(None);
            host.set_content(PreviewContent::Meta {
                icon_path,
                title,
                lines,
            });
        }
    }

    /// The heading, icon source and lines of the folder information. The heading of both the
    /// subfolder and the current folder passes through `safe_title` once, at the end (#1987,
    /// #2919). Applying it per branch let one branch show a disguised name as is.
    fn folder_info(
        state: &WindowState,
        pane_index: usize,
        folder: Option<FileItem>,
    ) -> (String, Option<std::path::PathBuf>, Vec<String>) {
        let pane = &state.ui.pane_manager.panes[pane_index];
        let (title, icon_path, lines) = if let Some(dir) = folder {
            // The focused subfolder: name + type + modified time.
            let icon_path = Self::folder_icon_path(state, &dir.path);
            let mut lines = vec![crate::fl!("file-type-dir")];
            if let Some(m) = dir.last_modified {
                let dt: chrono::DateTime<chrono::Local> = m.into();
                lines.push(dt.format("%Y/%m/%d %H:%M").to_string());
            }
            (dir.name, icon_path, lines)
        } else {
            // No target → the current folder: name + type + item count (excluding `..`).
            let current = pane.get_current_path().clone();
            let title = current
                .file_name()
                .unwrap_or_else(|| current.to_string_lossy().to_string());
            let item_count = Self::current_folder_item_count(pane);
            let current_pb = std::path::PathBuf::from(current.to_string_lossy().to_string());
            let icon_path = Self::folder_icon_path(state, &current_pb);
            let lines = vec![
                crate::fl!("file-type-dir"),
                crate::fl!("preview-folder-items", count = item_count),
            ];
            (title, icon_path, lines)
        };
        (safe_title(title), icon_path, lines)
    }

    /// The source of the system icon drawn in the folder information. A virtual path and a folder
    /// matching a location of an exclusion pattern (#1471) give `None` — the icon is looked up with
    /// `SHGetFileInfoW` on every draw, so even if a slow share was meant to be excluded, the UI
    /// thread would be made to wait here.
    fn folder_icon_path(state: &WindowState, path: &std::path::Path) -> Option<std::path::PathBuf> {
        let skip = Self::path_is_virtual(path)
            || state.ui.layout_state.preview_exclusion.excludes_place(path);
        (!skip).then(|| path.to_path_buf())
    }

    /// Builds the selected file's detail information rows (type/size/modified time/attributes),
    /// already localized (#796).
    fn build_details(item: &FileItem) -> PreviewDetails {
        let rows = vec![
            (crate::fl!("preview-details-type"), Self::type_text(item)),
            (crate::fl!("preview-details-size"), format_size(item.size)),
            (
                crate::fl!("preview-details-modified"),
                Self::modified_text(item),
            ),
            (
                crate::fl!("preview-details-attributes"),
                Self::attributes_text(item.attributes),
            ),
        ];
        PreviewDetails {
            title: safe_title(item.name.clone()),
            rows,
        }
    }

    /// The summary of the operation target and the cursor row (excluding `..`). The shared entry so
    /// that the preview and the Details tab decide the target with the **same decision** (#1507).
    ///
    /// While the cursor is on the advance's landing row (`preview_advanced_to`, #2430), the summary
    /// is emptied even if two or more marks remain, so that the cursor row is shown. When the
    /// cursor leaves, the mark is dropped. The mark is window-wide, so the view that advanced is
    /// also checked. With the path alone, when the focus moves to the opposite pane or another tab
    /// that has the same folder open, the digest would vanish on the side that did not advance.
    fn selection_target(
        state: &mut WindowState,
        pane_index: usize,
    ) -> (SelectionSummary, Option<FileItem>) {
        let tab = state.ui.pane_manager.panes[pane_index].active_tab();
        let view_id = tab.view_id;
        let mut summary = SelectionSummary::default();
        let mut focused: Option<FileItem> = None;
        if let Some(lv) = tab.list_view.as_ref() {
            // The same summary as the status bar (the marks, otherwise the cursor row; #2430).
            summary = lv.selection_summary();
            focused = lv
                .get_focused_item_index()
                .and_then(|index| lv.item_at(index as usize))
                .filter(|it| it.file_type != FileType::ParentDir);
        }
        let on_advanced_row = Self::is_advanced_row(state, view_id, focused.as_ref());
        if on_advanced_row {
            summary = SelectionSummary::default();
        } else {
            state.ui.layout_state.preview_advanced_to = None;
        }
        (summary, focused)
    }

    /// Whether the cursor row is the advance's landing row (`preview_advanced_to`, #2430).
    /// `view_id` is the view being looked at.
    fn is_advanced_row(
        state: &WindowState,
        view_id: crate::application::roles_updater::ViewId,
        focused: Option<&FileItem>,
    ) -> bool {
        state
            .ui
            .layout_state
            .preview_advanced_to
            .as_ref()
            .is_some_and(|(advanced_view, path)| {
                *advanced_view == view_id && focused.is_some_and(|it| &it.path == path)
            })
    }

    /// Whether the pane's cursor is on the advance's landing row (read-only; the mark is not
    /// dropped). In the meantime the Details tab shows the landing row even with two or more
    /// marks, so the tag target (`TagController::details_targets`) is aligned with this too
    /// (PR#2610 review P2).
    pub(crate) fn on_advanced_row(state: &WindowState, pane_index: usize) -> bool {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return false;
        };
        let tab = pane.active_tab();
        let focused = tab.list_view.as_ref().and_then(|lv| {
            lv.get_focused_item_index()
                .and_then(|index| lv.item_at(index as usize))
        });
        Self::is_advanced_row(state, tab.view_id, focused.as_ref())
    }

    /// Has the Details tab rebuilt (#1507). It drops the identity and then re-shows. The shared
    /// entry for routes where **the content changes even though the selection is the same**, such
    /// as attaching/detaching tags, the theme, the locale, and the arrival of metadata. If the
    /// Details tab is not shown, it does nothing (only the identity is dropped).
    pub fn refresh_info(state: &mut WindowState) {
        state.ui.layout_state.info_shown = None;
        if Self::is_active(state) && state.ui.layout_state.side_pane_tab == SidePaneTab::Details {
            Self::show_info(state, state.ui.pane_manager.active_pane_index());
        }
    }

    /// The base of the Details tab's "Location". For search results (`search://`) it is the
    /// search's origin; otherwise it is the current path.
    fn location_base(current: &VirtualPath) -> &VirtualPath {
        match current {
            VirtualPath::Search { base, .. } => base,
            other => other,
        }
    }

    /// The "Location" of an item in search results or a recursive enumeration: joins the
    /// relative directory decided by the enumeration side onto the base's display. The separator
    /// is `/` if the base is URL-shaped (contains `://`), otherwise `\`. If there is already a
    /// separator at the end, it is not doubled.
    ///
    /// An absolute location (one that has a `root`; a list without an origin such as the
    /// cross-tag view, #1772) is the whole of the location itself, so it is not joined with the
    /// base.
    fn joined_location(
        base_text: &str,
        relative_dir: Option<&crate::domain::file_system::RelativeLocation>,
    ) -> String {
        match relative_dir {
            None => base_text.to_string(),
            Some(r) if r.root().is_some() => r.display().to_string(),
            Some(r) => Self::join_location_text(base_text, r.display()),
        }
    }

    /// The string-joining part of [`joined_location`](Self::joined_location) (pure).
    fn join_location_text(base_text: &str, relative: &str) -> String {
        if relative.is_empty() {
            return base_text.to_string();
        }
        let sep = if base_text.contains("://") { '/' } else { '\\' };
        if base_text.ends_with(['/', '\\']) {
            format!("{base_text}{relative}")
        } else {
            format!("{base_text}{sep}{relative}")
        }
    }

    /// Builds the content of the Details tab (#1507) and hands it to the host. It uses only values
    /// the list holds and does no I/O (`Path::exists()` and the like stall for tens of seconds on a
    /// NAS).
    pub(super) fn show_info(state: &mut WindowState, pane_index: usize) {
        // Do nothing if the identity of what is shown is the same as last time. The comparison key
        // is built without scanning the rows (the marks are looked at by generation), so moving the
        // cursor while two or more are marked runs neither a scan of all marked rows nor a tag
        // check.
        let (summary, focused) = Self::selection_target(state, pane_index);
        let pane = &state.ui.pane_manager.panes[pane_index];
        let mark_epoch = pane
            .active_tab()
            .list_view
            .as_ref()
            .map_or(0, |lv| lv.mark_epoch());
        let shape = if summary.count >= 2 {
            InfoShape::Multi { mark_epoch }
        } else if let Some(item) = focused.as_ref() {
            InfoShape::Item {
                path: item.path.clone(),
                size: item.size,
                modified: item.last_modified,
                attributes: item.attributes,
                created: item.created,
                mark_epoch,
            }
        } else {
            InfoShape::Folder
        };
        let shown = InfoShown {
            pane: pane_index,
            view_id: pane.active_tab().view_id,
            folder_url: pane.get_current_path().to_canonical_url(),
            shape,
        };
        let listing = pane.active_tab().streaming_listing.is_some();
        if state.ui.layout_state.info_shown.as_ref() == Some(&shown) {
            if !listing {
                state.ui.layout_state.info_scroll_parked = None;
            }
            return;
        }

        // The targets to read in the background (only a local real item on the one cursor row).
        let single = focused.as_ref().filter(|_| summary.count < 2);
        let info_target = single.and_then(|item| Self::info_metadata_target(pane, item));
        let links_target = single.and_then(|item| Self::info_links_target(pane, item));
        Self::sync_info_metadata(state, info_target);
        Self::sync_info_links(state, links_target);
        let scroll = Self::info_scroll_for(state, shown.target(), listing);

        let pane = &state.ui.pane_manager.panes[pane_index];
        let metadata = state.ui.layout_state.info_metadata.as_ref().map(|(_, m)| m);
        let links = state
            .ui
            .layout_state
            .info_links
            .as_ref()
            .and_then(|(_, info)| info.as_ref());
        // For search results (`search://…`) the base is the origin's display, not the URL.
        let base = Self::location_base(pane.get_current_path());
        let base_text = Self::current_location_text(base);
        let mut view = if summary.count >= 2 {
            Self::build_info(InfoTarget::Multi(summary), None, None)
        } else if let Some(item) = focused.as_ref() {
            // The location joins the relative directory decided by the enumeration side (search
            // results, recursive enumeration) onto the base; the base if there is none.
            // `item.path.parent()` is not used — with GD/Box flat IDs the path does not represent
            // the location.
            let location = Self::joined_location(&base_text, item.relative_dir.as_ref());
            Self::build_info(InfoTarget::Item { item, location }, links, metadata)
        } else {
            let name = base
                .file_name()
                .unwrap_or_else(|| base.to_string_lossy().to_string());
            Self::build_info(
                InfoTarget::Folder {
                    name,
                    location: base_text,
                },
                None,
                None,
            )
        };
        view.tags = Self::build_info_tags(state, pane_index);
        Self::set_window_title(state, view.title.clone());
        state.ui.layout_state.info_view = Some(view.clone());
        state.ui.layout_state.info_shown = Some(shown);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_info(Some(view), scroll);
        }
    }

    /// The scroll position `target` starts with (#3382): the current one if it is already shown,
    /// the one from before the listing if it is back after a listing in parts, otherwise the top.
    /// `listing`: the listing of the tab shown is still arriving.
    fn info_scroll_for(
        state: &mut WindowState,
        target: super::layout_state::InfoTargetId,
        listing: bool,
    ) -> i32 {
        let current = state
            .ui
            .ui_components
            .preview_host
            .as_ref()
            .map_or(0, |host| host.info_scroll());
        let layout = &mut state.ui.layout_state;
        let previous = layout.info_target.replace(target.clone());
        if previous.as_ref() == Some(&target) {
            if !listing {
                layout.info_scroll_parked = None;
            }
            return current;
        }
        if listing && layout.info_scroll_parked.is_none() {
            layout.info_scroll_parked = previous.map(|previous| (previous, current));
        }
        let scroll = layout
            .info_scroll_parked
            .as_ref()
            .filter(|(parked, _)| *parked == target)
            .map_or(0, |(_, scroll)| *scroll);
        if !listing {
            layout.info_scroll_parked = None;
        }
        scroll
    }

    /// The Details tab's tag section (#1507). The targets are [`TagController::details_targets`]
    /// (the same as the target the details are showing), and if empty (the tag feature is
    /// unavailable, or a folder is displayed) the whole section is not shown.
    fn build_info_tags(state: &WindowState, pane_index: usize) -> Option<InfoTagSection> {
        use super::TagController;
        let targets = TagController::details_targets(state, pane_index);
        if targets.is_empty() {
            return None;
        }
        let tags = TagController::details_tags(state, &targets)
            .into_iter()
            .map(|(tag, removable)| InfoTag {
                id: tag.id.as_str().to_string(),
                name: crate::domain::suspicious_name::display_safe(&tag.name).into_owned(),
                color: state.ui.tags.color_for(tag.color),
                removable,
            })
            .collect();
        Some(InfoTagSection {
            heading: crate::fl!("info-row-tags"),
            none_label: crate::fl!("info-tags-none"),
            add_label: crate::fl!("info-tag-add"),
            more_label: |count| crate::fl!("info-other-names-more", count = count),
            tags,
        })
    }

    /// Whether the Details tab reads metadata for it. Only real files; directories and virtual
    /// paths (cloud, archive, etc.) are out of scope — aligned with what the column resolution
    /// (`MetadataResolver`) excludes. Returns the identity key ([`InfoKey`]) and the `RoleItem` to
    /// hand to the job.
    fn info_metadata_target(
        pane: &crate::presentation::components::pane::Pane,
        item: &FileItem,
    ) -> Option<(InfoKey, crate::application::roles_updater::RoleItem)> {
        if item.file_type.is_dir() {
            return None;
        }
        let current = pane.get_current_path();
        let role = super::roles_controller::build_role_item(0, item, current, 0, None)?;
        if role.is_virtual {
            return None;
        }
        let key = InfoKey {
            folder_url: current.to_canonical_url(),
            path: item.path.clone(),
            size: item.size,
            modified: item.last_modified,
        };
        Some((key, role))
    }

    /// Aligns the Details tab's metadata state with the target (it comes from `show_info`).
    ///
    /// If it is the same as the target already read or the target awaiting a result, nothing
    /// happens (it does not resubmit on every redraw). If it is a different item, it cancels the
    /// old job, advances the generation and submits anew. If there is no target, the value that
    /// was read is discarded too.
    ///
    /// The same item with another size or time is read again with the previous value kept, so the
    /// rows do not disappear while a file is being written (#3384). A read that is running is not
    /// cancelled: its completion redraws, which comes back here and submits the next one. A file that
    /// was replaced (`info_metadata_replaced`) is read again even with the same size and time.
    fn sync_info_metadata(
        state: &mut WindowState,
        target: Option<(InfoKey, crate::application::roles_updater::RoleItem)>,
    ) {
        let Some((key, role)) = target else {
            Self::cancel_info(state);
            state.ui.layout_state.info_metadata = None;
            return;
        };
        let layout = &state.ui.layout_state;
        let held = layout.info_metadata.as_ref().map(|(k, _)| k);
        let pending = layout.info_pending.as_ref().map(|(k, _)| k);
        let is_read = held == Some(&key) && !layout.info_metadata_replaced;
        if pending.map_or(is_read, |k| k.same_item(&key)) {
            return;
        }
        if !held.is_some_and(|k| k.same_item(&key)) {
            Self::cancel_info(state);
            state.ui.layout_state.info_metadata = None;
        }
        Self::submit_info_metadata(state, key, role);
    }

    /// Submits the reading of the metadata. **The only place that submits it.**
    fn submit_info_metadata(
        state: &mut WindowState,
        key: InfoKey,
        role: crate::application::roles_updater::RoleItem,
    ) {
        let layout = &mut state.ui.layout_state;
        layout.info_metadata_retry = None;
        layout.info_metadata_stale = false;
        layout.info_generation.0 = layout.info_generation.0.wrapping_add(1);
        layout.info_pending = Some((key, role.clone()));
        let generation = layout.info_generation;
        if let Some(jm) = state.services.job_manager.as_ref() {
            let job_id = jm.request_info_metadata(
                generation,
                role,
                state.services.metadata_resolver.clone(),
                state.services.info_metadata_notifier.clone(),
            );
            state.ui.layout_state.info_in_flight = Some(job_id);
        }
    }

    /// Cancels the Details tab's metadata read. It stops the job and advances the generation to
    /// discard late-arriving results. If nothing was submitted, it does nothing. A value kept from
    /// before a failed or unfinished read is dropped, so that showing the item again reads it.
    fn cancel_info(state: &mut WindowState) {
        let layout = &mut state.ui.layout_state;
        if layout.info_metadata_retry.take().is_some() || layout.info_pending.is_some() {
            layout.info_metadata = None;
        }
        let in_flight = layout.info_in_flight.take();
        if in_flight.is_none() && layout.info_pending.is_none() {
            return;
        }
        layout.info_pending = None;
        layout.info_generation.0 = layout.info_generation.0.wrapping_add(1);
        if let Some(old) = in_flight
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(old);
        }
    }

    /// Receipt of `AppMessage::InfoMetadataReady` (#1507). Only a result whose generation matches
    /// is adopted, and if the Details tab is shown it is redrawn. The redraw (`show_info`) submits
    /// another read only if the size or the time changed in the meantime (#3384).
    pub fn handle_info_metadata_ready(
        state: &mut WindowState,
        payload: crate::application::job_manager::InfoMetadataPayload,
    ) {
        if payload.target != state.ui.layout_state.info_generation {
            return;
        }
        let layout = &mut state.ui.layout_state;
        if layout.info_in_flight == Some(payload.job_id) {
            layout.info_in_flight = None;
        }
        let Some((key, role)) = layout.info_pending.take() else {
            return;
        };
        let stale = std::mem::take(&mut layout.info_metadata_stale);
        // Keep what was read before the other program opened the file (#3384), unless that was
        // another file. A read that found nothing in a version that has changed since says nothing
        // about the current one either.
        if payload.in_use || (stale && payload.metadata.is_none()) {
            // Taken, so that the redraw below does not read a file in use over and over.
            let discard = payload.in_use && std::mem::take(&mut layout.info_metadata_replaced);
            let kept = layout
                .info_metadata
                .take()
                .filter(|_| !discard)
                .map_or_else(Default::default, |(_, value)| value);
            layout.info_metadata = Some((key.clone(), kept));
            layout.info_metadata_retry = Some((key, role));
            Self::refresh_info(state);
            if stale {
                Self::retry_info_metadata(state);
            }
            return;
        }
        layout.info_metadata_replaced = false;
        // Even when there was no value (`None`), hold an empty value as "finished reading". Without
        // it, the key would mismatch on every redraw and resubmission would continue.
        layout.info_metadata = Some((key, payload.metadata.unwrap_or_default()));
        Self::refresh_info(state);
    }

    /// Whether the Details tab reads the links (#3373) and the named streams (#3374) of it: any
    /// file or folder, because a folder can have streams too. Virtual paths are out of scope, as
    /// in [`Self::info_metadata_target`].
    fn info_links_target(
        pane: &crate::presentation::components::pane::Pane,
        item: &FileItem,
    ) -> Option<InfoKey> {
        let current = pane.get_current_path();
        let role = super::roles_controller::build_role_item(0, item, current, 0, None)?;
        (!role.is_virtual).then(|| InfoKey {
            folder_url: current.to_canonical_url(),
            path: item.path.clone(),
            size: item.size,
            modified: item.last_modified,
        })
    }

    /// Aligns the Details tab's link information with the target (#3373). A target that is the
    /// same as the one read or being read is not submitted again. The same item with another size
    /// or time is read again with the previous rows kept (#3384).
    fn sync_info_links(state: &mut WindowState, target: Option<InfoKey>) {
        let layout = &mut state.ui.layout_state;
        if layout.info_links.as_ref().map(|(k, _)| k) == target.as_ref() {
            return;
        }
        if let Some((held, _)) = layout.info_links.as_mut()
            && let Some(key) = target.as_ref().filter(|key| held.same_item(key))
        {
            *held = key.clone();
            layout.info_links_stale = true;
            Self::reread_stale_links(state);
            return;
        }
        Self::clear_info_links(state);
        if let Some(key) = target {
            let path = key.path.clone();
            state.ui.layout_state.info_links = Some((key, None));
            Self::submit_info_links(state, path);
        }
    }

    /// Submits the reading of the link information. **The only place that submits it.**
    fn submit_info_links(state: &mut WindowState, path: std::path::PathBuf) {
        let layout = &mut state.ui.layout_state;
        layout.info_links_stale = false;
        layout.info_links_generation.0 = layout.info_links_generation.0.wrapping_add(1);
        let generation = layout.info_links_generation;
        if let Some(jm) = state.services.job_manager.as_ref() {
            let job_id = jm.request_info_links(
                generation,
                path,
                state.services.link_info_reader.clone(),
                state.services.info_links_notifier.clone(),
            );
            state.ui.layout_state.info_links_in_flight = Some(job_id);
        }
    }

    /// Stops the reading of the link information, discards late results and drops the value.
    fn clear_info_links(state: &mut WindowState) {
        let layout = &mut state.ui.layout_state;
        layout.info_links = None;
        layout.info_links_stale = false;
        layout.info_links_generation.0 = layout.info_links_generation.0.wrapping_add(1);
        if let Some(old) = layout.info_links_in_flight.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(old);
        }
    }

    /// The listing changed, so the link information held from before it (#3373), and a metadata read
    /// that is still running (#3384), can be out of date. Called before the selection is
    /// synchronized: a target submitted by that is read after the change and needs no second read.
    pub(super) fn mark_info_stale(state: &mut WindowState) {
        let layout = &mut state.ui.layout_state;
        layout.info_metadata_stale = layout.info_pending.is_some();
        layout.info_links_stale = layout.info_links.is_some();
    }

    /// Called with the events under `root`, before the diff made from them is applied. Notes whether
    /// another file took the place of the one whose metadata is held (#3384): a file that appears
    /// under a name that was already there, as when a program saves to a new file and renames it.
    pub(super) fn note_replaced_file(
        state: &mut WindowState,
        pane_index: usize,
        root: &std::path::Path,
        events: &[crate::domain::watcher::FsEvent],
    ) {
        use crate::domain::watcher::FsEvent;
        let layout = &state.ui.layout_state;
        let Some((held, _)) = layout.info_metadata.as_ref() else {
            return;
        };
        let held = held.path.to_string_lossy().to_lowercase();
        let replaced = events.iter().any(|event| match event {
            FsEvent::Added(name) | FsEvent::Renamed { new_name: name, .. } => {
                root.join(name).to_string_lossy().to_lowercase() == held
            }
            _ => false,
        });
        if !replaced || pane_index != state.ui.pane_manager.active_pane_index() {
            return;
        }
        // A read that is running may be of the file that is gone: drop it with the held value, so
        // that every read from here on is of the new file.
        if state.ui.layout_state.info_pending.is_some() {
            Self::cancel_info(state);
        }
        // The new file can have the same size and time, so what is shown would pass for current.
        state.ui.layout_state.info_shown = None;
        state.ui.layout_state.info_metadata_replaced = true;
    }

    /// Brings the Details tab in line with a list that a watch diff just changed (#3384). The
    /// Preview tab is left alone: it would load the file again after every write.
    ///
    /// The links are marked because a name added to or removed from this folder changes the link
    /// information of the other names, whose own rows do not change (#3373).
    pub(super) fn sync_after_watch_diff(state: &mut WindowState, pane_index: usize) {
        Self::mark_info_stale(state);
        if Self::is_active(state) && state.ui.layout_state.side_pane_tab == SidePaneTab::Details {
            Self::show_info(state, pane_index);
        }
        Self::reread_stale_info(state);
    }

    /// Reads again what is out of date after the list changed: metadata that could not be read
    /// because the file was in use (#3384), and the link information.
    pub(super) fn reread_stale_info(state: &mut WindowState) {
        Self::retry_info_metadata(state);
        Self::reread_stale_links(state);
    }

    /// Reads the metadata again if the last read found the file in use (#3384).
    fn retry_info_metadata(state: &mut WindowState) {
        if let Some((key, role)) = state.ui.layout_state.info_metadata_retry.take() {
            Self::submit_info_metadata(state, key, role);
        }
    }

    /// Reads the link information again if it is out of date (#3373), keeping the rows on screen
    /// until the new result. While a reading is running it waits for it to finish, so readings of
    /// a target that does not answer do not pile up.
    fn reread_stale_links(state: &mut WindowState) {
        let layout = &state.ui.layout_state;
        if !layout.info_links_stale || layout.info_links_in_flight.is_some() {
            return;
        }
        if let Some((key, _)) = layout.info_links.as_ref() {
            let path = key.path.clone();
            Self::submit_info_links(state, path);
        }
    }

    /// Receipt of `AppMessage::InfoLinksReady` (#3373). Only a result whose generation matches is
    /// adopted.
    pub fn handle_info_links_ready(
        state: &mut WindowState,
        payload: crate::application::job_manager::InfoLinksPayload,
    ) {
        let layout = &mut state.ui.layout_state;
        if payload.target != layout.info_links_generation {
            return;
        }
        if payload.finished {
            layout.info_links_in_flight = None;
        }
        if let Some((_, shown)) = layout.info_links.as_mut() {
            let mut info = payload.info;
            // Reading the same link again: keep the state shown so far until the target has been
            // checked.
            if let Some(new) = info.as_mut().and_then(|i| i.pointer.as_mut())
                && let Some(old) = shown.as_ref().and_then(|i| i.pointer.as_ref())
                && new.state.is_none()
                && (new.kind, &new.target) == (old.kind, &old.target)
            {
                new.state = old.state;
            }
            if *shown != info {
                *shown = info;
                Self::refresh_info(state);
            }
        }
        Self::reread_stale_links(state);
    }

    /// The location of the current folder for display. It is built the same as the address bar
    /// (#2415), but the Shell display-name query (I/O) is not passed.
    fn current_location_text(current: &VirtualPath) -> String {
        crate::presentation::breadcrumb::address_bar_view(
            current,
            None,
            |_| None,
            crate::infrastructure::known_folder_names::localized_name,
        )
        .text
    }

    /// Builds the Details tab's heading and rows, already localized (pure; no I/O).
    fn build_info(
        target: InfoTarget,
        links: Option<&crate::domain::link::LinkInfo>,
        metadata: Option<&crate::domain::item_metadata::ItemMetadata>,
    ) -> InfoView {
        match target {
            InfoTarget::Item { item, location } => {
                let mut rows = vec![
                    InfoRow::text(crate::fl!("preview-details-type"), Self::type_text(item)),
                    InfoRow::text(
                        crate::fl!("info-row-location"),
                        crate::domain::suspicious_name::display_safe(&location).into_owned(),
                    ),
                ];
                // A folder has no size (the list's `size` is 0), so omit it.
                if !item.file_type.is_dir() {
                    rows.push(InfoRow::text(
                        crate::fl!("preview-details-size"),
                        format_size(item.size),
                    ));
                }
                // An FS / item with no creation time omits the whole row (do not line up
                // "Unknown").
                if let Some(created) = item.created {
                    let dt: chrono::DateTime<chrono::Local> = created.into();
                    rows.push(InfoRow::text(
                        crate::fl!("info-row-created"),
                        dt.format("%Y/%m/%d %H:%M").to_string(),
                    ));
                }
                rows.push(InfoRow::text(
                    crate::fl!("preview-details-modified"),
                    Self::modified_text(item),
                ));
                rows.push(InfoRow::text(
                    crate::fl!("preview-details-attributes"),
                    Self::attributes_text(item.attributes),
                ));
                if let Some(links) = links {
                    rows.extend(Self::link_rows(links));
                    if let Some(streams) = &links.streams {
                        rows.extend(Self::stream_rows(streams));
                    }
                }
                if let Some(metadata) = metadata {
                    rows.extend(Self::metadata_rows(metadata));
                }
                InfoView {
                    title: safe_title(item.name.clone()),
                    rows,
                    tags: None,
                }
            }
            InfoTarget::Multi(summary) => InfoView {
                title: crate::fl!("info-title-multi", count = summary.count),
                rows: vec![
                    InfoRow::text(crate::fl!("info-row-count"), summary.count.to_string()),
                    InfoRow::text(crate::fl!("info-row-total-size"), format_size(summary.size)),
                ],
                tags: None,
            },
            InfoTarget::Folder { name, location } => InfoView {
                title: safe_title(name),
                rows: vec![InfoRow::text(
                    crate::fl!("info-row-location"),
                    crate::domain::suspicious_name::display_safe(&location).into_owned(),
                )],
                tags: None,
            },
        }
    }

    /// The link rows (#3373).
    ///
    /// The pointer rows come first (kind, target, and the state only while the target is missing or
    /// could not be checked), then the hard-link rows (the count, the other names with the label on
    /// the first only, and the "N more" line). Every path goes through `display_safe`.
    fn link_rows(links: &crate::domain::link::LinkInfo) -> Vec<InfoRow> {
        use crate::domain::link::{LinkTargetState, PointerKind};
        let safe = |path: &std::path::Path| {
            crate::domain::suspicious_name::display_safe(&path.to_string_lossy()).into_owned()
        };
        let mut rows = Vec::new();
        if let Some(pointer) = &links.pointer {
            let kind = match pointer.kind {
                PointerKind::Symbolic => crate::fl!("info-link-symbolic"),
                PointerKind::Junction => crate::fl!("info-link-junction"),
            };
            rows.push(InfoRow::text(crate::fl!("info-row-link-type"), kind));
            rows.push(InfoRow::path(
                crate::fl!("info-row-link-target"),
                safe(&pointer.target),
            ));
            let state = match pointer.state {
                Some(LinkTargetState::Missing) => Some(crate::fl!("info-link-target-missing")),
                Some(LinkTargetState::Unchecked) => Some(crate::fl!("info-link-target-unchecked")),
                Some(LinkTargetState::Exists) | None => None,
            };
            if let Some(state) = state {
                rows.push(InfoRow::text(crate::fl!("info-row-link-state"), state));
            }
        }
        if let Some(hard) = &links.hard_links {
            rows.push(InfoRow::text(
                crate::fl!("info-row-hard-links"),
                hard.count.to_string(),
            ));
            if let Some(names) = &hard.other_names {
                for (i, name) in names.iter().enumerate() {
                    let label = if i == 0 {
                        crate::fl!("info-row-other-names")
                    } else {
                        String::new()
                    };
                    rows.push(InfoRow::path(label, safe(name)));
                }
                let unlisted = hard.unlisted();
                if unlisted > 0 {
                    rows.push(InfoRow::text(
                        String::new(),
                        crate::fl!("info-other-names-more", count = unlisted),
                    ));
                }
            }
        }
        rows
    }

    /// The named-stream rows (#3374): the label on the first row only, `name (size)` per stream
    /// (a size of 0 is shown too), and the "N more" line when the pane does not list them all. The
    /// name is a string chosen by whoever wrote the stream, so it goes through `display_safe`.
    fn stream_rows(streams: &crate::domain::link::NamedStreams) -> Vec<InfoRow> {
        let mut rows = Vec::new();
        for (i, stream) in streams.listed.iter().enumerate() {
            let label = if i == 0 {
                crate::fl!("info-row-streams")
            } else {
                String::new()
            };
            rows.push(InfoRow::text(
                label,
                crate::fl!(
                    "info-stream-value",
                    name = crate::domain::suspicious_name::display_safe(&stream.name).into_owned(),
                    size = format_size(stream.size)
                ),
            ));
        }
        let unlisted = streams.unlisted();
        if unlisted > 0 {
            rows.push(InfoRow::text(
                String::new(),
                crate::fl!("info-other-names-more", count = unlisted),
            ));
        }
        rows
    }

    /// The metadata rows (date taken, image dimensions, title, etc.). **Only fields that have a
    /// value** become rows (whether there is a value is per field; deciding per item would line up
    /// rows with no value, #1385). The format is the same `metadata_cell_text` as the column
    /// display, and the labels are the same as the column headings.
    fn metadata_rows(metadata: &crate::domain::item_metadata::ItemMetadata) -> Vec<InfoRow> {
        use crate::domain::item_metadata::{MetadataField, MetadataSortValues};
        let values = MetadataSortValues::from(std::sync::Arc::new(metadata.clone()));
        MetadataField::ALL
            .into_iter()
            .filter(|field| values.has(*field))
            .map(|field| {
                let label_key = match field {
                    MetadataField::DateTaken => "label-col-date-taken",
                    MetadataField::Dimensions => "label-col-dimensions",
                    MetadataField::Title => "label-col-title",
                    MetadataField::Artist => "label-col-artist",
                    MetadataField::Album => "label-col-album",
                    MetadataField::PageCount => "label-col-pages",
                };
                let text = super::roles_controller::metadata_cell_text(field, Some(metadata));
                InfoRow::text(
                    crate::infrastructure::i18n::tr(label_key),
                    // The title and the like are strings inside the file and may contain control
                    // characters and bidirectional controls.
                    crate::domain::suspicious_name::display_safe(&text).into_owned(),
                )
            })
            .collect()
    }

    /// The type label (the same rule as `file_item_roles`). It distinguishes directory / with an
    /// extension / without an extension. The extension goes through `display_safe` (#2946), the
    /// same as the list's Type column.
    fn type_text(item: &FileItem) -> String {
        if item.file_type.is_dir() {
            crate::fl!("file-type-dir")
        } else if let Some(ext) = item.path.extension() {
            let ext = ext.to_string_lossy().to_uppercase();
            crate::fl!(
                "file-type-file",
                ext = crate::domain::suspicious_name::display_safe(&ext).into_owned()
            )
        } else {
            crate::fl!("file-type-file-generic")
        }
    }

    /// The modified-time label (the same format as `file_item_roles`, `%Y/%m/%d %H:%M`). When not
    /// obtained it is "Unknown".
    fn modified_text(item: &FileItem) -> String {
        if let Some(m) = item.last_modified {
            let dt: chrono::DateTime<chrono::Local> = m.into();
            dt.format("%Y/%m/%d %H:%M").to_string()
        } else {
            crate::fl!("file-date-unknown")
        }
    }

    /// Expands the Win32 attribute bits into the read-only/hidden/system labels. When none apply
    /// (including a `0` from cloud/archive) it is "—".
    fn attributes_text(attrs: u32) -> String {
        const READONLY: u32 = 0x1;
        const HIDDEN: u32 = 0x2;
        const SYSTEM: u32 = 0x4;
        let mut parts = Vec::new();
        if attrs & READONLY != 0 {
            parts.push(crate::fl!("preview-attr-readonly"));
        }
        if attrs & HIDDEN != 0 {
            parts.push(crate::fl!("preview-attr-hidden"));
        }
        if attrs & SYSTEM != 0 {
            parts.push(crate::fl!("preview-attr-system"));
        }
        if parts.is_empty() {
            crate::fl!("preview-attr-none")
        } else {
            parts.join(", ")
        }
    }

    /// Decides whether a path is virtual (the system icon cannot be looked up, as with
    /// cloud/archive) (the same heuristic as `pane_controller`).
    fn path_is_virtual(path: &std::path::Path) -> bool {
        let s = path.to_string_lossy();
        s.starts_with("https://")
            || s.starts_with("gdrive://")
            || (path.is_relative() && !VirtualPath::is_shell_parsing_name(&s))
    }

    /// Receipt of `WM_APP` PreviewReady (#795). Only a result whose generation matches is adopted
    /// and drawn to the host.
    pub fn handle_preview_ready(
        state: &mut WindowState,
        payload: crate::application::job_manager::PreviewReadyPayload,
    ) {
        // If the generation mismatches (the selection has already moved), discard it.
        if payload.target != state.ui.layout_state.preview_generation {
            return;
        }
        if state.ui.layout_state.preview_in_flight == Some(payload.job_id) {
            state.ui.layout_state.preview_in_flight = None;
        }
        // Text alone is handled separately. The decoding source's bytes are remembered so that it
        // can be decoded again with a character-encoding choice (#1361) without re-reading.
        if let PreviewResult::Text(text) = payload.result {
            // The choice stored by the full-text load (#2002). It is a different field from
            // `preview_encoding_override`, so these two lines have no ordering constraint (unlike
            // `forget_text_source`, which erases **both**). It is `take`n so that a carry-over,
            // once used, is not carried into the next display.
            let keep = state.ui.layout_state.preview_pending_encoding.take();
            state.ui.layout_state.preview_encoding_override = None;
            state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
                raw: text.raw.clone(),
                truncated: text.truncated,
                encoding: text.encoding,
                // The conclusion at the time of arrival becomes, as it is, the value of "this is
                // what automatic detection would give".
                detected: text.encoding,
            });
            match keep {
                // It is only a re-read of the same file, so show it with the character encoding
                // chosen by hand (#2002). The route that decodes again is the same one as for a
                // choice (#1361).
                Some(encoding) => Self::apply_encoding(state, Some(encoding)),
                None => Self::show_text(state, text),
            }
            Self::content_shown(state);
            return;
        }
        Self::forget_text_source(state);
        let content = Self::map_result(payload.result);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(content);
        }
        Self::content_shown(state);
    }

    /// Called **after the arrived content has been placed** on the host (#2015). The slideshow's
    /// interval is counted anew from here.
    ///
    /// At the point it was re-armed at the merge point of `update_for_selection` it was still
    /// "Loading…", and for the cloud or a large image the generation takes longer than the
    /// interval. **Even the moment of acceptance is still too early** — merely placing the full
    /// text into the EDIT uses hundreds of ms of the UI thread (#2002: about 93 ms/MiB), so arming
    /// before placing it would have that time subtracted from the interval. It is placed **after**
    /// `show_text` / `set_content`, and counting starts once placing has finished (the drawing's
    /// `WM_PAINT` is delivered before `WM_TIMER`, so the next tick always comes after it has been
    /// shown).
    fn content_shown(state: &mut WindowState) {
        super::SlideshowController::on_preview_changed(state);
    }

    /// The preview host reported the settlement of the IPreviewHandler's generation
    /// (`AppMessage::PreviewHandlerSettled`, #1363).
    ///
    /// For the handler family, the [`Self::content_shown`] that `handle_preview_ready` calls after
    /// `set_content` is still only the moment "Loading…" was shown (the generation continues on the
    /// worker). Unless counting restarts from here, where the actual content has been shown, the
    /// slideshow would show it for a shorter time by the time the generation took, or, if the
    /// generation is longer than the interval, advance to the next before it is shown.
    pub fn on_handler_settled(state: &mut WindowState) {
        Self::content_shown(state);
    }

    /// Whether the preview is still waiting for the IPreviewHandler's generation (#1363). The
    /// slideshow does not advance to the next during that time.
    pub fn awaiting_handler(state: &WindowState) -> bool {
        state
            .ui
            .ui_components
            .preview_host
            .as_ref()
            .is_some_and(|h| h.is_awaiting_handler())
    }

    // ─── Manual character-encoding choice (#1361) ─────────────────────────

    /// "Re-display with a specified character encoding" (`IDM_PREVIEW_ENCODING`). It shows the
    /// candidates popup and decodes again with the chosen character encoding **without
    /// re-reading**.
    ///
    /// When text is not being shown, it returns with a toast. Not blocking it with the enabled
    /// condition (`Command::enabled`) is for the same reason as #867, so as not to bring the
    /// preview's internal state into `CommandContext`.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread (it does not take
    /// `WindowState` as an argument because it runs the popup's modal loop, #1725. Command dispatch
    /// calls while holding `&mut WindowState`, so it arrives after posting with
    /// `AppMessage::ShowPopupMenu`).
    pub unsafe fn open_encoding_menu(window: HWND) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::components::toast_notification::ToastOptions;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // If the right pane is hidden, there is no way to specify even if the decoding
                    // source remains. Closing the pane leaves `preview_text_source` as it is, so
                    // without looking here it becomes "the menu opens but nothing happens".
                    let source = Self::is_active(state)
                        .then(|| state.ui.layout_state.preview_text_source.clone())
                        .flatten();
                    let Some(source) = source else {
                        if let Some(toast) = &mut state.ui.toast_manager {
                            toast.show(ToastOptions::warning(crate::fl!(
                                "toast-preview-encoding-unavailable"
                            )));
                        }
                        return None;
                    };
                    let current = state.ui.layout_state.preview_encoding_override;
                    let anchor = Self::popup_anchor(state, window);
                    let theme = &state.ui.theme_state.theme;
                    let builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(MenuIconStyle::from_tokens(
                            theme.colors(),
                            theme.scale(16),
                        ))
                        .with_style(MenuPopupStyle::from_theme(theme));
                    let builder = Self::build_encoding_menu(builder, &source, current);
                    // Carry over the preview at the time of opening (see
                    // `apply_preview_menu_choice`).
                    let opened_at = state.ui.layout_state.preview_generation;
                    Some(PopupRequest::new(builder, window, anchor).with_data(opened_at))
                },
                |state, cmd, opened_at| {
                    Self::apply_preview_menu_choice(state, window, cmd, opened_at);
                    || {}
                },
            );
        }
    }

    /// Runs the item chosen in the preview's popup **only against the same preview as at the time
    /// it was opened** (PR#2008 review P2).
    ///
    /// The popup is a modal loop, and while it is open `AppMessage` re-enters normally (#1725).
    /// So between showing the menu and closing it, a list replacement caused by file watching or
    /// a late-arriving enumeration result can **swap the preview's target for a different file**.
    /// What is re-fetched after `with_state` closes is the "current" state, so if let straight
    /// through, **the operation chosen in A's right-click takes effect on B** — for "Load the
    /// entire text", the I/O of re-reading B up to 8MiB and the UI stall would happen to a file
    /// that was not asked for.
    ///
    /// The identity is looked at by [`PreviewTarget`](crate::application::preview::PreviewTarget)
    /// (the generation of the preview request). It is the generation rather than the displayed
    /// file name because **a re-read of the same file is also a different thing** (during a
    /// re-read the decoding source has been swapped, and the truncation position and the
    /// character-encoding detection result from the time of opening no longer apply). The
    /// generation advances only in `submit_preview` and `invalidate`, and both only mean
    /// "replacing what is shown now".
    ///
    /// It is made a function that is self-contained in its arguments so that the gate can be
    /// measured without running the modal loop (if it were written inside the popup, not a single
    /// line would run unless the whole route were reproduced).
    fn apply_preview_menu_choice(
        state: &mut WindowState,
        window: HWND,
        cmd: usize,
        opened_at: crate::application::preview::PreviewTarget,
    ) {
        // Starting / stopping the slideshow (#2015) comes before the generation gate. While it is
        // running the generation advances on every tick, so placing it after the gate would make it
        // impossible to stop from the right-click. Starting / stopping does not depend on "what is
        // shown now".
        if cmd == menu::IDM_PREVIEW_SLIDESHOW {
            super::SlideshowController::toggle(state);
            return;
        }
        if state.ui.layout_state.preview_generation != opened_at {
            return;
        }
        if cmd == menu::IDM_PREVIEW_LOAD_FULL {
            Self::load_full_text(state);
        } else if cmd == menu::IDM_PREVIEW_LOAD_EXCLUDED {
            Self::load_excluded(state);
        } else if cmd == menu::IDM_PREVIEW_COPY_IMAGE {
            Self::copy_image(state, window);
        } else if cmd == menu::IDM_PREVIEW_COPY_TEXT {
            Self::copy_text(state, window);
        } else if let Some(op) = Self::image_op_for_command(cmd) {
            Self::image_op(state, op);
        } else if cmd == menu::IDM_PREVIEW_NEXT {
            super::preview_advance_controller::PreviewAdvanceController::advance(
                state,
                super::preview_advance_controller::AdvanceDirection::Next,
            );
        } else if cmd == menu::IDM_PREVIEW_PREV {
            super::preview_advance_controller::PreviewAdvanceController::advance(
                state,
                super::preview_advance_controller::AdvanceDirection::Prev,
            );
        } else if let Some(choice) =
            menu::encoding_cmd_index(cmd).and_then(Self::encoding_for_index)
        {
            Self::apply_encoding(state, choice);
        }
    }

    /// Maps a command id to an image operation (#1488). An unknown id gives `None`.
    ///
    /// **It is a pure function because this table is the source of the mismatch where "an
    /// operation different from the pressed item runs".** A failure such as meaning to rotate
    /// right but flipping vertically can only be noticed on a real machine (every item "does
    /// something", so it is only on pressing that one finds it differs).
    fn image_op_for_command(cmd: usize) -> Option<ImageOp> {
        Some(match cmd {
            c if c == menu::IDM_PREVIEW_ROTATE_LEFT => ImageOp::RotateLeft,
            c if c == menu::IDM_PREVIEW_ROTATE_RIGHT => ImageOp::RotateRight,
            c if c == menu::IDM_PREVIEW_FLIP_HORIZONTAL => ImageOp::FlipHorizontal,
            c if c == menu::IDM_PREVIEW_FLIP_VERTICAL => ImageOp::FlipVertical,
            c if c == menu::IDM_PREVIEW_ZOOM_ACTUAL => ImageOp::ActualSize,
            c if c == menu::IDM_PREVIEW_ZOOM_FIT => ImageOp::Fit,
            _ => return None,
        })
    }

    /// Changes the orientation / zoom of the image in the preview (#1488).
    ///
    /// What changes is **only the display**; the file's contents are not rewritten (the original
    /// orientation returns if the selection moves). When there is no target (no image is shown /
    /// the pane is closed), it returns with a toast — the same division as #1361 and #2002: the
    /// command's enabled condition is always true so as not to bring the preview's internal state
    /// into `CommandContext`.
    pub fn image_op(state: &mut WindowState, op: ImageOp) {
        use crate::presentation::components::toast_notification::ToastOptions;

        // An operation that changes the orientation scans one image three times on the UI thread
        // (reading the original DIB → rearranging → writing to the new DIB). The post-decode limit
        // is 40 million pixels (160MB original), so for a large picture it takes a noticeable
        // time. The hourglass is shown, treated the same as the full-text load of #2002. **An
        // operation of zoom only (actual size, fit) just rewrites one piece of state**, so it is
        // not shown — showing the hourglass in a stretch that does not block would only make it
        // vanish the moment the mouse moves, which is pointless.
        let _wait = op.rebuilds_bitmap().then(WaitCursor::show);
        let applied = Self::is_active(state)
            && state
                .ui
                .ui_components
                .preview_host
                .as_mut()
                .is_some_and(|host| host.apply_image_op(op));
        if !applied && let Some(toast) = &mut state.ui.toast_manager {
            toast.show(ToastOptions::warning(crate::fl!(
                "toast-preview-image-unavailable"
            )));
        }
    }

    /// Copies the image in the preview to the clipboard **in the orientation it is seen**
    /// (#1488).
    ///
    /// Copying after rotating/flipping puts the rotated picture on the clipboard (not the original
    /// orientation). The main use of this feature is the flow of adjusting in the preview and then
    /// pasting, and if the original orientation is needed, one can undo the rotation and then
    /// copy.
    pub fn copy_image(state: &mut WindowState, window: HWND) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::itemviews::clipboard;

        // The duplication and the assembly of `CF_DIB` also run two scans over one image (the same
        // reason as [`image_op`]).
        let _wait = WaitCursor::show();
        let snapshot = Self::is_active(state)
            .then(|| {
                state
                    .ui
                    .ui_components
                    .preview_host
                    .as_ref()
                    .and_then(|host| host.image_snapshot())
            })
            .flatten();
        let Some((pixels, width, height)) = snapshot else {
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.show(ToastOptions::warning(crate::fl!(
                    "toast-preview-image-unavailable"
                )));
            }
            return;
        };
        let ok = clipboard::set_clipboard_image(window, &pixels, width, height);
        if let Some(toast) = &mut state.ui.toast_manager {
            toast.show(if ok {
                ToastOptions::info(crate::fl!("toast-preview-image-copied"))
            } else {
                ToastOptions::warning(crate::fl!("toast-preview-copy-image-failed"))
            });
        }
    }

    /// Copies the preview body's selection range (the rectangle takes priority, otherwise the
    /// linear one) to the clipboard (#1362/#2003). The right-click, the command palette, and
    /// `Ctrl+C` when there is a rectangle (the key lane changes it to `IDM_PREVIEW_COPY_TEXT` and
    /// sends it) all come here.
    ///
    /// Unlike `copy_image` ([`Self::copy_image`]) it is **silent on success** — it is an operation
    /// that can be pressed many times with `Ctrl+C` (the same as the EDIT's ordinary copy), so a
    /// toast every time would get in the way at every step. It notifies with a toast only when
    /// nothing was placed, and **the wording is split by cause** (the pane is closed / text is not
    /// shown / there is no selection / the write failed). The command is `enabled: always`, so it
    /// is reachable from the palette in any state.
    pub fn copy_text(state: &mut WindowState, window: HWND) {
        use crate::presentation::components::preview_host::CopyTextOutcome;
        use crate::presentation::components::toast_notification::ToastOptions;

        // `window` is taken to match the signature of `copy_image`, but the write to the clipboard
        // is done with the hwnd the host itself holds, so it is not used here.
        let _ = window;
        let message = if !Self::is_active(state) {
            // A closed pane has no selection. The wording is the same "Show it first" as the
            // advance (#1408).
            Some(crate::fl!("toast-preview-advance-unavailable"))
        } else {
            let outcome = state
                .ui
                .ui_components
                .preview_host
                .as_ref()
                .map_or(CopyTextOutcome::NotText, |host| host.copy_text_selection());
            match outcome {
                CopyTextOutcome::Copied => None,
                CopyTextOutcome::NotText => Some(crate::fl!("toast-preview-copy-text-unavailable")),
                CopyTextOutcome::NoSelection => {
                    Some(crate::fl!("toast-preview-copy-text-no-selection"))
                }
                CopyTextOutcome::Failed => Some(crate::fl!("toast-preview-copy-text-failed")),
            }
        };
        if let Some(message) = message
            && let Some(toast) = &mut state.ui.toast_manager
        {
            toast.show(ToastOptions::warning(message));
        }
    }

    /// Maps the popup's order index to a choice (#1361).
    ///
    /// The first is "return to automatic detection", so it is `Some(None)`, and what follows is
    /// the order of [`TextEncoding::MENU_CANDIDATES`]. Out of range (the band was obtained but
    /// there is no candidate) gives `None`, and nothing happens.
    ///
    /// It is a pure function because this correspondence is the very source of the mismatch of
    /// "re-reading with a character encoding different from the one chosen" (band → index is
    /// watched separately by `menu::encoding_cmd_index`).
    fn encoding_for_index(index: usize) -> Option<Option<TextEncoding>> {
        match index {
            0 => Some(None),
            n => TextEncoding::MENU_CANDIDATES.get(n - 1).copied().map(Some),
        }
    }

    /// Stacks the items to line up in the image preview's right-click (#1488).
    ///
    /// The order is three bands: "the 4 that change the orientation", "the 2 for zoom" and "copy".
    /// It holds no enabled/disabled decision — an image is being shown by the time it gets here,
    /// so all 7 are meaningful, and a situation where it cannot run (the pane closed, the content
    /// was swapped) is answered by [`image_op`](Self::image_op) with a toast.
    ///
    /// It does not touch `WindowState`, so it can be called from the popup's "before opening"
    /// stretch (#1725).
    fn build_image_menu(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        slideshow_running: bool,
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        let image_ops = builder
            .add_item(
                menu::IDM_PREVIEW_ROTATE_LEFT,
                &crate::fl!("menu-preview-rotate-left"),
            )
            .add_item(
                menu::IDM_PREVIEW_ROTATE_RIGHT,
                &crate::fl!("menu-preview-rotate-right"),
            )
            .add_item(
                menu::IDM_PREVIEW_FLIP_HORIZONTAL,
                &crate::fl!("menu-preview-flip-horizontal"),
            )
            .add_item(
                menu::IDM_PREVIEW_FLIP_VERTICAL,
                &crate::fl!("menu-preview-flip-vertical"),
            )
            .add_separator()
            .add_item(
                menu::IDM_PREVIEW_ZOOM_ACTUAL,
                &crate::fl!("menu-preview-zoom-actual"),
            )
            .add_item(
                menu::IDM_PREVIEW_ZOOM_FIT,
                &crate::fl!("menu-preview-zoom-fit"),
            )
            .add_separator()
            .add_item(
                menu::IDM_PREVIEW_COPY_IMAGE,
                &crate::fl!("menu-preview-copy-image"),
            )
            // The preview advance (#1408). Even while an image is shown, it is fine to advance to
            // the next/previous "file" (the target is not limited to images).
            .add_separator();
        Self::build_advance_items(image_ops, slideshow_running)
    }

    /// Stacks the 2 items of the preview advance (#1408) and the slideshow's start/stop (#2015).
    ///
    /// **The 3 menus (image / text / other) show the same items**, so the order and the labels are
    /// held in one place. If only one changed the order, the same right-click would have a
    /// different order depending on what is shown. It does not touch `WindowState`, so it can be
    /// called from the popup's "before opening" stretch (#1725).
    ///
    /// `slideshow_running` is only for displaying the check state (the value itself is read from
    /// `WindowState` before opening and passed in).
    fn build_advance_items(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        slideshow_running: bool,
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        builder
            .add_item(menu::IDM_PREVIEW_PREV, &crate::fl!("menu-preview-prev"))
            .add_item(menu::IDM_PREVIEW_NEXT, &crate::fl!("menu-preview-next"))
            .add_check_item(
                menu::IDM_PREVIEW_SLIDESHOW,
                &crate::fl!("menu-preview-slideshow"),
                slideshow_running,
                true,
            )
    }

    /// Stacks the candidate items. The display position is **the top-left of the drawing-target
    /// host** (it is also opened from the command palette and keys, so showing it at the mouse
    /// cursor position could open it "somewhere on another monitor"; the same judgment as #867.
    /// Even when opened by right-click it is at the preview's corner, so it is not far from the
    /// line of sight) — that is decided by [`popup_anchor`](Self::popup_anchor).
    ///
    /// It does not touch `WindowState`, so it can be called from the popup's "before opening"
    /// stretch (#1725).
    fn build_encoding_menu(
        builder: crate::presentation::components::menu_builder::MenuBuilder,
        source: &PreviewTextSource,
        current: Option<TextEncoding>,
    ) -> crate::presentation::components::menu_builder::MenuBuilder {
        // The first is "return to automatic detection". The detection result is shown alongside, to
        // show what it would become when returned.
        let mut builder = builder.add_check_item(
            menu::ENCODING_CMD_FIRST,
            &crate::fl!(
                "preview-encoding-auto",
                encoding = source.detected.label().to_string()
            ),
            current.is_none(),
            true,
        );
        builder = builder.add_separator();
        for (index, encoding) in TextEncoding::MENU_CANDIDATES.iter().enumerate() {
            builder = builder.add_check_item(
                menu::ENCODING_CMD_FIRST + 1 + index,
                encoding.label(),
                current == Some(*encoding),
                true,
            );
        }
        builder
    }

    /// The right-click menu of the preview body (#2002).
    ///
    /// At the time of #1362 the right-click opened the character-encoding candidates directly, but
    /// since there are now two operations on the body, a menu is interposed. The character-encoding
    /// candidates hang from [`build_encoding_menu`](Self::build_encoding_menu) as a submenu, so
    /// **the number of steps from the right-click to choosing a character encoding increases by
    /// only one**.
    ///
    /// "Load the Whole Text" is enabled only when truncated. This is the only place that can see
    /// the state at the time of pressing, and the command (`preview-load-full`) side returns with a
    /// toast so as not to bring the preview's internal state into `CommandContext` (the same
    /// division as #1361).
    ///
    /// # Safety
    ///
    /// The same as [`open_encoding_menu`](Self::open_encoding_menu) (from the UI thread, via
    /// posting).
    pub unsafe fn open_context_menu(window: HWND) {
        use crate::presentation::components::menu_builder::{MenuBuilder, MenuIconStyle};
        use crate::presentation::components::popup_menu::MenuPopupStyle;
        use crate::presentation::components::toast_notification::ToastOptions;

        unsafe {
            popup_host::with_state(
                window,
                |state| {
                    // The slideshow's check state (#2015). Read it in the stretch before the popup
                    // opens (this is as far as `WindowState` can be passed).
                    let slideshow_running = super::SlideshowController::is_running(state);
                    // If an image is shown, line up the image operations (#1488). **Ask the host
                    // right before opening** — the content can be swapped between `WM_CONTEXTMENU`
                    // and the posting, so carrying along the kind at the time of pressing would
                    // mismatch.
                    let shows_image = Self::is_active(state)
                        && state
                            .ui
                            .ui_components
                            .preview_host
                            .as_ref()
                            .is_some_and(|host| host.shows_image());
                    if shows_image {
                        let anchor = Self::popup_anchor(state, window);
                        let theme = &state.ui.theme_state.theme;
                        let builder = MenuBuilder::new_popup()
                            .ok()?
                            .with_icon_style(MenuIconStyle::from_tokens(
                                theme.colors(),
                                theme.scale(16),
                            ))
                            .with_style(MenuPopupStyle::from_theme(theme));
                        let builder = Self::build_image_menu(builder, slideshow_running);
                        let opened_at = state.ui.layout_state.preview_generation;
                        return Some(
                            PopupRequest::new(builder, window, anchor).with_data(opened_at),
                        );
                    }
                    // If the preview is closed, the menu itself is meaningless (the advance does
                    // not work either). **The wording is "Show the preview pane first".** In
                    // #1408 the meaning here changed from "text is not shown" to "the pane is
                    // closed", so with the character-encoding wording
                    // (`toast-preview-encoding-unavailable`) as it was, "A text encoding can only
                    // be picked while text is shown" would appear even though it is closed.
                    if !Self::is_active(state) {
                        if let Some(toast) = &mut state.ui.toast_manager {
                            toast.show(ToastOptions::warning(crate::fl!(
                                "toast-preview-advance-unavailable"
                            )));
                        }
                        return None;
                    }
                    let source = state.ui.layout_state.preview_text_source.clone();
                    let Some(source) = source else {
                        // Neither text nor an image (a PDF / Office file delegated to
                        // `IPreviewHandler`, folder information, the multi-selection digest,
                        // "cannot be previewed"). **The character encoding and the full-text load
                        // cannot be offered, but the advance can** — the advance is an operation
                        // on the list's cursor, not on the content being shown. If nothing were
                        // shown here and it returned, then since no default key is assigned, the
                        // only entrance for paging through PDFs would be the command palette
                        // (#1408).
                        let anchor = Self::popup_anchor(state, window);
                        let theme = &state.ui.theme_state.theme;
                        let builder = MenuBuilder::new_popup()
                            .ok()?
                            .with_icon_style(MenuIconStyle::from_tokens(
                                theme.colors(),
                                theme.scale(16),
                            ))
                            .with_style(MenuPopupStyle::from_theme(theme));
                        // If it is stopped by an exclusion pattern, show "Load This File" at the
                        // top (#1471). When it is not stopped, do not show the item at all (a
                        // permanent disabled item would put a meaningless row for every PDF or
                        // folder information).
                        let builder = if state.ui.layout_state.preview_deferred.is_some() {
                            builder
                                .add_item(
                                    menu::IDM_PREVIEW_LOAD_EXCLUDED,
                                    &crate::fl!("menu-preview-load-excluded"),
                                )
                                .add_separator()
                        } else {
                            builder
                        };
                        let builder = Self::build_advance_items(builder, slideshow_running);
                        let opened_at = state.ui.layout_state.preview_generation;
                        return Some(
                            PopupRequest::new(builder, window, anchor).with_data(opened_at),
                        );
                    };
                    let can_load_more = source.truncated && Self::can_load_more(state);
                    let current = state.ui.layout_state.preview_encoding_override;
                    let anchor = Self::popup_anchor(state, window);
                    let theme = &state.ui.theme_state.theme;
                    let icon_style = MenuIconStyle::from_tokens(theme.colors(), theme.scale(16));
                    let style = MenuPopupStyle::from_theme(theme);
                    // Hand the same styling to the submenu too (it is not inherited from the
                    // parent).
                    let encodings = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(icon_style)
                        .with_style(style);
                    let encodings = Self::build_encoding_menu(encodings, &source, current);
                    let load_full_label = crate::fl!("menu-preview-load-full");
                    let mut builder = MenuBuilder::new_popup()
                        .ok()?
                        .with_icon_style(icon_style)
                        .with_style(style);
                    // Copy the selection range (#2003). The first item. **Ask the host right before
                    // opening** — the same reason as `shows_image` (the content can be swapped
                    // before the posting).
                    let has_text_selection = state
                        .ui
                        .ui_components
                        .preview_host
                        .as_ref()
                        .is_some_and(|host| host.has_text_selection());
                    let copy_text_label = crate::fl!("menu-preview-copy-text");
                    builder = if has_text_selection {
                        builder.add_item(menu::IDM_PREVIEW_COPY_TEXT, &copy_text_label)
                    } else {
                        builder.add_disabled_item(menu::IDM_PREVIEW_COPY_TEXT, &copy_text_label)
                    };
                    builder = builder.add_separator();
                    builder = if can_load_more {
                        builder.add_item(menu::IDM_PREVIEW_LOAD_FULL, &load_full_label)
                    } else {
                        builder.add_disabled_item(menu::IDM_PREVIEW_LOAD_FULL, &load_full_label)
                    };
                    builder = builder
                        .add_separator()
                        .add_submenu(encodings, &crate::fl!("menu-preview-encoding"));
                    // The preview advance (#1408). The same 2 items as the image side
                    // (`build_image_menu`).
                    builder = Self::build_advance_items(builder.add_separator(), slideshow_running);
                    // Carry over the preview at the time of opening (see
                    // `apply_preview_menu_choice`).
                    let opened_at = state.ui.layout_state.preview_generation;
                    Some(PopupRequest::new(builder, window, anchor).with_data(opened_at))
                },
                |state, cmd, opened_at| {
                    Self::apply_preview_menu_choice(state, window, cmd, opened_at);
                    || {}
                },
            );
        }
    }

    /// The screen coordinates at which to show the popup (slightly inside the top-left of the
    /// drawing-target host). If there is no host yet, it falls to the window's top-left.
    fn popup_anchor(state: &mut WindowState, window: HWND) -> (i32, i32) {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

        let offset = state.ui.theme_state.theme.scale(8);
        let target = state
            .ui
            .ui_components
            .preview_host
            .as_mut()
            .map(|host| host.hwnd())
            .filter(|hwnd| !hwnd.0.is_null())
            .unwrap_or(window);

        let mut rect = RECT::default();
        // SAFETY: Passes a valid window handle and a RECT to write into.
        if unsafe { GetWindowRect(target, &mut rect) }.is_err() {
            return (0, 0);
        }
        (rect.left + offset, rect.top + offset)
    }

    /// Decodes the held raw bytes again with the specified character encoding and redraws (#1361).
    ///
    /// When `forced` is `None` (return to automatic detection), it does not redo the detection but
    /// uses **the conclusion at the time of arrival** ([`PreviewTextSource::detected`]). The ANSI
    /// code page needed for detection can only be looked up in the infrastructure layer, which
    /// touches the OS, so trying to reproduce the detection here would make the default drift.
    fn apply_encoding(state: &mut WindowState, forced: Option<TextEncoding>) {
        let Some(source) = state.ui.layout_state.preview_text_source.clone() else {
            return;
        };
        let encoding = forced.unwrap_or(source.detected);
        let decoded = preview::decode_text_from(
            source.raw.clone(),
            source.truncated,
            DecodeOptions::forced(encoding),
        );
        state.ui.layout_state.preview_encoding_override = forced;
        state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
            encoding: decoded.encoding,
            ..source
        });
        Self::show_text(state, decoded);
    }

    /// Draws the decoded text to the host and updates the details strip's "Encoding" row.
    fn show_text(state: &mut WindowState, text: PreviewText) {
        let encoding = text.encoding;
        let body = Self::text_body(text, Self::can_load_more(state));
        // The cost of placing the body into the EDIT is about 93 ms/MiB on the UI thread (measured
        // in #2002). With the default 256KiB it is 32 ms and unnoticeable, but after a full-text
        // load it freezes for nearly a second. The hourglass is shown **only for the full-text
        // load** (showing it every time would make the cursor flicker whenever the selection
        // moves).
        //
        // The basis for the decision is **the limit of the submitted request**, not the length of
        // the body. Measuring by length, the note and the growth in bytes from decoding (Shift_JIS
        // becomes about 1.5 times in UTF-8) would ordinarily exceed the default limit, and the
        // "flicker on every selection" that was to be avoided would happen as it is.
        let full_load = state
            .ui
            .layout_state
            .preview_request
            .as_ref()
            .is_some_and(|r| r.text_limit > TEXT_PREVIEW_LIMIT_BYTES);
        let _wait = full_load.then(WaitCursor::show);
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(PreviewContent::Text(body));
            host.upsert_detail_row(
                crate::fl!("preview-details-encoding"),
                encoding.label().to_string(),
            );
        }
    }

    /// Discards the text's decoding source and the manual choice (#1361). Called when the
    /// displayed target changed / something other than text was shown. This being `None` itself
    /// means "a state in which the character encoding cannot be specified".
    fn forget_text_source(state: &mut WindowState) {
        state.ui.layout_state.preview_text_source = None;
        state.ui.layout_state.preview_encoding_override = None;
        // Discard the material for the full-text load (#2002) too. **If only the request were
        // left, "Load the Whole Text" after the target changed would go and read the previous
        // file.**
        state.ui.layout_state.preview_request = None;
        state.ui.layout_state.preview_pending_encoding = None;
        // The request deferred by exclusion (#1471) is the same. If left, "Load This File" after
        // the target changed would go and read the previous file.
        state.ui.layout_state.preview_deferred = None;
    }

    /// Whether generating the preview content is needed. Only when the right pane is visible
    /// (unified in #1531).
    ///
    /// It was originally private because there was no external caller (#1568), but the preview
    /// advance of #1408 ([`super::preview_advance_controller::PreviewAdvanceController`]) needs
    /// the same condition for the decision of "whether the preview is running", so it was widened
    /// to `pub(crate)`. No duplicate of the decision is made.
    pub(crate) fn is_active(state: &WindowState) -> bool {
        state.ui.layout_state.preview_visible
    }

    // ─── Internal helpers ─────────────────────────────────────────────────

    /// Advances the preview request's generation and returns the new target. From then on, results
    /// of the old generation are discarded by `handle_preview_ready`'s generation comparison.
    fn bump_generation(state: &mut WindowState) -> crate::application::preview::PreviewTarget {
        let g = &mut state.ui.layout_state.preview_generation;
        g.0 = g.0.wrapping_add(1);
        *g
    }

    /// Invalidates the current request (advances the generation and cancels the in-flight job).
    /// On the transition to no target, it keeps the result of an old queued or running job from
    /// being adopted.
    ///
    /// It was `pub` because `QuickLookController` called it when closing, and since that caller
    /// went away in #1531, it was returned to private.
    fn invalidate(state: &mut WindowState) {
        Self::bump_generation(state);
        Self::cancel_in_flight(state);
        // The text that was shown is no longer the target, so the character-encoding choice is
        // discarded with it (#1361).
        Self::forget_text_source(state);
    }

    /// Creates the host if it has not been created. The colors are derived from the theme at the
    /// time of creation and passed in (#1109). Later theme changes are distributed by
    /// `LayoutController::apply_theme_all` via `PreviewHost::apply_theme`.
    fn ensure_host(state: &mut WindowState, window: HWND) {
        if state.ui.ui_components.preview_host.is_none() {
            let colors = PreviewColors::from_tokens(
                state.ui.theme_state.theme.colors(),
                state.ui.theme_state.theme.is_dark(),
            );
            if let Ok(mut host) = PreviewHost::create(window, colors) {
                // The headings' wording and the tab to show (including the case where the Details
                // tab was saved in the restoration at startup).
                host.set_tab_labels(
                    crate::fl!("info-tab-details"),
                    crate::fl!("info-tab-preview"),
                );
                host.set_tab(state.ui.layout_state.side_pane_tab);
                state.ui.ui_components.preview_host = Some(host);
            }
        }
    }

    /// Cancels the in-flight preview job, if there is one.
    fn cancel_in_flight(state: &mut WindowState) {
        if let Some(old) = state.ui.layout_state.preview_in_flight.take()
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(old);
        }
    }

    /// Shows a message (dimmed, centered) in the host.
    fn show_message(state: &mut WindowState, message: String) {
        if let Some(host) = state.ui.ui_components.preview_host.as_mut() {
            host.set_content(PreviewContent::Message(message));
        }
    }

    /// Lays out the whole client again (the host's placement/visibility is the layout's job).
    fn relayout(state: &mut WindowState, window: HWND) {
        use crate::presentation::windows::main_window_layout::MainWindowLayout;
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut rect);
            MainWindowLayout::layout(
                window,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }
    }

    /// Converts the resolved result into drawable content (i18n is finished here, keeping the
    /// component independent of i18n).
    fn map_result(result: PreviewResult) -> PreviewContent {
        match result {
            PreviewResult::Image(bmp) => PreviewContent::Image(bmp),
            // Normally it does not come here (text branches off earlier, because
            // `handle_preview_ready` remembers it together with the decoding source). The
            // formatting is unified in `text_body` so that the same body results even if it is
            // reached. This has no `WindowState`, so the note is shown on the "can still be read"
            // side (#2002) — a result read up to the full-text limit never comes to this route.
            PreviewResult::Text(t) => PreviewContent::Text(Self::text_body(t, true)),
            // Host it with the OS's IPreviewHandler (PDF etc., #849). PreviewHost has the actual
            // hosting done on a worker thread (#1363), and on failure or non-response it falls
            // back to the bundled fallback (meta display).
            PreviewResult::Handler(h) => {
                let unresponsive = crate::application::preview::PreviewMeta {
                    reason: MetaReason::HandlerUnresponsive,
                    ..h.fallback_meta.clone()
                };
                PreviewContent::Handler {
                    clsid: h.clsid,
                    file_path: h.file_path,
                    tempdir: h._tempdir,
                    loading: crate::fl!("preview-loading"),
                    fallback: Box::new(Self::meta_content_unlogged(h.fallback_meta)),
                    unresponsive_fallback: Box::new(Self::meta_content_unlogged(unresponsive)),
                }
            }
            PreviewResult::Meta(m) => Self::meta_content(m),
        }
    }

    /// The body to display (up to the "…(truncated …)" note at the end). The initial display and
    /// the redisplay after a character-encoding choice (#1361) go through the same formatting.
    ///
    /// `can_load_more` is whether more can still be read with "Load the Whole Text" (#2002).
    /// **The note's wording is split so as not to write "you can read it all" at a dead end** — a
    /// file that is cut off even at the full-text limit stops at the same place however many
    /// times it is re-read.
    fn text_body(text: PreviewText, can_load_more: bool) -> String {
        let mut body = text.text;
        if text.truncated {
            body.push_str("\n\n");
            body.push_str(&if can_load_more {
                crate::fl!("preview-truncated")
            } else {
                crate::fl!("preview-truncated-full")
            });
        }
        body
    }

    /// Whether more can still be read with "Load the Whole Text" (#2002).
    ///
    /// The basis for the decision is **the limit of the request currently submitted**, not whether
    /// it was truncated. If it was read at the full-text limit and is still cut off, re-reading
    /// stops at the same position. When the request is not remembered (text is not shown), no note
    /// is shown either, so the value is not used.
    fn can_load_more(state: &WindowState) -> bool {
        state
            .ui
            .layout_state
            .preview_request
            .as_ref()
            .is_some_and(|r| r.text_limit < TEXT_PREVIEW_FULL_LIMIT_BYTES)
    }

    /// Converts the meta information into drawable content (`PreviewContent::Meta`) (already
    /// localized). Shared by the fallback display and the ordinary meta display.
    fn meta_content(m: crate::application::preview::PreviewMeta) -> PreviewContent {
        // An observation point for verification on a real machine (`RUST_LOG=debug`). The meta
        // display's wording is custom-drawn and cannot be read from outside.
        log::debug!(
            "preview: meta fallback reason={:?} path={}",
            m.reason,
            m.path.display()
        );
        Self::meta_content_unlogged(m)
    }

    /// The body of [`Self::meta_content`] that does not emit the log. A fallback that is **only
    /// handed over** to the handler (#1363; the host decides whether to show it and logs when it
    /// does) is built here — if the log were emitted at the time of building, the observation
    /// point would report a meta display that was not shown.
    fn meta_content_unlogged(m: crate::application::preview::PreviewMeta) -> PreviewContent {
        let reason = match m.reason {
            MetaReason::Unsupported => crate::fl!("preview-meta-unsupported"),
            MetaReason::TooLarge => crate::fl!("preview-meta-too-large"),
            MetaReason::DecodeFailed => crate::fl!("preview-meta-failed"),
            MetaReason::HandlerUnresponsive => crate::fl!("preview-meta-handler-unresponsive"),
            MetaReason::ArchivePasswordRequired { archive } => {
                crate::fl!(
                    "preview-meta-archive-password-required",
                    name = archive.as_str()
                )
            }
            MetaReason::ArchivePasswordIncorrect { archive } => {
                crate::fl!(
                    "preview-meta-archive-password-incorrect",
                    name = archive.as_str()
                )
            }
        };
        let lines = vec![reason, format_size(m.size)];
        // The system icon can be looked up only for a real file (non-virtual).
        let icon_path = (!m.is_virtual).then(|| m.path.clone());
        PreviewContent::Meta {
            icon_path,
            title: safe_title(m.display_name),
            lines,
        }
    }
}

/// Neutralizes the name shown in the preview's **heading** (#1987).
///
/// It applies only to the heading, and is not passed through the body of
/// [`PreviewContent::Text`]. The body is the file's contents, and a legitimate right-to-left
/// document has bidirectional control characters — opening up the body too would turn it into an
/// unreadable mass scattered with `<U+202B>`. That is the reason it cannot be built uniformly into
/// `text_draw::draw_text`.
///
/// It is called only when the selection changes, so whether it allocates is not worth measuring.
fn safe_title(name: String) -> String {
    crate::domain::suspicious_name::display_safe(&name).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::windows::window_state::DirectoryListingController;

    /// #1987: Opens up bidirectional control characters in the details strip's heading (the file
    /// name).
    ///
    /// It is not passed through the body ([`PreviewContent::Text`]). The body is the file's
    /// contents, and a legitimate right-to-left document has bidirectional control characters — if
    /// the heading and the body were painted by the same function, an Arabic or Hebrew document
    /// would become a mass scattered with `<U+202B>`.
    #[test]
    fn the_preview_heading_opens_bidi_controls() {
        let details = PreviewController::build_details(&crate::domain::file_system::FileItem::new(
            "photo\u{202E}gnp.exe".to_string(),
            std::path::PathBuf::from("photo\u{202E}gnp.exe"),
            crate::domain::file_system::FileType::File,
            1,
            None,
            0,
        ));
        assert_eq!(details.title, "photo<U+202E>gnp.exe");
    }

    /// #2946: the details tab's Type value embeds the extension, so it opens bidirectional control
    /// characters too (the same spelling as the list's Type column).
    #[test]
    fn the_details_type_opens_bidi_controls() {
        crate::tests::i18n::init_i18n();
        let text = PreviewController::type_text(&crate::domain::file_system::FileItem::new(
            "a.\u{202E}txt".to_string(),
            std::path::PathBuf::from("a.\u{202E}txt"),
            crate::domain::file_system::FileType::File,
            1,
            None,
            0,
        ));
        assert_eq!(text, crate::fl!("file-type-file", ext = "<U+202E>TXT"));
        assert!(!text.contains('\u{202E}'), "{text:?}");
    }

    /// #2919: the heading of a subfolder under the cursor opens bidirectional control characters
    /// too. Passing the raw name draws `photo<U+202E>gnp` with its disguised look.
    #[test]
    fn the_subfolder_heading_opens_bidi_controls() {
        let mut state = create_test_state();
        let (title, _, _) =
            PreviewController::folder_info(&state, 0, Some(dir_item("photo\u{202E}gnp")));
        assert_eq!(title, "photo<U+202E>gnp");

        // The display uses the same heading; it leaks if `show_folder_info` rebuilds the name.
        PreviewController::show_folder_info(&mut state, 0, Some(dir_item("photo\u{202E}gnp")));
        assert_eq!(
            state.ui.layout_state.preview_window_title,
            "photo<U+202E>gnp"
        );
    }
    use crate::presentation::windows::window_state::pane_test_support::{
        attach_mock_list_view, create_test_state, mk_item, push_second_pane,
    };

    /// The popup's order and the index → choice mapping agree (#1361).
    ///
    /// If they drift apart it shows up as "re-reading with a character encoding different from
    /// the one chosen", and since it is displayed garbled it is hard to notice. It traces in the
    /// same shape as the expression by which `show_encoding_menu` stacks the items (automatic
    /// detection first, then the order of [`TextEncoding::MENU_CANDIDATES`]).
    #[test]
    fn encoding_index_matches_the_popup_order() {
        assert_eq!(PreviewController::encoding_for_index(0), Some(None));
        for (index, encoding) in TextEncoding::MENU_CANDIDATES.iter().enumerate() {
            assert_eq!(
                PreviewController::encoding_for_index(index + 1),
                Some(Some(*encoding)),
                "index {} should point at {}",
                index + 1,
                encoding.label()
            );
        }
    }

    /// An index beyond the end of the candidates points at nothing. The band (16 slots) is wider
    /// than the candidates, so even within the band an index with no candidate can arrive.
    #[test]
    fn index_beyond_the_candidates_selects_nothing() {
        assert_eq!(
            PreviewController::encoding_for_index(TextEncoding::MENU_CANDIDATES.len() + 1),
            None
        );
        assert_eq!(
            PreviewController::encoding_for_index(menu::ENCODING_CMD_CAPACITY - 1),
            None
        );
    }

    /// The ids stacked into the popup fit in the band (#1361). If they overflow, the last
    /// candidate's id spills into the neighboring band and misfires outside the boundary that
    /// `command_bands_are_mutually_disjoint` guards.
    #[test]
    fn every_popup_item_stays_inside_the_band() {
        let last_id = menu::ENCODING_CMD_FIRST + TextEncoding::MENU_CANDIDATES.len();
        assert!(
            last_id <= menu::ENCODING_CMD_LAST,
            "{} candidates (+ automatic detection) do not fit in the band ({:#x}..={:#x})",
            TextEncoding::MENU_CANDIDATES.len(),
            menu::ENCODING_CMD_FIRST,
            menu::ENCODING_CMD_LAST
        );
        assert_eq!(
            menu::encoding_cmd_index(last_id),
            Some(TextEncoding::MENU_CANDIDATES.len())
        );
    }

    // ─── Following folder navigation (#1569) ──────────────────────────────

    fn dir_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// Builds a state with the preview open. The host is not created (even without a drawing
    /// target, what was made the thing to show appears in `preview_shown`).
    fn state_with_preview_open() -> WindowState {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        state
    }

    // ─── Full-text load of the body (#2002) ───────────────────────────────

    /// Builds a "showing truncated text" state. `limit` is the limit at which that body was read.
    fn state_showing_truncated_text(limit: usize) -> WindowState {
        let mut state = state_with_preview_open();
        let fs = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_fs();
        state.ui.layout_state.preview_request = Some(PreviewRequest {
            fs,
            path: std::path::PathBuf::from("C:\\big.log"),
            display_name: "big.log".to_string(),
            file_type: FileType::File,
            size: 99_999_999,
            is_virtual: false,
            text_limit: limit,
        });
        state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
            raw: std::sync::Arc::from(&b"abc"[..]),
            truncated: true,
            encoding: TextEncoding::Utf8,
            detected: TextEncoding::Utf8,
        });
        state
    }

    fn request_limit(state: &WindowState) -> Option<usize> {
        state
            .ui
            .layout_state
            .preview_request
            .as_ref()
            .map(|r| r.text_limit)
    }

    /// The full-text load **throws the same request again with a larger limit**.
    ///
    /// If the limit is not swapped in, the same 256KiB comes back even after re-reading. And
    /// `truncated` correctly stays set, so from the look of the note alone it does not look like
    /// "pressing it does nothing".
    #[test]
    fn loading_the_whole_text_reissues_the_request_with_the_larger_limit() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        let before = state.ui.layout_state.preview_generation;

        PreviewController::load_full_text(&mut state);

        assert_eq!(request_limit(&state), Some(TEXT_PREVIEW_FULL_LIMIT_BYTES));
        assert_ne!(
            state.ui.layout_state.preview_generation, before,
            "if it was thrown again, the generation should have advanced (otherwise a late-arriving old result would be taken)"
        );
    }

    /// A body that is not truncated is not thrown again (re-reading would not add a single
    /// character).
    #[test]
    fn a_body_that_is_not_truncated_is_not_reissued() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        if let Some(source) = state.ui.layout_state.preview_text_source.as_mut() {
            source.truncated = false;
        }
        let before = state.ui.layout_state.preview_generation;

        PreviewController::load_full_text(&mut state);

        assert_eq!(request_limit(&state), Some(TEXT_PREVIEW_LIMIT_BYTES));
        assert_eq!(state.ui.layout_state.preview_generation, before);
    }

    /// **A body that was already read at the full-text limit and is still cut off is not thrown
    /// again either.**
    ///
    /// Unless this is blocked, every press re-reads the same 8MiB and cuts at the same position —
    /// only the cost of pressing (reading + decoding + feeding on the UI thread) is paid while the
    /// display does not change by a single character.
    #[test]
    fn a_body_already_read_at_the_full_limit_is_not_reissued() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_FULL_LIMIT_BYTES);
        let before = state.ui.layout_state.preview_generation;

        PreviewController::load_full_text(&mut state);

        assert_eq!(state.ui.layout_state.preview_generation, before);
    }

    /// A character encoding chosen by hand (#1361) survives across the full-text load.
    ///
    /// It is a re-read of the same file, so returning to automatic detection just by reading the
    /// full text right after choosing Shift_JIS would look like the choice being reset. **It is
    /// stored at submission and restored at the arrival of the result**, so both ends are traced
    /// in a row.
    #[test]
    fn a_manual_encoding_survives_loading_the_whole_text() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        state.ui.layout_state.preview_encoding_override = Some(TextEncoding::ShiftJis);

        PreviewController::load_full_text(&mut state);
        assert_eq!(
            state.ui.layout_state.preview_pending_encoding,
            Some(TextEncoding::ShiftJis),
            "it should be stored at submission (`forget_text_source` discards the current choice, so unless stored it vanishes)"
        );

        // Receive it as if the full-text result had arrived. The generation advanced on the
        // re-throw, so use the current value.
        let payload = crate::application::job_manager::PreviewReadyPayload {
            job_id: crate::application::job_manager::JobId::from_raw(1),
            target: state.ui.layout_state.preview_generation,
            result: PreviewResult::Text(preview::decode_text_prefix(
                b"abc",
                false,
                DecodeOptions::default(),
            )),
        };
        PreviewController::handle_preview_ready(&mut state, payload);

        assert_eq!(
            state.ui.layout_state.preview_encoding_override,
            Some(TextEncoding::ShiftJis),
            "it should be restored on the arriving side"
        );
        assert_eq!(
            state.ui.layout_state.preview_pending_encoding, None,
            "a carry-over, once used, is not carried forward (it would affect the next selection's display)"
        );
    }

    // ─── Image preview operations (#1488) ─────────────────────────────────

    /// **The 6 ids map one-to-one to the 6 operations.**
    ///
    /// Even if two ids point at the same operation (even if a rotate-left is written in the
    /// rotate-right row), it compiles, and the menu opens normally. It is the kind of mistake you
    /// only notice on pressing, as "meant right but it turns left", so the bijection is pinned
    /// down here.
    #[test]
    fn each_image_menu_id_maps_to_its_own_operation() {
        let pairs = [
            (menu::IDM_PREVIEW_ROTATE_LEFT, ImageOp::RotateLeft),
            (menu::IDM_PREVIEW_ROTATE_RIGHT, ImageOp::RotateRight),
            (menu::IDM_PREVIEW_FLIP_HORIZONTAL, ImageOp::FlipHorizontal),
            (menu::IDM_PREVIEW_FLIP_VERTICAL, ImageOp::FlipVertical),
            (menu::IDM_PREVIEW_ZOOM_ACTUAL, ImageOp::ActualSize),
            (menu::IDM_PREVIEW_ZOOM_FIT, ImageOp::Fit),
        ];
        for (id, expected) in pairs {
            assert_eq!(
                PreviewController::image_op_for_command(id),
                Some(expected),
                "id={id}"
            );
        }
        // The targets do not overlap (= no two items become the same operation).
        let mut ops: Vec<ImageOp> = pairs.iter().map(|(_, op)| *op).collect();
        let before = ops.len();
        ops.dedup();
        assert_eq!(ops.len(), before, "some id points at the same operation");
    }

    /// **Preview items other than images do not fall into image operations.**
    ///
    /// In particular "Copy Image" is picked up by a different branch
    /// ([`PreviewController::copy_image`]). If it got mixed in here, the item pressed to copy
    /// would merely rotate the picture.
    #[test]
    fn the_other_preview_commands_are_not_image_operations() {
        for id in [
            menu::IDM_PREVIEW_COPY_IMAGE,
            menu::IDM_PREVIEW_LOAD_FULL,
            menu::IDM_PREVIEW_ENCODING,
            menu::ENCODING_CMD_FIRST,
            menu::ENCODING_CMD_FIRST + 1,
            menu::IDM_PREVIEW_SLIDESHOW,
        ] {
            assert_eq!(
                PreviewController::image_op_for_command(id),
                None,
                "id={id} is not an image operation"
            );
        }
    }

    // ─── Preview advance (#1408) ──────────────────────────────────────────

    /// The advance command chosen from the preview's right-click menu reaches, via
    /// `apply_preview_menu_choice`, the point of actually moving the cursor.
    ///
    /// This menu is built so that `popup_host` returns the chosen `cmd` directly and does not go
    /// through `WM_COMMAND` (the dispatch route is separate from the arm in
    /// `command_handler/view.rs`), so if the branch on the `apply_preview_menu_choice` side is
    /// missing, nothing happens even when it is chosen from the right-click.
    #[test]
    fn the_context_menu_ids_reach_the_advance() {
        let mut state = state_with_preview_open();
        navigate(
            &mut state,
            vec![mk_item("first.txt"), mk_item("second.txt")],
            "first.txt",
        );
        selection_changed(&mut state);
        let opened_at = state.ui.layout_state.preview_generation;

        PreviewController::apply_preview_menu_choice(
            &mut state,
            HWND::default(),
            menu::IDM_PREVIEW_NEXT,
            opened_at,
        );

        assert_eq!(
            focused_index(&state),
            Some(1),
            "IDM_PREVIEW_NEXT should advance the cursor to the next file"
        );
    }

    // ─── Slideshow start/stop (#2015) ─────────────────────────────────────

    /// Starting/stopping the slideshow comes before the generation gate, so the choice takes
    /// effect even if the generation advanced while the menu was open.
    ///
    /// **It fails if placed after the generation check in `apply_preview_menu_choice`** — while
    /// running, the generation advances on every tick, so placing it after would make it
    /// impossible to ever stop from the right-click.
    #[test]
    fn the_slideshow_menu_choice_survives_a_generation_change() {
        let mut state = state_with_preview_open();
        navigate(&mut state, vec![mk_item("first.txt")], "first.txt");
        selection_changed(&mut state);
        let opened_at = state.ui.layout_state.preview_generation;
        // Create "the generation advanced while it was open".
        PreviewController::bump_generation(&mut state);
        assert_ne!(
            state.ui.layout_state.preview_generation, opened_at,
            "premise: the generation has advanced"
        );

        PreviewController::apply_preview_menu_choice(
            &mut state,
            HWND::default(),
            menu::IDM_PREVIEW_SLIDESHOW,
            opened_at,
        );

        assert!(
            state.ui.layout_state.slideshow.is_some(),
            "start/stop should take effect even though the generation changed"
        );
    }

    // ─── Swapping between opening and closing the popup (PR#2008 review P2) ──

    /// Against the preview at the time the menu was opened, the chosen operation takes effect.
    #[test]
    fn a_menu_choice_applies_to_the_preview_it_was_opened_for() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        let opened_at = state.ui.layout_state.preview_generation;

        PreviewController::apply_preview_menu_choice(
            &mut state,
            HWND::default(),
            menu::IDM_PREVIEW_LOAD_FULL,
            opened_at,
        );

        assert_eq!(request_limit(&state), Some(TEXT_PREVIEW_FULL_LIMIT_BYTES));
    }

    /// **If the preview was swapped while the menu was open, the chosen operation is discarded.**
    ///
    /// The popup is a modal loop, and while it is open `AppMessage` re-enters (#1725). If the
    /// choice from A's menu were let through after the target moved to B through, for example, a
    /// list replacement by file watching, the I/O of re-reading B, which was not asked for, up to
    /// 8MiB and the UI stall would occur.
    #[test]
    fn a_menu_choice_is_dropped_when_the_preview_changed_while_it_was_open() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        let opened_at = state.ui.layout_state.preview_generation;
        // Create "swapped to another preview while the menu was open" (the generation advances).
        PreviewController::bump_generation(&mut state);
        let after_swap = state.ui.layout_state.preview_generation;

        PreviewController::apply_preview_menu_choice(
            &mut state,
            HWND::default(),
            menu::IDM_PREVIEW_LOAD_FULL,
            opened_at,
        );

        assert_eq!(
            request_limit(&state),
            Some(TEXT_PREVIEW_LIMIT_BYTES),
            "the swapped-in preview must not be re-read as the full text"
        );
        assert_eq!(
            state.ui.layout_state.preview_generation, after_swap,
            "it was not thrown again, so the generation should not move either"
        );
    }

    /// The character-encoding choice (#1361) goes through the same gate. A character encoding
    /// chosen on A does not take effect on B.
    #[test]
    fn an_encoding_choice_is_dropped_when_the_preview_changed_while_it_was_open() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        let opened_at = state.ui.layout_state.preview_generation;
        PreviewController::bump_generation(&mut state);

        // Pretend that a concrete character encoding was chosen, not the first in the order
        // (automatic detection).
        let cmd = menu::ENCODING_CMD_FIRST + 1;
        assert_eq!(
            menu::encoding_cmd_index(cmd).and_then(PreviewController::encoding_for_index),
            Some(Some(TextEncoding::MENU_CANDIDATES[0])),
            "the id the test hits should be a character-encoding choice"
        );

        PreviewController::apply_preview_menu_choice(&mut state, HWND::default(), cmd, opened_at);

        assert_eq!(
            state.ui.layout_state.preview_encoding_override, None,
            "a character encoding chosen on the previous target must not take effect on the swapped-in preview"
        );
    }

    /// When the target changes, the request is forgotten too.
    ///
    /// **If only the request were left, "Load the Whole Text" would go and read the previous
    /// file** — the entrance is blocked by whether the decoding source (`preview_text_source`)
    /// exists, but no combination that can get past that is created.
    #[test]
    fn forgetting_the_text_source_also_forgets_the_request() {
        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        state.ui.layout_state.preview_pending_encoding = Some(TextEncoding::ShiftJis);

        PreviewController::forget_text_source(&mut state);

        assert!(state.ui.layout_state.preview_request.is_none());
        assert!(state.ui.layout_state.preview_pending_encoding.is_none());
    }

    /// The truncation note **changes its wording depending on whether more can be read**.
    ///
    /// Writing "load everything" at a dead end (cut off even at the full-text limit) would lead the
    /// user to an operation that changes nothing when pressed.
    #[test]
    fn the_truncation_notice_tells_whether_there_is_more_to_load() {
        crate::tests::i18n::init_i18n();
        let text = || preview::decode_text_prefix(b"abc", true, DecodeOptions::default());
        let more = PreviewController::text_body(text(), true);
        let stop = PreviewController::text_body(text(), false);

        assert!(more.ends_with(&crate::fl!("preview-truncated")));
        assert!(stop.ends_with(&crate::fl!("preview-truncated-full")));
        assert_ne!(
            more, stop,
            "a dead end and a case with more should not show the same note"
        );
    }

    /// No note is added to a body that is not truncated.
    #[test]
    fn a_complete_body_carries_no_notice() {
        let text = preview::decode_text_prefix(b"abc", false, DecodeOptions::default());
        assert_eq!(PreviewController::text_body(text, true), "abc");
    }

    /// What `can_load_more` looks at is **the limit of the request currently submitted**, not
    /// whether it was truncated.
    #[test]
    fn can_load_more_reads_the_limit_of_the_request_in_flight() {
        let state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        assert!(PreviewController::can_load_more(&state));

        let state = state_showing_truncated_text(TEXT_PREVIEW_FULL_LIMIT_BYTES);
        assert!(!PreviewController::can_load_more(&state));

        let mut state = state_showing_truncated_text(TEXT_PREVIEW_LIMIT_BYTES);
        state.ui.layout_state.preview_request = None;
        assert!(
            !PreviewController::can_load_more(&state),
            "if the request is not remembered, one cannot say \"more can still be read\""
        );
    }

    /// One folder navigation: replaces the list and places the cursor on the `target` row.
    fn navigate(state: &mut WindowState, items: Vec<FileItem>, target: &str) {
        DirectoryListingController::apply_items_to_pane(state, 0, items, Some(target), true)
            .expect("apply_items_to_pane should succeed");
    }

    /// Imitates the receiver of the notification sent on a real machine **when the cursor is
    /// moved** (`ILVN_COMMAND_TARGET_CHANGED` → `listview_notify_handler`). This route being alive
    /// is the premise of #1569 (even alive, it is not sent on a list replacement), so the test
    /// also traces in the same order.
    fn selection_changed(state: &mut WindowState) {
        PreviewController::update_for_selection(state, 0);
    }

    fn focused_index(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()?
            .get_focused_item_index()
    }

    fn shown(state: &WindowState) -> &PreviewShown {
        state
            .ui
            .layout_state
            .preview_shown
            .as_ref()
            .expect("the target should be decided while the preview is shown")
    }

    /// Even when the cursor's display index is the same before and after a navigation, the preview
    /// changes to the destination's target (the reproduction of #1569; reproduced 2 out of 2 times
    /// with `IDM_NAV_UP` on a real machine).
    ///
    /// The selection route's notification (`ILVN_COMMAND_TARGET_CHANGED`) is sent only on a
    /// difference in `CommandTargetSummary`, and the summary holds only the display index. **It is
    /// never sent for a navigation where the index matches**, so unless the list-replacement side
    /// follows, the file from before the move remains.
    #[test]
    fn preview_follows_the_new_listing_even_when_the_cursor_index_is_unchanged() {
        let mut state = state_with_preview_open();

        // Child folder `zsub`: the cursor is on inner.txt at display index 1.
        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("inner.txt")],
            "inner.txt",
        );
        // On a real machine the notification is sent the moment the cursor is placed with `↓`, and
        // this becomes inner.txt.
        selection_changed(&mut state);
        assert_eq!(focused_index(&state), Some(1));
        assert!(
            matches!(shown(&state), PreviewShown::File { name, .. } if name == "inner.txt"),
            "before the move it should be showing inner.txt: {:?}",
            shown(&state)
        );

        // Go back to the parent folder: display index 1 is zsub (a folder).
        navigate(&mut state, vec![mk_item("a.txt"), dir_item("zsub")], "zsub");
        assert_eq!(
            focused_index(&state),
            Some(1),
            "reproduction condition: the cursor's display index is the same before and after the move"
        );
        assert!(
            matches!(shown(&state), PreviewShown::Folder { name, .. } if name == "zsub"),
            "it should change to the destination's zsub folder information (inner.txt from before the move must not remain): {:?}",
            shown(&state)
        );
    }

    /// A re-listing with the same target (F5 / file watching) does not rebuild the preview.
    ///
    /// Rebuilding would interpose "Loading…" every time and also release the manual
    /// character-encoding choice (#1361). The generation (`preview_generation`) advances on both
    /// generation and invalidation, so its not having advanced is the observation point for "the
    /// job was not thrown again".
    #[test]
    fn re_listing_the_same_folder_does_not_regenerate_the_preview() {
        let mut state = state_with_preview_open();
        let items = || vec![mk_item("x.txt"), mk_item("inner.txt")];

        navigate(&mut state, items(), "inner.txt");
        let generation = state.ui.layout_state.preview_generation;
        // Create a state with the manual choice in place (the rescue of #1361 for the text being
        // shown).
        state.ui.layout_state.preview_encoding_override = Some(TextEncoding::ShiftJis);

        navigate(&mut state, items(), "inner.txt");

        assert_eq!(
            state.ui.layout_state.preview_generation, generation,
            "it is the same target, so the preview request should not be thrown again"
        );
        assert_eq!(
            state.ui.layout_state.preview_encoding_override,
            Some(TextEncoding::ShiftJis),
            "the manual character-encoding choice (#1361) should remain while the same file keeps being viewed"
        );
    }

    /// When the target changes (for example the cursor moved within the same folder), it rebuilds.
    /// With the test above alone, even an implementation that "always does nothing" would be green.
    #[test]
    fn moving_to_another_file_regenerates_the_preview() {
        let mut state = state_with_preview_open();

        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("inner.txt")],
            "inner.txt",
        );
        let generation = state.ui.layout_state.preview_generation;
        state.ui.layout_state.preview_encoding_override = Some(TextEncoding::ShiftJis);

        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("inner.txt")],
            "x.txt",
        );

        assert_ne!(
            state.ui.layout_state.preview_generation, generation,
            "it moved to another file, so the preview should be shown again"
        );
        assert_eq!(
            state.ui.layout_state.preview_encoding_override, None,
            "when the displayed target changes, the manual character-encoding choice should be released (#1361)"
        );
    }

    /// **A selection-driven submission reads at the default limit** (#2002).
    ///
    /// This is the very reason this feature exists. The cost of placing the body into the EDIT is
    /// about 93 ms/MiB on the UI thread (measured), and this route is passed **every time the
    /// selection moves by one** — if the limit that `show_file` stacks were rewritten to the
    /// full-text side, merely sweeping through the list with the arrow keys would stall for 0.7
    /// seconds each time. Swapping the constant would turn none of the other tests red, so it is
    /// pinned down here by name.
    #[test]
    fn a_selection_driven_preview_reads_only_the_default_limit() {
        let mut state = state_with_preview_open();

        navigate(&mut state, vec![mk_item("x.txt")], "x.txt");

        assert_eq!(
            request_limit(&state),
            Some(TEXT_PREVIEW_LIMIT_BYTES),
            "a request submitted by selection should read at the default limit"
        );
    }

    // ─── Exclusion from automatic loading (#1471) ─────────────────────────

    fn exclude(state: &mut WindowState, patterns: &[&str]) {
        state.ui.layout_state.preview_exclusion =
            crate::application::preview_exclusion::PreviewExclusion::from_patterns(patterns);
    }

    fn deferred_name(state: &WindowState) -> Option<&str> {
        state
            .ui
            .layout_state
            .preview_deferred
            .as_ref()
            .map(|r| r.display_name.as_str())
    }

    /// Even if a file matching an exclusion is selected, no generation request is thrown and it is
    /// only deferred (the core of #1471).
    ///
    /// `preview_request` is set only by `submit_preview`, so its staying `None` is the observation
    /// point for "loading has not started".
    #[test]
    fn an_excluded_file_submits_no_preview_job() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);

        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");

        assert!(
            state.ui.layout_state.preview_request.is_none(),
            "a request for an excluded file must not be thrown"
        );
        assert_eq!(
            deferred_name(&state),
            Some("a.pdf"),
            "it should be deferred for the load operation"
        );
        assert!(
            matches!(shown(&state), PreviewShown::File { name, .. } if name == "a.pdf"),
            "the target's identity is that file regardless of exclusion: {:?}",
            shown(&state)
        );
    }

    /// A file that does not match the exclusion is thrown as before. With the test above alone,
    /// even an implementation that "never throws" would be green.
    #[test]
    fn a_file_outside_the_exclusion_is_still_submitted() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);

        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");

        assert!(state.ui.layout_state.preview_request.is_some());
        assert_eq!(deferred_name(&state), None);
    }

    /// "Load This File" throws the deferred request as it is.
    #[test]
    fn loading_an_excluded_file_submits_the_deferred_request() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");

        PreviewController::load_excluded(&mut state);

        let request = state.ui.layout_state.preview_request.as_ref();
        assert_eq!(
            request.map(|r| r.display_name.as_str()),
            Some("a.pdf"),
            "the deferred request should be thrown"
        );
        assert_eq!(
            request.map(|r| r.text_limit),
            Some(TEXT_PREVIEW_LIMIT_BYTES),
            "the load reads at the same default limit as selection-driven (not the full text)"
        );
        assert_eq!(
            deferred_name(&state),
            None,
            "once thrown, the deferral becomes empty"
        );
    }

    /// Moving from an excluded file to another file discards the deferral. If left, a "Load This
    /// File" pressed later would go and read the previous file.
    #[test]
    fn moving_off_an_excluded_file_forgets_the_deferred_request() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        let items = || vec![mk_item("a.pdf"), dir_item("sub")];
        navigate(&mut state, items(), "a.pdf");
        assert_eq!(deferred_name(&state), Some("a.pdf"));

        navigate(&mut state, items(), "sub");

        assert_eq!(deferred_name(&state), None);
    }

    /// When the exclusion is removed by a settings change, the same file is loaded without
    /// reselecting it. The identity (`preview_shown`) does not include whether it is excluded, so
    /// unless it is dropped it is rejected as the "same target".
    #[test]
    fn removing_the_exclusion_loads_the_file_without_reselecting_it() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");
        assert!(state.ui.layout_state.preview_request.is_none());

        PreviewController::apply_config(&mut state, &crate::domain::config::AppConfig::default());

        assert!(
            state.ui.layout_state.preview_request.is_some(),
            "it should be loaded once the exclusion is removed"
        );
    }

    /// If the settings change does not change the exclusion, it does not re-show (the generation
    /// does not advance). This prevents "Loading…" from being interposed on every unrelated OK such
    /// as a theme change.
    #[test]
    fn an_unrelated_settings_change_does_not_regenerate_the_preview() {
        let mut state = state_with_preview_open();
        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");
        let generation = state.ui.layout_state.preview_generation;

        PreviewController::apply_config(&mut state, &crate::domain::config::AppConfig::default());

        assert_eq!(state.ui.layout_state.preview_generation, generation);
    }

    /// A folder in an excluded place does not look up an icon (the drawing-time `SHGetFileInfoW`
    /// stalls the UI thread on a slow share). A name pattern does not apply to folders.
    #[test]
    fn a_folder_in_an_excluded_place_draws_no_icon() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &[r"\\*", "*.pdf"]);

        let unc = std::path::Path::new(r"\\nas\share\photos");
        assert_eq!(PreviewController::folder_icon_path(&state, unc), None);
        let local = std::path::Path::new(r"C:\old.pdf");
        assert_eq!(
            PreviewController::folder_icon_path(&state, local),
            Some(local.to_path_buf())
        );
    }

    /// A file inside an archive is also checked against the archive file's location. The entry's
    /// `path` is a relative path inside the archive, so with that alone it would not match
    /// `L:\*`, and it would go and extract an archive on a drive that was supposed to be excluded.
    #[test]
    fn a_file_inside_an_archive_in_an_excluded_place_is_held_back() {
        let exclusion =
            crate::application::preview_exclusion::PreviewExclusion::from_patterns(&[r"L:\*"]);
        let entry = std::path::Path::new("inner/a.png");
        let on_nas = VirtualPath::from_archive(
            std::path::PathBuf::from(r"L:\photos.zip"),
            std::path::PathBuf::from("inner"),
        );
        assert!(PreviewController::holds_back(
            &exclusion, &on_nas, entry, "a.png"
        ));
        // A nested archive is also checked against the outermost real entity.
        let nested =
            VirtualPath::enter_archive(&on_nas, std::path::PathBuf::from("inner/deep.zip"));
        assert!(nested.is_in_archive());
        assert!(PreviewController::holds_back(
            &exclusion, &nested, entry, "a.png"
        ));

        let local = VirtualPath::from_archive(
            std::path::PathBuf::from(r"C:\photos.zip"),
            std::path::PathBuf::from("inner"),
        );
        assert!(!PreviewController::holds_back(
            &exclusion, &local, entry, "a.png"
        ));
    }

    /// A connection file system row is also checked against the URL that includes the connection
    /// target (#2435). The row's `path` is an absolute path on the server and has no host, so
    /// unless `holds_back` builds the URL, a per-server pattern would miss on every connection
    /// target. It must not match a different connection target.
    #[test]
    fn a_file_on_an_excluded_connection_host_is_held_back() {
        let cases = [
            (
                "sftp://*@nas.local:*",
                "sftp://alice@nas.local:22/home/alice",
                "sftp://alice@other.local:22/home/alice",
                "/home/alice/a.txt",
            ),
            (
                "ftp://nas.local:*",
                "ftp://nas.local:21/pub",
                "ftp://other.local:21/pub",
                "/pub/a.txt",
            ),
            (
                "davs://*@nas.local:*",
                "davs://alice@nas.local:443/dav",
                "davs://alice@other.local:443/dav",
                "/dav/a.txt",
            ),
            (
                "s3://*@s3.nas.local:*",
                "s3://AKIA@s3.nas.local:443/bucket",
                "s3://AKIA@s3.other.local:443/bucket",
                "/bucket/a.txt",
            ),
        ];
        for (pattern, excluded, other, row) in cases {
            let exclusion =
                crate::application::preview_exclusion::PreviewExclusion::from_patterns(&[pattern]);
            let excluded = VirtualPath::from_string(excluded);
            let other = VirtualPath::from_string(other);
            assert!(excluded.is_connection(), "{excluded:?}");
            assert!(other.is_connection(), "{other:?}");
            let row = std::path::Path::new(row);
            assert!(
                PreviewController::holds_back(&exclusion, &excluded, row, "a.txt"),
                "{pattern} should match {excluded:?}"
            );
            assert!(
                !PreviewController::holds_back(&exclusion, &other, row, "a.txt"),
                "{pattern} must not match {other:?}"
            );
        }
    }

    /// A pattern pointing at a connection target matches the subtree beneath it as an ancestor,
    /// and also matches when written with the decoded name (the address bar's form). Checking
    /// against the canonical URL (percent-encoded) would miss `写真`.
    #[test]
    fn a_connection_folder_pattern_covers_its_subtree_in_the_displayed_form() {
        let exclusion = crate::application::preview_exclusion::PreviewExclusion::from_patterns(&[
            "sftp://alice@NAS.local:22/home/alice/写真",
        ]);
        let folder = VirtualPath::from_string("sftp://alice@nas.local:22/home/alice/写真/2024");
        assert!(PreviewController::holds_back(
            &exclusion,
            &folder,
            std::path::Path::new("/home/alice/写真/2024/a.png"),
            "a.png"
        ));
        let sibling = VirtualPath::from_string("sftp://alice@nas.local:22/home/alice/写真2");
        assert!(!PreviewController::holds_back(
            &exclusion,
            &sibling,
            std::path::Path::new("/home/alice/写真2/a.png"),
            "a.png"
        ));
    }

    /// A search-result row based on a connection file system is also checked by building its
    /// location from the base. The current location is `search://`, so without looking at the base
    /// the connection target cannot be known.
    #[test]
    fn a_search_row_on_an_excluded_connection_host_is_held_back() {
        let exclusion = crate::application::preview_exclusion::PreviewExclusion::from_patterns(&[
            "sftp://*@nas.local:*",
        ]);
        let search = |base: &str| VirtualPath::Search {
            base: Box::new(VirtualPath::from_string(base)),
            query: Box::new(crate::domain::virtual_path::SearchQuery::new("a")),
        };
        let row = std::path::Path::new("/home/alice/sub/a.txt");
        assert!(PreviewController::holds_back(
            &exclusion,
            &search("sftp://alice@nas.local:22/home/alice"),
            row,
            "a.txt"
        ));
        assert!(!PreviewController::holds_back(
            &exclusion,
            &search("sftp://alice@other.local:22/home/alice"),
            row,
            "a.txt"
        ));
    }

    /// A URL-shaped pattern does not match local, UNC or archive, and a path-only pattern as before
    /// (`/home/*`) matches the same-named path on any connection target as before.
    #[test]
    fn connection_url_patterns_leave_other_places_as_they_were() {
        let url_only =
            crate::application::preview_exclusion::PreviewExclusion::from_patterns(&["sftp://*"]);
        let local = VirtualPath::from_string(r"C:\work");
        assert!(!PreviewController::holds_back(
            &url_only,
            &local,
            std::path::Path::new(r"C:\work\a.txt"),
            "a.txt"
        ));
        let unc = VirtualPath::from_string(r"\\nas\share");
        assert!(!PreviewController::holds_back(
            &url_only,
            &unc,
            std::path::Path::new(r"\\nas\share\a.txt"),
            "a.txt"
        ));
        let archive = VirtualPath::from_archive(
            std::path::PathBuf::from(r"C:\photos.zip"),
            std::path::PathBuf::from("inner"),
        );
        assert!(!PreviewController::holds_back(
            &url_only,
            &archive,
            std::path::Path::new("inner/a.png"),
            "a.png"
        ));

        let path_only =
            crate::application::preview_exclusion::PreviewExclusion::from_patterns(&["/home/*"]);
        for host in ["nas.local", "other.local"] {
            let folder = VirtualPath::from_string(&format!("sftp://alice@{host}:22/home/alice"));
            assert!(PreviewController::holds_back(
                &path_only,
                &folder,
                std::path::Path::new("/home/alice/a.txt"),
                "a.txt"
            ));
        }
    }

    /// If an exclusion change does not change the decision for the file currently shown, it does
    /// not re-show. Even if an unrelated pattern is added for a file loaded by hand (which also
    /// matched the old exclusion), it is not returned to the guidance text.
    #[test]
    fn an_unrelated_exclusion_change_keeps_a_manually_loaded_file() {
        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");
        PreviewController::load_excluded(&mut state);
        // The state after a non-text result such as an image or a PDF has arrived
        // (`handle_preview_ready` calls `forget_text_source` for non-text and forgets the
        // request). If the request were used as the material for the decision, it would be treated
        // here as "no file shown" and re-shown (PR#2432 review P2).
        PreviewController::forget_text_source(&mut state);
        assert!(state.ui.layout_state.preview_request.is_none());
        let generation = state.ui.layout_state.preview_generation;

        let config = crate::domain::config::AppConfig {
            preview: Some(crate::domain::config::PreviewConfig {
                excludes: Some(vec!["*.pdf".to_string(), "*.iso".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        PreviewController::apply_config(&mut state, &config);

        assert_eq!(
            state.ui.layout_state.preview_generation, generation,
            "the decision does not change, so it should not re-show"
        );
        assert_eq!(
            deferred_name(&state),
            None,
            "it should not return to the guidance text (the deferral)"
        );
    }

    /// "Load This File" when there is no deferred request, or when the pane is closed, throws
    /// nothing.
    #[test]
    fn loading_without_a_held_back_file_submits_nothing() {
        let mut state = state_with_preview_open();
        navigate(&mut state, vec![dir_item("sub")], "sub");
        PreviewController::load_excluded(&mut state);
        assert!(state.ui.layout_state.preview_request.is_none());

        let mut state = state_with_preview_open();
        exclude(&mut state, &["*.pdf"]);
        navigate(&mut state, vec![mk_item("a.pdf")], "a.pdf");
        state.ui.layout_state.preview_visible = false;
        PreviewController::load_excluded(&mut state);
        assert!(
            state.ui.layout_state.preview_request.is_none(),
            "it should not throw to a closed pane"
        );
    }

    /// After a full-text load, moving to another file returns to the default limit (#2002).
    ///
    /// If it did not return, it would become "once the full text has been read, every later file
    /// is read in full too", and the point of pinning the limit above would be lost.
    #[test]
    fn moving_on_after_a_full_load_goes_back_to_the_default_limit() {
        let mut state = state_with_preview_open();
        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("big.log")],
            "big.log",
        );
        // Create the premise of a full-text load (truncated text is being shown).
        state.ui.layout_state.preview_text_source = Some(PreviewTextSource {
            raw: std::sync::Arc::from(&b"abc"[..]),
            truncated: true,
            encoding: TextEncoding::Utf8,
            detected: TextEncoding::Utf8,
        });
        PreviewController::load_full_text(&mut state);
        assert_eq!(request_limit(&state), Some(TEXT_PREVIEW_FULL_LIMIT_BYTES));

        navigate(
            &mut state,
            vec![mk_item("x.txt"), mk_item("big.log")],
            "x.txt",
        );

        assert_eq!(
            request_limit(&state),
            Some(TEXT_PREVIEW_LIMIT_BYTES),
            "the next file should return to the default limit"
        );
    }

    /// A re-listing of a background pane must not steal the preview. The preview is decided by the
    /// active pane's selection (the other side is shown only when the pane is switched with
    /// `ILVN_GOT_FOCUS`).
    #[test]
    fn a_background_pane_listing_does_not_steal_the_preview() {
        let mut state = state_with_preview_open();
        push_second_pane(&mut state);
        state.ui.pane_manager.panes[1].active_tab_mut().list_view =
            Some(Box::new(crate::tests::mocks::MockListView::new()));

        navigate(&mut state, vec![mk_item("inner.txt")], "inner.txt");
        selection_changed(&mut state);
        let before = shown(&state).clone();

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            1,
            vec![mk_item("other.txt")],
            Some("other.txt"),
            true,
        )
        .expect("apply_items_to_pane should succeed");

        assert_eq!(
            shown(&state),
            &before,
            "it should keep showing the active pane's (0) target"
        );
    }

    /// If closed during generation and reopened, the discarded target is resubmitted (PR#1582
    /// review P2).
    ///
    /// The `cancel_in_flight` on closing only discards the job, and "Loading…" remains in the host.
    /// If the identity were carried over, the reopening would be rejected by deduplication and stay
    /// stuck until the selection moves.
    #[test]
    fn reopening_the_pane_resubmits_the_target_whose_job_was_cancelled() {
        let mut state = state_with_preview_open();
        navigate(&mut state, vec![mk_item("inner.txt")], "inner.txt");
        let generation = state.ui.layout_state.preview_generation;
        let null_window = HWND(std::ptr::null_mut());

        PreviewController::toggle(&mut state, null_window); // OFF: discards the job being generated
        assert!(!state.ui.layout_state.preview_visible);
        PreviewController::toggle(&mut state, null_window); // ON: reopens

        assert!(state.ui.layout_state.preview_visible);
        assert_ne!(
            state.ui.layout_state.preview_generation, generation,
            "the discarded target should be resubmitted on reopening (not stuck on \"Loading\")"
        );
    }

    /// Even with the same path, size and modified time, **a different folder being viewed makes it
    /// a different thing** and it is shown again. An item's `path` does not include connection
    /// information depending on the FS (for SFTP/FTP it is the remote absolute path itself), so
    /// keying on the path alone would leave the preview on the previous connection target for a
    /// same-named file on another host.
    #[test]
    fn the_same_path_in_another_folder_is_a_different_target() {
        let mut state = state_with_preview_open();

        navigate(&mut state, vec![mk_item("notes.txt")], "notes.txt");
        let first = shown(&state).clone();

        // Replace only the current folder (the item keeps the same path/size/modified time).
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\other"),
            ));
        navigate(&mut state, vec![mk_item("notes.txt")], "notes.txt");

        assert_ne!(
            shown(&state),
            &first,
            "a same-named file in another folder (another FS) should not be treated as the same"
        );
    }

    /// The multi-selection digest is decided only by the count and the total size (the drawing
    /// uses only those two values). If the count changes it is shown again, and if only the
    /// breakdown is swapped while the total is the same it is not shown again.
    #[test]
    fn the_multi_selection_digest_is_keyed_by_count_and_total_size() {
        let summary = |count, size| SelectionSummary {
            count,
            size,
            has_file: true,
        };
        let digest = |s| {
            PreviewController::desired_content(
                &state_with_preview_open(),
                0,
                s,
                Some(&mk_item("cursor.txt")),
            )
        };
        let two = digest(summary(2, 10));
        let three = digest(summary(3, 10));
        let two_larger = digest(summary(2, 11));

        assert!(matches!(
            two,
            PreviewShown::Multi {
                count: 2,
                total_size: 10
            }
        ));
        assert_eq!(
            two,
            digest(summary(2, 10)),
            "the same count and total size give the same digest = not shown again"
        );
        assert_ne!(two, three, "if the count changes it should be shown again");
        assert_ne!(
            two, two_larger,
            "if the total size changes it should be shown again"
        );
    }

    // ─── The digest is mark-based (#2430) ─────────────────────────────────

    fn sized(name: &str, size: u64) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::File,
            size,
            None,
            0,
        )
    }

    /// Arcs that peek at the `MockListView`'s marks, cursor, call record and model.
    struct MarkObserver {
        checked_indices: std::sync::Arc<std::sync::Mutex<Vec<i32>>>,
        selected_index: std::sync::Arc<std::sync::Mutex<Option<i32>>>,
        calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        model_items: std::sync::Arc<std::sync::Mutex<Vec<FileItem>>>,
    }

    /// Plugs a `MockListView` holding the observation Arcs into pane 0 and enumerates `items`.
    fn state_with_marks(items: Vec<FileItem>) -> (WindowState, MarkObserver) {
        let mut state = create_test_state();
        let mock = crate::tests::mocks::MockListView::new();
        let observer = MarkObserver {
            checked_indices: mock.checked_indices.clone(),
            selected_index: mock.selected_index.clone(),
            calls: mock.calls.clone(),
            model_items: mock.model_items.clone(),
        };
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(mock));
        state.ui.layout_state.preview_visible = true;
        let first = items[0].name.clone();
        navigate(&mut state, items, &first);
        (state, observer)
    }

    fn mark(observer: &MarkObserver, marks: &[i32], cursor: i32) {
        *observer.checked_indices.lock().unwrap() = marks.to_vec();
        *observer.selected_index.lock().unwrap() = Some(cursor);
    }

    /// With two or more marks, the digest is shown wherever the cursor is, and the count and size
    /// are the values of the same summary as the status bar (`selection_summary`).
    ///
    /// The mock's `get_selected_item_indices` returns the check set, so even the old implementation
    /// that collects the highlight would pass on the count alone. **That the summary was read** is
    /// pinned down by the call record (that the real view's summary counts the marks rather than
    /// the highlight is guarded by `selection_ops::tests`).
    #[test]
    fn marks_drive_the_digest_even_when_the_cursor_is_elsewhere() {
        let (mut state, observer) = state_with_marks(vec![
            sized("a.txt", 1),
            sized("b.txt", 20),
            sized("c.txt", 300),
            sized("d.txt", 4000),
        ]);
        mark(&observer, &[0, 1, 2], 3);
        observer.calls.lock().unwrap().clear();

        selection_changed(&mut state);
        let read_summary = observer
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "selection_summary");

        assert_eq!(
            shown(&state),
            &PreviewShown::Multi {
                count: 3,
                total_size: 321
            },
            "it should show the digest of the 3 marks, not the cursor row (d.txt)"
        );
        let status_bar = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("the list exists")
            .selection_summary();
        assert_eq!(
            (status_bar.count, status_bar.size),
            (3, 321),
            "the same values as the status bar"
        );
        assert!(
            read_summary,
            "the digest should be built from the same summary as the status bar"
        );
    }

    /// With only one mark, it shows the cursor row rather than the digest (it is not fixed on the
    /// marked row).
    #[test]
    fn a_single_mark_still_previews_the_cursor_row() {
        let (mut state, observer) = state_with_marks(vec![
            sized("a.txt", 1),
            sized("b.txt", 20),
            sized("c.txt", 300),
        ]);
        mark(&observer, &[0], 2);

        selection_changed(&mut state);

        match shown(&state) {
            PreviewShown::File { name, .. } => assert_eq!(name, "c.txt", "show the cursor row"),
            other => panic!("it should be a single-file preview: {other:?}"),
        }
    }

    /// A mark on `..` plus one file does not make a digest. `..` is in neither the operation's
    /// target nor the status bar's count (1 item), so the digest's "two or more" is aligned with
    /// that.
    #[test]
    fn a_mark_on_the_parent_dir_does_not_count_toward_the_digest() {
        let parent = FileItem::new(
            "..".to_string(),
            std::path::PathBuf::from("C:\\"),
            FileType::ParentDir,
            0,
            None,
            0,
        );
        let (mut state, observer) =
            state_with_marks(vec![parent, sized("a.txt", 1), sized("b.txt", 20)]);
        assert_eq!(
            observer
                .model_items
                .lock()
                .unwrap()
                .first()
                .map(|it| it.file_type),
            Some(FileType::ParentDir),
            "premise: the list should have `..` at the head"
        );
        mark(&observer, &[0, 1], 2);

        selection_changed(&mut state);

        match shown(&state) {
            PreviewShown::File { name, .. } => assert_eq!(name, "b.txt", "show the cursor row"),
            other => panic!("`..` should not be counted into a digest: {other:?}"),
        }
    }

    /// Clearing the marks back to 0 returns from the digest to the cursor row's single preview.
    #[test]
    fn clearing_the_marks_goes_back_to_the_cursor_row() {
        let (mut state, observer) = state_with_marks(vec![
            sized("a.txt", 1),
            sized("b.txt", 20),
            sized("c.txt", 300),
        ]);
        mark(&observer, &[0, 1], 2);
        selection_changed(&mut state);
        assert!(matches!(
            shown(&state),
            PreviewShown::Multi { count: 2, .. }
        ));

        mark(&observer, &[], 2);
        selection_changed(&mut state);

        match shown(&state) {
            PreviewShown::File { name, .. } => assert_eq!(name, "c.txt"),
            other => panic!("it should return to a single-file preview: {other:?}"),
        }
    }

    /// With no target (an empty folder) it shows the current folder's information, and follows when
    /// the folder changes. A navigation between empty folders has the cursor `None` in both, the
    /// form in which the selection route's notification is least likely to be sent.
    #[test]
    fn an_empty_folder_shows_the_current_folder_and_follows_navigation() {
        let mut state = state_with_preview_open();

        DirectoryListingController::apply_items_to_pane(&mut state, 0, vec![], None, true)
            .expect("apply_items_to_pane should succeed");
        selection_changed(&mut state);
        let first = shown(&state).clone();
        assert!(
            matches!(first, PreviewShown::CurrentFolder { item_count: 0, .. }),
            "an empty folder should show the current folder's information: {first:?}"
        );

        // Navigate to another empty folder (only the current path changes).
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(crate::domain::virtual_path::VirtualPath::from_physical(
                std::path::PathBuf::from("C:\\other"),
            ));
        DirectoryListingController::apply_items_to_pane(&mut state, 0, vec![], None, true)
            .expect("apply_items_to_pane should succeed");

        assert_ne!(
            shown(&state),
            &first,
            "it should change to the destination's folder information (the current path is part of the target's identity)"
        );
    }

    // ─── Details tab (#1507) ──────────────────────────────────────────────

    /// All transitions of opening/closing and tabs (2 states × 2 tabs × 2 commands). There is one
    /// rule: "if it is open and showing the command's tab, close it (the tab is kept); otherwise
    /// open on the command's tab".
    #[test]
    fn side_pane_command_table() {
        use SidePaneCmd::{Details as CmdD, Preview as CmdP};
        use SidePaneTab::{Details as D, Preview as P};
        let table = [
            // (open, tab, command) -> (open, tab)
            ((false, P, CmdP), (true, P)),
            ((false, P, CmdD), (true, D)),
            ((false, D, CmdP), (true, P)),
            ((false, D, CmdD), (true, D)),
            ((true, P, CmdP), (false, P)),
            ((true, P, CmdD), (true, D)),
            ((true, D, CmdP), (true, P)),
            ((true, D, CmdD), (false, D)),
        ];
        for ((visible, tab, cmd), expected) in table {
            assert_eq!(
                side_pane_command(visible, tab, cmd),
                expected,
                "visible={visible} tab={tab:?} cmd={cmd:?}"
            );
        }
    }

    /// While the Details tab is shown, no preview job is submitted even if the selection moves (and
    /// the generation does not advance).
    #[test]
    fn details_tab_does_not_submit_preview_job() {
        let mut state = state_with_preview_open();
        navigate(
            &mut state,
            vec![mk_item("a.txt"), mk_item("b.txt")],
            "a.txt",
        );
        assert!(state.ui.layout_state.preview_request.is_some());

        PreviewController::apply_tab(&mut state, SidePaneTab::Details);
        let generation = state.ui.layout_state.preview_generation;
        assert!(
            state.ui.layout_state.preview_request.is_none(),
            "switching to Details should discard the request in progress"
        );

        // Nothing is submitted for any of a selection move, a list replacement or a reselection.
        navigate(
            &mut state,
            vec![mk_item("b.txt"), mk_item("c.txt")],
            "b.txt",
        );
        selection_changed(&mut state);
        assert!(
            state.ui.layout_state.preview_request.is_none(),
            "a preview job must not be submitted on the Details tab"
        );
        assert_eq!(state.ui.layout_state.preview_generation, generation);
        assert!(state.ui.layout_state.preview_shown.is_none());
    }

    /// Returning from Details to Preview shows even the same file again (nothing is submitted while
    /// on Details, so if the identity were left it would be rejected as the "same target" and stay
    /// empty).
    #[test]
    fn select_preview_tab_resubmits() {
        let mut state = state_with_preview_open();
        let null_window = HWND(std::ptr::null_mut());
        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");

        PreviewController::select_tab(&mut state, null_window, SidePaneTab::Details);
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Details);
        assert!(state.ui.layout_state.preview_request.is_none());
        let generation = state.ui.layout_state.preview_generation;

        PreviewController::select_tab(&mut state, null_window, SidePaneTab::Preview);

        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Preview);
        let request = state.ui.layout_state.preview_request.as_ref();
        assert!(
            request.is_some_and(|r| r.display_name == "a.txt"),
            "even the same file should be resubmitted on returning to Preview: {request:?}"
        );
        assert_ne!(state.ui.layout_state.preview_generation, generation);
    }

    /// `switch-side-pane-tab` (#2611) swaps the tab only while open and **does not open or close**.
    /// A change that opens it while closed, or closes it while open, fails here.
    #[test]
    fn switch_tab_flips_only_while_open() {
        let mut state = state_with_preview_open();
        let null_window = HWND(std::ptr::null_mut());
        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Preview);

        PreviewController::switch_tab(&mut state, null_window);
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Details);
        assert!(
            state.ui.layout_state.preview_visible,
            "switching should not close it"
        );

        PreviewController::switch_tab(&mut state, null_window);
        assert_eq!(state.ui.layout_state.side_pane_tab, SidePaneTab::Preview);
        assert!(
            state.ui.layout_state.preview_visible,
            "switching should not close it"
        );

        state.ui.layout_state.preview_visible = false;
        PreviewController::switch_tab(&mut state, null_window);
        assert_eq!(
            state.ui.layout_state.side_pane_tab,
            SidePaneTab::Preview,
            "the tab should not change while closed either"
        );
        assert!(
            !state.ui.layout_state.preview_visible,
            "it should not open while closed"
        );
    }

    /// For an item with no creation time (S3, SFTP, archive, etc.), the whole row is omitted.
    #[test]
    fn info_rows_omit_missing_created() {
        crate::tests::i18n::init_i18n();
        let created_label = crate::fl!("info-row-created");
        let labels = |item: &FileItem| -> Vec<String> {
            PreviewController::build_info(
                InfoTarget::Item {
                    item,
                    location: "C:/work".to_string(),
                },
                None,
                None,
            )
            .rows
            .into_iter()
            .map(|row| row.label)
            .collect()
        };

        let mut item = mk_item("a.txt");
        item.created = None;
        assert!(
            !labels(&item).contains(&created_label),
            "the creation-time row is shown even though created is None"
        );

        item.created =
            Some(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(86_400));
        assert!(
            labels(&item).contains(&created_label),
            "the creation-time row is not shown even though created is set"
        );
    }

    /// The Location row becomes the current folder's display name when there is no location
    /// decided by the enumeration side (`relative_dir`). The three shapes (single, multiple, none
    /// selected) each have the rows expected.
    #[test]
    fn info_view_shapes_follow_the_target() {
        crate::tests::i18n::init_i18n();
        let item = mk_item("a.txt");
        let single = PreviewController::build_info(
            InfoTarget::Item {
                item: &item,
                location: "C:/work".to_string(),
            },
            None,
            None,
        );
        assert_eq!(single.title, "a.txt");
        assert!(
            single
                .rows
                .iter()
                .any(|r| r.label == crate::fl!("info-row-location") && r.value == "C:/work")
        );

        let multi = PreviewController::build_info(
            InfoTarget::Multi(SelectionSummary {
                count: 3,
                size: 2048,
                has_file: true,
            }),
            None,
            None,
        );
        assert_eq!(multi.rows.len(), 2);
        assert_eq!(multi.rows[0].value, "3");

        let folder = PreviewController::build_info(
            InfoTarget::Folder {
                name: "work".to_string(),
                location: "C:/work".to_string(),
            },
            None,
            None,
        );
        assert_eq!(folder.title, "work");
        assert_eq!(folder.rows.len(), 1);
    }

    // ─── Details tab metadata (#1507 M2) ──────────────────────────────────

    /// A state with the Details tab open (mock list + real `JobManager`). Submission is observed
    /// through `info_pending`, `info_in_flight` and the generation (`info_generation`).
    fn state_with_details_open() -> WindowState {
        let mut state = state_with_preview_open();
        crate::presentation::windows::window_state::pane_test_support::enable_role_resolve_jobs(
            &mut state,
        );
        PreviewController::apply_tab(&mut state, SidePaneTab::Details);
        state
    }

    fn mk_dir(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            std::path::PathBuf::from(format!("C:\\{name}")),
            FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// A folder listed in parts shows another row until the cursor row arrives. The scroll position
    /// of the details comes back with the row (#3382), and is not handed to another row or kept
    /// after the listing.
    #[test]
    fn the_details_scroll_survives_a_listing_in_parts() {
        use super::super::layout_state::InfoTargetId;
        let mut state = state_with_details_open();
        let parent = unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
            };
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                windows::core::w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .expect("message-only parent window");
        let colors = crate::presentation::components::preview_host::PreviewColors::from_tokens(
            state.ui.theme_state.theme.colors(),
            false,
        );
        state.ui.ui_components.preview_host = Some(
            crate::presentation::components::preview_host::PreviewHost::create(parent, colors)
                .expect("preview host"),
        );
        let id = |name: &str| -> InfoTargetId {
            InfoShown {
                pane: 0,
                view_id: crate::application::roles_updater::ViewId(1),
                folder_url: "C:/a".into(),
                shape: InfoShape::Item {
                    path: name.into(),
                    size: 1,
                    modified: None,
                    attributes: 0,
                    created: None,
                    mark_epoch: 0,
                },
            }
            .target()
        };
        let mut show = |name: &str, scrolled: Option<i32>, listing: bool| {
            let scroll = PreviewController::info_scroll_for(&mut state, id(name), listing);
            let host = state.ui.ui_components.preview_host.as_mut().expect("host");
            host.set_info(None, scrolled.unwrap_or(scroll));
            scroll
        };
        show("x", Some(70), false);
        assert_eq!(show("x", None, true), 70, "the same row in the first part");
        assert_eq!(show("first", None, true), 0, "a row shown for a moment");
        assert_eq!(show("second", None, true), 0);
        assert_eq!(show("x", None, false), 70, "the listing is complete");

        assert_eq!(show("first", None, true), 0);
        assert_eq!(show("first", None, false), 0, "the row is gone");
        assert_eq!(show("x", None, false), 0, "not kept after the listing");

        show("x", Some(70), false);
        assert_eq!(show("y", None, false), 0, "another row without a listing");
        assert_eq!(show("x", None, false), 0);

        // A tab switch in the middle of the listing returns to the top: the position set aside is
        // not used when the row is back.
        show("x", Some(70), false);
        assert_eq!(show("first", None, true), 0);
        PreviewController::apply_tab(&mut state, SidePaneTab::Preview);
        PreviewController::apply_tab(&mut state, SidePaneTab::Details);
        let scroll = PreviewController::info_scroll_for(&mut state, id("x"), false);
        assert_eq!(scroll, 0, "the tab was switched during the listing");

        state.ui.ui_components.preview_host = None;
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(parent) };
    }

    /// The scroll position of the details is kept while the target is the same (#3382): reading the
    /// item again with another size, time or mark does not change the target; another item, another
    /// folder and another kind of selection do.
    #[test]
    fn the_details_target_ignores_what_changes_on_a_reread() {
        let shown = |folder: &str, shape: InfoShape| InfoShown {
            pane: 0,
            view_id: crate::application::roles_updater::ViewId(1),
            folder_url: folder.into(),
            shape,
        };
        let item = |name: &str, size: u64| InfoShape::Item {
            path: name.into(),
            size,
            modified: (size > 1).then(std::time::SystemTime::now),
            attributes: size as u32,
            created: None,
            mark_epoch: size,
        };
        let base = shown("C:/a", item("x", 1)).target();
        assert_eq!(base, shown("C:/a", item("x", 2)).target());
        for other in [
            shown("C:/a", item("y", 1)),
            shown("C:/b", item("x", 1)),
            shown("C:/a", InfoShape::Folder),
            shown("C:/a", InfoShape::Multi { mark_epoch: 1 }),
        ] {
            assert_ne!(base, other.target());
        }
    }

    /// Selecting a real file on the Details tab submits a metadata read. Directories and virtual
    /// paths are not submitted.
    #[test]
    fn details_tab_submits_info_metadata_for_local_file() {
        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_item("a.jpg")], "a.jpg");
        assert!(
            state.ui.layout_state.info_pending.is_some(),
            "a metadata read should be submitted for a real file's cursor row"
        );
        assert!(state.ui.layout_state.info_in_flight.is_some());

        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_dir("dir")], "dir");
        assert!(
            state.ui.layout_state.info_pending.is_none(),
            "a directory is not submitted"
        );

        let mut state = state_with_details_open();
        let mut remote = mk_item("a.jpg");
        remote.path = std::path::PathBuf::from("https://example.com/a.jpg");
        navigate(&mut state, vec![remote], "a.jpg");
        assert!(
            state.ui.layout_state.info_pending.is_none(),
            "a virtual path is not submitted"
        );
    }

    /// Repeating `show_info` on the same item neither advances the generation nor resubmits (both
    /// while loading and after it has finished reading).
    #[test]
    fn same_item_does_not_resubmit_info_metadata() {
        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_item("a.jpg")], "a.jpg");
        let generation = state.ui.layout_state.info_generation;
        let job = state.ui.layout_state.info_in_flight;

        PreviewController::show_info(&mut state, 0);
        assert_eq!(state.ui.layout_state.info_generation, generation);
        assert_eq!(state.ui.layout_state.info_in_flight, job);

        // Redrawing after it has finished reading is the same.
        let payload = crate::application::job_manager::InfoMetadataPayload {
            job_id: job.expect("job"),
            target: generation,
            metadata: None,
            in_use: false,
        };
        PreviewController::handle_info_metadata_ready(&mut state, payload);
        assert!(state.ui.layout_state.info_metadata.is_some());
        PreviewController::show_info(&mut state, 0);
        assert_eq!(state.ui.layout_state.info_generation, generation);
        assert!(state.ui.layout_state.info_pending.is_none());
        assert!(state.ui.layout_state.info_in_flight.is_none());
    }

    /// A result whose generation does not match (one that arrived after the item moved) is not
    /// adopted.
    #[test]
    fn stale_info_metadata_is_discarded() {
        let mut state = state_with_details_open();
        navigate(
            &mut state,
            vec![mk_item("a.jpg"), mk_item("b.jpg")],
            "a.jpg",
        );
        let stale = state.ui.layout_state.info_generation;
        let job = state.ui.layout_state.info_in_flight.expect("job");
        navigate(
            &mut state,
            vec![mk_item("a.jpg"), mk_item("b.jpg")],
            "b.jpg",
        );
        assert_ne!(state.ui.layout_state.info_generation, stale);

        PreviewController::handle_info_metadata_ready(
            &mut state,
            crate::application::job_manager::InfoMetadataPayload {
                job_id: job,
                target: stale,
                metadata: Some(crate::domain::item_metadata::ItemMetadata {
                    title: Some("old".to_string()),
                    ..Default::default()
                }),
                in_use: false,
            },
        );

        assert!(
            state.ui.layout_state.info_metadata.is_none(),
            "a result of an old generation must not be adopted"
        );
        assert!(state.ui.layout_state.info_pending.is_some());
    }

    /// Switching to the Preview tab cancels the read, advances the generation and also discards the
    /// value that was read.
    #[test]
    fn leaving_details_cancels_info_metadata() {
        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_item("a.jpg")], "a.jpg");
        let generation = state.ui.layout_state.info_generation;

        PreviewController::apply_tab(&mut state, SidePaneTab::Preview);

        assert!(state.ui.layout_state.info_in_flight.is_none());
        assert!(state.ui.layout_state.info_pending.is_none());
        assert_ne!(state.ui.layout_state.info_generation, generation);
    }

    /// Rows are only for fields that have a value. Title alone gives 1 row; date taken and image
    /// dimensions give 2 rows.
    #[test]
    fn info_rows_skip_missing_fields() {
        use crate::domain::item_metadata::ItemMetadata;
        use crate::infrastructure::i18n;
        crate::tests::i18n::init_i18n();
        let item = mk_item("a.jpg");
        let build = |m: Option<&ItemMetadata>| {
            PreviewController::build_info(
                InfoTarget::Item {
                    item: &item,
                    location: "C:/".to_string(),
                },
                None,
                m,
            )
            .rows
        };
        let base = build(None).len();
        let labels = |m: &ItemMetadata| -> Vec<String> {
            build(Some(m))
                .into_iter()
                .skip(base)
                .map(|r| r.label)
                .collect()
        };

        let title_only = ItemMetadata {
            title: Some("T".to_string()),
            ..Default::default()
        };
        assert_eq!(labels(&title_only), vec![i18n::tr("label-col-title")]);

        let photo = ItemMetadata {
            date_taken: Some(std::time::SystemTime::UNIX_EPOCH),
            width: Some(640),
            height: Some(480),
            ..Default::default()
        };
        let photo_labels = vec![
            i18n::tr("label-col-date-taken"),
            i18n::tr("label-col-dimensions"),
        ];
        assert_eq!(labels(&photo), photo_labels);
        assert!(labels(&ItemMetadata::default()).is_empty());
    }

    // ─── Details tab link information (#3373) ─────────────────────────────

    use crate::domain::link::{LinkInfo, LinkPointer, LinkTargetState, PointerKind};

    fn pointer(target: &str, state: Option<LinkTargetState>) -> LinkInfo {
        LinkInfo {
            pointer: Some(LinkPointer {
                kind: PointerKind::Symbolic,
                target: std::path::PathBuf::from(target),
                state,
            }),
            ..Default::default()
        }
    }

    /// Delivers a result for the current generation, as the job does.
    fn deliver_links(state: &mut WindowState, info: Option<LinkInfo>, finished: bool) {
        let layout = &state.ui.layout_state;
        let payload = crate::application::job_manager::InfoLinksPayload {
            job_id: layout.info_links_in_flight.expect("job"),
            target: layout.info_links_generation,
            info,
            finished,
        };
        PreviewController::handle_info_links_ready(state, payload);
    }

    fn held_links(state: &WindowState) -> Option<&LinkInfo> {
        let (_, info) = state.ui.layout_state.info_links.as_ref()?;
        info.as_ref()
    }

    #[test]
    fn link_rows_follow_the_kind_and_state() {
        crate::tests::i18n::init_i18n();
        let rows = |info: &LinkInfo| PreviewController::link_rows(info);

        for state in [None, Some(LinkTargetState::Exists)] {
            let r = rows(&pointer("C:/real/target.txt", state));
            assert_eq!(r.len(), 2, "{r:?}");
            assert_eq!(r[0].label, crate::fl!("info-row-link-type"));
            assert_eq!(r[0].value, crate::fl!("info-link-symbolic"));
            assert!(!r[0].is_path);
            assert_eq!(r[1].label, crate::fl!("info-row-link-target"));
            assert_eq!(r[1].value, "C:/real/target.txt");
            assert!(r[1].is_path, "the target must be shortened in the middle");
        }

        let missing = rows(&pointer("C:/gone", Some(LinkTargetState::Missing)));
        assert_eq!(missing.len(), 3, "{missing:?}");
        assert_eq!(missing[2].label, crate::fl!("info-row-link-state"));
        assert_eq!(missing[2].value, crate::fl!("info-link-target-missing"));
        assert!(!missing[2].is_path);

        let unchecked = rows(&pointer("//srv/x", Some(LinkTargetState::Unchecked)));
        assert_eq!(unchecked.len(), 3, "{unchecked:?}");
        assert_eq!(unchecked[2].value, crate::fl!("info-link-target-unchecked"));

        let mut junction = pointer("C:/dest", None);
        junction.pointer.as_mut().unwrap().kind = PointerKind::Junction;
        assert_eq!(rows(&junction)[0].value, crate::fl!("info-link-junction"));
    }

    #[test]
    fn hard_link_rows_list_the_names_and_the_rest() {
        use crate::domain::link::HardLinks;
        crate::tests::i18n::init_i18n();
        let hard = |count: u32, names: Option<Vec<&str>>| LinkInfo {
            hard_links: Some(HardLinks {
                count,
                other_names: names.map(|n| n.into_iter().map(std::path::PathBuf::from).collect()),
            }),
            ..Default::default()
        };

        let r = PreviewController::link_rows(&hard(3, Some(vec!["C:/a/one", "C:/b/two"])));
        assert_eq!(r.len(), 3, "{r:?}");
        assert_eq!(r[0].label, crate::fl!("info-row-hard-links"));
        assert_eq!(r[0].value, "3");
        assert_eq!(r[1].label, crate::fl!("info-row-other-names"));
        assert_eq!(r[1].value, "C:/a/one");
        assert!(r[1].is_path);
        assert_eq!(r[2].label, "", "only the first name carries the label");
        assert_eq!(r[2].value, "C:/b/two");
        assert!(r[2].is_path);

        let names: Vec<&str> = vec!["C:/1", "C:/2", "C:/3", "C:/4", "C:/5"];
        let r = PreviewController::link_rows(&hard(8, Some(names)));
        assert_eq!(r.len(), 7, "{r:?}");
        assert_eq!(r[6].label, "");
        assert_eq!(r[6].value, crate::fl!("info-other-names-more", count = 2));
        assert!(!r[6].is_path);

        let r = PreviewController::link_rows(&hard(4, None));
        assert_eq!(
            r.len(),
            1,
            "an unknown name list adds only the count: {r:?}"
        );
        assert_eq!(r[0].value, "4");

        assert!(PreviewController::link_rows(&LinkInfo::default()).is_empty());
    }

    #[test]
    fn stream_rows_show_the_name_and_the_size() {
        use crate::domain::link::{NamedStream, NamedStreams};
        crate::tests::i18n::init_i18n();
        let stream = |name: &str, size: u64| NamedStream {
            name: name.to_string(),
            size,
        };
        let streams = |count: usize, listed: Vec<NamedStream>| NamedStreams { count, listed };

        let r = PreviewController::stream_rows(&streams(
            2,
            vec![stream("Zone.Identifier", 0), stream("note", 2048)],
        ));
        assert_eq!(r.len(), 2, "{r:?}");
        assert_eq!(r[0].label, crate::fl!("info-row-streams"));
        assert_eq!(
            r[0].value,
            crate::fl!(
                "info-stream-value",
                name = "Zone.Identifier",
                size = format_size(0)
            ),
            "a size of 0 is shown too"
        );
        assert_eq!(r[1].label, "", "only the first row carries the label");
        assert_eq!(
            r[1].value,
            crate::fl!("info-stream-value", name = "note", size = format_size(2048))
        );
        assert!(r.iter().all(|row| !row.is_path));

        let five: Vec<NamedStream> = (0..5).map(|i| stream(&format!("s{i}"), 1)).collect();
        let r = PreviewController::stream_rows(&streams(5, five.clone()));
        assert_eq!(r.len(), 5, "exactly the limit has no remainder row: {r:?}");

        let r = PreviewController::stream_rows(&streams(8, five));
        assert_eq!(r.len(), 6, "{r:?}");
        assert_eq!(r[5].label, "");
        assert_eq!(r[5].value, crate::fl!("info-other-names-more", count = 3));
        assert!(!r[5].is_path);

        let r = PreviewController::stream_rows(&streams(1, vec![stream("a\u{202E}b", 1)]));
        assert!(r[0].value.contains("<U+202E>"), "{:?}", r[0].value);
        assert!(!r[0].value.contains('\u{202E}'));

        // Through `build_info`: after the attributes, before the metadata.
        let item = mk_item("a.jpg");
        let links = LinkInfo {
            streams: Some(streams(1, vec![stream("note", 5)])),
            ..Default::default()
        };
        let metadata = crate::domain::item_metadata::ItemMetadata {
            title: Some("T".to_string()),
            ..Default::default()
        };
        let view = PreviewController::build_info(
            InfoTarget::Item {
                item: &item,
                location: "C:/".to_string(),
            },
            Some(&links),
            Some(&metadata),
        );
        let pos = |label: String| view.rows.iter().position(|r| r.label == label).unwrap();
        let streams_at = pos(crate::fl!("info-row-streams"));
        assert!(pos(crate::fl!("preview-details-attributes")) < streams_at);
        assert!(streams_at < pos(crate::infrastructure::i18n::tr("label-col-title")));
    }

    #[test]
    fn files_and_folders_submit_info_links_but_virtual_paths_do_not() {
        let submitted = |item: FileItem| {
            let mut state = state_with_details_open();
            let name = item.name.clone();
            navigate(&mut state, vec![item], &name);
            state.ui.layout_state.info_links_in_flight.is_some()
        };
        assert!(submitted(mk_item("a.txt")));
        assert!(submitted(mk_dir("dir")), "a folder can have streams");
        let mut remote = mk_item("a.txt");
        remote.path = std::path::PathBuf::from("https://example.com/a.txt");
        assert!(!submitted(remote));
    }

    #[test]
    fn stale_info_links_are_discarded() {
        let mut state = state_with_details_open();
        let items = || vec![mk_item("a.txt"), mk_item("b.txt")];
        navigate(&mut state, items(), "a.txt");
        let target = state.ui.layout_state.info_links_generation;
        let job_id = state.ui.layout_state.info_links_in_flight.expect("job");
        navigate(&mut state, items(), "b.txt");
        PreviewController::handle_info_links_ready(
            &mut state,
            crate::application::job_manager::InfoLinksPayload {
                job_id,
                target,
                info: Some(pointer("old", None)),
                finished: true,
            },
        );
        assert_eq!(held_links(&state), None);
        assert!(state.ui.layout_state.info_links_in_flight.is_some());
    }

    #[test]
    fn leaving_details_cancels_info_links() {
        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");
        let generation = state.ui.layout_state.info_links_generation;
        PreviewController::apply_tab(&mut state, SidePaneTab::Preview);
        let layout = &state.ui.layout_state;
        assert!(layout.info_links_in_flight.is_none() && layout.info_links.is_none());
        assert_ne!(layout.info_links_generation, generation);
    }

    /// Listing the same folder again reads the links again, and what was shown stays (with the
    /// state of the target) until that target has been checked.
    #[test]
    fn relisting_rereads_links_and_keeps_the_shown_rows() {
        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");
        deliver_links(&mut state, Some(pointer("t", None)), false);
        let missing = pointer("t", Some(LinkTargetState::Missing));
        deliver_links(&mut state, Some(missing.clone()), true);
        // The result of a read that became stale before it finished is read once more.
        if state.ui.layout_state.info_links_in_flight.is_some() {
            deliver_links(&mut state, Some(missing.clone()), true);
        }
        assert!(state.ui.layout_state.info_links_in_flight.is_none());

        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");
        assert!(
            state.ui.layout_state.info_links_in_flight.is_some(),
            "the links are read again although the size and the time did not change"
        );
        assert_eq!(held_links(&state), Some(&missing));
        deliver_links(&mut state, Some(pointer("t", None)), false);
        assert_eq!(held_links(&state), Some(&missing));
        let exists = pointer("t", Some(LinkTargetState::Exists));
        deliver_links(&mut state, Some(exists.clone()), true);
        assert_eq!(held_links(&state), Some(&exists));
        assert!(state.ui.layout_state.info_links_in_flight.is_none());
    }

    /// While a read waits for a target, listing again does not start another one; it runs once
    /// after the first has finished.
    #[test]
    fn relisting_does_not_stack_reads() {
        let mut state = state_with_details_open();
        navigate(&mut state, vec![mk_item("a.txt")], "a.txt");
        let job = state.ui.layout_state.info_links_in_flight;
        assert!(job.is_some());
        for _ in 0..3 {
            navigate(&mut state, vec![mk_item("a.txt")], "a.txt");
            assert_eq!(state.ui.layout_state.info_links_in_flight, job);
        }
        deliver_links(&mut state, None, true);
        let second = state.ui.layout_state.info_links_in_flight;
        assert!(second.is_some() && second != job);
        deliver_links(&mut state, None, true);
        assert_eq!(state.ui.layout_state.info_links_in_flight, None);
    }

    // ─── The same file, changed on disk (#3384) ───────────────────────────

    /// `a.jpg` with `size`, as the list holds it after a write.
    fn written(size: u64) -> Vec<FileItem> {
        let mut item = mk_item("a.jpg");
        item.size = size;
        vec![item, mk_item("b.jpg")]
    }

    /// Completes the metadata read in flight: a title, or the file was in use.
    fn deliver_title(state: &mut WindowState, title: Option<&str>) {
        let layout = &state.ui.layout_state;
        let payload = crate::application::job_manager::InfoMetadataPayload {
            job_id: layout.info_in_flight.expect("job"),
            target: layout.info_generation,
            metadata: title.map(|title| crate::domain::item_metadata::ItemMetadata {
                title: Some(title.to_string()),
                ..Default::default()
            }),
            in_use: title.is_none(),
        };
        PreviewController::handle_info_metadata_ready(state, payload);
    }

    fn shown_values(state: &WindowState) -> Vec<String> {
        let view = state.ui.layout_state.info_view.as_ref().expect("details");
        view.rows.iter().map(|row| row.value.clone()).collect()
    }

    fn shows(state: &WindowState, value: &str) -> bool {
        shown_values(state).iter().any(|shown| shown == value)
    }

    #[test]
    fn a_changed_file_keeps_its_rows_until_they_are_read_again() {
        let mut state = state_with_details_open();
        navigate(&mut state, written(5), "a.jpg");
        deliver_title(&mut state, Some("before"));
        deliver_links(&mut state, Some(pointer("C:/before", None)), true);
        if state.ui.layout_state.info_links_in_flight.is_some() {
            deliver_links(&mut state, Some(pointer("C:/before", None)), true);
        }

        navigate(&mut state, written(23), "a.jpg");
        for value in [&format_size(23), "before", "C:/before"] {
            assert!(shows(&state, value), "{value}: {:?}", shown_values(&state));
        }
        deliver_title(&mut state, Some("after"));
        deliver_links(&mut state, Some(pointer("C:/after", None)), true);
        for value in [&format_size(23), "after", "C:/after"] {
            assert!(shows(&state, value), "{value}: {:?}", shown_values(&state));
        }
        assert!(!shows(&state, "before") && !shows(&state, "C:/before"));
    }

    #[test]
    fn another_file_drops_the_rows() {
        let mut state = state_with_details_open();
        navigate(&mut state, written(5), "a.jpg");
        deliver_title(&mut state, Some("before"));
        deliver_links(&mut state, Some(pointer("C:/before", None)), true);
        navigate(&mut state, written(5), "b.jpg");
        assert!(!shows(&state, "before") && !shows(&state, "C:/before"));
        assert!(state.ui.layout_state.info_in_flight.is_some());
    }

    /// The read in flight is neither cancelled nor joined by another one; one more runs after it.
    #[test]
    fn repeated_writes_do_not_stack_metadata_reads() {
        let mut state = state_with_details_open();
        navigate(&mut state, written(1), "a.jpg");
        let job = state.ui.layout_state.info_in_flight;
        assert!(job.is_some());
        for size in 2..5 {
            navigate(&mut state, written(size), "a.jpg");
            assert_eq!(state.ui.layout_state.info_in_flight, job);
        }
        deliver_title(&mut state, Some("first"));
        assert!(shows(&state, "first"));
        let second = state.ui.layout_state.info_in_flight;
        assert!(second.is_some() && second != job);
        deliver_title(&mut state, Some("second"));
        assert!(shows(&state, "second"));
        assert_eq!(state.ui.layout_state.info_in_flight, None);
    }

    #[test]
    fn a_file_in_use_keeps_the_metadata_and_is_read_again() {
        let mut state = state_with_details_open();
        navigate(&mut state, written(5), "a.jpg");
        deliver_title(&mut state, Some("before"));
        navigate(&mut state, written(23), "a.jpg");
        deliver_title(&mut state, None);
        assert!(shows(&state, "before"), "{:?}", shown_values(&state));
        assert_eq!(
            state.ui.layout_state.info_in_flight, None,
            "it waits for the next change"
        );

        // The next change of the list reads it again although this file did not change.
        PreviewController::sync_after_watch_diff(&mut state, 0);
        assert!(state.ui.layout_state.info_in_flight.is_some());
        deliver_title(&mut state, Some("after"));
        assert!(shows(&state, "after") && !shows(&state, "before"));

        // Coming back to a file that was in use reads it again too.
        navigate(&mut state, written(24), "a.jpg");
        deliver_title(&mut state, None);
        navigate(&mut state, written(24), "b.jpg");
        navigate(&mut state, written(24), "a.jpg");
        assert!(!shows(&state, "after"));
        assert!(state.ui.layout_state.info_in_flight.is_some());
    }

    /// The other program closes the file while the read that will find it in use is still running.
    /// No later change reports that, so the read runs once more, and only once.
    #[test]
    fn a_change_during_a_read_that_finds_the_file_in_use_is_not_lost() {
        let mut state = state_with_details_open();
        navigate(&mut state, written(5), "a.jpg");
        PreviewController::sync_after_watch_diff(&mut state, 0);
        deliver_title(&mut state, None);
        assert!(state.ui.layout_state.info_in_flight.is_some());
        deliver_title(&mut state, None);
        assert_eq!(state.ui.layout_state.info_in_flight, None);
    }

    /// A program writes a file in two steps. The read of the incomplete first version found nothing,
    /// but the list already has the second one, so the rows wait for the next read.
    #[test]
    fn an_empty_result_of_an_older_version_does_not_remove_the_rows() {
        let empty = |state: &mut WindowState| {
            let layout = &state.ui.layout_state;
            let payload = crate::application::job_manager::InfoMetadataPayload {
                job_id: layout.info_in_flight.expect("job"),
                target: layout.info_generation,
                metadata: None,
                in_use: false,
            };
            PreviewController::handle_info_metadata_ready(state, payload);
        };
        let mut state = state_with_details_open();
        navigate(&mut state, written(5), "a.jpg");
        deliver_title(&mut state, Some("before"));
        navigate(&mut state, written(6), "a.jpg");
        navigate(&mut state, written(23), "a.jpg");
        empty(&mut state);
        assert!(shows(&state, "before"), "{:?}", shown_values(&state));
        assert!(state.ui.layout_state.info_in_flight.is_some());
        // Nothing changed during this read: the file really has no metadata.
        empty(&mut state);
        assert!(!shows(&state, "before"));
        assert_eq!(state.ui.layout_state.info_in_flight, None);
    }

    /// The metadata of the file that was replaced is not kept when the new one is in use.
    #[test]
    fn a_replaced_file_does_not_lend_its_metadata_to_the_new_one() {
        use crate::domain::watcher::FsEvent;
        let root = std::path::Path::new("C:\\");
        let renamed = |new_name: &str| FsEvent::Renamed {
            old_name: "new.tmp".into(),
            new_name: new_name.into(),
        };
        for (event, kept) in [
            (renamed("A.jpg"), false),
            (FsEvent::Added("a.jpg".into()), false),
            (FsEvent::Modified("a.jpg".into()), true),
            (renamed("b.jpg"), true),
        ] {
            let mut state = state_with_details_open();
            navigate(&mut state, written(5), "a.jpg");
            deliver_title(&mut state, Some("before"));
            PreviewController::note_replaced_file(
                &mut state,
                0,
                root,
                std::slice::from_ref(&event),
            );
            navigate(&mut state, written(23), "a.jpg");
            assert!(shows(&state, "before"), "until the read ends: {event:?}");
            deliver_title(&mut state, None);
            assert_eq!(shows(&state, "before"), kept, "{event:?}");
        }

        // Once the new file was read, its own metadata is kept like any other.
        let mut state = state_with_details_open();
        navigate(&mut state, written(5), "a.jpg");
        deliver_title(&mut state, Some("before"));
        PreviewController::note_replaced_file(&mut state, 0, root, &[renamed("a.jpg")]);
        navigate(&mut state, written(6), "a.jpg");
        deliver_title(&mut state, Some("after"));
        navigate(&mut state, written(23), "a.jpg");
        deliver_title(&mut state, None);
        assert!(shows(&state, "after"));

        // The new file can have the same size and time. It is read all the same, once.
        for (title, expected) in [(Some("after"), "after"), (None, "")] {
            let mut state = state_with_details_open();
            navigate(&mut state, written(5), "a.jpg");
            deliver_title(&mut state, Some("before"));
            PreviewController::note_replaced_file(&mut state, 0, root, &[renamed("a.jpg")]);
            navigate(&mut state, written(5), "a.jpg");
            assert!(shows(&state, "before"));
            assert!(state.ui.layout_state.info_in_flight.is_some());
            deliver_title(&mut state, title);
            assert!(!shows(&state, "before"));
            assert!(expected.is_empty() || shows(&state, expected));
            assert_eq!(state.ui.layout_state.info_in_flight, None, "{title:?}");
        }

        // A read that started before the replacement is not adopted.
        let mut state = state_with_details_open();
        navigate(&mut state, written(5), "a.jpg");
        deliver_title(&mut state, Some("before"));
        navigate(&mut state, written(6), "a.jpg");
        let old = state.ui.layout_state.info_generation;
        PreviewController::note_replaced_file(&mut state, 0, root, &[renamed("a.jpg")]);
        navigate(&mut state, written(23), "a.jpg");
        assert_ne!(state.ui.layout_state.info_generation, old);
        assert!(state.ui.layout_state.info_in_flight.is_some());
        assert!(!shows(&state, "before"));
    }

    /// A listing again (`F5`) retries a file that was in use, and closing the pane during that read
    /// does not leave the old value behind as if it had been read.
    #[test]
    fn closing_the_pane_during_a_reread_does_not_keep_the_old_metadata() {
        let mut state = state_with_details_open();
        navigate(&mut state, written(5), "a.jpg");
        deliver_title(&mut state, Some("before"));
        navigate(&mut state, written(23), "a.jpg");
        deliver_title(&mut state, None);
        navigate(&mut state, written(23), "a.jpg");
        assert!(state.ui.layout_state.info_in_flight.is_some(), "relisted");

        PreviewController::cancel_info(&mut state);
        PreviewController::refresh_info(&mut state);
        assert!(!shows(&state, "before"));
        assert!(state.ui.layout_state.info_in_flight.is_some());
    }

    // ─── Details tab tags (#1507 M3) ──────────────────────────────────────

    use crate::application::tag_manager::TagManager;
    use crate::domain::tag::{TagColor, TagStore};
    use crate::presentation::itemviews::tag_badges::TagState;
    use crate::presentation::windows::window_state::TagController;

    /// A state with the Details tab open and the tag feature wired up. The first of `items` is the
    /// cursor row.
    fn state_with_tags(items: Vec<FileItem>) -> (WindowState, MarkObserver, Arc<TagManager>) {
        use crate::domain::config::AppConfig;
        use crate::presentation::theme::color_tokens::{AccentColors, ColorTokens};
        let (mut state, observer) = state_with_marks(items);
        let store = Arc::new(TagManager::new());
        state.ui.tags = TagState::new(store.clone());
        state.ui.tags.refresh_colors(
            &ColorTokens::new(false, AccentColors::DEFAULT),
            &AppConfig::default(),
        );
        PreviewController::apply_tab(&mut state, SidePaneTab::Details);
        PreviewController::show_info(&mut state, 0);
        (state, observer, store)
    }

    use std::sync::Arc;

    fn key_of(state: &WindowState, name: &str) -> String {
        let current = state.ui.pane_manager.panes[0].get_current_path();
        crate::application::navigator::item_identity_key(current, &sized(name, 0))
            .expect("it can be derived")
    }

    /// The details tags handed to the host (name, whether to show "×"). Fails if there is no
    /// section.
    fn shown_tags(state: &WindowState) -> Vec<(String, bool)> {
        state
            .ui
            .layout_state
            .info_view
            .as_ref()
            .and_then(|view| view.tags.as_ref())
            .expect("the tag section should be shown")
            .tags
            .iter()
            .map(|t| (t.name.clone(), t.removable))
            .collect()
    }

    /// Fails if, with two items marked, a tag that only one of them has appears as a chip (only
    /// the common tags are shown).
    #[test]
    fn multi_selection_shows_common_tags_only() {
        let (mut state, observer, store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        let red = store.create("red", TagColor::Red).id;
        let blue = store.create("blue", TagColor::Blue).id;
        store.assign(&key_of(&state, "a.txt"), &red);
        store.assign(&key_of(&state, "a.txt"), &blue);
        store.assign(&key_of(&state, "b.txt"), &red);

        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);

        assert_eq!(
            shown_tags(&state),
            vec![("red".to_string(), true)],
            "only red, which every target has. blue, which only a has, is not shown"
        );
    }

    /// The "×" of a tag handed out by a rule alone is not shown (pressing it would not change the
    /// appearance and would remove only the manual assignment, #1455). It is shown for a manually
    /// assigned tag.
    #[test]
    fn rule_only_tag_has_no_remove_button() {
        use crate::application::tag_rule::TagRule;
        let (mut state, _observer, store) = state_with_tags(vec![sized("a.txt", 1)]);
        let manual = store.create("manual", TagColor::Red).id;
        let by_rule = store.create("by-rule", TagColor::Blue).id;
        store.assign(&key_of(&state, "a.txt"), &manual);
        store.set_rules(vec![TagRule::new(by_rule, "*.txt", "", true)]);

        // The store was rewritten directly, so have it rebuilt even though the selection is the
        // same (in production, attaching/detaching does the same through `refresh_tag_views`).
        PreviewController::refresh_info(&mut state);

        let tags = shown_tags(&state);
        assert!(
            tags.contains(&("manual".to_string(), true)),
            "show × for a manual assignment: {tags:?}"
        );
        assert!(
            tags.contains(&("by-rule".to_string(), false)),
            "× must not be shown for a tag that comes only from a rule: {tags:?}"
        );
    }

    /// Attaching/detaching while the Details tab is shown updates the tags in the content handed to
    /// the host (the details are redrawn at the exit of `persist_and_refresh`).
    #[test]
    fn tag_change_refreshes_info_pane() {
        let (mut state, _observer, store) = state_with_tags(vec![sized("a.txt", 1)]);
        store.create("red", TagColor::Red);
        assert!(shown_tags(&state).is_empty(), "none is attached at first");

        TagController::handle_toggle_tag(&mut state, 0);
        assert_eq!(
            shown_tags(&state),
            vec![("red".to_string(), true)],
            "the assignment reaches the details"
        );

        let red = TagController::tags(&state).remove(0).id;
        TagController::handle_unassign_tag(&mut state, &red);
        assert!(
            shown_tags(&state).is_empty(),
            "the removal reaches the details too"
        );
    }

    /// Pressing "×" with multiple targets removes the manual assignment from all targets.
    #[test]
    fn remove_tag_unassigns_from_all_targets() {
        let (mut state, observer, store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        let red = store.create("red", TagColor::Red).id;
        for name in ["a.txt", "b.txt", "c.txt"] {
            store.assign(&key_of(&state, name), &red);
        }
        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);

        TagController::handle_unassign_tag(&mut state, &red);

        for name in ["a.txt", "b.txt"] {
            assert!(
                store.assigned_ids(&key_of(&state, name)).is_empty(),
                "it was not removed from {name}"
            );
        }
        assert_eq!(
            store.assigned_ids(&key_of(&state, "c.txt")),
            vec![red],
            "a row that is not marked is not touched"
        );
    }

    /// If, with two or more marks left, the advance lands on a different row, the details show the
    /// landing row, so the marks' common tags are not shown, and "×" does not remove from the
    /// marked rows either (PR#2610 review P2).
    #[test]
    fn advance_landing_does_not_show_or_touch_the_marks_tags() {
        let (mut state, observer, store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        let red = store.create("red", TagColor::Red).id;
        for name in ["a.txt", "b.txt"] {
            store.assign(&key_of(&state, name), &red);
        }
        mark(&observer, &[0, 1], 2);
        PreviewController::follow_cursor(&mut state, 0);
        let view = state
            .ui
            .layout_state
            .info_view
            .as_ref()
            .expect("show the details");
        assert_eq!(view.title, "c.txt");
        assert!(
            view.tags.is_none(),
            "the marks' tags must not be shown while the landing row is shown"
        );
        assert!(TagController::details_targets(&state, 0).is_empty());

        TagController::handle_unassign_tag(&mut state, &red);
        for name in ["a.txt", "b.txt"] {
            assert_eq!(
                store.assigned_ids(&key_of(&state, name)),
                vec![red.clone()],
                "the tags of {name} must not be removed"
            );
        }

        // Leaving the landing row and returning to the digest shows the common tags.
        mark(&observer, &[0, 1], 0);
        PreviewController::update_for_selection(&mut state, 0);
        assert_eq!(shown_tags(&state), vec![("red".to_string(), true)]);
    }

    /// With one mark and the cursor on a different row, the row the details show and the target of
    /// "+" (the marked row) disagree, so the whole tag section is not shown.
    #[test]
    fn single_mark_away_from_the_cursor_hides_the_tag_section() {
        let (mut state, observer, _store) =
            state_with_tags(vec![sized("a.txt", 1), sized("b.txt", 1)]);
        mark(&observer, &[1], 0);
        PreviewController::show_info(&mut state, 0);
        assert!(
            state
                .ui
                .layout_state
                .info_view
                .as_ref()
                .is_some_and(|v| v.tags.is_none())
        );
    }

    /// Navigates to `tag://{id}` with the equivalent of `OpenTag` (`TagController::open_tag`). A
    /// locked tab diverts to a new tab, so it is observed at that tab's current location.
    #[test]
    fn open_tag_navigates_to_tag_query() {
        let (mut state, _observer, store) = state_with_tags(vec![sized("a.txt", 1)]);
        let red = store.create("red", TagColor::Red).id;
        // The provider that resolves `tag://` needs the assignment table that is wired at startup.
        state.services.cloud_fs.set_tag_manager(store.clone());
        state.ui.pane_manager.panes[0].active_tab_mut().attrs.locked = true;

        TagController::open_tag(&mut state, HWND(std::ptr::null_mut()), &red);

        assert_eq!(
            state.ui.pane_manager.panes[0].get_current_path(),
            &VirtualPath::TagQuery {
                id: red.as_str().to_string()
            },
            "the active pane's current location becomes tag://{{id}}"
        );
    }

    // ─── Details tab location, deduplication and advance landing (#1507 review fixes) ──

    /// A search result's "Location" becomes the origin's display, not the URL (`search://…`), and
    /// what is under `sub` connects beneath it. If the origin is URL-shaped it joins with `/`,
    /// otherwise with `\`. It fails if `search://` appears.
    #[test]
    fn search_result_location_joins_base_and_relative_dir() {
        use crate::domain::file_system::RelativeLocation;
        use crate::domain::virtual_path::SearchQuery;
        let base = VirtualPath::from_physical(std::path::PathBuf::from("C:\\work"));
        let search = VirtualPath::Search {
            base: Box::new(base.clone()),
            query: Box::new(SearchQuery::default()),
        };
        let base_text =
            PreviewController::current_location_text(PreviewController::location_base(&search));
        assert!(
            !base_text.contains("search://"),
            "the origin's display: {base_text}"
        );
        assert_eq!(
            base_text,
            PreviewController::current_location_text(&base),
            "the search result's base is the origin itself"
        );

        // Directly under the origin (no relative location) → the origin's display.
        assert_eq!(
            PreviewController::joined_location(&base_text, None),
            base_text
        );
        // Under `sub` → beneath the origin.
        let sub = RelativeLocation::new(vec![std::sync::Arc::from("sub")], '\\');
        assert_eq!(
            PreviewController::joined_location(&base_text, sub.as_ref()),
            format!("{base_text}\\sub")
        );
        // If there is already a separator at the end, it is not doubled.
        assert_eq!(
            PreviewController::join_location_text("C:\\work\\", "sub"),
            "C:\\work\\sub"
        );
        // A URL-shaped origin joins with `/`.
        assert_eq!(
            PreviewController::join_location_text("sftp://host/dir", "sub"),
            "sftp://host/dir/sub"
        );
        // An absolute location (a list with no origin) is not joined with the base.
        let absolute = RelativeLocation::absolute("D:\\", vec![std::sync::Arc::from("x")], '\\');
        assert_eq!(
            PreviewController::joined_location("tag://t1", absolute.as_ref()),
            "D:\\x"
        );
        // A current path that is not a search is itself.
        assert_eq!(
            PreviewController::current_location_text(PreviewController::location_base(&base)),
            PreviewController::current_location_text(&base)
        );
    }

    /// `search://` does not appear in the "Location" row of details built in a search-result list
    /// (it is run through to the actual construction).
    #[test]
    fn search_result_details_show_the_base_not_the_search_url() {
        use crate::domain::file_system::RelativeLocation;
        use crate::domain::virtual_path::SearchQuery;
        crate::tests::i18n::init_i18n();
        let (mut state, observer, _store) = state_with_tags(vec![sized("a.txt", 1)]);
        let base = VirtualPath::from_physical(std::path::PathBuf::from("C:\\work"));
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(VirtualPath::Search {
                base: Box::new(base.clone()),
                query: Box::new(SearchQuery::default()),
            });
        observer.model_items.lock().unwrap()[0].relative_dir =
            RelativeLocation::new(vec![std::sync::Arc::from("sub")], '\\');

        PreviewController::refresh_info(&mut state);

        let rows = state
            .ui
            .layout_state
            .info_view
            .as_ref()
            .expect("details")
            .rows
            .clone();
        let location = rows
            .iter()
            .find(|r| r.label == crate::fl!("info-row-location"))
            .map(|r| r.value.clone())
            .expect("the Location row");
        assert!(!location.contains("search://"), "{location}");
        assert_eq!(
            location,
            format!("{}\\sub", PreviewController::current_location_text(&base))
        );
    }

    /// Calling `show_info` with the same target does not rebuild. The same holds when only the
    /// cursor moves with two marks left (the scan of all marked rows and the tag check do not run).
    /// It is observed by emptying `info_view` and then calling, and seeing that it is not rebuilt.
    /// The forcing route (`refresh_info`) rebuilds.
    #[test]
    fn info_pane_skips_rebuild_when_nothing_changed() {
        let (mut state, observer, _store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);
        assert!(state.ui.layout_state.info_view.is_some());
        let shown = state.ui.layout_state.info_shown.clone();
        assert!(shown.is_some());

        // Move only the cursor with the same mark set.
        state.ui.layout_state.info_view = None;
        observer.calls.lock().unwrap().clear();
        mark(&observer, &[0, 1], 2);
        PreviewController::show_info(&mut state, 0);
        assert!(
            state.ui.layout_state.info_view.is_none(),
            "it should not rebuild if the mark set is the same"
        );
        assert_eq!(state.ui.layout_state.info_shown, shown);

        // If the mark set changes, it rebuilds.
        mark(&observer, &[0, 1, 2], 2);
        PreviewController::show_info(&mut state, 0);
        assert!(state.ui.layout_state.info_view.is_some());

        // The forcing route drops the identity and rebuilds.
        state.ui.layout_state.info_view = None;
        PreviewController::refresh_info(&mut state);
        assert!(state.ui.layout_state.info_view.is_some());
    }

    /// Even with deduplication, attaching/detaching a tag (with two marks left and the set the
    /// same) reaches the details.
    #[test]
    fn tag_change_still_refreshes_info_pane() {
        let (mut state, observer, store) =
            state_with_tags(vec![sized("a.txt", 1), sized("b.txt", 1)]);
        store.create("red", TagColor::Red);
        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);
        assert!(shown_tags(&state).is_empty());

        TagController::handle_toggle_tag(&mut state, 0);
        assert_eq!(
            shown_tags(&state),
            vec![("red".to_string(), true)],
            "the assignment reaches the details even if the mark set is the same"
        );
    }

    /// The Details tab also follows the preview advance's landing (#2430): even with two or more
    /// marks, while the cursor is on the row that was landed on it shows that row, and when it
    /// leaves it returns to the digest.
    #[test]
    fn details_tab_follows_advance_landing() {
        crate::tests::i18n::init_i18n();
        let (mut state, observer, _store) = state_with_tags(vec![
            sized("a.txt", 1),
            sized("b.txt", 1),
            sized("c.txt", 1),
        ]);
        mark(&observer, &[0, 1], 0);
        PreviewController::show_info(&mut state, 0);
        let multi = state
            .ui
            .layout_state
            .info_view
            .as_ref()
            .map(|v| v.title.clone());
        assert_eq!(
            multi,
            Some(crate::fl!("info-title-multi", count = 2)),
            "the digest at first"
        );

        // The cursor lands on c.txt by the advance (the marks remain).
        mark(&observer, &[0, 1], 2);
        PreviewController::follow_cursor(&mut state, 0);
        assert_eq!(
            state
                .ui
                .layout_state
                .info_view
                .as_ref()
                .map(|v| v.title.as_str()),
            Some("c.txt"),
            "show the row that was landed on"
        );

        // It does not return to the digest even on an ordinary selection notification that arrives
        // later.
        PreviewController::update_for_selection(&mut state, 0);
        assert_eq!(
            state
                .ui
                .layout_state
                .info_view
                .as_ref()
                .map(|v| v.title.as_str()),
            Some("c.txt")
        );

        // When the cursor leaves, it returns to the digest.
        mark(&observer, &[0, 1], 0);
        PreviewController::update_for_selection(&mut state, 0);
        assert_eq!(
            state
                .ui
                .layout_state
                .info_view
                .as_ref()
                .map(|v| v.title.clone()),
            multi
        );
    }
}
