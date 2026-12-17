use crate::application::job_manager::JobId;
use crate::application::preview::{PreviewTarget, TextEncoding};
use crate::presentation::windows::window_state::FocusedPane;

pub struct LayoutState {
    /// The split ratio of the 2 panes (a ratio to the content width). Persisted to
    /// `window.splitter_pos`.
    pub pane_splitter_pos: f32,
    pub is_dragging_pane_splitter: bool,
    /// The width of the tree view (a ratio to the working width). Persisted to
    /// `window.tree_splitter_pos` (#1420).
    pub tree_splitter_pos: f32,
    pub is_dragging_tree_splitter: bool,
    pub show_tree_view: bool,
    /// The visibility of the toolbar (command bar #677) (#1505). On by default. Toggled by
    /// `IDM_VIEW_TOOLBAR` and persisted to `window.show_toolbar`.
    ///
    /// **The address bar row is not folded.** Only the lower tier of the header band (the command
    /// bar row) is hidden, and the band height is decided in one stroke by
    /// `layout::header_band_height(dpi, show_toolbar, show_folder_bar)`.
    pub show_toolbar: bool,
    /// The visibility of the folder bar (the permanent registered-folder bar #1431). Off by
    /// default. Toggled by `IDM_VIEW_FOLDER_BAR` and persisted to `window.show_folder_bar`. The
    /// band height is decided by `layout::header_band_height(dpi, show_toolbar, show_folder_bar)`.
    pub show_folder_bar: bool,
    /// The visibility of the status bar (#1505). On by default. Toggled by
    /// `IDM_VIEW_STATUS_BAR` and persisted to `window.show_status_bar`.
    ///
    /// The cloud connection icon (#680) is an owner-draw part of the status bar, so it is hidden
    /// together. The query being typed in incremental search (`status-search`) also appears only
    /// here, so it is not visible while hidden (by specification;
    /// `docs/dev/specs/ui/status_bar.md`).
    pub show_status_bar: bool,
    pub last_focused_pane: FocusedPane,
    /// Whether Mica could be extended to the header band (#822). `apply_window_frame_attributes`
    /// decides it from whether the system backdrop was accepted, and it is used for the band
    /// clearing of the parent WM_PAINT and the switching of the glass drawing of the child
    /// renderer. On an unsupported OS it stays false = the conventional opaque band.
    pub header_mica_active: bool,
    /// The rectangle of the whole list surface of the panes (below the tab band, excluding the
    /// tree and the preview). In client coordinates of the main window, and
    /// `MainWindowLayout::layout` writes it on every placement.
    ///
    /// Used for the drop-target decision and the range of the indicator when a tab is carried to
    /// the right edge of the list to make two panes (#1497). If it is not derived from the same
    /// numbers as the placement, the indicator and the pane list that actually appears drift
    /// apart.
    pub pane_content_rect: windows::Win32::Foundation::RECT,
    /// The visibility of the preview pane (#795). Off by default. Toggled by `IDM_VIEW_PREVIEW`.
    /// Not persisted (#796 moves it to a container that persists the width / ON-OFF to
    /// WindowConfig).
    pub preview_visible: bool,
    /// The width of the preview pane (96 DPI logical pixels). Used after DPI scaling at layout
    /// time.
    pub preview_width_px: i32,
    /// The tab the side pane is showing (#1507). Independent of show/hide (`preview_visible`), and
    /// kept even when closed. Persisted as `WindowConfig::side_pane_tab`.
    pub side_pane_tab: crate::domain::config::SidePaneTab,
    /// Whether to show the side pane in a floating separate window detached from the main window
    /// (#1443). Independent of show/hide (`preview_visible`), and kept even when closed — the next
    /// time it is opened with `F3`, it opens in the same container. The separate window is
    /// `ui_components.preview_window`, and it is shown when `preview_visible` and this are both
    /// true.
    pub preview_floating: bool,
    /// Whether to keep the separate window always on top (`WS_EX_TOPMOST`) (#1443). On by default.
    pub preview_window_topmost: bool,
    /// The last position of the separate window (the window rectangle in screen coordinates and
    /// physical pixels, #1443). Noted every time it closes, and used the next time it opens and
    /// when saving to the config. `None` opens it at the center of the main window at the default
    /// size.
    pub preview_window_bounds: Option<windows::Win32::Foundation::RECT>,
    /// The target name shown in the caption of the separate window (#1443). It keeps being updated
    /// while docked on the right, and is put as it is when the separate window is opened (changing
    /// the container does not rebuild the content, so unless it is remembered here, the caption
    /// would be empty until the selection moves next).
    pub preview_window_title: String,
    /// Whether the left-edge splitter of the preview pane is being dragged (#796). The same type
    /// as the tree/pane splitters.
    pub is_dragging_preview_splitter: bool,
    /// The generation of preview requests (#795). Incremented on every selection change, and a
    /// result that arrives late is discarded.
    pub preview_generation: PreviewTarget,
    /// The preview generation job currently submitted (#795). Held so that it can be
    /// `request_cancel`ed on a selection change.
    pub preview_in_flight: Option<JobId>,
    /// The raw bytes of the text preview being displayed now and the truncation flag (#1361).
    ///
    /// Held so that, when the character encoding is specified again, it can be decoded again
    /// **without re-reading the file**. It is `None` while something other than text is displayed
    /// / nothing is displayed, and this is itself the decision of "whether the character encoding
    /// can be specified".
    pub preview_text_source: Option<PreviewTextSource>,
    /// The character encoding the user specified by hand (#1361). `None` is auto-detection.
    ///
    /// **It is released every time the display target changes** (`PreviewController::show_file`).
    /// The specification is a rescue for "re-reading this file that is garbled right now", not a
    /// setting to apply to all files afterwards (Issue #1361's "valid only while displayed, not
    /// persisted").
    pub preview_encoding_override: Option<TextEncoding>,
    /// The target most recently shown in the preview (#1569).
    /// `PreviewController::update_for_selection` uses it for the decision "do not show the same
    /// thing again".
    pub preview_shown: Option<PreviewShown>,
    /// The generation of the metadata reading of the Details tab (#1507). Advanced on every
    /// submission and cancellation, and a result that arrives late is discarded. Independent of the
    /// preview generation (`preview_generation`) (the Details tab does not create a preview).
    pub info_generation: PreviewTarget,
    /// The metadata reading job currently submitted (#1507). Held in order to cancel it.
    pub info_in_flight: Option<JobId>,
    /// The target that has been submitted (waiting for the result). Used to tie a key to the
    /// completed result and so as not to resubmit the same target.
    pub info_pending: Option<(InfoKey, crate::application::roles_updater::RoleItem)>,
    /// The metadata that has been read. Even when `ItemMetadata` is empty it means "finished
    /// reading" (without holding the empty value, an item with no values would be resubmitted on
    /// every redraw). While the same item is being read again after a change, or could not be read
    /// because it was in use, the previous value stays here (#3384).
    pub info_metadata: Option<(InfoKey, crate::domain::item_metadata::ItemMetadata)>,
    /// The target whose metadata could not be read because another program had it open (#3384). It
    /// is read again on the next listing or watch diff.
    pub info_metadata_retry: Option<(InfoKey, crate::application::roles_updater::RoleItem)>,
    /// The list changed while the metadata was being read, so a read that finds the file in use, or
    /// nothing in it, is already out of date and runs once more (#3384).
    pub info_metadata_stale: bool,
    /// Another file took the place of the one the metadata was read from (#3384). It is read even if
    /// its size and time are the same, and the previous value is shown only until that read ends,
    /// even if the read finds the new file in use.
    pub info_metadata_replaced: bool,
    /// The generation of the link information reading of the Details tab (#3373). Independent of
    /// `info_generation`: the two jobs are submitted and re-read separately.
    pub info_links_generation: PreviewTarget,
    /// The link information job that has not finished (#3373).
    pub info_links_in_flight: Option<JobId>,
    /// The target whose link information is being read or has been read, and the value. The value
    /// is `None` until the first result arrives and when there is nothing to show. While the same
    /// target is being read again, the previous value stays here so the rows do not flicker.
    pub info_links: Option<(InfoKey, Option<crate::domain::link::LinkInfo>)>,
    /// The listing was replaced since the link information was read, so it has to be read again
    /// (#3373). A new link, or a target that came back, changes neither the size nor the
    /// modification time, so `InfoKey` does not notice.
    pub info_links_stale: bool,
    /// What was most recently handed to the host as the Details tab (#1507). The host's window
    /// cannot be read from outside drawing, so this doubles as an observation point of "what was
    /// handed over" (tests read whether a tag attach/detach reached the details). `None` once the
    /// Details tab is left.
    pub info_view: Option<crate::presentation::components::preview_host::InfoView>,
    /// The identity of what the Details tab most recently built (#1507). `show_info` does nothing
    /// for the same identity — so that a scan of all marked rows and tag matching are not run
    /// every time the cursor moves while 2 or more are marked. The routes that want to rebuild
    /// (tag attach/detach, arrival of metadata, change of locale and theme, tab switch, closing
    /// the pane) drop it to `None` before calling.
    pub info_shown: Option<InfoShown>,
    /// What the content handed to the host last is about (#3382). Unlike [`Self::info_shown`] it
    /// is not dropped by a rebuild, because it tells whether the scroll position may be kept.
    pub info_target: Option<InfoTargetId>,
    /// The target and the scroll position of the details from before a listing in progress (#3382).
    ///
    /// A listing that arrives in parts may not have the cursor row yet, and shows another row until
    /// it does. The position is put back when the target returns, and dropped when the listing ends.
    pub info_scroll_parked: Option<(InfoTargetId, i32)>,
    /// The real-entity path of the row where the preview advance (#1408) / slideshow (#2015)
    /// landed (#2430).
    ///
    /// When 2 or more are marked, the preview shows a digest, but the advance moves only the
    /// cursor while leaving the marks, so as it is, "it advanced but nothing changes". While the
    /// cursor is on this row, the advance target takes priority over the digest. So that it is not
    /// cleared by the `ILVN_COMMAND_TARGET_CHANGED` that arrives late after the advance (it fires
    /// at the exit of the next `WM_PAINT`), it is held as state rather than as a one-shot
    /// argument. When the cursor moves to another row, `PreviewController::update_for_selection`
    /// drops it.
    ///
    /// **It also holds the view of the advance source (the tab's `view_id`).** The mark is
    /// window-wide, so with the path alone, when focus moves to the opposite pane or another tab
    /// that opened the same folder, even the digest of the side that did not advance disappears.
    pub preview_advanced_to: Option<(
        crate::application::roles_updater::ViewId,
        std::path::PathBuf,
    )>,
    /// The generation request of the file being shown now (#2002). Held so that "Load the Whole
    /// Text" can **resubmit the same request with the whole-text limit**.
    ///
    /// It is not rebuilt from the selection so that "the file being shown now" is read even if the
    /// list selection has moved before the whole text is loaded (the preview is updated
    /// asynchronously with the selection). It is held also while something other than text is
    /// shown (splitting by kind has no use, and adds one more decision).
    pub preview_request: Option<crate::application::preview::PreviewRequest>,
    /// A generation request that hit an exclusion pattern (#1471) and was **deposited without
    /// being thrown**.
    ///
    /// Held so that "Load" (`IDM_PREVIEW_LOAD_EXCLUDED`) can throw the same request as it is. The
    /// reason it is not rebuilt from the selection is the same as
    /// [`preview_request`](Self::preview_request). When the display target changes,
    /// `forget_text_source` discards it together.
    pub preview_deferred: Option<crate::application::preview::PreviewRequest>,
    /// The exclusion of automatic preview loading (#1471). Rebuilt at startup and when the
    /// settings change.
    pub preview_exclusion: crate::application::preview_exclusion::PreviewExclusion,
    /// A note held while the parent folder is being listed for "continue into the adjacent
    /// folder" (#1408).
    ///
    /// The boundary crossing becomes a two-step asynchronous process: list the parent (wait here)
    /// → pick the adjacent folder and navigate there (the landing is held on the tab side by
    /// [`crate::presentation::windows::window_state::AdvanceLanding`]). The tab or pane can be
    /// switched while waiting, so not only the `job_id` but also **which tab the advance was
    /// for** (`view_id`) is noted, to decide whether the result that arrived may be accepted (the
    /// same reason as `BreadcrumbFlyoutPending` of #825).
    pub preview_advance: Option<PendingAdvance>,
    /// The slideshow running (#2015). `None` is stopped.
    pub slideshow: Option<super::SlideshowRun>,
    /// The number of slideshows started so far. The source of the identifier of the next run
    /// (`SlideshowRunId`).
    pub slideshow_runs: u64,
    /// The character encoding specification to re-apply when the result of the whole-text load
    /// (#2002) arrives.
    ///
    /// `handle_preview_ready` unconditionally discards [`Self::preview_encoding_override`] with the
    /// arrived result (so that the display of a new file does not drag along the specification of
    /// the previous file). A whole-text load is a **re-read of the same file**, so passing it
    /// through as it is would send it back to auto-detection merely by loading the whole text right
    /// after choosing Shift_JIS. It is deposited here and restored on the receiving side.
    pub preview_pending_encoding: Option<TextEncoding>,
}

/// A request that is waiting for the listing of the parent folder for "continue into the adjacent
/// folder" (#1408).
///
/// It holds the name of the origin folder because that decides **where** in the parent's list to
/// look for the next/previous. It is the name rather than the parent's path because what is
/// searched for is a position inside the parent's list (for the same reason `..` is not looked at).
pub struct PendingAdvance {
    /// The listing job of the parent folder that was submitted. If the completion that arrived
    /// differs from this, a newer request is waiting, so it is discarded.
    pub job_id: JobId,
    /// The tab that started the advance. The tab/pane can be switched while waiting for the
    /// listing, so this is the check key so that **a different tab is not moved by mistake** on
    /// arrival (the same as #825).
    pub view_id: crate::application::roles_updater::ViewId,
    /// Which direction the advance was. It decides both the direction in which the neighbor is
    /// picked and the landing point at the destination.
    pub dir: super::AdvanceDirection,
    /// Who started the advance (#2015). A boundary crossing started by a slideshow tick is
    /// discarded **together with the listing that is still waiting** at the moment the slideshow
    /// is stopped ([`SlideshowController::stop`]). Otherwise, even though the user stopped it
    /// during the parent's listing, the arrived result would take them to the adjacent folder after
    /// "stopped". A boundary crossing the user started by hand is unrelated to stopping the
    /// slideshow, so it is kept.
    ///
    /// [`SlideshowController::stop`]: super::SlideshowController::stop
    pub origin: super::AdvanceOrigin,
    /// The parent folder whose listing was thrown. **It is the check key and also the base from
    /// which the destination is built.**
    ///
    /// `view_id` is numbered only once per tab and **does not change when it moves**, so it can
    /// only say "whether it is the same tab". If the user moves the same tab to another location
    /// while waiting, a check by `view_id` alone passes, and the tab jumps to **the neighbor
    /// picked from the old parent's list**. It goes as far as checking that the parent of the
    /// current location on arrival matches this.
    ///
    /// When building the destination too, use this instead of taking the parent again from the
    /// current location. Taking it again would produce the same drift as above, in the form
    /// "inheriting the old neighbor's id into the new parent's segment chain" (ID-based clouds).
    pub parent: crate::domain::virtual_path::VirtualPath,
    /// The name of the folder where the user was when the advance started. The row is found in the
    /// parent's list, and the next/previous folder after it is picked.
    pub from_folder_name: String,
    /// The generation of what the preview was showing when the advance started
    /// ([`PreviewTarget`]).
    ///
    /// **Checking the location alone is not enough.** If the user selects another file while
    /// staying in the same folder, neither the tab nor the folder changes, so the check passes, and
    /// the result that returns late takes them to the adjacent folder. The longer the wait, as with
    /// SMB / clouds, the more likely they are pulled away right after operating "stop advancing and
    /// look at something else". The generation is advanced by `update_for_selection` **only when
    /// what is shown changes**, so merely selecting the same file again does not change it.
    pub generation: PreviewTarget,
}

/// The identity of the target shown in the preview (#1569).
///
/// **It always holds which list is being viewed (`folder_url`) together.** An item's `path` does
/// not contain connection information depending on the FS (SFTP/FTP use the remote absolute path
/// itself), so keying on path, size and modification time alone would judge **a file with the same
/// name and size on another host** to be identical, and the content of the previous connection
/// target would remain (the target / FS / path form are decided as a set; the same type as #1545).
///
/// **It holds only the values that affect drawing.** The preview follows not only
/// `ILVN_COMMAND_TARGET_CHANGED` but also runs from the fix point of a folder move
/// (`DirectoryListingController`), so the decision not to show the same thing again is needed
/// here. Because the decision is made on "**whether what is shown changed**" rather than "whether
/// the selection changed", a re-listing (F5 / file watch) does not rebuild the preview and slip in
/// a "Loading", nor release the manual character encoding specification (#1361).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PreviewShown {
    /// A selection of 2 or more → a digest. Only the count and the total size affect drawing.
    Multi { count: usize, total_size: u64 },
    /// A single file → content + details. It includes size, modification time and attributes so
    /// that it can be shown again when the content changes (they are also values shown in the
    /// details strip).
    File {
        folder_url: String,
        path: std::path::PathBuf,
        name: String,
        size: u64,
        modified: Option<std::time::SystemTime>,
        attributes: u32,
    },
    /// The focused folder → folder information (name + type + modification time).
    Folder {
        folder_url: String,
        path: std::path::PathBuf,
        name: String,
        modified: Option<std::time::SystemTime>,
    },
    /// No target → information on the current folder (name + type + item count).
    ///
    /// `VirtualPath` does not have `PartialEq` (and comparing `PathBuf`s mixes things up at a drive
    /// root, #958), so the identity is held by the normalized URL.
    CurrentFolder { url: String, item_count: usize },
}

/// The identity of "which list and which item" the metadata of the Details tab (#1507) belongs to.
///
/// It includes the identity of the list (the normalized URL of the current folder) — the item's
/// `path` alone would collide with a same-named item on another host on an FS that has no
/// connection information (the remote absolute path of SFTP/FTP). `path` is included in addition
/// to modification time and size because a rename preserves the modification time (#1385).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoKey {
    pub folder_url: String,
    pub path: std::path::PathBuf,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
}

impl InfoKey {
    /// Whether it is the same item, even if its size or time changed (#3384).
    pub fn same_item(&self, other: &Self) -> bool {
        self.folder_url == other.folder_url && self.path == other.path
    }
}

/// The identity of "what the Details tab is showing right now" (#1507). Rows are not scanned at the
/// stage of building the comparison key (the set of marks is looked at by the generation
/// `check_epoch`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoShown {
    /// The pane being shown.
    pub pane: usize,
    /// The list of the active tab of that pane.
    pub view_id: crate::application::roles_updater::ViewId,
    /// The normalized URL of the current folder (so that same-named items on an FS with no
    /// connection information are not mixed up; the same reason as `InfoKey`).
    pub folder_url: String,
    pub shape: InfoShape,
}

impl InfoShown {
    /// What the content is about, without the values that change when the same target is read again
    /// (size, times, marks).
    pub fn target(&self) -> InfoTargetId {
        InfoTargetId {
            pane: self.pane,
            view_id: self.view_id,
            folder_url: self.folder_url.clone(),
            subject: match &self.shape {
                InfoShape::Folder => InfoSubject::Folder,
                InfoShape::Item { path, .. } => InfoSubject::Item(path.clone()),
                InfoShape::Multi { .. } => InfoSubject::Multi,
            },
        }
    }
}

/// The target of the Details tab (#3382). The scroll position is kept only while it is the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoTargetId {
    pane: usize,
    view_id: crate::application::roles_updater::ViewId,
    folder_url: String,
    subject: InfoSubject,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum InfoSubject {
    Folder,
    Item(std::path::PathBuf),
    Multi,
}

/// The shape of "what is being shown" of [`InfoShown`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InfoShape {
    /// No target / `..`: the current folder.
    Folder,
    /// One cursor row. It also includes the generation of marks (the target of tags changes
    /// depending on whether the 1 marked item is different from the cursor row).
    Item {
        path: std::path::PathBuf,
        size: u64,
        modified: Option<std::time::SystemTime>,
        /// Values that also show attributes and creation time in the details. A change of
        /// attributes (`A`) does not move the modification time, so they are needed in the key.
        attributes: u32,
        created: Option<std::time::SystemTime>,
        mark_epoch: u64,
    },
    /// 2 or more marks. Looked at by the generation of the set (it does not change on a cursor
    /// move).
    Multi { mark_epoch: u64 },
}

/// The material of the text preview held for re-decoding (#1361).
#[derive(Clone)]
pub struct PreviewTextSource {
    /// The leading prefix that was read (at most `PreviewRequest::text_limit` — normally 256KiB
    /// of `TEXT_PREVIEW_LIMIT_BYTES`, up to 8MiB after a whole-text load (#2002)). Re-specifying
    /// the character encoding decodes all of this again, so after reading the whole text that cost
    /// is also 32 times.
    pub raw: std::sync::Arc<[u8]>,
    /// Whether it was truncated at the limit. Affects the termination handling of decoding and the
    /// display of "…(truncated …)".
    pub truncated: bool,
    /// The encoding actually in use now (the result of auto-detection, or the manually specified
    /// value).
    pub encoding: TextEncoding,
    /// The conclusion that auto-detection reached. Kept so that even during manual specification
    /// it can show "what it would become if returned to auto".
    pub detected: TextEncoding,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            pane_splitter_pos: 0.5,
            is_dragging_pane_splitter: false,
            // The tree width at startup (before #1420, 0.25 was also hard-coded in
            // `initialization.rs` and disagreed with the 0.2 here). The fallback for an unset
            // config is made this one place only.
            tree_splitter_pos: 0.25,
            is_dragging_tree_splitter: false,
            show_tree_view: false,
            // The bars are shown by default (#1505). `WindowConfig::default` is also true, and the
            // fallback when restoring from the config is unified there.
            show_toolbar: true,
            show_folder_bar: false,
            show_status_bar: true,
            last_focused_pane: FocusedPane::ListView,
            header_mica_active: false,
            pane_content_rect: windows::Win32::Foundation::RECT::default(),
            preview_visible: false,
            // The default width in 96 DPI logical pixels (equivalent to Explorer's preview).
            preview_width_px: 320,
            side_pane_tab: crate::domain::config::SidePaneTab::Preview,
            preview_floating: false,
            preview_window_topmost: true,
            preview_window_bounds: None,
            preview_window_title: String::new(),
            is_dragging_preview_splitter: false,
            preview_generation: PreviewTarget(0),
            preview_in_flight: None,
            preview_text_source: None,
            preview_encoding_override: None,
            preview_shown: None,
            info_generation: PreviewTarget(0),
            info_in_flight: None,
            info_pending: None,
            info_metadata: None,
            info_metadata_retry: None,
            info_metadata_stale: false,
            info_metadata_replaced: false,
            info_links_generation: PreviewTarget(0),
            info_links_in_flight: None,
            info_links: None,
            info_links_stale: false,
            info_view: None,
            info_shown: None,
            info_target: None,
            info_scroll_parked: None,
            preview_advanced_to: None,
            preview_request: None,
            preview_deferred: None,
            preview_exclusion: Default::default(),
            preview_pending_encoding: None,
            preview_advance: None,
            slideshow: None,
            slideshow_runs: 0,
        }
    }
}

/// Rounds the split ratio of a splitter read from the config into **the same range that dragging
/// can produce** (#1420).
///
/// - Unset (`None`) uses `default` as it is.
/// - A non-finite value (`NaN` / `±inf`) is also dropped to `default`. `f32::clamp` returns `NaN`
///   as it is, and if the ratio stays `NaN` the width calculation collapses to `0` and the tree
///   disappears, so it is stopped here.
/// - Anything else is clamped to `min..=max`. config.toml can be edited by hand, so the list is
///   kept from disappearing even for a value like `tree_splitter_pos = 5.0`.
pub fn sanitize_splitter_pos(saved: Option<f32>, default: f32, min: f32, max: f32) -> f32 {
    match saved {
        Some(v) if v.is_finite() => v.clamp(min, max),
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::constants::layout;

    /// The restore of the tree width falls within the same range as dragging (#1420).
    ///
    /// If the range were held separately on the drag side of `main_window_layout` and on this
    /// restore side, moving only one of them would create the state where "writing the config by
    /// hand can make a ratio that dragging cannot", so this pins that both look at the same
    /// constants.
    #[test]
    fn tree_splitter_pos_is_restored_within_the_drag_range() {
        let d = LayoutState::default().tree_splitter_pos;
        let call = |saved| {
            sanitize_splitter_pos(
                saved,
                d,
                layout::TREE_SPLITTER_MIN,
                layout::TREE_SPLITTER_MAX,
            )
        };

        assert_eq!(call(None), d, "unset falls to the default");
        assert_eq!(call(Some(0.4)), 0.4, "in-range is kept as it is");
        assert_eq!(
            call(Some(layout::TREE_SPLITTER_MIN)),
            layout::TREE_SPLITTER_MIN,
            "exactly the lower limit passes"
        );
        assert_eq!(
            call(Some(layout::TREE_SPLITTER_MAX)),
            layout::TREE_SPLITTER_MAX,
            "exactly the upper limit passes"
        );
        assert_eq!(
            call(Some(5.0)),
            layout::TREE_SPLITTER_MAX,
            "an oversized hand-written value is rounded to the upper limit (the list stays)"
        );
        assert_eq!(
            call(Some(-1.0)),
            layout::TREE_SPLITTER_MIN,
            "a negative value is rounded to the lower limit"
        );
    }

    /// A non-finite value falls to the default. `f32::clamp` returns `NaN` as it is, so clamping
    /// alone lets it through and the width calculation collapses to 0 (`NaN as i32` is 0).
    #[test]
    fn non_finite_splitter_pos_falls_back_to_the_default() {
        let d = 0.25;
        let call = |saved| sanitize_splitter_pos(saved, d, 0.1, 0.5);

        assert_eq!(call(Some(f32::NAN)), d, "NaN falls to the default");
        assert_eq!(call(Some(f32::INFINITY)), d, "+inf falls to the default");
        assert_eq!(
            call(Some(f32::NEG_INFINITY)),
            d,
            "-inf falls to the default"
        );
    }

    /// The pane split ratio goes through the same container (#1420). This pins that its range
    /// differs from the tree's (0.1 to 0.9).
    #[test]
    fn pane_splitter_pos_uses_its_own_range() {
        let d = LayoutState::default().pane_splitter_pos;
        let call = |saved| {
            sanitize_splitter_pos(
                saved,
                d,
                layout::PANE_SPLITTER_MIN,
                layout::PANE_SPLITTER_MAX,
            )
        };

        assert_eq!(call(None), 0.5, "unset is 0.5");
        assert_eq!(
            call(Some(0.8)),
            0.8,
            "a value above the tree's upper limit 0.5 still passes for the pane"
        );
        assert_eq!(
            call(Some(5.0)),
            layout::PANE_SPLITTER_MAX,
            "an oversized value goes to the upper limit"
        );
    }
}
