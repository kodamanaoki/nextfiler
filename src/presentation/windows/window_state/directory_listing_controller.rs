use super::WindowState;
use super::file_operation_controller::FileOperationController;
use super::popup_host;
use super::preview_advance_controller::{AdvanceLanding, AdvanceOrigin};
use super::tab::{SearchViewMemory, SelectionRestore};
use super::{
    DirWatcherController, MetadataSortController, NavigationController, RolesController,
    StatusUiController,
};
use super::{SlideshowController, StopReason};
use crate::application::item_model::{FileItemModel, ItemModel, SortRole, SortSpec};
use crate::application::visibility_filter::{VisibilityFilter, VisibilitySource};
use crate::domain::FileItem;
use crate::domain::config::ConfigStore;
use crate::domain::error::AppError;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::itemviews::item_list_view::ViewPlaceholder;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::main_window::app_message::{
    AppMessage, ModalDialogKind, try_post_app_message,
};
use windows::Win32::Foundation::HWND;

/// The material fixed before asking for an archive's key (stage 0) (#1942).
///
/// **It carries the failed error along.** If the input is aborted, the failure has to be shown the
/// same way as when nothing was asked, and that needs the `AppError`
/// ([`DirectoryListingController::report_listing_failure`]).
pub struct ArchivePasswordRequest {
    /// Where the key is deposited = the **identity** of the archive being opened
    /// ([`identity_of`](crate::application::archive_password::identity_of), #1972).
    ///
    /// For a nested archive it includes the inner components. If it were collapsed to the root
    /// physical archive, the key of the inner archive would never reach the provider.
    archive: crate::domain::archive_identity::ArchiveIdentity,
    /// The file name of the archive shown in the dialog.
    archive_name: String,
    /// Whether to use the wording for "the answer that was given was wrong".
    retry: bool,
    /// Whether the listing that raised this failure was **already running when the key was
    /// deposited** (#1961).
    ///
    /// If it was, that listing ran to the end with the key from before the deposit (mostly no key)
    /// — **there is no need to ask again; it is enough to reopen with the current custody**. The
    /// answer of another pane that asked about the same archive first simply did not arrive in time
    /// for this listing.
    ///
    /// **It cannot be decided from "which keys are in custody now".** Which key a listing actually
    /// ran with is invisible from the UI, so reading the custody after the answer misreads it as
    /// "failed with the key that was just deposited" — and then throws away the correct key and
    /// asks again (PR#1971 review P1). The material for the decision is not the custody value but
    /// **the job of the listing that was running at the moment the key was deposited**
    /// ([`ArchivePromptState::mark_stale`]).
    predates_answer: bool,
    pane_idx: usize,
    /// The **stable ID** of the tab that raised the failed listing (#1942 review P2).
    ///
    /// The index (`tab_idx`) cannot be carried. The post is appended to the end of the queue, so a
    /// tab switch or close that was waiting earlier may be processed first, and `AppMessage`s are
    /// delivered even during a modal loop. If the tab was closed, the index **points to a different
    /// tab or is out of range**, and if the active tab changed, `navigate_to_path` (which moves the
    /// pane's active tab) sends a different tab to the archive. Look the tab up again by this ID
    /// right before opening and after the dialog closes.
    view_id: crate::application::roles_updater::ViewId,
    /// Where to reopen once the key is entered.
    requested_path: VirtualPath,
    /// The failure to show when the prompt is aborted.
    error: AppError,
}

/// The whereabouts of the tab looked up again by `view_id` (#1942 review P2).
///
/// "Present" and "active" are separated because the key prompt treats them differently — if the
/// tab is not active it cannot be asked (`navigate_to_path` moves the active tab), but the failure
/// can still be shown on that tab.
enum TabLookup {
    /// Alive as the active tab of that pane.
    Active(usize),
    /// Alive but not active.
    Inactive(usize),
    /// The pane as a whole, or the tab, was closed.
    Gone,
}

/// Whether the cleanup of a listing failure skips the self-deletion check of the displayed path
/// (`handle_self_deletion`) (#1376).
///
/// When it is unreachable (the `Unresolved` wrapper is stripped before looking) and the displayed
/// path is across the network. The check's `GetFileAttributesW` hits the unreachable share on the
/// UI thread, and with a cold SMB negative cache it blocks for about 21 seconds.
///
/// The check looks at the **displayed** path, while the error belongs to the **destination**. If
/// the displayed path is local the check is fast, so it is not skipped — so that the fallback to an
/// ancestor is not omitted just that once when moving from a vanished local folder to an
/// unreachable share.
fn skips_self_deletion_probe(e: &AppError, displayed_is_network: bool) -> bool {
    displayed_is_network && matches!(e.root_cause(), AppError::NetworkUnreachable { .. })
}

/// Whether to **notify** about a listing failure (#1961).
///
/// The list's placeholder (#897) is raised either way — the job of not leaving it stuck on
/// "Loading…" belongs to every tab that holds a failure. Only the message box / toast side can be
/// chosen, and it is used to **narrow the same failure to one notification when several panes hold
/// it**.
enum FailureNotice {
    /// Notify in addition to the display (the default).
    Notify,
    /// Display only. When another party already notified about the same failure.
    PlaceholderOnly,
}

/// The progress of the key prompt, so that the same archive is **asked about only once** (#1961).
///
/// # Looking just before delivery is not enough
///
/// Failures arrive independently per pane, and
/// [`DirectoryListingController::begin_password_prompt`] posts one per pane. The fixed folders at
/// startup open the same place on both sides (#1472), so pointing at an encrypted archive in dual
/// pane **stacks two at the same time**. And the first modal loop delivers unconsumed messages with
/// `DispatchMessageW` (`DialogHelper::run_modal_loop`), so **the second one opens before the first
/// has deposited the key**. Just "checking whether it is already in custody before opening" misses
/// it.
///
/// So the archive being asked about is noted here, and a request for the same archive that arrives
/// while the prompt is open is **queued as a follower**. When the answer comes out they are handled
/// together (reopen if a key was entered, show the failure if it was aborted).
#[derive(Default)]
pub struct ArchivePromptState {
    /// The prompts currently open (outermost first). Normally only one is open at a time, but a
    /// request for another archive delivered during the modal loop can nest, so they are stacked
    /// rather than overwritten.
    open: Vec<OpenArchivePrompt>,
    /// Pairs of **the listing that was running at the moment the prompt was settled** with its
    /// archive and outcome (PR#1971 review P1).
    ///
    /// That listing ran to the end with the key from before the settling (mostly no key), so even
    /// if it fails and comes back the same question must not be raised again. How each outcome is
    /// handled is in [`PromptOutcome`].
    ///
    /// The material for the decision is held here because **it cannot be decided from the custody
    /// value** — which key a listing actually ran with is invisible from the UI, and reading it
    /// after the answer misreads it as "failed with the key that was just deposited", throwing that
    /// key away and asking again.
    ///
    /// It does not grow without bound: entries are pushed only when a prompt is settled, and each
    /// time **the ones that finished running are dropped** ([`Self::mark_settled`]). The upper
    /// bound is about the number of tabs.
    settled: Vec<(
        crate::application::job_manager::JobId,
        crate::domain::archive_identity::ArchiveIdentity,
        PromptOutcome,
    )>,
}

/// The outcome of a settled key prompt (#1961 / PR#1971 review P1).
///
/// **With either outcome, the listing of the same archive that was running at that time is
/// treated as settled.** If the settling were not handed on, a failure that arrives late would
/// raise the same question again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptOutcome {
    /// A key was entered. A failure that arrives late reopens with that key.
    Answered,
    /// It was aborted. A failure that arrives late is **only displayed, without asking again** —
    /// the user has already answered "not needed", and notifying once, at the abort, is enough.
    Declined,
}

/// One open key prompt (#1961).
struct OpenArchivePrompt {
    /// The archive being asked about now.
    archive: crate::domain::archive_identity::ArchiveIdentity,
    /// Followers for the same archive that arrived while it was open.
    waiting: Vec<ArchivePasswordRequest>,
}

impl ArchivePromptState {
    /// If the prompt for `archive` is open, queues `request` as a follower.
    ///
    /// Returns `None` if it was queued. If there is nowhere to queue it, **returns `request` as it
    /// is** (the value is not dropped, so that the caller can proceed; the same shape as
    /// `modal_pump::capture`).
    ///
    /// The check uses **the same comparator** as the custodian ([`same_archive_identity`]. The root
    /// is case-folded by Windows rules, while the components inside the archive are distinguished —
    /// if only this place had a different rule, the keys would be held separately while the asking
    /// is merged into one (or the reverse).
    ///
    /// [`same_archive_identity`]: crate::application::archive_password::same_archive_identity
    #[must_use]
    fn enqueue(&mut self, request: ArchivePasswordRequest) -> Option<ArchivePasswordRequest> {
        use crate::application::archive_password::same_archive_identity;

        match self
            .open
            .iter_mut()
            .find(|prompt| same_archive_identity(&prompt.archive, &request.archive))
        {
            Some(prompt) => {
                prompt.waiting.push(request);
                None
            }
            None => Some(request),
        }
    }

    /// Marks that asking about `archive` has begun.
    fn begin(&mut self, archive: &crate::domain::archive_identity::ArchiveIdentity) {
        self.open.push(OpenArchivePrompt {
            archive: archive.clone(),
            waiting: Vec::new(),
        });
    }

    /// Closes the prompt for `archive` and returns the followers that were waiting.
    fn finish(
        &mut self,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
    ) -> Vec<ArchivePasswordRequest> {
        use crate::application::archive_password::same_archive_identity;

        let Some(at) = self
            .open
            .iter()
            .rposition(|prompt| same_archive_identity(&prompt.archive, archive))
        else {
            return Vec::new();
        };
        self.open.remove(at).waiting
    }

    /// The prompt for `archive` has settled — hands the outcome on to **the listings that were
    /// running at that time** (`in_flight`) (PR#1971 review P1).
    ///
    /// **Call it not only when a key was entered but also when it was aborted.** If the call is
    /// forgotten on an abort, a failure that arrives late raises the same question again, and the
    /// error is also notified twice.
    ///
    /// What is noted is the lineup **right before** the settling; jobs resubmitted by the reopen
    /// are not included (those run with the new key, so if they fail there is nothing to do but
    /// really ask again).
    ///
    /// Each call drops the ones that finished running (those not in `in_flight`). Entries grow only
    /// here, so this alone keeps it from growing without bound.
    fn mark_settled(
        &mut self,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
        in_flight: &[crate::application::job_manager::JobId],
        outcome: PromptOutcome,
    ) {
        use crate::application::archive_password::same_archive_identity;

        self.settled.retain(|(job, _, _)| in_flight.contains(job));
        for job in in_flight {
            let at = self
                .settled
                .iter()
                .position(|(j, a, _)| j == job && same_archive_identity(a, archive));
            match at {
                // A note for the same job and the same archive is **overwritten by the later
                // settling** (e.g. when it was asked again after an abort and answered). If the
                // old outcome were kept, a late arrival would act on a decision already overturned.
                Some(at) => self.settled[at].2 = outcome,
                None => self.settled.push((*job, archive.clone(), outcome)),
            }
        }
    }

    /// Whether the failure of `job` was running since before the settling of the prompt for
    /// `archive` (if it was noted, removes it and returns its outcome).
    ///
    /// **It does not loop forever because of the job's identity.** A reopen submits a new job, so
    /// if that fails again it is not in the notes = this time it falls to the asking side. It is
    /// removed here to drop the spent one early (even if left, [`Self::mark_settled`] sweeps it
    /// next time).
    fn take_settled(
        &mut self,
        job: crate::application::job_manager::JobId,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
    ) -> Option<PromptOutcome> {
        use crate::application::archive_password::same_archive_identity;

        let at = self
            .settled
            .iter()
            .position(|(j, a, _)| *j == job && same_archive_identity(a, archive))?;
        Some(self.settled.remove(at).2)
    }
}

/// The set of row decorators (the extension point of #887) attached to a list model.
///
/// The decorators are taken from `state`, but by the time the model is built the pane is mutably
/// borrowed. This is a container for taking them all out beforehand, and **when a decorator is
/// added, fixing only this place reaches every call of
/// [`build_list_model`](DirectoryListingController::build_list_model)** (adding an argument per
/// call would mean fixing 4 places each time, and forgetting one would break silently as "the
/// decoration works only for one way of opening a folder").
struct RowDecorators {
    /// Dims the items being cut (#872).
    cut: crate::presentation::itemviews::clipboard::CutDecorator,
    /// The text color per extension group and the faded display of hidden files (#865). The warning
    /// color of disguised file names (#1372) is also held by the same decorator — the warning and
    /// the extension color fight over the same `text_color`, so the priority is resolved inside the
    /// decorator rather than by the order of this `Vec`. The elapsed-time color of the modified
    /// date (#1416) lives there too, but it touches `modified_color`, so it has no priority
    /// relationship.
    file_colors: crate::presentation::itemviews::file_colors::FileColorDecorator,
    /// The item state overlay (#479). The decorator cannot be made until the folder to display is
    /// decided, so only the shared handle is held here and it is assembled in
    /// [`into_vec`](RowDecorators::into_vec).
    overlay_badges: crate::presentation::itemviews::overlay_badges::OverlayBadgeState,
    /// File tags (#1317). The canonical URL of a row is built from the location being displayed, so
    /// like the state overlay only the shared handle is held.
    tags: crate::presentation::itemviews::tag_badges::TagState,
}

impl RowDecorators {
    /// Takes the shared handles out of `state` before the pane is mutably borrowed (all are clones
    /// of an `Arc`).
    fn collect(state: &WindowState) -> Self {
        Self {
            cut: state.ui.clipboard.decorator(),
            file_colors: state.ui.file_colors.decorator(),
            overlay_badges: state.ui.overlay_badges.clone(),
            tags: state.ui.tags.clone(),
        }
    }

    /// Assembles them into the form passed to [`FileItemModel::set_decorators`]. `path` is the
    /// folder this model displays, and is the key by which the state overlay (#479) looks up its
    /// own scan result.
    ///
    /// The coloring goes first and the cut dimming after. The `ItemRoles` fields they touch,
    /// `text_color` and `dimmed`, do not overlap (hidden files and cut both only set `dimmed`, so
    /// they do not cancel each other), so the result does not depend on the order, but it is kept
    /// to the reading order "base color → the state expression on top of it". The state overlay and
    /// the tags touch only `overlays` (and `tags_text`), so they do not interfere with the others
    /// wherever they are placed.
    ///
    /// **Stack the tags before the state overlay.** They use different corners so they do not
    /// overlap, but the renderer draws badges in the same corner "first one on top". When tags
    /// overlap each other, the one that should come to the front is the first in definition order,
    /// so the stacking order is also matched to the definition order.
    fn into_vec(
        self,
        path: &VirtualPath,
    ) -> Vec<std::sync::Arc<dyn crate::application::item_model::RowDecorator>> {
        vec![
            std::sync::Arc::new(self.file_colors),
            std::sync::Arc::new(self.cut),
            std::sync::Arc::new(self.tags.decorator(path.clone())),
            std::sync::Arc::new(self.overlay_badges.decorator(
                crate::presentation::itemviews::overlay_badges::dir_key(path),
            )),
        ]
    }
}

/// Decides the state of the in-view placeholder (#897) from the settled listing `items` and the
/// destination `path`.
///
/// Whether there is content is counted excluding `..` (ParentDir). A local file system listing
/// contains one `..` even for an empty folder, so `items.is_empty()` cannot decide "empty folder".
fn placeholder_for_listing(items: &[FileItem], path: &VirtualPath) -> ViewPlaceholder {
    let has_content = items
        .iter()
        .any(|item| item.file_type != crate::domain::file_system::FileType::ParentDir);
    placeholder_for_content(has_content, path)
}

/// Decides the state from whether there is content and the destination `path`, on the premise that
/// "the listing is settled" (#897). [`placeholder_for_listing`] and [`placeholder_for_displayed`]
/// share the empty/search case split.
fn placeholder_for_content(has_content: bool, path: &VirtualPath) -> ViewPlaceholder {
    if has_content {
        ViewPlaceholder::None
    } else if path.search_base().is_some() {
        // Zero search results (`search://`) are "no hits", not an "empty folder".
        ViewPlaceholder::NoSearchResults
    } else if matches!(path, VirtualPath::Shell(s) if s == crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME)
    {
        // Zero items in the shell's "Network" are "not found", not an "empty folder" (#1489).
        ViewPlaceholder::NoNetworkHosts
    } else if path.is_wpd() && path.is_root_location() {
        // Zero items at the root of a WPD device may mean a device plugged in while the screen was
        // locked is not showing its storage (#2766). Instead of saying "empty", it guides the user
        // to unlock and press F5. Under a storage (`/内部共有ストレージ/…`) `is_root_location` is
        // false, so it behaves as before.
        ViewPlaceholder::NoDeviceStorage
    } else {
        ViewPlaceholder::EmptyFolder
    }
}

/// Finds the settled state for **what the tab's view is displaying now** (#897).
///
/// Used when a listing fails while trying to move to another place. The navigator is not
/// committed and the display stays as it was, so the "Loading…" that was raised is dismissed here
/// and the original description is restored. Without dismissing it, if a move fails while an empty
/// folder is displayed, "Loading…" stays forever.
///
/// The count excludes `..` (counted in O(1), the same way as the status bar). If there are 0 items
/// while a filter is active, the view side prefers the filter-derived message over `EmptyFolder`,
/// so it need not be considered here.
pub(super) fn placeholder_for_displayed(
    tab: &crate::presentation::windows::window_state::tab::Tab,
) -> ViewPlaceholder {
    let Some(lv) = &tab.list_view else {
        return ViewPlaceholder::None;
    };
    let visible = lv.get_item_count().max(0) as usize;
    let has_parent = lv
        .item_at(0)
        .map(|item| item.file_type == crate::domain::file_system::FileType::ParentDir)
        .unwrap_or(false);
    let content = visible.saturating_sub(has_parent as usize);
    placeholder_for_content(content > 0, tab.navigator.get_current_path())
}

pub struct DirectoryListingController;

impl DirectoryListingController {
    /// Builds the list model from the listing `items` and the target path `path`. For search
    /// results (`search://`) the "Location" column (#653) is enabled and shows the location each
    /// item carries (`FileItem::relative_dir`, #1303). Otherwise it is an ordinary list model. The
    /// view (`ItemListView`) looks at `ItemModel::has_location()` on `set_model` and switches the
    /// location column on or off automatically.
    ///
    /// `saved_sort` (#478) is the saved sort of this folder (already resolved as per-folder →
    /// global default). Only when it is `Some` and differs from the hard-coded default (Name
    /// ascending) is [`set_sort`](ItemModel::set_sort) applied right after the model is created.
    /// `items` arrives in Name ascending order (display order) from the listing worker /
    /// `sort_in_display_order`, so for Name ascending or `None` it is used as it is, with no need
    /// to re-sort.
    fn build_list_model(
        items: Vec<FileItem>,
        path: &VirtualPath,
        saved_sort: Option<SortSpec>,
        saved_group: Option<SortRole>,
        decorators: RowDecorators,
    ) -> Box<dyn ItemModel> {
        // Whether to show the "Location" column is decided only by whether this is a **synthetic
        // view with no real entity** (search results #482 / tag aggregation #1318) (#1303). Whether
        // the base has a real path (= is local) is not looked at — the listing side puts the
        // location value on each item, so it can be shown as it is even on a cloud base.
        //
        // The location of a search is relative to the origin and that of a tag aggregation is
        // absolute, but as a column it is the same "where it is", and the display side just shows
        // the value that is carried (`file_item_roles`).
        let mut model = FileItemModel::with_location(items, path.is_synthetic_view());
        if let Some(spec) = saved_sort {
            // presorted is in Name ascending display order. If it matches the default (a single
            // Name-ascending key), no re-sort is needed.
            if spec != SortSpec::default() {
                model.set_sort(spec);
            }
        }
        // #880: the reference of the group display. Set it after applying the sort (grouping is a
        // later projection that stably redistributes the sorted display order, so in the reverse
        // order it would be rebuilt by the re-sort).
        if let Some(role) = saved_group {
            model.set_group_role(Some(role));
        }
        // Row decoration (dimming of cut items #872 / per-extension coloring #865).
        model.set_decorators(decorators.into_vec(path));
        Box::new(model)
    }

    /// A pure helper that resolves the saved group reference of `path` from `repo` (#880).
    /// Like [`Self::resolve_sort_from_repo`], it is shaped not to borrow `state`, so that it can be
    /// called from a route that holds the pane mutably borrowed.
    fn resolve_group_from_repo(
        repo: &dyn ConfigStore,
        path: &VirtualPath,
        memory: Option<&SearchViewMemory>,
    ) -> Option<SortRole> {
        // #3411: The remembered grouping of a search wins (including "turned off").
        if let Some(group) = memory.and_then(|m| m.group_role) {
            return group;
        }
        if path.search_base().is_some() {
            return None;
        }
        let config = repo.load();
        let role_str = config.resolved_group_role(&path.to_canonical_url())?;
        SortRole::from_config_str(&role_str)
    }

    /// Resolves the saved sort of this folder `path` (#478). Falls back in the order per-folder →
    /// global default, and returns `None` if neither has one (or if `config_repository` is unset).
    fn resolve_saved_sort(
        state: &WindowState,
        path: &VirtualPath,
        memory: Option<&SearchViewMemory>,
    ) -> Option<SortSpec> {
        if let Some(spec) = memory.and_then(|m| m.sort) {
            return Some(spec);
        }
        let repo = state.services.config_repository.as_ref()?;
        DirectoryListingController::resolve_sort_from_repo(repo.as_ref(), path, None)
    }

    /// A pure helper that resolves the saved sort of `path` from `repo` (it does not borrow
    /// `state`, so it can be called through an Arc clone of `config_repository` from a route that
    /// holds the pane mutably borrowed (`apply_items_to_pane`)).
    fn resolve_sort_from_repo(
        repo: &dyn ConfigStore,
        path: &VirtualPath,
        memory: Option<&SearchViewMemory>,
    ) -> Option<SortSpec> {
        // #3411: The remembered sort of a search wins.
        if let Some(spec) = memory.and_then(|m| m.sort) {
            return Some(spec);
        }
        let config = repo.load();
        let (role_str, descending, then) = config.resolved_sort(&path.to_canonical_url())?;
        SortRole::from_config_str(&role_str)
            .map(|role| SortSpec::from_config(role, descending, &then))
    }

    /// Resolves the saved display mode (details/grid) of this folder `path` (#535). Falls back in
    /// the order per-folder → global default, and returns `None` if neither has one (or if
    /// `config_repository` is unset) (the caller uses the hard-coded default = details view).
    /// Search results (`search://`) are a temporary view and not saved, so this is always `None`
    /// (= details).
    pub(crate) fn resolve_saved_view_mode(
        state: &WindowState,
        path: &VirtualPath,
        memory: Option<&SearchViewMemory>,
    ) -> Option<crate::presentation::itemviews::item_list_view::ViewMode> {
        // #3411: The view mode the user chose in this search is remembered in the tab.
        if let Some(mode) = memory.and_then(|m| m.view_mode) {
            return Some(mode);
        }
        // Search results (`search://`) are a temporary view and not saved
        // (`persist_view_mode_for_pane` also returns early). If `resolved_view_mode` were called
        // here, then with `view_defaults.view_mode = "grid"` set the global default Grid would be
        // returned, the "Location" column (#653) of the search results would disappear, and even
        // the thumbnail generation gate would be enabled for a temporary view that is not saved.
        // Always use the default = details.
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        let config = repo.load();
        let mode_str = config.resolved_view_mode(&path.to_canonical_url())?;
        crate::presentation::itemviews::item_list_view::ViewMode::from_config_str(&mode_str)
    }

    /// Resolves the saved group display reference of this folder `path` (#880). Falls back in the
    /// order per-folder → global default, and if neither has one (or the saved string is unknown =
    /// [`GROUP_ROLE_NONE`](crate::domain::config::GROUP_ROLE_NONE)) it is `None` = no grouping.
    /// Search results (`search://`) are a temporary view and not saved, so this is always `None`
    /// (for the same reason as [`Self::resolve_saved_view_mode`]).
    pub(crate) fn resolve_saved_group_role(
        state: &WindowState,
        path: &VirtualPath,
        memory: Option<&SearchViewMemory>,
    ) -> Option<SortRole> {
        if let Some(group) = memory.and_then(|m| m.group_role) {
            return group;
        }
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        let role_str = repo.load().resolved_group_role(&path.to_canonical_url())?;
        SortRole::from_config_str(&role_str)
    }

    /// Resolves the saved icon size tier of this folder `path` (#883). Falls back in the order
    /// per-folder → global default, and returns `None` if neither has one (or if
    /// `config_repository` is unset or the saved string is unknown) (the caller uses the
    /// hard-coded default = medium size). Search results (`search://`) are a temporary view and
    /// not saved, so this is always `None` (for the same reason as
    /// [`Self::resolve_saved_view_mode`]).
    pub(crate) fn resolve_saved_icon_size(
        state: &WindowState,
        path: &VirtualPath,
        memory: Option<&SearchViewMemory>,
    ) -> Option<crate::presentation::itemviews::item_list_view::IconSize> {
        if let Some(size) = memory.and_then(|m| m.icon_size) {
            return Some(size);
        }
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        let size_str = repo.load().resolved_icon_size(&path.to_canonical_url())?;
        crate::presentation::itemviews::item_list_view::IconSize::from_config_str(&size_str)
    }

    /// Resolves the whole set of listing filters (#835 hidden attribute + #1457 always-hidden
    /// patterns) for `path`. The tree, the breadcrumb flyout, preview advance and watcher-derived
    /// diffs go through here. The tab's temporary override is not looked at (it exists only for the
    /// list's pane).
    pub(crate) fn resolve_visibility(state: &WindowState, path: &VirtualPath) -> VisibilityFilter {
        Self::visibility_source(state, None).resolve(path)
    }

    /// Gathers the material for listing the active tab of pane `pane_index` (including the tab's
    /// temporary override) **without resolving it yet** (#2265). The list's navigation
    /// (`request_navigation`) does not decide the final path until right before the listing, so
    /// this is put on the request and resolved on the worker side. The check mark of the menu
    /// (`ViewSettingsController::current_show_hidden`) is also resolved from the same material.
    pub(crate) fn tab_visibility_source(
        state: &WindowState,
        pane_index: usize,
    ) -> VisibilitySource {
        let show_hidden_override = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .and_then(|p| p.active_tab().show_hidden_override.clone());
        Self::visibility_source(state, show_hidden_override)
    }

    fn visibility_source(
        state: &WindowState,
        show_hidden_override: Option<(String, bool)>,
    ) -> VisibilitySource {
        VisibilitySource {
            config: state
                .services
                .config_repository
                .as_ref()
                .map(|repo| std::sync::Arc::new(repo.load())),
            show_hidden_override,
            hide: state.ui.global_hide.effective(),
        }
    }

    /// Resolves the saved "columns to show (visible columns)" of this folder `path` (#836). Falls
    /// back in the order per-folder → global default, and if neither has one (or if
    /// `config_repository` is unset) it is the hard-coded default = the default displayed columns
    /// (Name/Size/Type/Modified). The "Status" column (#1105) can be toggled but is hidden by
    /// default, so it does not come in here and is restored from the saved value only when the user
    /// chose it. Unknown column names in the saved string are skipped. So that the result does not
    /// become effectively empty (collapsing to Name only, etc.), the view side's
    /// `set_visible_columns` renormalizes it to require Name and to the canonical order. The search
    /// results' "Location" column (#653) is on a separate axis and is not included.
    pub(crate) fn resolve_saved_visible_columns(
        state: &WindowState,
        path: &VirtualPath,
        memory: Option<&SearchViewMemory>,
    ) -> Vec<crate::presentation::itemviews::columns::ColumnId> {
        use crate::presentation::itemviews::columns;
        // #3411: The columns the user chose in this search are remembered in the tab.
        if let Some(cols) = memory.and_then(|m| m.visible_columns.as_ref()) {
            return cols.clone();
        }
        // Default = the registry's default displayed columns (Name/Size/Type/Modified) in
        // canonical order.
        let defaults = || columns::default_columns().collect::<Vec<_>>();
        let Some(repo) = state.services.config_repository.as_ref() else {
            return defaults();
        };
        let config = repo.load();
        match config.resolved_visible_columns(&path.to_canonical_url()) {
            Some(names) => {
                let cols: Vec<columns::ColumnId> = names
                    .iter()
                    .filter_map(|s| columns::column_by_config_str(s))
                    // The location column (#653) is on a separate, automatically controlled axis,
                    // so it is ignored even if it is in the saved value.
                    .filter(|c| *c != columns::LOCATION)
                    .collect();
                // If the saved values are all unknown and none remains, fall to the default.
                if cols.is_empty() { defaults() } else { cols }
            }
            None => defaults(),
        }
    }

    /// Resolves the saved column widths (#834) of this folder `path`. Falls back per column in the
    /// order per-folder → global default, and returns `None` if neither has one (or if
    /// `config_repository` is unset) (the caller uses the hard-coded default = `COL_*_WIDTH` of
    /// `build_metrics`). Search results (`search://`) are a temporary view and not saved, so this
    /// is always `None`. The values are column config key → 96 dpi logical px.
    pub(crate) fn resolve_saved_column_widths(
        state: &WindowState,
        path: &VirtualPath,
        memory: Option<&SearchViewMemory>,
    ) -> Option<std::collections::BTreeMap<String, i32>> {
        if let Some(widths) = memory.and_then(|m| m.column_widths.as_ref()) {
            return Some(widths.clone());
        }
        if path.search_base().is_some() {
            return None;
        }
        let repo = state.services.config_repository.as_ref()?;
        repo.load().resolved_column_widths(&path.to_canonical_url())
    }

    /// Saves the confirmed display mode immediately for the current folder of the active tab (#535;
    /// the same immediate-save policy as #478). Search results (`search://`) are not folders and
    /// the key changes with every search, so they are not saved. A no-op if `config_repository` is
    /// unset (tests). `Tree` has no mapping, so it is not saved.
    pub(crate) fn persist_view_mode_for_pane(
        state: &mut WindowState,
        pane_index: usize,
        mode: crate::presentation::itemviews::item_list_view::ViewMode,
    ) {
        let Some(mode_str) = mode.as_config_str() else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();
        // #3411: A search is not saved to the config; the tab remembers the value while it shows
        // the same search.
        if path.search_base().is_some() {
            pane.active_tab_mut().search_view_mut_for(&path).view_mode = Some(mode);
            return;
        }
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_view_mode(key, mode_str.to_string());
        let _ = repo.save(&config);
    }

    /// Saves the confirmed icon size tier immediately for the current folder of the active tab
    /// (#883; the same immediate-save policy as #478/#535). Search results (`search://`) are not
    /// saved because the key changes with every search. A no-op if `config_repository` is unset
    /// (tests).
    pub(crate) fn persist_icon_size_for_pane(
        state: &mut WindowState,
        pane_index: usize,
        size: crate::presentation::itemviews::item_list_view::IconSize,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();
        // #3411: A search is not saved to the config; the tab remembers the value while it shows
        // the same search.
        if path.search_base().is_some() {
            pane.active_tab_mut().search_view_mut_for(&path).icon_size = Some(size);
            return;
        }
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_icon_size(key, size.as_config_str().to_string());
        let _ = repo.save(&config);
    }

    /// Saves the confirmed group display reference immediately for the current folder of the active
    /// tab (#880; the same immediate-save policy as #478/#535). `None` (no grouping) is also saved
    /// explicitly (when the global default groups, an implementation that deleted the key would not
    /// let the user turn grouping off). Search results (`search://`) are not saved because the key
    /// changes with every search. A no-op if `config_repository` is unset (tests).
    pub(crate) fn persist_group_role_for_pane(
        state: &mut WindowState,
        pane_index: usize,
        role: Option<SortRole>,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();
        // #3411: A search is not saved to the config; the tab remembers the value while it shows
        // the same search.
        if path.search_base().is_some() {
            pane.active_tab_mut().search_view_mut_for(&path).group_role = Some(role);
            return;
        }
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_group_role(key, role.map(|r| r.as_config_str().to_string()));
        let _ = repo.save(&config);
    }

    /// Saves the confirmed "show hidden files" immediately for the current folder of the active tab
    /// (#835; the same immediate-save policy as #478/#535). Search results (`search://`) are not
    /// saved because the key changes with every search and would bloat the config. A no-op if
    /// `config_repository` is unset (tests).
    pub(crate) fn persist_show_hidden_for_pane(state: &WindowState, pane_index: usize, show: bool) {
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path();
        if path.search_base().is_some() {
            return;
        }
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_show_hidden(key, show);
        let _ = repo.save(&config);
    }

    /// Saves the confirmed "columns to show (visible columns)" immediately for the current folder
    /// of the active tab (#836; the same immediate-save policy as #478/#535/#835). Search results
    /// (`search://`) are not saved because the key changes with every search. A no-op if
    /// `config_repository` is unset (tests). `columns` is the set of base columns, and is mapped to
    /// stable strings (`ColumnId::as_str`) for saving.
    pub(crate) fn persist_visible_columns_for_pane(
        state: &mut WindowState,
        pane_index: usize,
        columns: &[crate::presentation::itemviews::columns::ColumnId],
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();
        // #3411: A search is not saved to the config; the tab remembers the value while it shows
        // the same search.
        if path.search_base().is_some() {
            pane.active_tab_mut()
                .search_view_mut_for(&path)
                .visible_columns = Some(columns.to_vec());
            return;
        }
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let key = path.to_canonical_url();
        let names: Vec<String> = columns.iter().map(|c| c.as_str().to_string()).collect();
        let mut config = repo.load();
        config.set_folder_visible_columns(key, names);
        let _ = repo.save(&config);
    }

    /// Saves the confirmed sort immediately for the current folder of the active tab (#478; the
    /// same immediate-save policy as Pinned and others, for crash resilience). Search results
    /// (`search://`) are not folders and the key changes with every search, which would bloat the
    /// config, so they are not saved. A no-op if `config_repository` is unset (tests).
    pub(crate) fn persist_sort_for_pane(
        state: &mut WindowState,
        pane_index: usize,
        spec: SortSpec,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();
        // #3411: A search is not saved to the config; the tab remembers the value while it shows
        // the same search.
        if path.search_base().is_some() {
            pane.active_tab_mut().search_view_mut_for(&path).sort = Some(spec);
            return;
        }
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let key = path.to_canonical_url();
        let mut config = repo.load();
        let (role, descending) = spec.primary();
        config.set_folder_sort(
            key,
            role.as_config_str().to_string(),
            descending,
            spec.secondary_config_strs(),
        );
        let _ = repo.save(&config);
    }

    /// Saves the confirmed column widths immediately for the current folder of the active tab
    /// (#834; the same immediate-save policy as #478/#535/#835). `widths` is column config key →
    /// 96 dpi logical px. Search results (`search://`) are not saved because the key changes with
    /// every search and would bloat the config. A no-op if `config_repository` is unset (tests).
    /// It is `pub(crate)` because `listview_notify_handler` calls it on receiving
    /// `ILVN_COLUMN_RESIZED`.
    pub(crate) fn persist_column_widths_for_pane(
        state: &mut WindowState,
        pane_index: usize,
        widths: std::collections::BTreeMap<String, i32>,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let path = pane.active_tab().navigator.get_current_path().clone();
        // #3411: A search is not saved to the config; the tab remembers the value while it shows
        // the same search.
        if path.search_base().is_some() {
            pane.active_tab_mut()
                .search_view_mut_for(&path)
                .column_widths = Some(widths);
            return;
        }
        let Some(repo) = &state.services.config_repository else {
            return;
        };
        let key = path.to_canonical_url();
        let mut config = repo.load();
        config.set_folder_column_widths(key, widths);
        let _ = repo.save(&config);
    }

    /// Assembles the first display at startup (`WM_CREATE`) synchronously into the active tab of
    /// the given pane (#1956).
    ///
    /// Only this is synchronous because at the time of `WM_CREATE` the destination of the
    /// completion notification (`notifier.set_hwnd`) does not exist yet, and a result thrown to the
    /// Concurrent lane would be discarded with `HWND=0`.
    ///
    /// **If the listing fails, an empty list must not be settled as "the contents of that
    /// folder".** This route has no [`Tab::in_flight_listing`], so it does not go through the `Err`
    /// arm of [`handle_list_dir_complete`](Self::handle_list_dir_complete) — the password prompt
    /// for an encrypted archive (#1397), the error notification and the ancestor fallback of a
    /// vanished folder (#552) — and if the failure were swallowed it would become **0 items with
    /// neither a prompt nor an error**. The failure is carried over in
    /// [`Tab::initial_listing_failed`], and after the HWND is settled
    /// [`NavigationController::retry_failed_initial_listings`] reopens with an ordinary
    /// re-listing.
    ///
    /// [`Tab::in_flight_listing`]: crate::presentation::windows::window_state::Tab::in_flight_listing
    /// [`Tab::initial_listing_failed`]:
    ///     crate::presentation::windows::window_state::Tab::initial_listing_failed
    /// [`NavigationController::retry_failed_initial_listings`]:
    ///     crate::presentation::windows::window_state::NavigationController::retry_failed_initial_listings
    ///
    /// **A network path skips the synchronous listing** (#1376). Listing an unreachable server
    /// blocks the OS for about 21 seconds, and this is inside WM_CREATE (the UI thread), so no
    /// window appears in the meantime. The skip is expressed with the same mark as a failure
    /// (`initial_listing_failed`) and "Loading…" — the reopen checks reachability on the async lane
    /// and lists (a toast on failure), so what is needed is the same outcome, "reopen later by the
    /// ordinary route". The only reader of this mark is the reopen, and nowhere does it matter to
    /// tell "failure" and "skip" apart.
    pub fn apply_initial_listing(state: &mut WindowState, pane_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_index) else {
            return;
        };
        let tab = pane.active_tab();
        // The initial synchronous display is unsorted from list_current_visible, so normally
        // presorted=false (the display-order sort happens on the apply_items_to_pane side).
        // However, fixed-layout synthetic listings (drives:// / cloud://, #656) are returned by the
        // FS already in the intended order, so for an FS with preserves_listing_order the re-sort
        // is suppressed (this prevents the order from being broken for just the first frame when
        // these are displayed on session restore).
        let presorted = tab.navigator.get_current_fs().preserves_listing_order();
        // This route does not go through `StreamingSink`, so the listing filter (#835 / #1457) is
        // applied here via the sink. Without it, a `Thumbs.db` in the restored location would be
        // visible only right after startup and vanish at the first re-listing. The rule is put on
        // the sink (`list_current_visible`) so that the descent of recursive listings (search,
        // flattening) is narrowed by the same rule (#2338).
        // A `--new-window` argument that may name a file (#3153, `Tab::file_opens_parent`) is not
        // listed here either: listing it would treat a file as a folder, and only the worker may
        // ask a remote what it is (an unreachable one would hold `WM_CREATE`). The reopen after
        // the HWND is settled submits its `Settle` with the file check.
        let listed = if tab.file_opens_parent
            || Self::defers_initial_listing(tab.navigator.get_current_path())
        {
            None
        } else {
            let visibility = Self::resolve_visibility(state, tab.navigator.get_current_path());
            Some(tab.navigator.list_current_visible(visibility))
        };

        let items = match listed {
            Some(Ok(items)) => items,
            None => {
                log::info!(
                    "Network path or --new-window argument, so the synchronous listing at startup is skipped (reopen after the HWND is settled)"
                );
                state.ui.pane_manager.panes[pane_index]
                    .active_tab_mut()
                    .initial_listing_failed = true;
                Vec::new()
            }
            Some(Err(e)) => {
                log::warn!(
                    "Initial listing at startup failed (reopen after the HWND is settled): {e}"
                );
                state.ui.pane_manager.panes[pane_index]
                    .active_tab_mut()
                    .initial_listing_failed = true;
                Vec::new()
            }
        };
        let failed = state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .initial_listing_failed;
        // #1405: A failed startup (handed over to the reopen) does not look up the cursor memory —
        // `items` is empty so there is no position to restore, and the reopen's listing
        // (`NavKind::Replace`) will not pass through here again (the memory read in
        // `handle_list_dir_complete` excludes `Replace`). A skipped `--new-window` argument
        // (#3153) reopens with a `Settle` instead, whose completion looks the memory up itself.
        let remembered = if failed {
            None
        } else {
            let current_path = state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .navigator
                .get_current_path()
                .clone();
            NavigationController::remembered_selection(state, &current_path)
        };
        let _ = Self::apply_items_to_pane_with_memory(
            state, pane_index, items, None, presorted, remembered,
        );
        if failed {
            // An empty list was fed in, so [`apply_items_to_pane`](Self::apply_items_to_pane) has
            // settled "This folder is empty" (`placeholder_for_listing`). **That is exactly the
            // symptom of #1956** — until the reopen lands, the window keeps saying the failure is
            // empty. For a local permission error it is momentary, but if the restored location is
            // a NAS it stays like that for tens of seconds. It is certain that the reopen will be
            // thrown, so this is swapped for "Loading…".
            //
            // The reopen (`NavKind::Replace`) itself does not raise this — the #897 branch of
            // `request_navigation` shows "Loading…" only when "moving to a different place" (to
            // avoid the list vanishing on a re-listing of the same place). So this is the only
            // place that can raise it.
            if let Some(lv) = &state.ui.pane_manager.panes[pane_index]
                .active_tab()
                .list_view
            {
                lv.set_placeholder(ViewPlaceholder::Loading);
            }
        }
    }

    /// Whether to skip the synchronous listing at startup (#1376). Only for a physical path across
    /// the network that is not a pseudo root.
    fn defers_initial_listing(path: &VirtualPath) -> bool {
        match path {
            VirtualPath::Physical(p) => {
                !crate::domain::virtual_path::is_pseudo_root_path(p)
                    && crate::infrastructure::network_path::is_network_path(p)
            }
            _ => false,
        }
    }

    /// Draws using the items already fetched when navigation succeeded.
    /// Unlike `refresh_pane`, it does not call `list_current()`, so a double fetch is avoided.
    pub fn apply_items_to_active_pane(
        state: &mut WindowState,
        items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
    ) -> Result<(), windows::core::Error> {
        DirectoryListingController::apply_items_to_pane(
            state,
            state.ui.pane_manager.active_pane_index(),
            items,
            target_name,
            false,
        )
    }

    /// Draws the items already fetched into the given pane (no re-fetch).
    ///
    /// If `presorted` is true, the items are treated as already [`sort_in_display_order`]-ed and
    /// the re-sort is skipped (#540 Phase 2b: the async listing is sorted on the worker thread).
    /// If false, they are sorted here as before (an input route that is unsorted, such as the
    /// synchronous initial display).
    ///
    /// A wrapper for calls with nowhere to restore the cursor memory (#1405) to
    /// (`remembered: None`). The body is
    /// [`apply_items_to_pane_with_memory`](Self::apply_items_to_pane_with_memory).
    pub fn apply_items_to_pane(
        state: &mut WindowState,
        pane_index: usize,
        items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
        presorted: bool,
    ) -> Result<(), windows::core::Error> {
        DirectoryListingController::apply_items_to_pane_with_memory(
            state,
            pane_index,
            items,
            target_name,
            presorted,
            None,
        )
    }

    /// The body of [`apply_items_to_pane`](Self::apply_items_to_pane). `remembered` is a restore
    /// hint made from the cursor memory (#1405), used as the candidate when there is no
    /// `pending_selection` (the hint for a cross-boundary landing or a re-listing).
    ///
    /// **`pending_selection` takes priority.** That one is a hint taken from the display "before
    /// this listing was submitted", and works for a re-listing that returns to the same folder
    /// (refresh, the first listing of a duplicated tab). `remembered` is "the memory from the last
    /// time this folder was visited", and is passed only to a listing that came in from a different
    /// place — in practice both are never filled at the same time, but the priority order is
    /// decided here.
    pub fn apply_items_to_pane_with_memory(
        state: &mut WindowState,
        pane_index: usize,
        mut items: Vec<crate::domain::FileItem>,
        target_name: Option<&str>,
        presorted: bool,
        remembered: Option<SelectionRestore>,
    ) -> Result<(), windows::core::Error> {
        // Normalize the FileItemModel to display order (the choke point of every model build). A
        // local listing is in FindFirstFileW order (mixed), so it is sorted into `..` first,
        // directories first, then name order, which also satisfies the binary-search premise of
        // differential insertion (#538). The async listing is already sorted on the worker side
        // (`presorted`), so it is skipped here to avoid blocking the UI thread.
        if !presorted {
            crate::application::item_model::sort_in_display_order(&mut items);
        }
        // #478: Resolving the saved sort needs config_repository (= an immutable borrow of state),
        // but the pane is mutably borrowed right after, so clone the Arc first to cut the borrow
        // (the clone is cheap, a refcount++).
        let config_repo = state.services.config_repository.clone();
        // #887: The row decorators (cut dimming #872 / extension colors #865) are also taken out
        // before the pane is mutably borrowed.
        let decorators = RowDecorators::collect(state);
        // #1771: The row icons of a section-heading listing read the tag color table. Like the
        // decorators, take a copy before the pane is mutably borrowed (an `Arc` clone, so there is
        // one real object).
        let tag_state = state.ui.tags.clone();
        // #1415: The persistent cache of folder sizes. It is used for restoring right after
        // set_model, so clone the Arc before the pane is mutably borrowed (the same reason as
        // config_repo).
        let folder_size_cache = state.services.folder_size_cache.clone();
        // #2327: The rows hit by the restore. Handed to the background staleness check after the
        // list is finished being settled.
        let mut cached_size_hits = Vec::new();
        // Replacing the model and restoring the cursor are split before and after, **with the
        // re-application of the instant filter in between** (#1407). The cursor's restore position
        // must be decided in "the display order after filtering" — the hint's `index` was taken
        // from the display after filtering, so applying it to the unfiltered model points to a
        // different row when the cursor item has vanished, and if that row is hidden by the
        // re-application right after, **the cursor falls off entirely**. The policy decided on the
        // replacing side is carried out to here and applied after the filter.
        let pending_cursor = if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) {
            let tab = pane.active_tab_mut();
            // The list is replaced with a new model, so the background sort in progress becomes
            // stale (#540 route B). Advance the generation so the completion notification is
            // discarded, and also clear in_flight_sort (discarding the job's result is enough).
            tab.bump_sort_generation();
            tab.in_flight_sort = None;
            // The whole-metadata scan (#1385) is also thrown away for the same reason. The stable
            // IDs of its result belong to the old model and point to different items in the new
            // one.
            MetadataSortController::cancel_slot(
                &mut tab.metadata_scan,
                state.services.job_manager.as_ref(),
            );
            // The pattern marks waiting for the scan (#2578) are not thrown away. For a re-listing
            // of the same folder they are hit by the scan at listing completion, and for a
            // different place `ensure_metadata_scan` and the application drop them by checking the
            // location.
            // #1049: The selection restore hint is used only once. By the time we get here, the
            // `set_model` of the first streaming batch has collapsed the selection to the first
            // row, so **it must not be read back from the list** (the collapsed 0 would be mistaken
            // for the "restore destination" and the cursor would return to `..`). A stale hint has
            // already been discarded at the entrance of `handle_list_dir_complete`.
            //
            // #1405: If there is no `pending_selection`, use `remembered`, made from the cursor
            // memory (for the caller-side priority order, see the doc of
            // [`apply_items_to_pane_with_memory`]).
            let restore = tab
                .pending_selection
                .take()
                .map(|p| p.restore)
                .or(remembered)
                .unwrap_or_default();
            if let Some(lv) = &tab.list_view {
                // Single source (#625): the only holder of the list is the view's FileItemModel.
                // items is handed to the model as it is, without copying (the old double holding in
                // current_items and the full clone are removed).
                let is_empty = items.is_empty();

                // The formatting of the display roles (name/size/type/date/provisional icon) is
                // gathered in the ItemModel layer (#480). Right after the listing it is drawn first
                // with provisional icons, and when the role-resolve job (`RoleResolveJob`) for the
                // visible range completes, they are swapped for real icons via
                // `AppMessage::RoleResolved` (#477). For search results (`search://`) the
                // "Location" column (#653) is enabled.
                let current_path = tab.navigator.get_current_path().clone();
                // #478: Resolve the saved sort of this folder and apply it initially (Name
                // ascending if there is none).
                // #3411: The view the user changed in a search is remembered in the tab and wins.
                let search_memory = tab.search_view_for(&current_path);
                let saved_sort = search_memory.and_then(|m| m.sort).or_else(|| {
                    config_repo.as_ref().and_then(|repo| {
                        DirectoryListingController::resolve_sort_from_repo(
                            repo.as_ref(),
                            &current_path,
                            None,
                        )
                    })
                });
                // #880: The group display reference is also restored by the same route.
                let saved_group = match search_memory.and_then(|m| m.group_role) {
                    Some(group) => group,
                    None => config_repo.as_ref().and_then(|repo| {
                        DirectoryListingController::resolve_group_from_repo(
                            repo.as_ref(),
                            &current_path,
                            None,
                        )
                    }),
                };
                // #897: The listing is settled, so dismiss "Loading…" and, if there are 0 items, show
                // the reason. Decide before items is moved into the model.
                lv.set_placeholder(placeholder_for_listing(&items, &current_path));
                lv.set_model(DirectoryListingController::build_list_model(
                    items,
                    &current_path,
                    saved_sort,
                    saved_group,
                    decorators,
                ));

                // #1415: Restore the values in the persistent cache to the folder rows (stale
                // display). Before `seed_roles_updater_for_pane` (later) — even if a reorder
                // happens, the later re-seed of role resolution is submitted looking at the current
                // order.
                if let Some(cache) = folder_size_cache.as_ref() {
                    cached_size_hits = super::FolderSizeController::apply_cached_sizes(
                        lv.as_ref(),
                        &current_path,
                        cache,
                    );
                }

                // Restore the marks and the scroll position (#1407). Apply it **independently of
                // where the cursor is restored**: a re-listing whose destination the caller names
                // (the rename following after a watcher buffer overflow #546, the completion of a
                // file operation) also reopens the same folder, so whether the marks live or die
                // must not depend on whether the cursor policy is `Restore`.
                //
                // Place it **before the re-application of the filter**: `set_filter` notes "the
                // whole selection as if there were no filter" by stable ID (#642), so if the marks
                // are restored to the unfiltered model first, the marks of rows hidden by the
                // narrowing are also in the note and come back when the filter is cleared. If they
                // were restored afterwards, only the visible rows could be restored.
                if !restore.checked_paths.is_empty() {
                    lv.set_checks_by_path(&restore.checked_paths);
                }
                if let Some(offset) = restore.scroll_offset {
                    lv.set_scroll_offset(offset);
                }

                // Decide where the cursor goes (the real path, name and position in `restore` are
                // used up here).
                //
                // The cross-boundary landing (#1408) has top priority. It is the result of "sending
                // to the neighboring folder", so the destination is decided by the **file** at the
                // end, and cannot be expressed by a name or a position.
                let strategy = if let Some(pending) = tab.pending_advance_landing.take() {
                    match pending.landing {
                        AdvanceLanding::FirstFile => SelectionStrategy::FirstFile,
                        AdvanceLanding::LastFile => SelectionStrategy::LastFile,
                    }
                } else if let Some(target) = target_name {
                    if target.is_empty() {
                        SelectionStrategy::Index(0)
                    } else {
                        SelectionStrategy::Name(target.to_string())
                    }
                } else {
                    SelectionStrategy::Restore(restore)
                };

                // A section-heading listing (cloud #656 / tags #1318) puts SVGs into the row icons.
                DirectoryListingController::apply_section_listing_icons(tab, &tag_state);

                pane.update_active_tab_text();
                Some((strategy, is_empty))
            } else {
                None
            }
        } else {
            None
        };

        // Filter-mode handling after the model is rebuilt (#644). For a refresh of the same
        // directory (file operation completion, watching), the match term is re-applied to the
        // unfiltered new model to keep it, and for navigation to a different directory the filter
        // is dismissed. The filter is a transient narrowing within the current folder (#642).
        // Called regardless of the active pane — the mode is tied to the pane that started it
        // (#2216), and which pane's rebuild is relevant is decided by the controller side from the
        // origin.
        crate::presentation::windows::window_state::OmnibarController::on_model_rebuilt(
            state,
            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            pane_index,
        );

        // The cursor restore is decided in **the display order after the filter is re-applied**
        // (#1049 / #1407). The saved sort (#478) is applied to the model by `build_list_model`, so
        // deciding by the listing side's items (Name ascending) would select a different row in a
        // folder with a non-default sort (PR #1053 review P2).
        if let Some((strategy, is_empty)) = &pending_cursor
            && !*is_empty
            && let Some(lv) = state
                .ui
                .pane_manager
                .panes
                .get(pane_index)
                .and_then(|pane| pane.active_tab().list_view.as_ref())
        {
            let index_to_select = strategy.resolve_in_view(lv.as_ref());
            lv.set_selected_item(index_to_select);
            lv.ensure_visible(index_to_select);
        }

        if pane_index == state.ui.pane_manager.active_pane_index() {
            StatusUiController::update_ui_state(state);
            StatusUiController::update_status_bar(state);
        }

        // Swap the view depending on whether this is Home (`home://`, #681). Navigation and refresh
        // all pass through here, so this is the only sync point where the display does not
        // diverge across a transition.
        super::HomeController::sync(
            state,
            state
                .ui
                .main_window
                .unwrap_or(windows::Win32::Foundation::HWND(std::ptr::null_mut())),
            pane_index,
        );

        // Register this tab's items with the visible-range role resolution (icons), and submit the
        // first resolve job with the current viewport. Even if the tab is inactive and the
        // ListView is hidden, only set_items is done with ViewportRange::default() (empty), and
        // when it is activated later the actual visible range is submitted via `update_viewport`.
        RolesController::seed_roles_updater_for_pane(state, pane_index);

        // If the saved sort specification is metadata, start the whole scan of the unscanned part
        // here, where the listing is settled (#1385). It is not started in intermediate streaming
        // batches (#533).
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        {
            MetadataSortController::ensure_metadata_scan(state, pane_index, tab_index);
        }

        // Re-gather the item state overlay (#479) in the background. It is started here, where the
        // listing is settled, so the state is fresh after navigation, F5, or a re-listing after a
        // file operation (it is not run on routes that merely rebuild the model, such as sorting or
        // filtering — there is no reason to start `git` when the folder's contents have not
        // changed).
        super::OverlayController::refresh_for_pane(state, pane_index);

        // #2327: Check by a direct stat in the background whether the rows restored with `≈` are
        // still correct (if there is no hit, it just stops the previous check).
        if let Some(tab_index) = state
            .ui
            .pane_manager
            .panes
            .get(pane_index)
            .map(|p| p.active_tab_index())
        {
            super::FolderSizeController::begin_stale_check(
                state,
                pane_index,
                tab_index,
                cached_size_hits,
            );
        }

        // The list was replaced, so realign the preview to the target of the new list (#1569).
        // `ILVN_COMMAND_TARGET_CHANGED`, which fires on a selection move, fires only on a change of
        // the display index, and when the index is the same before and after the move, as with
        // `IDM_NAV_UP`, it never fires = the preview of the file from before the move remains. If
        // what to show does not change, it is rejected on the `update_for_selection` side, so a
        // re-listing of the same folder (F5 / file watching) does not resubmit the job.
        //
        // It is limited to the active pane so that the re-listing of a background pane does not
        // steal the preview.
        if pane_index == state.ui.pane_manager.active_pane_index() {
            super::PreviewController::mark_info_stale(state);
            super::PreviewController::update_for_selection(state, pane_index);
            super::PreviewController::reread_stale_info(state);
        }

        Ok(())
    }

    /// Applies the SVG of the row icons directly to a section-heading listing (cloud `cloud://`
    /// #656 / tags `tag://` #1318). A pseudo path would fall to the generic folder icon under role
    /// resolution, so the same SVG as the tree is applied (`seed_roles_updater_for_pane` removes
    /// the matching items from the resolution targets).
    ///
    /// Which picture goes on which row in which color is decided only by
    /// [`section_listing_icon`](crate::presentation::utils::section_listing_icon), and it **looks
    /// at the same answer as the children of the tree's "Tags" section
    /// (`TreeController::tag_node_icon`)** (#1771). The exclusion check of the resolution layer
    /// shares the `section_listing_svg_id` inside it.
    ///
    /// `tags` is the tag color table (#1771). The caller takes a copy before borrowing the pane.
    /// **It must be called again when the theme changes** — the iIcon registered here keeps its
    /// baked-in color and is not swapped even if the color table is rebuilt
    /// (`LayoutController::apply_theme_all` goes through it).
    pub(super) fn apply_section_listing_icons(
        tab: &crate::presentation::windows::window_state::tab::Tab,
        tags: &crate::presentation::itemviews::tag_badges::TagState,
    ) {
        let current = tab.navigator.get_current_path().clone();
        // If this is not a target listing, no row is looked at. This runs on every listing, so a
        // normal folder (possibly 100,000 items) must not have all its rows walked (the hot-path
        // discipline of #1266).
        if !crate::presentation::utils::is_section_listing(&current) {
            return;
        }
        let Some(lv) = &tab.list_view else {
            return;
        };
        let mut targets: Vec<(usize, crate::presentation::utils::SectionListingIcon)> = Vec::new();
        lv.for_each_item(&mut |_i, stable_id, item| {
            if let Some(spec) = crate::presentation::utils::section_listing_icon(
                &current,
                &item.path.to_string_lossy(),
                tags,
            ) {
                targets.push((stable_id, spec));
            }
        });
        for (stable_id, spec) in targets {
            // The same resource in the same color is cached in the view and registered only once
            // (it does not grow).
            let icon = lv.custom_icon_from_svg(spec.res_id, spec.tint);
            if icon >= 0 {
                // A custom (SVG) icon gets no shell overlay (#898).
                lv.apply_resolved_icon(
                    stable_id,
                    crate::application::item_model::IconRef::plain(icon),
                );
            }
        }
    }

    /// The **only place** that asks for a key for a listing that could not open an encrypted
    /// archive without a key (#1397).
    ///
    /// Returns `Ok(())` if it triggered a reopen (the caller does not proceed to the error
    /// display). If the target archive could not be reached, it returns the received error as it
    /// is with `Err`, and falls to the error display as before.
    /// If a key should be asked for, it **posts** the prompt and returns `Ok(())`. If not, it
    /// returns the error as it is with `Err(e)` (the caller handles it as an ordinary failure).
    ///
    /// **It does not open here** (#1942). The caller ([`Self::handle_list_dir_complete`]) holds
    /// `&mut WindowState`, and the prompt's modal loop would overlap that borrow. What opens it is
    /// [`Self::open_archive_password`].
    ///
    /// # Deposit before knowing whether the key works
    ///
    /// The extraction side (`with_archive_password`) **deposits only a key that worked**, but here
    /// there is no choice but to deposit and then reopen — because the only way to try a key is to
    /// list once more. A typo does not remain because the next failure comes back as
    /// [`AppError::ArchivePasswordIncorrect`] and **the custody is discarded right before asking**.
    /// Without discarding it, the wrong key would stick to that archive and both the listing and
    /// the preview would keep failing.
    ///
    /// **What discards it is [`Self::open_archive_password`], not here** (#1961). If it were
    /// discarded here, even the correct key of another pane that asked about the same archive first
    /// would vanish — when the left and right re-listings come out of step, the failure of the side
    /// that returns late would take "the key that was just deposited" along with it.
    ///
    /// # It does not loop
    ///
    /// One prompt per failure, and the reopen happens only when the user confirms the input. If the
    /// user keeps getting it wrong they are asked any number of times, but each time involves a
    /// click, so it does not spin automatically.
    ///
    /// # Nothing happens unless the failed tab is the active one of its pane
    ///
    /// [`NavigationController::navigate_to_path`], used for the reopen, moves **the active tab of
    /// that pane**, and there is no entry that resubmits specifying the failed `tab_idx` (PR#1649
    /// review P2). If an encrypted archive is opened in tab A and the user switches to tab B during
    /// the listing, the answer to the prompt raised by A's failure makes **B jump to A's
    /// destination**. The key is deposited, so going back to that tab and reopening will work.
    fn begin_password_prompt(
        state: &mut WindowState,
        window: HWND,
        job_id: crate::application::job_manager::JobId,
        pane_idx: usize,
        tab_idx: usize,
        requested_path: &VirtualPath,
        error: AppError,
    ) -> Result<(), AppError> {
        let VirtualPath::Archive { archive_path, .. } = requested_path else {
            return Err(error);
        };
        // **The key differs from archive to archive**, so the key is not "the root physical
        // archive" but the identity of the archive being opened (#1972). If deposited at the root,
        // the key of the inner archive would not reach the provider, and the outer and inner keys
        // would be merged as the same archive (the deduplication of #1961), and the name shown in
        // the prompt would also be the outermost archive. The use differs from the encoding
        // (#1502), which is correct at the root.
        let Some(archive) = crate::application::archive_password::identity_of(archive_path) else {
            return Err(error);
        };

        // **Was this listing already running when the prompt for the same archive was settled?**
        // (PR#1971 review P1). If it was, it ran to the end with the key from before the settling,
        // so the same question must not be raised again. The reason the custody value is not used
        // for the decision is as written in [`ArchivePasswordRequest::predates_answer`].
        let predates_answer = match state.ui.archive_prompt.take_settled(job_id, &archive) {
            // Right after an abort. **Only display, without asking again** — the user has already
            // answered "not needed", and notifying once, at the abort, is enough. It is also shown
            // to a tab that is not active, so it is done before the "is it active" check below.
            Some(PromptOutcome::Declined) => {
                Self::report_listing_failure_with(
                    state,
                    window,
                    pane_idx,
                    tab_idx,
                    requested_path,
                    error,
                    FailureNotice::PlaceholderOnly,
                );
                return Ok(());
            }
            Some(PromptOutcome::Answered) => true,
            None => false,
        };

        if state.ui.pane_manager.panes[pane_idx].active_tab_index() != tab_idx {
            return Err(error);
        }

        // The wording changes between "not asked yet" and "the answer that was given was wrong". If
        // it were shown again with the same wording, one could not tell whether the input did not
        // arrive or was wrong. The decision is made through [`AppError::root_cause`], as the caller
        // does (#1802. Stripping on only one side would swap the wording).
        let retry = matches!(error.root_cause(), AppError::ArchivePasswordIncorrect(_));
        // Discarding the key that did not work is done on the delivery side (right before asking),
        // not here — if it were discarded here, **even the correct key of another pane that asked
        // about the same archive first would vanish**. This happens when the left and right
        // re-listings come out of step, and the lost key means asking again, and the reopen of the
        // side that had not yet opened would also lose its key.

        let archive_name = archive.display_name();
        // If it cannot be posted, it cannot be asked. **It must not just return** — the caller
        // reads that as "asked" and skips the failure display, so the list would stay stuck on
        // "Loading…" (the shape #897 closed). Have the carried error returned and fall to the same
        // route as when nothing was asked.
        let posted = try_post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::ArchivePassword {
                request: Box::new(ArchivePasswordRequest {
                    archive,
                    archive_name,
                    retry,
                    predates_answer,
                    pane_idx,
                    view_id: state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].view_id,
                    requested_path: requested_path.clone(),
                    error,
                }),
            }),
        );
        if let Err(AppMessage::ShowModalDialog(ModalDialogKind::ArchivePassword { request })) =
            posted
        {
            return Err(request.error);
        }
        Ok(())
    }

    /// Asks for an archive's key and reopens once it is entered (the delivery target of
    /// [`ModalDialogKind::ArchivePassword`], #1942).
    ///
    /// The borrow has 3 stages (the same shape as `popup_host`):
    /// 1. **Before opening** — take the dialog service **by value**.
    /// 2. **During the modal loop** — zero borrow.
    /// 3. **After closing** — re-fetch, deposit the key and reopen. **If aborted, fall to the same
    ///    way of showing the failure as when nothing was asked** (this is why `error` is carried
    ///    along. Returning without raising the placeholder leaves the list stuck on "Loading…",
    ///    #897).
    ///
    /// [`ModalDialogKind::ArchivePassword`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::ArchivePassword
    ///
    /// # Safety
    ///
    /// `window` is the main window, and this must be called from the UI thread.
    pub(crate) unsafe fn open_archive_password(window: HWND, request: ArchivePasswordRequest) {
        use crate::presentation::windows::window_state::NavigationController;

        // --- 1. Before opening ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        // **If the same archive is being asked about right now, wait for that answer** (#1961). If
        // both sides of dual pane open the same encrypted archive, 2 requests are stacked at the
        // same time, and the first modal loop delivers the second on the spot — without making it
        // wait here, the user would be made to enter the same key for the same archive twice.
        //
        // Make it wait **before deciding which tab to show it to**. The tab can move before the
        // answer comes out, and how to show it if it did (`settle_waiting`) cannot be decided until
        // the answer is out.
        let Some(request) = state.ui.archive_prompt.enqueue(request) else {
            return;
        };

        // The tab can move between posting and delivery (#1942 review P2). **Asking is allowed only
        // if the failed tab itself is still the active one of its pane** — `navigate_to_path` moves
        // the pane's active tab, so if it has switched, a different tab would be sent to the
        // archive. If it cannot be asked, fall to the same way of showing the failure as when
        // nothing was asked.
        match Self::active_tab_by_view_id(state, request.pane_idx, request.view_id) {
            TabLookup::Active(_) => {}
            TabLookup::Inactive(tab_idx) => {
                Self::report_listing_failure(
                    state,
                    window,
                    request.pane_idx,
                    tab_idx,
                    &request.requested_path,
                    request.error,
                );
                return;
            }
            // The tab itself was closed. There is nobody to show it to, so quietly drop it (and no
            // key is deposited — the user has not entered a single character yet).
            TabLookup::Gone => return,
        }

        // **If this is the failure of a listing that was already running when the key was
        // deposited, reopen without asking** (#1961). It merely did not arrive in time for the
        // answer of another pane that asked about the same archive first, and asking again would be
        // nothing but making the user enter the same key twice. The same discipline as the
        // extraction side's (`JobArchivePassword::password`) "do not ask while there is a key being
        // remembered" is applied to the listing side too.
        //
        // The reason the **custody value is not used** for the decision is as written in
        // [`ArchivePasswordRequest::predates_answer`] (PR#1971 review P1). The mark disappears once
        // used, so if the reopened one fails again — that is a job that ran with the new key — it
        // falls to the asking side this time.
        if request.predates_answer
            && state
                .services
                .archive_password
                .password_for_identity(&request.archive)
                .is_some()
        {
            let ArchivePasswordRequest {
                pane_idx,
                requested_path,
                ..
            } = request;
            NavigationController::navigate_to_path_as_fallback(
                state,
                window,
                pane_idx,
                requested_path,
                None,
            );
            return;
        }

        let ArchivePasswordRequest {
            archive,
            archive_name,
            retry,
            pane_idx,
            view_id,
            requested_path,
            error,
            ..
        } = request;
        // **Discard the key that did not work, then ask** (the discipline of #1397; it was #1961
        // that moved the place of discarding from posting time to here). Without discarding it, the
        // wrong key would stick to that archive and both the listing and the preview would keep
        // failing. A `retry` request that reaches here is the failure of a **listing that ran after
        // the deposit** (the ones that had been running from before are reopened above), so the
        // current custody is exactly that key that did not work.
        if retry {
            state.services.archive_password.set(&archive, None);
        }
        // From here on it **opens**. The note is made right before opening, and no mark is left at
        // the early returns above (if one were left, followers would keep waiting for a prompt that
        // was never asked).
        state.ui.archive_prompt.begin(&archive);
        let dialog_service = state.services.dialog_service.clone();

        // --- 2. During the modal loop: zero borrow of `WindowState` ---
        // Passing null for h_font makes the dialog side create the default font (Body 14px).
        let prompt = if retry {
            crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Retry
        } else {
            crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Required
        };
        let password = dialog_service.show_archive_password_dialog(
            window,
            &archive_name,
            prompt,
            windows::Win32::Graphics::Gdi::HFONT(std::ptr::null_mut()),
        );

        // --- 3. After closing: re-fetch, then carry on ---
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        // Take over the followers for the same archive that arrived while it was open (#1961).
        // **This is the only place that takes them out**, and whichever outcome follows below, the
        // same answer is handed out.
        let waiting = state.ui.archive_prompt.finish(&archive);
        // The modal loop also delivers `AppMessage`s, so look it up again here too.
        let lookup = Self::active_tab_by_view_id(state, pane_idx, view_id);
        let Some(password) = password else {
            if let TabLookup::Active(tab_idx) | TabLookup::Inactive(tab_idx) = lookup {
                Self::report_listing_failure(
                    state,
                    window,
                    pane_idx,
                    tab_idx,
                    &requested_path,
                    error,
                );
            }
            for follower in waiting {
                Self::settle_waiting(state, window, follower, false);
            }
            // **An abort is also a settling** (PR#1971 review P1). If it is not handed on to the
            // listings of the same archive that are still running, a failure that arrives late
            // raises the same question again, and the notification happens twice.
            Self::mark_settled_for(state, &archive, PromptOutcome::Declined);
            return;
        };
        // **The key is deposited.** Even if the reopen is not possible, it works as it is when the
        // user returns to that tab or through other entry points (preview, content search) (see
        // "Deposit before knowing whether the key works" in `begin_password_prompt`).
        state
            .services
            .archive_password
            .set(&archive, Some(password));
        // **Note the listings that were running at the moment of the deposit** (PR#1971 review P1).
        // They ran to the end with the key from before the deposit, so even if a failure arrives
        // late, no one asks again. The note is made **before** the reopen is submitted — a job
        // submitted again runs with the new key, so if it fails there is nothing to do but really
        // ask.
        Self::mark_settled_for(state, &archive, PromptOutcome::Answered);
        if matches!(lookup, TabLookup::Active(_)) {
            NavigationController::navigate_to_path_as_fallback(
                state,
                window,
                pane_idx,
                requested_path,
                None,
            );
        }
        for follower in waiting {
            Self::settle_waiting(state, window, follower, true);
        }
    }

    /// Marks that an explicit command (#2177) has begun asking for the key of `archive`.
    ///
    /// It goes into the **same ledger** (`ArchivePromptState`) as the prompt that comes from a
    /// listing failure ([`Self::open_archive_password`]) so that, even if a listing of the same
    /// archive fails and arrives while it is open, a second prompt is not opened and is queued as a
    /// follower instead (the same shape as #1961). It is closed by
    /// [`Self::settle_explicit_prompt`], and **the two must always be called as a pair** — if left
    /// open, failures of that archive would be queued as followers forever and never handed out.
    pub(crate) fn begin_explicit_prompt(
        state: &mut WindowState,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
    ) {
        state.ui.archive_prompt.begin(archive);
    }

    /// The key input of an explicit command (#2177) has settled — does **the same cleanup** as the
    /// prompt that comes from a listing failure.
    ///
    /// 1. Close the ledger and take over the followers for the same archive that arrived while it
    ///    was open.
    /// 2. Hand the outcome on to **the listings that were running at the moment of settling**
    ///    ([`Self::mark_settled_for`]). If a key was entered, those listings merely ran to the end
    ///    with the key from before the deposit, so even if a failure arrives they reopen with the
    ///    current custody without asking again. If it was aborted, they only display, without
    ///    asking again.
    /// 3. Handle the followers according to the answer ([`Self::settle_waiting`]).
    ///
    /// The order of the calls is **after the key is deposited** (when `answered`). If called
    /// earlier, the followers' reopen would run without a key.
    pub(crate) fn settle_explicit_prompt(
        state: &mut WindowState,
        window: HWND,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
        answered: bool,
    ) {
        let waiting = state.ui.archive_prompt.finish(archive);
        let outcome = if answered {
            PromptOutcome::Answered
        } else {
            PromptOutcome::Declined
        };
        Self::mark_settled_for(state, archive, outcome);
        for follower in waiting {
            Self::settle_waiting(state, window, follower, answered);
        }
    }

    /// Hands the settling of the prompt for `archive` on to **the listings that are still running
    /// now** (PR#1971 review P1).
    ///
    /// It is called from only the 2 places where it settles (a key was entered / aborted). **Call
    /// it in both** — if the call is forgotten on the abort side, a failure that arrives late
    /// raises the same question again. The settling of an explicit command (#2177) comes here via
    /// [`Self::settle_explicit_prompt`].
    fn mark_settled_for(
        state: &mut WindowState,
        archive: &crate::domain::archive_identity::ArchiveIdentity,
        outcome: PromptOutcome,
    ) {
        let in_flight: Vec<crate::application::job_manager::JobId> = state
            .ui
            .pane_manager
            .panes
            .iter()
            .flat_map(|pane| pane.tabs.iter())
            .filter_map(|tab| tab.in_flight_listing)
            .collect();
        state
            .ui
            .archive_prompt
            .mark_settled(archive, &in_flight, outcome);
    }

    /// Handles one follower that was waiting for the prompt whose answer has come out (#1961).
    ///
    /// The way of showing is matched to the one that asked — reopen if a key was entered, and if
    /// aborted fall to the same failure display as [`Self::report_listing_failure`]. The lookup of
    /// the tab is the same too, and if it is not active it is not reopened (`navigate_to_path`
    /// moves the active tab).
    ///
    /// # Only the one that asked notifies
    ///
    /// A follower raises **only the list's placeholder**. It is the same failure of the same
    /// archive, so there is no point in showing as many message boxes as there are panes, and 2
    /// were measured to appear (#1961).
    fn settle_waiting(
        state: &mut WindowState,
        window: HWND,
        request: ArchivePasswordRequest,
        answered: bool,
    ) {
        use crate::presentation::windows::window_state::NavigationController;

        let ArchivePasswordRequest {
            pane_idx,
            view_id,
            requested_path,
            error,
            ..
        } = request;
        let tab_idx = match Self::active_tab_by_view_id(state, pane_idx, view_id) {
            TabLookup::Active(tab_idx) => {
                if answered {
                    NavigationController::navigate_to_path_as_fallback(
                        state,
                        window,
                        pane_idx,
                        requested_path,
                        None,
                    );
                    return;
                }
                tab_idx
            }
            TabLookup::Inactive(tab_idx) => tab_idx,
            // The tab itself was closed. There is nobody to show it to.
            TabLookup::Gone => return,
        };
        Self::report_listing_failure_with(
            state,
            window,
            pane_idx,
            tab_idx,
            &requested_path,
            error,
            FailureNotice::PlaceholderOnly,
        );
    }

    /// Looks up the tab of `view_id` again (#1942 review P2).
    ///
    /// An index after crossing a modal cannot be trusted — if the tab was closed it **points to a
    /// different tab or is out of range**. After looking it up again by ID, it also returns whether
    /// it is the active one of that pane.
    fn active_tab_by_view_id(
        state: &WindowState,
        pane_idx: usize,
        view_id: crate::application::roles_updater::ViewId,
    ) -> TabLookup {
        let Some(pane) = state.ui.pane_manager.panes.get(pane_idx) else {
            return TabLookup::Gone;
        };
        let Some(tab_idx) = pane.tabs.iter().position(|tab| tab.view_id == view_id) else {
            return TabLookup::Gone;
        };
        if pane.active_tab_index() == tab_idx {
            TabLookup::Active(tab_idx)
        } else {
            TabLookup::Inactive(tab_idx)
        }
    }

    /// Shows a listing failure on screen (#552 / #897 / #1310).
    ///
    /// This is the failure branch of [`Self::handle_list_dir_complete`] itself. When asking for an
    /// archive's key was aborted it also falls here ([`Self::open_archive_password`]), so **it
    /// looks the same whether it was asked or not**.
    fn report_listing_failure(
        state: &mut WindowState,
        window: HWND,
        pane_idx: usize,
        tab_idx: usize,
        requested_path: &VirtualPath,
        e: AppError,
    ) {
        Self::report_listing_failure_with(
            state,
            window,
            pane_idx,
            tab_idx,
            requested_path,
            e,
            FailureNotice::Notify,
        );
    }

    /// The body of [`Self::report_listing_failure`]. Lets the caller choose only whether to notify
    /// (#1961. When several panes hold the same failure, only one notifies).
    fn report_listing_failure_with(
        state: &mut WindowState,
        window: HWND,
        pane_idx: usize,
        tab_idx: usize,
        requested_path: &VirtualPath,
        e: AppError,
        notice: FailureNotice,
    ) {
        // If the listing failure comes from "the displayed local folder itself having vanished",
        // fall back to the nearest ancestor without showing an error dialog (#552). For example the
        // case of trying to move to an already deleted parent with BackSpace. Otherwise (the
        // display source is alive and the cause is permissions, the network, etc.) show the error
        // as before.
        // However, it is not called for an unreachable failure (#1376). It applies
        // `GetFileAttributesW` to the displayed path on the UI thread, so even if the probe fails
        // fast the SMB negative cache stays cold, and the UI stops here for about 21 seconds the
        // first time. Unreachable is not grounds for "vanished" either.
        let displayed_is_network = state
            .ui
            .pane_manager
            .panes
            .get(pane_idx)
            .and_then(|p| {
                p.active_tab()
                    .navigator
                    .get_current_path()
                    .as_physical_path()
            })
            .is_some_and(|p| crate::infrastructure::network_path::is_network_path(p));
        if !skips_self_deletion_probe(&e, displayed_is_network)
            && DirWatcherController::handle_self_deletion(state, window, pane_idx)
        {
            return;
        }
        // #897: So as not to stay stuck on "Loading…", pass the fact of the failure and its cause to
        // the view. But show it only **when the failed listing was for the path displayed by that
        // tab** (right after opening in a new tab, or when a re-listing of the displayed folder
        // fails). When it failed while trying to move to a different place, the navigator is not
        // committed and the displayed list is alive, and layering an error on it would mislead the
        // user into thinking "the folder I can see is broken". It is a mix-up that does real harm,
        // so a path match is made the condition. Identification is done with the canonical URL, the
        // same as the config layer (a direct comparison of `VirtualPath` misses on things like
        // drive-relative notation, #958).
        // This is the merge point of the failure branch, and **it is also called after crossing a
        // modal** (the key prompt of #1942). The caller passes the index looked up again by
        // `view_id`, but no shape that crashes by indexing out of range is left — if there is
        // nobody to show it to, drop it.
        if state
            .ui
            .pane_manager
            .panes
            .get(pane_idx)
            .and_then(|pane| pane.tabs.get(tab_idx))
            .is_none()
        {
            return;
        }
        let displays_failed_path = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
            .navigator
            .get_current_path()
            .to_canonical_url()
            == requested_path.to_canonical_url();

        // For an FS with no watching (cloud, connection), when the listing of the displayed folder
        // itself failed with "definitely missing" (#1310). It moves to an ancestor like the local
        // route above, but the ancestor search is a round trip to the service, so the whole
        // decision is sent to the background (it does not ride on `handle_self_deletion`, which can
        // settle on the spot). A network outage or expired authentication falls to `Unknown` and
        // does not come here, so it becomes an error as before.
        //
        // **The error notification is suppressed only when the check could be started.** If it
        // could not be started (already checking, root view, etc.) and we stay silent, the failure
        // appears nowhere and the list stays stuck on "Loading…".
        let probing_self_deletion = displays_failed_path
            && crate::presentation::utils::presence_from_app_error(&e).is_missing()
            && DirWatcherController::begin_existence_probe(state, window, pane_idx);

        let tab = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx];
        let placeholder = if displays_failed_path {
            // Pass the key and arguments, not a resolved string (#1652). The placeholder is read on
            // every repaint, so resolving it here would not follow a language switch.
            ViewPlaceholder::Error {
                key: e.message_key(),
                args: e.message_args(),
            }
        } else {
            // The move failed. The display stays on the original folder, so return to its settled
            // state.
            placeholder_for_displayed(tab)
        };
        if let Some(lv) = &tab.list_view {
            lv.set_placeholder(placeholder);
        }
        // Even while a self-deletion check is in progress, **leave the placeholder raised** (only
        // the notification is suppressed). If it were swapped for "Loading…", then when the check
        // turned out alive or undecidable — for example when the listing got 404 but the `get_item`
        // right after succeeded — it would end up spinning forever. If it moves to an ancestor,
        // that listing dismisses it, so it appears only for a moment.
        if probing_self_deletion {
            return;
        }
        // If another party already notified about the same failure, finish with only the display
        // here (#1961).
        if matches!(notice, FailureNotice::PlaceholderOnly) {
            return;
        }
        let title = crate::fl!("error-title-default");
        crate::presentation::error_notification::ErrorPresenter::post_notify(window, &title, &e);
    }

    /// Receives `AppMessage::ListDirComplete` and reflects the listing result in the target tab.
    ///
    /// Identifies the tab with `Tab.in_flight_listing == Some(job_id)` among all panes/tabs, and if
    /// there is no match discards it as a stale result (tab already deleted, overwritten by another
    /// job, notification after cancellation). Only on success is the Navigator's state committed,
    /// and if it is the active tab the ListView is redrawn.
    pub fn handle_list_dir_complete(
        state: &mut WindowState,
        window: HWND,
        completion: crate::application::job_manager::ListDirCompletion,
    ) {
        let crate::application::job_manager::ListDirCompletion {
            job_id,
            path: requested_path,
            result,
            ..
        } = completion;

        // Scan all panes/tabs and identify the tab with in_flight_listing == Some(job_id).
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.in_flight_listing == Some(job_id))
                    .map(|ti| (pi, ti))
            });
        let Some((pane_idx, tab_idx)) = target else {
            return;
        };

        // Whether the navigator was already committed by the first streaming batch (#557).
        // `streaming_listing` is raised only when the first batch was drawn in the active visible
        // tab, so if it is raised `begin_navigation` has also been executed. Capture it before
        // clearing.
        let early_committed =
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].streaming_listing == Some(job_id);

        // Clear in_flight, then proceed to result processing. The tracking of progressive display
        // also ends here (on success apply_items_to_pane rebuilds the final model with all items,
        // #533).
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].in_flight_listing = None;
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].streaming_listing = None;
        // Stop the tab's spinner (#679). The listing ends here regardless of success, failure or
        // cancellation.
        state.ui.pane_manager.panes[pane_idx].sync_tab_loading();

        // #1049: Only the selection restore hint tied to this job is valid. One from another job
        // (e.g. a transition to a different folder right after a refresh was submitted) is dropped
        // here so that `apply_items_to_pane` does not wrongly restore it at the destination.
        {
            let tab = &mut state.ui.pane_manager.panes[pane_idx].tabs[tab_idx];
            if !matches!(&tab.pending_selection, Some(p) if p.job == job_id) {
                tab.pending_selection = None;
            }
            // The cross-boundary landing point (#1408) is dropped by the same rule. If the
            // navigation that was thrown fails, it never reaches `apply_items_to_pane` and only the
            // landing point remains, and **the next listing of that tab** eats it and the cursor
            // jumps to the file at the end. Hijacking (the re-listing derived from watching the old
            // folder settles first) can be prevented by the same check too.
            if !matches!(&tab.pending_advance_landing, Some(p) if p.job == job_id) {
                tab.pending_advance_landing = None;
            }
            // The fallback mark of the drive memory (#1350) is dropped by the same rule. If the
            // completion of another job (e.g. another transition was submitted to this tab earlier)
            // is not the tied job, it is dropped as stale.
            if !matches!(&tab.pending_drive_fallback, Some(p) if p.job == job_id) {
                tab.pending_drive_fallback = None;
            }
        }

        // If the listing **did not succeed** (failure, cancellation, key inquiry), the
        // cross-boundary landing point (#1408) is consumed and dropped here. On success
        // `apply_items_to_pane` eats it, but on failure nobody eats it and it remains — if it
        // remains, `SlideshowController::advance_in_progress` keeps seeing this mark and, with the
        // display still showing as running, discards every tick forever (PR#2077 review P2). For a
        // slideshow's boundary crossing, the run itself is also stopped (silent, since the error is
        // shown by `report_listing_failure` below. Leaving it to the next tick would repeat the
        // same failure on the same neighbor). A landing point that remains at this point passed the
        // check above = it is only this job's. What is stopped is **only the run that threw that
        // landing** (`stop_run`). After the user stops and restarts, the failed listing of the
        // previous run can arrive, and stopping without checking the run would take the current run
        // along with it.
        if result.is_err()
            && let Some(landing) = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .pending_advance_landing
                .take()
            && let AdvanceOrigin::Slideshow(run) = landing.origin
        {
            SlideshowController::stop_run(state, run, StopReason::Silent);
        }

        let prepared = match result {
            Ok(p) => p,
            Err(AppError::OperationCancelled) => {
                // The fallback mark of the drive memory (#1350) is not used on cancellation but
                // simply dropped (not handed on to the next job. The check block above drops only
                // other jobs' marks, so this job's own is dropped explicitly here).
                state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].pending_drive_fallback = None;
                return;
            }
            Err(e) => {
                // Drive memory (#1350): if the remembered destination is **definitely missing**
                // (`PathNotFound`), delete the memory and fall back to the root. Decide this before
                // the password prompt (#1397).
                //
                // Fall back only when it is "definitely missing". If it fell back on a disconnected
                // NAS, a transient permission error, etc., the root's listing would make the user
                // wait for a timeout once more (at worst 47 seconds x 2), and a transient outage
                // would even lose the memory. For those, drop the mark and proceed to the ordinary
                // error notification below, keeping the memory.
                //
                // However, for `PermissionDenied` **only the memory is deleted** (no fallback, the
                // ordinary error notification). If a remembered destination that has become
                // permanently inaccessible through an ACL change were kept, entering from the drive
                // bar, cycling or a card would fail there every time, with no way out except from
                // another drive. What is lost by deleting it is only "the next entry becomes the
                // root", which is lighter than keeping a memory of a place that cannot be entered.
                if let Some(fallback) = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                    .pending_drive_fallback
                    .take()
                    && fallback.job == job_id
                {
                    let missing =
                        crate::presentation::utils::presence_from_app_error(&e).is_missing();
                    let denied = matches!(e.root_cause(), AppError::PermissionDenied(_));
                    // Delete only if the record is **still the value used for this entry**. If,
                    // during the listing, another tab moved to a different place on the same drive
                    // and updated the record, that is a new valid record and is kept (the
                    // comparison and the deletion are done inside the lock of
                    // `forget_drive_dir_if`).
                    if missing || denied {
                        state
                            .services
                            .history_manager
                            .forget_drive_dir_if(fallback.drive, &fallback.remembered);
                    }
                    let tab = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx];
                    let active_tab_idx = state.ui.pane_manager.panes[pane_idx].active_tab_index();
                    // `navigate_to_path_as_fallback` works only on the active tab (it is
                    // `pane.active_tab_mut()` that calls `prepare_set_path`). A failure in a hidden
                    // tab cannot be sent down this path, so it proceeds to the ordinary error
                    // notification below.
                    //
                    // It does not fall back while locked (#1395) either. A tab that was locked
                    // during the listing is still at its original place (the remembered destination
                    // is before the commit), so there is no reason to move it past the lock —
                    // `navigate_to_path_as_fallback` does not look at the lock.
                    if missing && tab_idx == active_tab_idx && !tab.attrs.locked {
                        use crate::presentation::windows::window_state::NavigationController;
                        NavigationController::navigate_to_path_as_fallback(
                            state,
                            window,
                            pane_idx,
                            fallback.root,
                            Some(String::new()),
                        );
                        return;
                    }
                }
                // An attempt was made to open an encrypted archive without a key (or with a wrong
                // key) (#1397). **This is the only merge point where the result of what the user
                // tried to open arrives**, so raise the prompt and reopen. The reason the provider
                // side does not ask is this route; if it asked there, a modal would pop out even
                // from the scan of the preview or content search.
                //
                // The decision is made through [`AppError::root_cause`] (#1802). A tab inside an
                // archive that was open at the previous exit can be restored without its FS being
                // resolved — a nested inner archive needs the outer key, so at the time of
                // `resolve` it becomes `ArchivePasswordRequired`, and that arrives wrapped in a
                // stand-in (`UnresolvedFileSystem`). If checked while still wrapped, **it ends with
                // an error without asking for the key**.
                //
                // The prompt is **posted** (#1942). This is a context holding `&mut WindowState`,
                // and running a modal loop would make re-entry overlap that borrow. So that what is
                // seen does not change if it is aborted, `e` is put on the post and returned from
                // the delivery target to [`Self::report_listing_failure`] below.
                let e = if matches!(
                    e.root_cause(),
                    AppError::ArchivePasswordRequired(_) | AppError::ArchivePasswordIncorrect(_)
                ) {
                    match Self::begin_password_prompt(
                        state,
                        window,
                        job_id,
                        pane_idx,
                        tab_idx,
                        &requested_path,
                        e,
                    ) {
                        Ok(()) => return,
                        Err(e) => e,
                    }
                } else {
                    e
                };
                // If the following of continuous path sync (#1432) failed with "there is no
                // corresponding folder on the opposite side", it is not reported as an error (it
                // would appear on every move of the source side). The display is returned to the
                // original place and, with the sync kept, only the fact that it did not follow is
                // conveyed by a toast. Failures other than "missing", such as permissions or a
                // network outage, need the user to fix them, so they are reported as before.
                //
                // If the transition of an inter-pane command (sync, swap, open in the other)
                // failed, the reference point is taken again from the actual locations of both
                // panes so that the place that was not reached is not used as the reference (the
                // way of reporting stays that of an ordinary failure).
                use crate::presentation::windows::window_state::tab::NavSyncJobOrigin;
                let mark = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                    .nav_sync_job
                    .take_if(|mark| mark.job == job_id)
                    .map(|mark| mark.origin);
                if mark == Some(NavSyncJobOrigin::PaneCommand) {
                    use crate::presentation::windows::window_state::NavigationController;
                    NavigationController::rebase_nav_sync_to_current(state);
                }
                if mark == Some(NavSyncJobOrigin::Follow)
                    && crate::presentation::utils::presence_from_app_error(&e).is_missing()
                {
                    Self::report_listing_failure_with(
                        state,
                        window,
                        pane_idx,
                        tab_idx,
                        &requested_path,
                        e,
                        FailureNotice::PlaceholderOnly,
                    );
                    if let Some(toast) = &mut state.ui.toast_manager {
                        toast.show(
                            crate::presentation::components::toast_notification::ToastOptions::warning(
                                crate::fl!("toast-nav-sync-missing"),
                            ),
                        );
                    }
                    return;
                }
                Self::report_listing_failure(state, window, pane_idx, tab_idx, &requested_path, e);
                return;
            }
        };

        // State commit (current_fs / current_path / history) and post-success processing.
        let target_name = prepared.target_name.clone();
        let target_path = prepared.target_path.clone();
        let kind = prepared.kind;
        // The mark of a background tab's first listing (`Tab::deferred_settle`, #2054) is dropped
        // **here, where the listing succeeded**. If it were dropped at the time the request could
        // be built (`refresh_listing_request`), then after `list_directory` itself fails (NAS
        // outage, permission error) and exits to the `Err` arm above, the re-listing would be
        // `Replace` and would never pass the history registration limited to `Push | Settle`
        // (PR#2058 review P2). The kind does not matter — if this tab has ever settled a listing,
        // it is not "never listed yet". Note it before dropping: the completion of a deferred first
        // listing (tab restore, tab set, a background tab shown for the first time) is not counted
        // in the drive memory (#1350) (see the record below).
        let deferred_first_listing =
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].deferred_settle;
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].deferred_settle = false;
        // The `--new-window` argument mark (#3153) belongs to the same first listing: once a
        // listing has landed, the tab's location is settled and later listings ask nothing.
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].file_opens_parent = false;
        // Between the worker sorting and the result reaching here, natural order (#1357) may have
        // been switched in the settings dialog. `None` (a fixed-layout synthetic listing) is not in
        // name order to begin with, so it is not touched.
        let stale_sort_mode = prepared.sorted_natural.is_some_and(|sorted_with| {
            sorted_with != crate::application::name_sort::natural_sort_enabled()
        });
        let mut items = if early_committed {
            // `begin_navigation` was already done by the first streaming batch. The navigator state
            // is already settled with the final path, so it is not committed again (to avoid a
            // double push into the history, #557), and only the full items for the final sort are
            // taken out.
            prepared.items
        } else {
            // #3411: The move is committed here, before anything reads the remembered view.
            forget_search_view_on_move(
                &mut state.ui.pane_manager.panes[pane_idx].tabs[tab_idx],
                prepared.kind,
            );
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .commit_navigation(prepared)
        };
        // If items sorted in the old mode were handed to the model as they are, the model would be
        // inconsistent — order in the old mode, collation keys in the new mode — and the premise of
        // the binary search of differential insertion (`order` is sorted by the current comparison
        // function) would break. Re-sort here, **before branching on whether the tab is visible**
        // (an inactive tab does not go through `apply_items_to_pane` and goes straight to
        // `build_list_model`, and `build_list_model` does not re-sort if the saved sort is the
        // default Name ascending).
        if stale_sort_mode {
            crate::application::item_model::sort_in_display_order(&mut items);
        }
        let items = items;

        // The registration of the visited location (address history, jump list, SharePoint) is done
        // here **regardless of whether the tab is visible** (PR#2058 review). The key point is to
        // place it before the hidden-tab branch below — if the user switches to another tab before
        // completion from a background tab that submitted a Settle, the completion reaches the
        // hidden tab and returns in that branch. The mark (`deferred_settle`) has been dropped
        // above, so if it is not registered there it is never registered.
        Self::register_visited_location(state, pane_idx, tab_idx, kind);

        // Continuous path sync (#1432). Here, where the location is settled, is the merge point of
        // the completion of all navigation, so the following of the opposite pane is started from
        // here (whether to make it the origin is decided by the callee). It is not started at the
        // time of the early commit (`early_committed`) — if the listing fails afterward, a
        // divergence remains where the source side stayed advanced while only the opposite side
        // moved.
        {
            use crate::presentation::windows::window_state::NavigationController;
            NavigationController::follow_nav_sync(state, window, pane_idx, tab_idx, job_id, kind);
        }

        // Drive memory (#1350). It succeeded, so this job's fallback mark is no longer used (the
        // remembered destination was reached, so there is no need to return to `root`).
        state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].pending_drive_fallback = None;
        // The record is made **even when the setting is off** — it is cheap, and can be used right
        // away when the setting is turned back on later. It is not recorded on a re-listing of the
        // same path (`Replace`): what we want to remember is "the place reached by entering that
        // drive", and there is no point in overwriting it continually with a re-listing that merely
        // stays where it already is. A tab switch (the re-listing of `refresh_pane`) falls under
        // this too, so a tab that was only switched to and looked at is not counted as "last
        // visited". The deferred first listing when a background tab is shown **for the first
        // time** (`Settle` of `deferred_settle`) is likewise only switching and looking, so it is
        // not counted — if it were, an asymmetry would arise in which only the first switch of the
        // same tab overwrites the memory.
        if kind != crate::application::navigator::NavKind::Replace && !deferred_first_listing {
            use crate::presentation::windows::window_state::NavigationController;
            let current_path = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .get_current_path();
            if let Some(c) = NavigationController::drive_memory_key(current_path) {
                let recorded = current_path.address_bar_path();
                let _ = state.services.history_manager.record_drive_dir(c, recorded);
            }
        }

        let active_tab_idx = state.ui.pane_manager.panes[pane_idx].active_tab_index();
        let is_active_tab_in_pane = tab_idx == active_tab_idx;
        let is_active_pane = state.ui.pane_manager.active_pane_index() == pane_idx;

        // #1405: For a listing that arrived at a different place (with neither a `target_name` nor a
        // cross-boundary landing point), look up the cursor position remembered for that place.
        // **The case of showing a background tab for the first time (`Settle` of
        // `deferred_first_listing`) is also included** — `kind != Replace` lets `Settle` through
        // too, so there is no need to treat it specially here. A tab restored at startup in the
        // background reaches this only because it carries the mark (#3054); unmarked, its first
        // listing was a `Replace` and landed on `..`. When there is a
        // landing point (#1408), the destination is decided by the file at the end, so the memory
        // is not looked at.
        //
        // **An empty `target_name` (`Some("")`) looks up the memory as "not named".** The routes
        // that open a folder in the list (Enter / double-click), go to the root with `\`, or open a
        // cloud item pass `Some(String::new())` under the existing convention "select the first".
        // If this were counted as "named", the memory would never take effect in the most commonly
        // used way of entering (found in in-app verification). A `target_name` that names a name
        // (such as the source folder name of "go up") takes priority over the memory as before.
        let unnamed_target = target_name.as_deref().is_none_or(str::is_empty);
        //
        // A launch argument naming a file that was redirected to its parent (#3147) carries the
        // file's path. It goes through the same restore hint, which matches the path first and
        // the name second (`find_row`), so a second item of the same display name in the folder
        // (MEGA) is not focused instead. It is this navigation's own destination, so it takes
        // the place of the memory.
        let remembered = if let Some(path) = target_path {
            Some(SelectionRestore {
                path: Some(path),
                name: target_name.clone(),
                ..SelectionRestore::default()
            })
        } else if kind != crate::application::navigator::NavKind::Replace
            && unnamed_target
            && state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .pending_advance_landing
                .is_none()
        {
            use crate::presentation::windows::window_state::NavigationController;
            let current_path = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .get_current_path()
                .clone();
            // A deferred first listing also looks under the spelling it was requested with
            // (#3054). The tab's path came from the config, where it was saved as the tab showed
            // it — and a tab that was never settled (the active tab listed at startup, a tab opened
            // from argv) shows the spelling as given, 8.3 short names included. A `Settle` corrects
            // the spelling before listing (`canonical_physical`), so the memory saved under the
            // short name is only found under the requested path. The case alone does not need
            // this (`location_match_key` folds it).
            NavigationController::remembered_selection(state, &current_path).or_else(|| {
                deferred_first_listing
                    .then(|| NavigationController::remembered_selection(state, &requested_path))
                    .flatten()
            })
        } else {
            None
        };

        if !is_active_tab_in_pane {
            // #1049: There is no UI to restore into (a hidden tab), so the hint is dropped unused. If
            // it were left, the cursor would jump to an old position when the tab is switched to
            // and re-listed later.
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].pending_selection = None;
            // **The cross-boundary landing point (#1408), on the contrary, is used even in a hidden
            // tab.** `pending_selection` is dropped because it is "a restore hint for when the user
            // comes back later", and if another re-listing intervenes while hidden it would point
            // to an old position. The landing point is **this navigation's own destination**, so if
            // it were dropped here the cursor would stay at the default (mostly `..`), and the user
            // coming back to the tab would see the parent-directory item instead of the first file
            // of the neighboring folder. Moreover, the entrance of `handle_list_dir_complete` drops
            // it at the next listing as a job mismatch, so **it never lands again**.
            let landing = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .pending_advance_landing
                .take()
                .filter(|pending| pending.job == job_id)
                .map(|pending| pending.landing);
            // Inactive tab: update only the hidden ListView's model (single source #625). items is
            // already sorted on the worker side (list_for_request), so no re-sort is needed (#540
            // Phase 2b). The consistency of index access and the premise of differential insertion
            // (sorted in display order) are kept as they are (#538).
            // #478: Resolve the saved sort, then borrow the tab (both are immutable borrows of state
            // and can coexist).
            let current_path = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                .navigator
                .get_current_path()
                .clone();
            // #3411: The view remembered for a search wins over the config.
            let search_memory =
                state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].search_view_for(&current_path);
            let saved_sort =
                DirectoryListingController::resolve_saved_sort(state, &current_path, search_memory);
            let saved_group = DirectoryListingController::resolve_saved_group_role(
                state,
                &current_path,
                search_memory,
            );
            // #3411: The layout (mode, columns, widths, icon size) is resolved the same way, so a
            // new search landing in a hidden tab does not keep the layout of the previous one.
            let (target_mode, target_columns, saved_widths, target_icon_size) =
                RolesController::resolve_view_layout(state, Some(&current_path), search_memory);
            let decorators = RowDecorators::collect(state);
            // #1771: The color table of the row icons. Apply it in a hidden tab too — no
            // re-listing runs when the user switches back, so if it is not applied here they remain
            // plain, uncolored tag icons.
            let tag_state = state.ui.tags.clone();
            // #1415: The persistent cache. Restore it right after set_model in a hidden tab too (the
            // same reason as the active side).
            let folder_size_cache = state.services.folder_size_cache.clone();
            // #2327: Start the background staleness check in a hidden tab too (the same as the
            // active side).
            let mut cached_size_hits = Vec::new();
            // The hidden tab's model is also replaced, so discard the in-flight metadata scan
            // (#1385).
            MetadataSortController::cancel_for_tab(state, pane_idx, tab_idx);
            let tab = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx];
            if let Some(lv) = &tab.list_view {
                // For search results (`search://`), enable the "Location" column (#653).
                // commit_navigation is done and the navigator points to the final path.
                // #897: Align the state in an inactive tab too (so that when the tab is switched to
                // later, an empty folder does not look like a blank with no explanation).
                lv.set_placeholder(placeholder_for_listing(&items, &current_path));
                let model = DirectoryListingController::build_list_model(
                    items,
                    &current_path,
                    saved_sort,
                    saved_group,
                    decorators,
                );
                lv.set_model(model);
                RolesController::apply_view_layout(
                    lv.as_ref(),
                    target_mode,
                    target_columns,
                    &saved_widths,
                    target_icon_size,
                );
                // #1415: Restore the values in the persistent cache to the folder rows (stale
                // display).
                if let Some(cache) = folder_size_cache.as_ref() {
                    cached_size_hits = super::FolderSizeController::apply_cached_sizes(
                        lv.as_ref(),
                        &current_path,
                        cache,
                    );
                }
                // Reflect the cross-boundary landing point in the hidden tab's model too (#1408).
                // Place it **after** `set_model` has collapsed the selection.
                if let Some(landing) = landing {
                    let strategy = match landing {
                        AdvanceLanding::FirstFile => SelectionStrategy::FirstFile,
                        AdvanceLanding::LastFile => SelectionStrategy::LastFile,
                    };
                    let index = strategy.resolve_in_view(lv.as_ref());
                    lv.set_selected_item(index);
                    lv.ensure_visible(index);
                } else if let Some(remembered) = &remembered {
                    // #1405: Apply the cursor memory only when there is no landing point. After
                    // `set_model`, at the same position as the landing point (the scroll position
                    // is restored before the cursor, the same order as #1407).
                    if let Some(offset) = remembered.scroll_offset {
                        lv.set_scroll_offset(offset);
                    }
                    let strategy = SelectionStrategy::Restore(remembered.clone());
                    let index = strategy.resolve_in_view(lv.as_ref());
                    lv.set_selected_item(index);
                    lv.ensure_visible(index);
                }
                // A section-heading listing (cloud #656 / tags #1318) puts SVGs into the row icons.
                DirectoryListingController::apply_section_listing_icons(tab, &tag_state);
            }
            super::FolderSizeController::begin_stale_check(
                state,
                pane_idx,
                tab_idx,
                cached_size_hits,
            );
            // In a hidden tab too, if the saved sort specification is metadata, read the unscanned
            // part beforehand (#1385).
            MetadataSortController::ensure_metadata_scan(state, pane_idx, tab_idx);
            return;
        }

        // Drawing + UI state update. items was sorted on the worker side (list_for_request), and if
        // the mode had gone stale it was re-sorted just before here, so it is `presorted` either
        // way. `remembered` (#1405) takes effect only when there is no `pending_selection` (the
        // priority order of [`apply_items_to_pane_with_memory`]).
        let _ = DirectoryListingController::apply_items_to_pane_with_memory(
            state,
            pane_idx,
            items,
            // When the memory was found, do not pass the empty `target_name` (select the first) —
            // if passed, `SelectionStrategy::Index(0)` wins before the memory.
            if remembered.is_some() {
                None
            } else {
                target_name.as_deref()
            },
            true,
            remembered,
        );

        use crate::application::navigator::NavKind;

        // If this is the active pane, notify all Panels of the URL change. By the diff check, tree
        // sync and the like run only when the path changed (Push/Back/Forward), and are skipped on
        // a same-path re-listing (Replace) (equivalent to the old `kind != Replace` guard).
        if is_active_pane {
            PanelHost::url_changed(state, window);
        }
        // Re-attach the watcher to the displayed folder of the pane (active tab) whose navigation
        // completed (#536). With two panes, the folder of each is watched even when the
        // navigation is on the inactive side. On a same-path re-listing (Replace),
        // `reattach_watcher` is a no-op.
        DirWatcherController::reattach_watcher(state, window, pane_idx);
        // While listing (in-flight), `apply_fs_events` skips applying diffs and leaves the events
        // in the watcher buffer. Reflect the pending ones against the authoritative model after
        // completion (#533 / PR #556 re-review P2). On a same-folder refresh, this prevents missing
        // changes made after the scan (deletion of an already listed item, etc.). On a transition
        // to a different folder, the preceding `reattach_watcher` has replaced the watcher itself,
        // the old folder's events have already been discarded, and here it only drains the empty
        // events of the new watcher.
        DirWatcherController::apply_fs_events(state, window, pane_idx);
        // When the re-listing (Replace) of an FS with no watching (cloud, connection) finishes,
        // check in the background whether the displayed folder itself still exists (#1310). The
        // completion of a file operation (`refresh_ui_after_op`) and F5 pass through here.
        //
        // **The success of a re-listing is not proof that "the folder is alive".** Google Drive's
        // listing is the query `'{id}' in parents`, so even for a vanished parent ID it returns 200
        // + an empty list, and a deleted folder lingers as an "empty folder". The decision needs
        // the fetch of the item's own metadata.
        //
        // It is started after the listing completes because, until `in_flight_listing` is cleared,
        // it would be rejected by the in-flight guard of `apply_fallback` (PR #555 P1). It is not
        // started on ordinary navigation (Push/Back/Forward), so the round trips increase only on a
        // re-listing.
        if kind == NavKind::Replace {
            DirWatcherController::begin_existence_probe(state, window, pane_idx);
        }
        // Adjust focus only when the path moved (Push/Back/Forward).
        //
        // `Settle` (a new tab #2013, the first listing of a background tab #2054) is not included.
        // For both, focus is already decided at the time of opening / activation — in particular
        // the activation of a background tab goes through `TabFocus::KeepUnlessHidden` (the merge
        // of #1712, the drag dwell of #1498), which protects "keeping the hand on the address field
        // or the tree". Pulling it to the list here would break that at the moment the listing
        // completes. As with `Replace`, each route of tab switching is built on the premise that
        // "focus is not placed on completion either" (`tab_ops::close_tabs` /
        // `PaneLifecycleController::close_tab`).
        if is_active_pane
            && matches!(
                kind,
                NavKind::Push | NavKind::Back | NavKind::Forward | NavKind::Jump(_)
            )
        {
            // For navigation that came from a tree operation (the tree had focus just before),
            // leave the focus on the tree so that the up/down cursor movement can continue.
            // Otherwise (double-click in the list, address bar, Back/Forward, etc.) go to the list
            // as before.
            let keep_tree_focus = state.ui.layout_state.last_focused_pane
                == crate::presentation::windows::window_state::FocusedPane::TreeView
                && state.ui.layout_state.show_tree_view
                && state.ui.tree_view_state.view.is_some();
            if keep_tree_focus {
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.set_focus();
                }
            } else {
                // If the destination is `home://`, the list is hidden. The decision of where to go
                // is left to `focus_content_view` (focus is not given to a hidden view, #681).
                super::LayoutController::focus_content_view(state, pane_idx);
            }
        }

        // **Last**, once the list has settled, start edit-in-place for the newly created item
        // (#884). Before this point, the `apply_fs_events` right after (the deferred application of
        // the creation event) would touch the model with a diff and close the edit.
        FileOperationController::try_begin_pending_inline_rename(state, pane_idx);
    }

    /// Registers the location whose listing was settled as a "visited location" — the address
    /// bar's history pull-down, the taskbar jump list (#799), and SharePoint bookmarks.
    ///
    /// Only `Push` (new navigation) and `Settle` (the first listing of a new tab / background tab,
    /// #2013 / #2054) are registered. Back/Forward are already in the history, and Replace is a
    /// re-listing of the same path.
    ///
    /// **It registers even if the tab is hidden** (PR#2058 review). All the registration targets
    /// are state of the whole window and have nothing to do with which tab is visible. If the tab
    /// is switched before the listing completes, the job survives and the completion reaches the
    /// hidden tab, so registering only the visible tab would drop "a place where the user switched
    /// away early" from the history. **The path is taken from `tabs[tab_idx]`** — with
    /// `active_tab()`, the completion of a hidden tab would register the location of a different
    /// tab.
    fn register_visited_location(
        state: &mut WindowState,
        pane_idx: usize,
        tab_idx: usize,
        kind: crate::application::navigator::NavKind,
    ) {
        use crate::application::navigator::NavKind;
        use crate::presentation::windows::window_state::tree_controller::TreeController;

        if !matches!(kind, NavKind::Push | NavKind::Settle) {
            return;
        }
        let (canonical, display, current_path) = {
            let nav = &state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].navigator;
            let p = nav.get_current_path();
            // History display name: Home / sections (#656) use a fixed localized name.
            (
                p.to_canonical_url(),
                crate::presentation::utils::display_path(p),
                p.clone(),
            )
        };
        let _ = state
            .services
            .history_manager
            .add_history(canonical.clone());
        if let Some(ab) = &state.ui.ui_components.address_bar {
            ab.add_history_display(&display, &canonical);
        }
        // Reflect it in the taskbar jump list "Recent" (#799). A move that does not change the head
        // of the history falls to the diff check inside, so it is fine to call this every time.
        crate::presentation::windows::window_state::JumpListController::refresh(state);
        // On successful SharePoint navigation: add to the bookmarks and persist, and add the site
        // to the tree.
        if let VirtualPath::SharePoint { url } = &current_path {
            let url_str = url.clone();
            let already = state
                .services
                .registered_folder_manager
                .get()
                .iter()
                .any(|f| f.path == url_str);
            if !already {
                state
                    .services
                    .registered_folder_manager
                    .add(url_str.clone());
                if let Some(repo) = &state.services.config_repository {
                    let mut config = repo.load();
                    config.registered_folders =
                        Some(state.services.registered_folder_manager.to_vec());
                    let _ = repo.save(&config);
                }
                TreeController::add_sharepoint_site_to_tree(state, &url_str);
                crate::presentation::windows::window_state::FolderBarController::notify_changed();
            }
        }
    }

    /// Receives `AppMessage::ListDirPartial` and progressively displays a batch from the middle of
    /// the listing scan (#533).
    ///
    /// Matches the target tab by `job_id` (the same logic as complete), and draws only when that
    /// tab is the **active visible tab** (invisible tabs are reflected all at once on completion).
    /// The first batch replaces the model with a new arrival-order model (clearing the old folder
    /// display), and afterwards batches are appended to the end. The settling (final sort,
    /// history, watching, focus) is done on the `handle_list_dir_complete` side.
    pub fn handle_list_dir_partial(
        state: &mut WindowState,
        partial: crate::application::job_manager::ListDirPartial,
    ) {
        let crate::application::job_manager::ListDirPartial {
            job_id, items, nav, ..
        } = partial;

        // Identify the tab with in_flight_listing == job_id. Stale / canceled ones are discarded.
        let target = state
            .ui
            .pane_manager
            .panes
            .iter()
            .enumerate()
            .find_map(|(pi, pane)| {
                pane.tabs
                    .iter()
                    .position(|t| t.in_flight_listing == Some(job_id))
                    .map(|ti| (pi, ti))
            });
        let Some((pane_idx, tab_idx)) = target else {
            return;
        };

        // Draw progressively only for the active visible tab (a background tab is reflected in the
        // model all at once on completion).
        if tab_idx != state.ui.pane_manager.panes[pane_idx].active_tab_index() {
            return;
        }

        let is_first =
            state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].streaming_listing != Some(job_id);

        // #478/#535/#836: Before creating the new model in the first batch, resolve the saved sort,
        // display mode, visible columns and column widths of the destination folder (done with an
        // immutable borrow of state before the pane is mutably borrowed). The final path prefers
        // nav (NavCommit); the refresh kinds (nav=None) use the current path. Later batches only
        // append and do not create a model, so it is not needed for them. If the display mode,
        // visible columns and column widths were not applied in the first batch, moving between
        // folders with different settings would keep showing the old folder's configuration until
        // the listing completes (apply_items_to_pane→seed) (#535/#836 review). With cloud or very
        // many items the old configuration would remain for a long time until the whole listing
        // completes, so it is aligned in the first batch.
        let (saved_sort, saved_group, target_mode, target_columns, saved_widths) = if is_first {
            let path_for_sort = match nav.as_ref() {
                Some(commit) => commit.path.clone(),
                None => state.ui.pane_manager.panes[pane_idx].tabs[tab_idx]
                    .navigator
                    .get_current_path()
                    .clone(),
            };
            // #3411: A committed move elsewhere forgets the remembered view first, so that a Push
            // to the same search URL starts from the defaults in this batch too.
            if let Some(commit) = nav.as_ref() {
                forget_search_view_on_move(
                    &mut state.ui.pane_manager.panes[pane_idx].tabs[tab_idx],
                    commit.kind,
                );
            }
            // #3411: The view remembered for a search wins over the config.
            let search_memory =
                state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].search_view_for(&path_for_sort);
            let sort = DirectoryListingController::resolve_saved_sort(
                state,
                &path_for_sort,
                search_memory,
            );
            // #880: The group reference is also applied from the first batch. If we waited until
            // completion, the rows would be arranged without groups only during the listing, and at
            // the moment of completion all rows would appear to be rearranged.
            let group = DirectoryListingController::resolve_saved_group_role(
                state,
                &path_for_sort,
                search_memory,
            );
            // If nothing is saved, the default = details (List). For search:// the resolve side
            // always returns None = details.
            let mode = DirectoryListingController::resolve_saved_view_mode(
                state,
                &path_for_sort,
                search_memory,
            )
            .unwrap_or(crate::presentation::itemviews::item_list_view::ViewMode::List);
            // If nothing is saved, the default = all columns (#836).
            let columns = DirectoryListingController::resolve_saved_visible_columns(
                state,
                &path_for_sort,
                search_memory,
            );
            // #834: The saved column widths are also applied in the first batch, so drawing starts
            // with the correct column widths without waiting for the listing to complete.
            let widths = DirectoryListingController::resolve_saved_column_widths(
                state,
                &path_for_sort,
                search_memory,
            );
            (sort, group, Some(mode), Some(columns), widths)
        } else {
            (None, None, None, None, None)
        };

        // #887: Take out the row decorators (cut dimming #872 / extension colors #865) before the
        // pane is mutably borrowed.
        let decorators = RowDecorators::collect(state);
        let pane = &mut state.ui.pane_manager.panes[pane_idx];
        let tab = &mut pane.tabs[tab_idx];
        let Some(lv) = tab.list_view.as_ref() else {
            return;
        };

        // #1049: The first batch's `set_model` collapses the selection to the first row. If the row
        // to be restored is already contained in this batch, take it back on the spot so that the
        // cursor's round trip is not shown. This is a partial listing in arrival order, so
        // **restoring by index would point to a different item** (it is not used). If the path /
        // name has not appeared yet, stay silent and settle it in the final model at completion
        // (`apply_items_to_pane`).
        let restore = if is_first {
            tab.pending_selection
                .as_ref()
                .filter(|p| p.job == job_id)
                .map(|p| p.restore.clone())
        } else {
            None
        };

        // The display position where the rows appended in a later batch start to line up (#1121).
        // `None` for the first batch.
        let mut appended_from: Option<usize> = None;
        // The resolve roles required by the visible columns settled in the first batch (#1105 /
        // #1373). Noted here to reflect them in the `roles_updater` gate after the borrow of `lv` is
        // released. `None` (unchanged) for later batches.
        let mut column_roles: Option<Vec<crate::application::roles_updater::RoleKind>> = None;

        if is_first {
            // First batch: clear the old folder display and start drawing with a new arrival-order
            // model (single source #625: the only holder of the list is the model). For search
            // results (`search://`), enable the "Location" column (#653). The final path is taken
            // from NavCommit because it is before begin_navigation (the navigator still points to
            // the origin, #557). The refresh kinds with no nav fall back to the current path.
            let model = match nav.as_ref() {
                Some(commit) => DirectoryListingController::build_list_model(
                    items,
                    &commit.path,
                    saved_sort,
                    saved_group,
                    decorators,
                ),
                None => DirectoryListingController::build_list_model(
                    items,
                    tab.navigator.get_current_path(),
                    saved_sort,
                    saved_group,
                    decorators,
                ),
            };
            // #897: Dismiss "Loading…" at the point the first batch arrives (the Issue's "limited to
            // the period before the first batch arrives"). The listing is still in progress here,
            // so do not go as far as saying "empty" and stay silent, leaving the settling of 0
            // items to completion (`apply_items_to_pane`).
            lv.set_placeholder(ViewPlaceholder::None);
            // The model is replaced with the first batch's, so discard the metadata scan (#1385)
            // for the old model. Later batches do not start a scan (#533: do not apply values to a
            // model in the middle of a listing).
            MetadataSortController::cancel_slot(
                &mut tab.metadata_scan,
                state.services.job_manager.as_ref(),
            );
            // The pattern marks waiting for the scan (#2578) are not thrown away. For a re-listing
            // of the same folder they are hit by the scan at listing completion, and for a
            // different place `ensure_metadata_scan` and the application drop them by checking the
            // location.
            lv.set_model(model);
            // #535: Apply the saved display mode of the destination folder in the first batch
            // (details ⇄ grid). This starts drawing with the correct geometry without waiting for
            // the listing to complete. The gate is matched to this mode below.
            if let Some(mode) = target_mode {
                lv.set_view_mode(mode);
            }
            // #836: Apply the saved visible columns of the destination folder in the first batch
            // (reflected in the column configuration only in details mode). This starts drawing
            // with the correct column configuration without waiting for the listing to complete,
            // even when moving to a folder with different settings.
            if let Some(columns) = target_columns {
                lv.set_visible_columns(Some(columns));
            }
            // #1105 / #1373: Decide the roles to put on the resolve gate from the settled display
            // mode and visible columns. Read the effective set after normalization from the view
            // (the saved value is before Name is made mandatory and before the default fallback).
            if let Some(mode) = target_mode {
                column_roles = Some(
                    crate::presentation::windows::window_state::roles_controller::column_roles_wanted(
                        mode,
                        &lv.visible_columns(),
                    ),
                );
            }
            // #834: Apply the saved column widths in the first batch (after the visible columns are
            // settled and after set_view_mode; effective only for List). None is treated as an
            // empty map and returns every column to the hard-coded default.
            lv.apply_saved_column_widths(
                saved_widths
                    .as_ref()
                    .unwrap_or(&std::collections::BTreeMap::new()),
            );
            // Restore the selection after the display mode and column configuration are settled
            // (the row height for `ensure_visible` is then settled). The search is done in the
            // display order after the model is applied (the saved sort is applied to the first
            // batch too).
            //
            // `ensure_visible` does not notify the parent of a visible-range change (#1116), so
            // submitting for rows that appear after scrolling is handled by the role-resolve seed
            // below (#1121). The seed reads `viewport_range()` after this point, so there is no
            // need to call it explicitly here.
            if let Some(index) = restore
                .as_ref()
                .and_then(|r| find_row(lv.as_ref(), r.path.as_deref(), r.name.as_deref()))
            {
                lv.set_selected_item(index);
                lv.ensure_visible(index);
            }
            tab.streaming_listing = Some(job_id);
            // The arrival of the first batch is taken as confirmation that the listing succeeded,
            // and the navigator state (current_path / FS / history) is settled to the destination
            // (#557). This makes "current directory based" operations such as create new and paste
            // target the displayed folder without waiting for the listing to complete. The final
            // path was normalized before the listing, so it has the same value as commit_navigation
            // at completion and does not push twice.
            if let Some(commit) = nav {
                tab.navigator.begin_navigation(commit);
            }
        } else {
            // Later batch: append to the end (model only, #625). To register the appended part with
            // the role-resolve layer, note the count before appending = the display position where
            // the new rows start to line up (#1121).
            appended_from = Some(lv.get_item_count().max(0) as usize);
            lv.append_streaming_batch(items);
        }

        // The model was replaced / grew by streaming, so advance the generation (#540 route B P1).
        // This lets an async sort started during the partial listing be detected as stale at
        // completion, preventing the wrong application of an order that lacks the batches that
        // arrived after the snapshot (dropping of later rows). The first batch also discards the
        // old folder's in-flight sort.
        tab.bump_sort_generation();
        if is_first {
            tab.in_flight_sort = None;
        }

        // #535: Update the thumbnail generation gate to match the display mode applied in the first
        // batch (mutably borrow roles_updater after releasing the mutable borrow of tab). ON only
        // for Grid folders. This prevents the old folder's gate from remaining and unnecessary
        // thumbnail submissions from continuing for a details folder.
        if let Some(mode) = target_mode {
            let view_id = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].view_id;
            let want_thumbnails =
                mode == crate::presentation::itemviews::item_list_view::ViewMode::Grid;
            state
                .ui
                .roles_updater
                .set_thumbnails_enabled(view_id, want_thumbnails);
        }
        // #1105 / #1373: Likewise, update the resolve gate for the visible columns in the first batch.
        // Without this, the old folder's gate would remain until the listing completes
        // (`apply_items_to_pane`→seed), and even in a folder that does not show the target column
        // the shell property store would keep being opened for every visible item (in the opposite
        // direction, in a folder that shows the column the cells would stay empty until the listing
        // completes).
        if let Some(roles) = column_roles {
            let view_id = state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].view_id;
            state.ui.roles_updater.set_column_roles(view_id, roles);
        }

        // #1121: Align the role-resolve layer to the model now displayed. The first batch replaced the
        // model with the new folder's, so **re-seed** (`set_items` cancels the in-flight jobs of
        // the origin folder and clears `resolved`). Without this, until the listing completes a
        // resolve job would run against the origin's items every time the visible range changes,
        // and since `view_id` is tab-specific and unchanged, the old folder's icons would land on
        // unrelated rows of the new model whose stable IDs match (and a stable ID that had been
        // resolved in the old folder would be regarded as "resolved" and remain a provisional icon
        // at the destination). Later batches register only the appended part. Submitting **after**
        // the thumbnail gate is updated means the kinds that match the display mode settled in the
        // first batch (Icon only / Icon+Thumbnail) are submitted.
        if is_first {
            RolesController::seed_role_items_for_pane(state, pane_idx);
        } else if let Some(from) = appended_from {
            RolesController::append_role_items_for_pane(state, pane_idx, from);
        }

        if is_first {
            // The first streaming batch does not go through apply_items_to_pane, so the temporary
            // mode handling is also explicitly passed here (#644). If the origin list moved to a
            // different directory, dismiss it and sync the address bar to the new path, and for a
            // refresh of the same directory re-apply the match term. Which pane's rebuild it is is
            // decided by the controller from the origin (#2216), so it is called for a background
            // pane too.
            crate::presentation::windows::window_state::OmnibarController::on_model_rebuilt(
                state,
                windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                pane_idx,
            );
        }
        if pane_idx == state.ui.pane_manager.active_pane_index() {
            if is_first {
                // Sync the address bar display, committed early, to the destination (force=true
                // reliably updates it even while typing, #557. It does not disturb the active
                // display in a background pane). If a temporary mode remains,
                // `allows_path_refresh` stops the match term from being overwritten.
                StatusUiController::refresh_address_drive_bar(state, true);
                // By the first batch the list has been replaced with the destination's. Make the
                // preview follow here too (#1569). If left only to completion
                // (`apply_items_to_pane`), in a folder with a long listing **the origin's file
                // would remain the whole time**, body and details included. If the target changes
                // with the final selection restore, it is shown again there, and if it does not
                // change it is rejected.
                super::PreviewController::update_for_selection(state, pane_idx);
            }
            StatusUiController::update_status_bar(state);
        }
    }
}

#[derive(Debug)]
enum SelectionStrategy {
    Name(String),
    Index(i32),
    /// Cross-boundary landing (#1408): the **first file** row in display order.
    FirstFile,
    /// Cross-boundary landing (#1408): the **last file** row in display order.
    LastFile,
    /// Restore the cursor with the hint taken from the display before the re-listing (#1049).
    Restore(SelectionRestore),
}

impl SelectionStrategy {
    /// Decides the row to select in **the display order after the model is applied**.
    ///
    /// The key point is to take the material for the decision from the view. The saved sort (#478)
    /// is applied to the model by `build_list_model`, so deciding the index by the listing side's
    /// `items` (Name ascending) would point to a different row in a folder sorted by Size / date or
    /// in descending order (PR #1053 review P2).
    fn resolve_in_view(
        &self,
        lv: &dyn crate::presentation::components::specs::ListViewOperation,
    ) -> i32 {
        let count = lv.get_item_count();
        if count <= 0 {
            return 0;
        }
        let len = count as usize;
        match self {
            SelectionStrategy::Name(name) => {
                find_row(lv, None, Some(name)).unwrap_or(0) // Default to 0 if not found
            }
            SelectionStrategy::Index(idx) => clamp_index(*idx, len),
            // Cross-boundary landing (#1408). Look for **the end of the files, not the end of the
            // rows** — if it fell to `Index(0)`, the cursor would sit on `..`, and although it was
            // sent to the neighboring folder the preview would become folder information. It falls
            // to 0 only when it lands in a folder with no files at all (that is `..` or a folder
            // row, and pressing advance once more moves on to the next neighbor).
            SelectionStrategy::FirstFile | SelectionStrategy::LastFile => {
                let want_last = matches!(self, SelectionStrategy::LastFile);
                let mut found: Option<i32> = None;
                lv.for_each_item(&mut |index, _stable_id, item| {
                    if item.file_type.is_dir() {
                        return;
                    }
                    if found.is_none() || want_last {
                        found = Some(index as i32);
                    }
                });
                found.unwrap_or(0)
            }
            // The real path is the first candidate, then the name (#1049). If it can be found by
            // path, it is not mixed up even when files of the same name from different folders line
            // up in search results (`search://`). The name is needed for following **after a
            // rename** (the old path disappears on rename). If neither is found it falls to the
            // position: when it vanished by deletion, that index points to the **next row** that
            // moved up, and if the last one vanished it is clamped to the previous row (following
            // Explorer. The same feel as the differential-application route `apply_diff`).
            SelectionStrategy::Restore(restore) => {
                find_row(lv, restore.path.as_deref(), restore.name.as_deref())
                    .unwrap_or_else(|| restore.index.map_or(0, |idx| clamp_index(idx, len)))
            }
        }
    }
}

/// Finds, in one pass, the row in the display-order list that matches `path` (preferred) or `name`.
///
/// The list can be huge, so it is not scanned twice, once for the path and once for the name. If a
/// row matching `path` is found it is returned, and otherwise the first row matching `name` is
/// returned.
fn find_row(
    lv: &dyn crate::presentation::components::specs::ListViewOperation,
    path: Option<&std::path::Path>,
    name: Option<&str>,
) -> Option<i32> {
    if path.is_none() && name.is_none() {
        return None;
    }
    let mut by_path: Option<i32> = None;
    let mut by_name: Option<i32> = None;
    lv.for_each_item(&mut |index, _stable_id, item| {
        if by_path.is_none() && path.is_some_and(|p| item.path == p) {
            by_path = Some(index as i32);
        }
        if by_name.is_none() && name.is_some_and(|n| item.name == n) {
            by_name = Some(index as i32);
        }
    });
    by_path.or(by_name)
}

/// Fits `index` into `[0, len - 1]`. `len == 0` returns 0.
///
/// If the upper bound is written plainly as `len as i32 - 1`, then `len == 0` becomes
/// `clamp(0, -1)` and **panics** (`min > max`). The caller [`SelectionStrategy::determine_index`]
/// rejects an empty list first, so it is not reached at present, but the upper-bound calculation
/// is saturated here so as not to depend on that premise.
fn clamp_index(index: i32, len: usize) -> i32 {
    index.clamp(0, len.saturating_sub(1) as i32)
}

/// Forgets the view remembered for a search (#3411) once a move elsewhere is **committed**.
///
/// It is done where the listing lands (the first streaming batch or the completion), not when the
/// navigation is requested: a navigation that fails or is cancelled leaves the tab on the search
/// with its changed view still displayed, and forgetting early would let the next sort fall back
/// to the defaults. A same-path re-listing (`Replace`: sort, refresh, automatic updates) keeps it.
fn forget_search_view_on_move(
    tab: &mut super::tab::Tab,
    kind: crate::application::navigator::NavKind,
) {
    if kind != crate::application::navigator::NavKind::Replace {
        tab.search_view = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::{JobId, ListDirCompletion, ListDirPartial};
    use crate::application::navigator::{NavKind, PreparedListing};
    use crate::presentation::windows::window_state::pane_test_support::{
        FixedConfigStore, ViewportHandle, attach_mock_list_view, attach_mock_list_view_observed,
        attach_mock_list_view_with_viewport, attach_mock_list_view_with_viewport_and_stable_base,
        create_test_state, create_test_state_with_fs, enable_role_resolve_jobs,
        icon_role_submitted, mk_item, nav_commit, seed_list_with_viewport,
        sync_status_role_submitted,
    };
    use crate::presentation::windows::window_state::tab::PendingAdvanceLanding;
    use crate::tests::modal_pump::with_modal_pump;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use windows::Win32::Foundation::HWND;

    /// Only a Physical network path has its synchronous listing deferred at startup.
    #[test]
    fn startup_defers_network_listing() {
        let d = |s: &str| {
            DirectoryListingController::defers_initial_listing(&VirtualPath::Physical(
                PathBuf::from(s),
            ))
        };
        assert!(d(r"\\srv\share"));
        assert!(d(r"\\srv\share\sub"));
        assert!(!d(r"C:\x"));
        assert!(!d("drives://"));
        assert!(!d("cloud://"));
    }

    #[test]
    fn unreachable_skips_self_deletion_probe() {
        let unreachable = AppError::NetworkUnreachable { server: "s".into() };
        assert!(skips_self_deletion_probe(&unreachable, true));
        assert!(skips_self_deletion_probe(
            &AppError::Unresolved(Arc::new(AppError::NetworkUnreachable {
                server: "s".into()
            })),
            true
        ));
        assert!(!skips_self_deletion_probe(
            &AppError::Io(std::io::Error::other("x")),
            true
        ));
        // If the displayed folder is local, the check is fast, so it is not skipped (a failed
        // move out of a vanished local folder must not lose the fallback to an ancestor).
        assert!(!skips_self_deletion_probe(&unreachable, false));
    }

    /// Builds a listing of only `..` (ParentDir), the equivalent of an empty folder on the local
    /// FS.
    fn parent_dir_item() -> FileItem {
        FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\"),
            crate::domain::file_system::FileType::ParentDir,
            0,
            None,
            0,
        )
    }

    fn folder_item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\{name}")),
            crate::domain::file_system::FileType::Directory,
            0,
            None,
            0,
        )
    }

    /// Builds a listing with `landing` deposited for a cross-boundary landing (#1408) and returns
    /// the row the cursor landed on.
    ///
    /// `target_name` can be passed too — because a test that passes only one of them cannot pin
    /// down the order in which **the landing wins over the name specification**.
    fn land_with_target(
        landing: AdvanceLanding,
        items: Vec<FileItem>,
        target_name: Option<&str>,
    ) -> (Option<i32>, Option<AdvanceLanding>) {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_advance_landing = Some(PendingAdvanceLanding {
            job: JobId::from_raw(1),
            landing,
            origin: AdvanceOrigin::User,
        });
        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, target_name, true)
            .expect("apply_items_to_pane should succeed");
        let focused = state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index());
        let left_over = state.ui.pane_manager.panes[0]
            .active_tab()
            .pending_advance_landing
            .map(|p| p.landing);
        (focused, left_over)
    }

    fn land_with(landing: AdvanceLanding, items: Vec<FileItem>) -> Option<i32> {
        land_with_target(landing, items, None).0
    }

    /// A landing after advancing to the neighboring folder is the **first file**, not the first row
    /// (#1408).
    ///
    /// If it fell back to `SelectionStrategy::Index(0)`, the cursor would sit on `..` and the
    /// preview would show folder information even though the user advanced. Folders lining up at
    /// the top (the display order `..` → directories → files) is normal, so what gets skipped is
    /// not only `..`.
    #[test]
    fn landing_on_the_first_file_skips_the_parent_entry_and_folders() {
        let landed = land_with(
            AdvanceLanding::FirstFile,
            vec![
                parent_dir_item(),     // 0: ..
                folder_item("sub"),    // 1: folder
                mk_item("first.txt"),  // 2: first file
                mk_item("second.txt"), // 3
            ],
        );
        assert_eq!(landed, Some(2));
    }

    /// A landing after going back to the previous folder is the **last file**. The row at the end
    /// is not necessarily a file.
    #[test]
    fn landing_on_the_last_file_takes_the_last_file_not_the_last_row() {
        let landed = land_with(
            AdvanceLanding::LastFile,
            vec![parent_dir_item(), mk_item("first.txt"), mk_item("last.txt")],
        );
        assert_eq!(landed, Some(2));
    }

    /// A landing **wins over** `target_name` (#1408).
    ///
    /// A test that passes only one of them does not catch a mutation that swaps the order of the
    /// branches. A cross-boundary navigation is thrown with `target_name: None`, so both are never
    /// set in real use, but it is this branch that decides the order, so that decision is pinned
    /// down here.
    #[test]
    fn the_landing_wins_over_the_target_name() {
        let (focused, _) = land_with_target(
            AdvanceLanding::FirstFile,
            vec![
                parent_dir_item(),
                mk_item("first.txt"),
                mk_item("named.txt"),
            ],
            Some("named.txt"),
        );
        assert_eq!(
            focused,
            Some(1),
            "should land on the first file, not the name specification"
        );
    }

    /// A landing is used up **only once** (#1408).
    ///
    /// A mutation that turns `take()` into `as_ref().copied()` means the next listing eats the
    /// landing that remained after consumption (left behind), but a test that only looks at the
    /// landing itself stays green.
    #[test]
    fn the_landing_is_consumed_once() {
        let (_, left_over) = land_with_target(
            AdvanceLanding::FirstFile,
            vec![parent_dir_item(), mk_item("first.txt")],
            None,
        );
        assert_eq!(left_over, None, "the used landing must not be left");
    }

    /// A cross-boundary landing point is valid **only for the listing job that carries it**
    /// (#1408; the same rule as `pending_selection` of #1049).
    ///
    /// Without tying it to the job, it breaks in two ways. A landing point that never reached
    /// `apply_items_to_pane` because the thrown navigation failed stays on the tab, and **the
    /// next listing of that tab** eats it, so the cursor jumps to the file at the end (left
    /// behind). Conversely, if a re-listing derived from watching the old folder is committed
    /// before the landing, that re-listing steals the landing point. Both are closed by "drop it
    /// on the completion of another job".
    #[test]
    fn a_landing_is_dropped_when_another_listing_completes_first() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let window = HWND(std::ptr::null_mut());

        // The boundary crossing deposited the landing point on the listing of job 5.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_advance_landing = Some(PendingAdvanceLanding {
            job: JobId::from_raw(5),
            landing: AdvanceLanding::FirstFile,
            origin: AdvanceOrigin::User,
        });

        // But another listing (job 6) is committed first.
        let other = JobId::from_raw(6);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(other);
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: other,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\elsewhere")),
                result: Err(AppError::OperationCancelled),
            },
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_none(),
            "the landing point must be dropped on the completion of another listing"
        );
    }

    /// Conversely, **on the completion of the job that carries it, the landing point survives and
    /// is used** (the drop above is not too broad).
    ///
    /// That it survived is seen from **whether the cursor landed on the landing point's row**.
    /// It used to be seen as "remains unconsumed" on a canceled finish, but a failed/canceled
    /// completion now drops the landing point (PR#2077 review P2; if it stayed, the slideshow's
    /// `advance_in_progress` would wait forever), so it was changed to see "it was eaten and took
    /// effect" on a successful completion. An implementation that widens the check and drops even
    /// its own job's landing point leaves the cursor on the default first row (`..`).
    #[test]
    fn a_landing_survives_the_completion_of_its_own_listing() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let mine = JobId::from_raw(5);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_advance_landing = Some(PendingAdvanceLanding {
            job: mine,
            landing: AdvanceLanding::FirstFile,
            origin: AdvanceOrigin::User,
        });
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(mine);

        let dest = VirtualPath::from_physical(PathBuf::from("C:\\mine"));
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: mine,
                pane_index: 0,
                path: dest.clone(),
                result: Ok(PreparedListing {
                    path: dest,
                    fs,
                    items: vec![
                        parent_dir_item(),
                        folder_item("sub"),
                        mk_item("first.txt"),
                        mk_item("second.txt"),
                    ],
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            selected(&state),
            Some(2),
            "the completion of its own listing must not drop the landing point; it must land on \
             the first file"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_none(),
            "the used landing point must not be left"
        );
    }

    /// Only when it arrives at a folder with no files at all does it fall to the first row
    /// (pressing advance from there moves on to the next neighbor). **It does not panic and does
    /// not return an out-of-range index.**
    #[test]
    fn landing_in_a_folder_without_files_falls_back_to_the_first_row() {
        let landed = land_with(
            AdvanceLanding::FirstFile,
            vec![parent_dir_item(), folder_item("only-a-folder")],
        );
        assert_eq!(landed, Some(0));
    }

    /// Zero items in the shell's "Network" give a discovery guide, not an empty folder (#1489).
    #[test]
    fn placeholder_for_listing_of_empty_network_explains_discovery() {
        let network =
            VirtualPath::Shell(crate::domain::virtual_path::NETWORK_SHELL_PARSING_NAME.to_string());
        assert_eq!(
            placeholder_for_listing(&[], &network),
            ViewPlaceholder::NoNetworkHosts
        );
        assert_eq!(
            placeholder_for_listing(&[folder_item("NAS")], &network),
            ViewPlaceholder::None
        );
        // Zero items in other shell folders (Recycle Bin) are an empty folder as before.
        let recycle =
            VirtualPath::Shell(crate::domain::virtual_path::RECYCLE_BIN_PARSING_NAME.to_string());
        assert_eq!(
            placeholder_for_listing(&[], &recycle),
            ViewPlaceholder::EmptyFolder
        );
    }

    /// Zero items at the root of a WPD device give a guide, while an empty folder under the
    /// storage stays "empty" (#2766).
    #[test]
    fn placeholder_for_listing_of_empty_device_root_explains_lock() {
        let root = VirtualPath::Wpd {
            device: "A208SH".to_string(),
            path: "/".to_string(),
        };
        assert_eq!(
            placeholder_for_listing(&[], &root),
            ViewPlaceholder::NoDeviceStorage
        );
        assert_eq!(
            placeholder_for_listing(&[folder_item("内部共有ストレージ")], &root),
            ViewPlaceholder::None
        );
        let nested = VirtualPath::Wpd {
            device: "A208SH".to_string(),
            path: "/内部共有ストレージ/DCIM".to_string(),
        };
        assert_eq!(
            placeholder_for_listing(&[], &nested),
            ViewPlaceholder::EmptyFolder
        );
    }

    /// The empty-folder check does not count `..`. If it were decided by `items.is_empty()`, an
    /// empty folder on the local FS that contains one `..` would be misjudged as "not empty".
    #[test]
    fn placeholder_for_listing_ignores_parent_dir() {
        let folder = VirtualPath::from_physical(PathBuf::from("C:\\empty"));
        assert_eq!(
            placeholder_for_listing(&[], &folder),
            ViewPlaceholder::EmptyFolder
        );
        assert_eq!(
            placeholder_for_listing(&[parent_dir_item()], &folder),
            ViewPlaceholder::EmptyFolder
        );
        assert_eq!(
            placeholder_for_listing(&[parent_dir_item(), mk_item("a.txt")], &folder),
            ViewPlaceholder::None
        );
    }

    /// Zero search results (`search://`) mean "no hits", not "empty folder".
    #[test]
    fn placeholder_for_listing_distinguishes_search() {
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        assert!(
            search.search_base().is_some(),
            "search:// must be constructed"
        );
        assert_eq!(
            placeholder_for_listing(&[], &search),
            ViewPlaceholder::NoSearchResults
        );
        // With hits, it stays silent as usual.
        assert_eq!(
            placeholder_for_listing(&[mk_item("report.txt")], &search),
            ViewPlaceholder::None
        );
    }

    /// The "Location" column (#653) **also appears in a search on a cloud base** (#1303).
    ///
    /// It used to need the real path of the search origin (`as_physical_path()`), so on a cloud
    /// base the whole column disappeared. The location is brought by the item, so whether to show
    /// the column is decided only by "is it a search result".
    #[test]
    fn location_column_is_enabled_for_cloud_search_bases_too() {
        let state = create_test_state();
        let cases = [
            "search://file:///C:/pics?q=report",
            "search://gdrive://root/workid:work?q=report",
            "search://https://www.dropbox.com/home/Work?q=report",
        ];
        for url in cases {
            let path = VirtualPath::from_string(url);
            assert!(
                path.search_base().is_some(),
                "search:// must be constructed: {url}"
            );
            let model = DirectoryListingController::build_list_model(
                vec![mk_item("report.txt")],
                &path,
                None,
                None,
                RowDecorators::collect(&state),
            );
            assert!(
                model.has_location(),
                "the Location column should be enabled: {url}"
            );
        }
        // It does not appear in an ordinary folder listing (i.e. it stays an automatic axis
        // limited to search results).
        let folder = VirtualPath::from_physical(PathBuf::from(r"C:\pics"));
        let model = DirectoryListingController::build_list_model(
            vec![mk_item("report.txt")],
            &folder,
            None,
            None,
            RowDecorators::collect(&state),
        );
        assert!(!model.has_location());
    }

    /// When a listing completes with zero items, the view must be told to show "This folder is
    /// empty".
    #[test]
    fn apply_items_to_pane_reports_empty_folder() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item()],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::EmptyFolder);
    }

    /// When there are items, the state that was up just before (loading, etc.) must reliably be
    /// cleared.
    #[test]
    fn apply_items_to_pane_clears_placeholder_when_items_arrive() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::None);
    }

    /// The arrival of the first streaming batch must clear "Loading…" (#897's condition of limiting
    /// it to #533's "first batch not yet arrived" period). The listing is still in progress, so it
    /// does not say "empty".
    #[test]
    fn handle_list_dir_partial_clears_loading_on_first_batch() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let fs = state.services.file_system.clone();

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }

        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("a.txt")],
                nav: Some(nav_commit("C:\\target", fs, NavKind::Push)),
            },
        );

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::None);
    }

    /// When the first synchronous listing at startup fails, it leaves a mark and hands over to the
    /// reopen after the HWND is established (#1956).
    ///
    /// Builds the state where the current location is "an archive that needed a key and could not
    /// be resolved", i.e. the stand-in FS. This route used to collapse the error into an empty
    /// list with `unwrap_or_default()`, and since `in_flight_listing` was not set either, it
    /// **never reached** the password prompt or the error notification.
    #[test]
    fn apply_initial_listing_marks_the_tab_when_the_listing_fails() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .navigator
            .set_current_fs_for_test(Arc::new(
                crate::infrastructure::unresolved_filesystem::UnresolvedFileSystem::new(
                    AppError::ArchivePasswordRequired("secret.7z".to_string()),
                ),
            ));

        DirectoryListingController::apply_initial_listing(&mut state, 0);

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .initial_listing_failed,
            "a failed first listing must leave a mark and must not commit an empty list as the \
             contents"
        );
        // The axis of #1956 is "what the user can see". If only the mark were checked, nobody
        // would inspect the state that keeps showing "This folder is empty" until the reopen
        // lands.
        assert_eq!(
            *placeholder.lock().unwrap(),
            ViewPlaceholder::Loading,
            "while waiting for the reopen it must be \"Loading\", not \"empty\""
        );
    }

    /// The synchronous listing at startup also goes through the listing filter (always-hide
    /// patterns, #1457).
    ///
    /// This route does not pass through `StreamingSink`, so unless it is dropped here, the
    /// restored folder's `Thumbs.db` is visible only right after startup.
    #[test]
    fn apply_initial_listing_applies_the_global_hide_patterns() {
        use crate::domain::config::{AppConfig, FilterConfig};
        let fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]));
        fs.set_directory_listing(
            PathBuf::from("C:\\"),
            vec![mk_item("keep.txt"), mk_item("Thumbs.db")],
        );
        let mut state = create_test_state_with_fs(fs);
        state.ui.global_hide =
            crate::presentation::windows::window_state::GlobalHideState::new(&AppConfig {
                filter: Some(FilterConfig {
                    clear_on_go_up: None,
                    hide_patterns: Some(vec!["thumbs.db".to_string()]),
                    held_scopes_operations: None,
                }),
                ..Default::default()
            });
        let (items, _placeholder) = attach_mock_list_view_observed(&mut state);

        DirectoryListingController::apply_initial_listing(&mut state, 0);

        let names: Vec<String> = items
            .lock()
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert!(names.contains(&"keep.txt".to_string()), "{names:?}");
        assert!(
            !names.contains(&"Thumbs.db".to_string()),
            "the always-hide patterns also take effect in the synchronous listing at startup: \
             {names:?}"
        );
    }

    /// A startup whose listing succeeded sets no mark, i.e. the reopen after the HWND is
    /// established does not run (#1956).
    #[test]
    fn apply_initial_listing_leaves_the_tab_unmarked_on_success() {
        let mut state =
            create_test_state_with_fs(Arc::new(crate::tests::mocks::MockFileSystem::new(vec![
                "C:\\",
            ])));
        let (items, placeholder) = attach_mock_list_view_observed(&mut state);

        DirectoryListingController::apply_initial_listing(&mut state, 0);

        assert!(
            !state.ui.pane_manager.panes[0]
                .active_tab()
                .initial_listing_failed
        );
        // `MockFileSystem` returns one `dummy.txt` for a folder that could be listed.
        assert!(
            items.lock().unwrap().iter().any(|i| i.name == "dummy.txt"),
            "a successful first listing is drawn as it is"
        );
        assert_eq!(
            *placeholder.lock().unwrap(),
            ViewPlaceholder::None,
            "a successful startup must not leave \"Loading\""
        );
    }

    /// When a listing that carries a cross-boundary landing (#1408) **fails**, the landing point
    /// is dropped, and for a slideshow (#2015) boundary crossing the run is stopped too.
    ///
    /// **It fails if the `result.is_err()` branch of `handle_list_dir_complete` is removed** — the
    /// landing point remains, and `advance_in_progress` keeps seeing it and keeps discarding every
    /// tick while the display stays as in a running state (PR#2077 review P2). A cancellation
    /// (`OperationCancelled`) takes the same route, so it is checked in the second half.
    #[test]
    fn a_failed_landing_listing_drops_the_marker_and_ends_the_slideshow() {
        use crate::presentation::windows::window_state::SlideshowRun;

        for err in [
            AppError::PermissionDenied("C:\\dest".to_string()),
            AppError::OperationCancelled,
        ] {
            let mut state = create_test_state();
            attach_mock_list_view(&mut state);
            let window = HWND(std::ptr::null_mut());
            let job = JobId::from_raw(9);
            let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
            let run = crate::presentation::windows::window_state::SlideshowRunId(1);
            state.ui.layout_state.slideshow = Some(SlideshowRun {
                id: run,
                view_id,
                interval_ms: 1000,
            });
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.in_flight_listing = Some(job);
                tab.pending_advance_landing = Some(PendingAdvanceLanding {
                    job,
                    landing: AdvanceLanding::FirstFile,
                    origin: AdvanceOrigin::Slideshow(run),
                });
            }

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: VirtualPath::from_physical(PathBuf::from("C:\\dest")),
                    result: Err(err),
                },
            );

            assert!(
                state.ui.pane_manager.panes[0]
                    .active_tab()
                    .pending_advance_landing
                    .is_none(),
                "the landing point of a failed listing must not remain"
            );
            assert!(
                state.ui.layout_state.slideshow.is_none(),
                "if the slideshow's boundary crossing could not land, the run must be stopped"
            );
        }
    }

    /// Even if the listing of a landing thrown by the **previous run** fails, the **current run**
    /// that was started again must not be stopped (only the landing point is dropped).
    ///
    /// The shape is "start A → stop A during the cross-boundary listing (the landing point
    /// remains) → start B → A's listing arrives as a failure". **It fails if the stop in
    /// `handle_list_dir_complete` is `stop` instead of `stop_run`** (the third round of the
    /// PR#2077 review P2).
    #[test]
    fn a_failed_landing_of_a_previous_run_does_not_end_the_current_run() {
        use crate::presentation::windows::window_state::SlideshowController;

        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        state.ui.layout_state.preview_visible = true;
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![mk_item("only.txt")],
            Some("only.txt"),
            true,
        )
        .expect("apply should succeed");

        // Start A and build the situation where A's tick crossed the boundary and threw a
        // navigation (waiting for the landing).
        SlideshowController::toggle(&mut state);
        let run_a = state.ui.layout_state.slideshow.as_ref().expect("A runs").id;
        let job = JobId::from_raw(11);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.pending_advance_landing = Some(PendingAdvanceLanding {
                job,
                landing: AdvanceLanding::FirstFile,
                origin: AdvanceOrigin::Slideshow(run_a),
            });
        }
        // The user stops A (the wait for the landing remains, as specified) and starts B right
        // away.
        SlideshowController::toggle(&mut state);
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_some(),
            "premise: the wait for the landing does not disappear on stop"
        );
        SlideshowController::toggle(&mut state);
        let run_b = state.ui.layout_state.slideshow.as_ref().expect("B runs").id;
        assert_ne!(run_a, run_b);

        // A's listing arrives as a failure.
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\dest")),
                result: Err(AppError::OperationCancelled),
            },
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_none(),
            "A's landing point must be dropped"
        );
        assert_eq!(
            state.ui.layout_state.slideshow.as_ref().map(|run| run.id),
            Some(run_b),
            "A's failure must not stop B"
        );
    }

    /// Even if the landing of the user's boundary crossing (`User`) fails, a running slideshow
    /// must not be dragged along (only the landing point is dropped).
    #[test]
    fn a_failed_manual_landing_does_not_end_a_running_slideshow() {
        use crate::presentation::windows::window_state::SlideshowRun;

        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let job = JobId::from_raw(10);
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.layout_state.slideshow = Some(SlideshowRun {
            id: crate::presentation::windows::window_state::SlideshowRunId(1),
            view_id,
            interval_ms: 1000,
        });
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.pending_advance_landing = Some(PendingAdvanceLanding {
                job,
                landing: AdvanceLanding::LastFile,
                origin: AdvanceOrigin::User,
            });
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\dest")),
                result: Err(AppError::OperationCancelled),
            },
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_advance_landing
                .is_none()
        );
        assert!(
            state.ui.layout_state.slideshow.is_some(),
            "the failure of a manual boundary crossing must not stop the slideshow"
        );
    }

    /// When the re-listing of the displayed folder itself fails, an error state with its cause
    /// must be passed to the view. The navigation itself is not committed, as before.
    #[test]
    fn handle_list_dir_complete_reports_error_cause_for_displayed_path() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }
        // Build the situation where the failed listing is that of "the folder currently
        // displayed".
        let displayed = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: displayed.clone(),
                result: Err(AppError::PermissionDenied("C:\\".to_string())),
            },
        );

        // It is in an error state with a cause (the wording is the key if i18n is uninitialized
        // and the translated text if initialized, but either way a non-empty cause is carried).
        match &*placeholder.lock().unwrap() {
            ViewPlaceholder::Error { key, args } => assert!(
                !key.is_empty() && !args.is_empty(),
                "an empty error cause cannot be told apart from \"Loading\""
            ),
            other => panic!("expected Error placeholder, got {other:?}"),
        }
        // On failure the navigation is not committed (as before).
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .navigator
                .get_current_path(),
            &displayed
        );
    }

    /// When it fails **while trying to move to another place**, no error is laid over the
    /// displayed folder. The navigator is not committed and the listing is intact as before, so
    /// showing an error there would give the false impression that "the visible folder is broken".
    /// At the same time "Loading…" is always cleared (if left, "Loading…" would never go away after
    /// a failed move while an empty folder is displayed).
    #[test]
    fn handle_list_dir_complete_restores_displayed_state_when_navigation_fails() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let window = HWND(std::ptr::null_mut());

        // The displayed folder is "only `..` = empty". From here, a move to another place fails.
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item()],
            None,
            true,
        )
        .expect("apply should succeed");
        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::EmptyFolder);

        let job = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }

        let elsewhere = VirtualPath::from_physical(PathBuf::from("C:\\denied"));
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: elsewhere.clone(),
                result: Err(AppError::PermissionDenied("C:\\denied".to_string())),
            },
        );

        // It is back to the committed state of the displayed folder (empty folder), not an error.
        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::EmptyFolder);
    }

    /// The completion notification of a cancellation (a new navigation crushed the old job) must
    /// not touch the placeholder. If it were cleared here, the late-arriving old notification
    /// would erase the "Loading…" that the later navigation put up.
    #[test]
    fn handle_list_dir_complete_leaves_placeholder_on_cancel() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        if let Some(lv) = &state.ui.pane_manager.panes[0].active_tab().list_view {
            lv.set_placeholder(ViewPlaceholder::Loading);
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\x")),
                result: Err(AppError::OperationCancelled),
            },
        );

        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::Loading);
    }

    // ─── Wiring of the self-deletion fallback for an FS without watching (#1310) ────────────
    //
    // The check and the ancestor search themselves are pinned down on the
    // `dir_watcher_controller` side. What is checked here is **whether the completion of a
    // listing is connected to that check** (the lesson of #708: a test of the implementation and a
    // test of the wiring are different things). If the condition that triggers it is wrong,
    // nothing happens on a real machine, or conversely every navigation adds a needless round trip
    // to the cloud.

    /// The folder on the side being deleted (`Google Drive/Folder1/Folder3`).
    const FOLDER3: &[(&str, &str)] = &[
        ("root", "Google Drive"),
        ("id1", "Folder1"),
        ("id3", "Folder3"),
    ];

    /// Even when a re-listing (Replace) **succeeds**, the displayed folder itself must be checked
    /// to still exist.
    ///
    /// Google Drive's listing is the query `'{id}' in parents`, so **even a vanished parent ID
    /// returns 200 + an empty list**. If only the success of the listing were looked at, a deleted
    /// folder would stay put as an "empty folder" (the very symptom on a real machine in Issue
    /// #1310).
    #[test]
    fn an_unwatched_pane_checks_itself_after_a_successful_refresh() {
        use crate::presentation::windows::window_state::pane_test_support::{
            gd_path, next_probe, probing_fs, show_gdrive_folder,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_mock_list_view(&mut state);
        let (probe, rx, _gate) = probing_fs(&["id3"]);
        let fs: Arc<dyn crate::domain::FileSystem> = probe;
        show_gdrive_folder(&mut state, FOLDER3, fs.clone());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: gd_path(FOLDER3),
                result: Ok(PreparedListing {
                    path: gd_path(FOLDER3),
                    fs,
                    items: vec![],
                    kind: NavKind::Replace,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            next_probe(&rx).path,
            PathBuf::from("id3"),
            "an empty listing coming back does not prove the folder exists, so the item itself is \
             checked"
        );
    }

    /// An ordinary navigation (Push) does not check. The place moved to is somewhere that has just
    /// been listed, so there is no reason to add a round trip (on a cloud, a round trip counts
    /// directly against the API quota).
    #[test]
    fn an_unwatched_pane_does_not_check_itself_on_ordinary_navigation() {
        use crate::presentation::windows::window_state::pane_test_support::{
            existence_probe_in_flight, gd_path, probing_fs, show_gdrive_folder,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        attach_mock_list_view(&mut state);
        // Hold the gate to keep the worker stopped. "No check has happened" cannot be seen from an
        // empty channel (it may simply not have arrived yet), so it is seen by the claim ticket.
        let (probe, _rx, gate) = probing_fs(&["id3"]);
        let held = gate.lock().unwrap();
        let fs: Arc<dyn crate::domain::FileSystem> = probe;
        show_gdrive_folder(&mut state, FOLDER3, fs.clone());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: gd_path(FOLDER3),
                result: Ok(PreparedListing {
                    path: gd_path(FOLDER3),
                    fs,
                    items: vec![],
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert!(
            !existence_probe_in_flight(&state, 0),
            "a round trip must not be added on every move"
        );
        drop(held);
    }

    // ── Retry when an encrypted archive could not be opened (#1397) ─────────────────────

    /// An `archive://` path pointing inside `C:\secret.7z`.
    fn encrypted_archive_path() -> VirtualPath {
        VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_physical(PathBuf::from(r"C:\secret.7z"))),
            internal_path: PathBuf::new(),
        }
    }

    /// When a listing fails, returns `(what was asked, the stored key, the error text shown)`.
    ///
    /// The errors are checked by **text, not by count**. When asking again succeeds, it reopens
    /// the same place, but the test state has no provider at all (`Vec::new()` in
    /// `pane_test_support`), so that reopen raises another error. Checking by count would count
    /// that and read as **it failed even though it asked again**. What is wanted is "the original
    /// failure is not reported as it is", so that is checked directly.
    fn complete_with(
        error: AppError,
        stored: Option<&str>,
    ) -> (
        Vec<(
            String,
            crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt,
        )>,
        Option<String>,
        Vec<String>,
    ) {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        if let Some(stored) = stored {
            state.services.archive_password.set(
                &crate::domain::archive_identity::ArchiveIdentity::physical(PathBuf::from(
                    r"C:\secret.7z",
                )),
                Some(stored.to_string()),
            );
        }

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // The key prompt is posted, so pump until it is delivered (#1942).
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(error),
                },
            )
        });

        let asked = dialogs.archive_password_calls.lock().unwrap().clone();
        let stored = state
            .services
            .archive_password
            .password_for(Path::new(r"C:\secret.7z"));
        let errors = dialogs
            .error_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, message)| message.clone())
            .collect();
        (asked, stored, errors)
    }

    /// **When opening an archive that needs a key fails, ask and reopen.**
    ///
    /// This is the only merge point where the result of what the user tried to open arrives. If it
    /// ended by showing an error, a 7z with encrypted headers would have **no way to be opened at
    /// all**.
    #[test]
    fn a_password_protected_archive_prompts_instead_of_alerting() {
        let original = AppError::ArchivePasswordRequired("secret.7z".to_string());
        let reported = crate::presentation::error_notification::ErrorPresenter::localize(&original);
        let (asked, stored, errors) = complete_with(original, None);

        assert_eq!(
            asked,
            vec![(
                "secret.7z".to_string(),
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Required
            )],
            "it was not asked with the archive name, as a first-time prompt"
        );
        assert_eq!(
            stored,
            Some("hunter2".to_string()),
            "the entered key is not stored (reopening would fail the same way)"
        );
        assert!(
            !errors.contains(&reported),
            "the original failure is reported as it is even though it could ask again: {errors:?}"
        );
    }

    /// **If it was wrong, drop the stored key and then ask as a "re-entry".**
    ///
    /// If it were not dropped, the wrong key would stay stuck to that archive and both the listing
    /// and the preview would keep failing.
    #[test]
    fn an_incorrect_password_is_dropped_before_asking_again() {
        let original = AppError::ArchivePasswordIncorrect("secret.7z".to_string());
        let reported = crate::presentation::error_notification::ErrorPresenter::localize(&original);
        let (asked, stored, errors) = complete_with(original, Some("wrong"));

        assert_eq!(
            asked,
            vec![(
                "secret.7z".to_string(),
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Retry
            )],
            "it was not asked as a \"re-entry\""
        );
        assert_eq!(
            stored,
            Some("hunter2".to_string()),
            "the wrong key remains (the next listing would keep failing with the same key)"
        );
        assert!(
            !errors.contains(&reported),
            "the original failure is reported as it is even though it could ask again: {errors:?}"
        );
    }

    /// **It asks even for a failure that arrived from a tab restored without being resolved**
    /// (#1802).
    ///
    /// A tab that had the inside of an archive open at the previous exit can be restored without
    /// its FS being resolved — a nested inner archive needs the outer key, so it becomes
    /// `ArchivePasswordRequired` at the time of `resolve`, and that arrives wrapped in the
    /// stand-in (`UnresolvedFileSystem`). **The wrapper lets the variant-based dispatch check pass
    /// straight through**, so checking without stripping it ends with an error without asking for
    /// the key.
    ///
    /// That the choice of "re-entry" is also decided through the same wrapper is pinned down
    /// together on the wrong-key side (stripping only one of them would swap the wording).
    #[test]
    fn a_wrapped_password_failure_still_prompts() {
        for (inner, expect_retry, stored_before) in [
            (
                AppError::ArchivePasswordRequired("secret.7z".to_string()),
                false,
                None,
            ),
            (
                AppError::ArchivePasswordIncorrect("secret.7z".to_string()),
                true,
                Some("wrong"),
            ),
        ] {
            let wrapped = AppError::Unresolved(Arc::new(inner));
            let (asked, stored, _) = complete_with(wrapped, stored_before);
            let expect_prompt = if expect_retry {
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Retry
            } else {
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Required
            };

            assert_eq!(
                asked,
                vec![("secret.7z".to_string(), expect_prompt)],
                "it was not asked for a wrapped failure (or the choice between first-time and \
                 re-entry is reversed)"
            );
            assert_eq!(
                stored,
                Some("hunter2".to_string()),
                "the entered key is not stored"
            );
        }
    }

    /// **It does not ask if the failed tab is not the active one** (PR#1649 review P2).
    ///
    /// What `navigate_to_path`, used for the reopen, moves is **the active tab of that pane**, so
    /// if the user switches to B during A's listing, the answer to the prompt shown for A's
    /// failure makes **B jump to A's destination**. It falls to the conventional error without
    /// asking, and lets the user reopen after returning to that tab.
    #[test]
    fn a_background_tab_failure_never_prompts() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        // During the listing in tab A (index 0), switch to tab B (index 1).
        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0].tabs[0].in_flight_listing = Some(job);
        let added = state.ui.pane_manager.panes[0]
            .add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\other")));
        state.ui.pane_manager.panes[0].set_active_tab_index(added);
        assert_ne!(added, 0, "no tab was added (this check would be vacuous)");

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: encrypted_archive_path(),
                result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
            },
        );

        assert!(
            dialogs.archive_password_calls.lock().unwrap().is_empty(),
            "a prompt was shown for the failure of an inactive tab (the answer would move another \
             tab)"
        );
        assert!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z"))
                .is_none()
        );
    }

    /// **A nested archive asks under its own name, not the root physical archive's, and stores the
    /// key for itself** (#1972).
    ///
    /// Collapsing it to the root breaks three things at once — (1) the stored key does not show up
    /// in the provider's lookup, so the same prompt keeps appearing every time it is committed (2)
    /// the outer key and the inner key are merged as the same archive (the deduplication of
    /// #1961) (3) it displays `outer.zip` while asking for the key of `inner.7z`.
    #[test]
    fn a_nested_archive_asks_and_stores_for_the_inner_archive() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        // The root of `inner.7z` inside `C:\outer.zip`.
        let nested = VirtualPath::Archive {
            archive_path: Box::new(VirtualPath::from_archive(
                PathBuf::from(r"C:\outer.zip"),
                PathBuf::from("inner.7z"),
            )),
            internal_path: PathBuf::new(),
        };

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: nested.clone(),
                    result: Err(AppError::ArchivePasswordRequired("inner.7z".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().clone(),
            vec![(
                "inner.7z".to_string(),
                crate::presentation::dialogs::archive_password_dialog::ArchivePasswordPrompt::Required
            )],
            "the name of the archive being asked about is the outermost archive"
        );
        let inner_identity = crate::application::archive_password::identity_of(&nested)
            .expect("identity of the inner archive");
        assert_eq!(
            state
                .services
                .archive_password
                .password_for_identity(&inner_identity),
            Some("hunter2".to_string()),
            "the inner archive's key is not stored under that archive's identity"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\outer.zip")),
            None,
            "the inner archive's key is stored as the key of the outermost archive"
        );
        // **It cannot be looked up by a flattened path** (the second item of PR#1976 review P1).
        // The comparison rules differ between the physical root and the components inside the
        // archive, so a spelling joined into one path is treated as something different.
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\outer.zip\inner.7z")),
            None,
            "a flattened path looks up the inner archive's key"
        );
    }

    /// Builds the material for opening the key prompt, with the `view_id` of the failed tab.
    fn password_request(
        state: &WindowState,
        pane_idx: usize,
        tab_idx: usize,
    ) -> ArchivePasswordRequest {
        ArchivePasswordRequest {
            archive: crate::domain::archive_identity::ArchiveIdentity::physical(PathBuf::from(
                r"C:\secret.7z",
            )),
            archive_name: "secret.7z".to_string(),
            retry: false,
            predates_answer: false,
            pane_idx,
            view_id: state.ui.pane_manager.panes[pane_idx].tabs[tab_idx].view_id,
            requested_path: encrypted_archive_path(),
            error: AppError::ArchivePasswordRequired("secret.7z".to_string()),
        }
    }

    /// **If the tab was closed between posting and delivery, dismiss without asking** (#1942
    /// review P2).
    ///
    /// A post is appended to the end of the queue, so a tab closure that was waiting earlier can be
    /// processed first. Using the noted index as it is **points at another tab or out of range**,
    /// and the failure display side crashes.
    #[test]
    fn a_closed_tab_drops_the_password_prompt() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        // The one that failed is the second tab. Build the request and then close it (i.e. the
        // shape of being closed before delivery).
        let tab_idx = state.ui.pane_manager.panes[0].add_tab(encrypted_archive_path());
        let request = password_request(&state, 0, tab_idx);
        assert!(state.ui.pane_manager.panes[0].remove_tab(tab_idx));

        with_modal_pump(&mut state, |_, window| unsafe {
            DirectoryListingController::open_archive_password(window, request)
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            0,
            "must not ask for a key on behalf of a closed tab"
        );
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "an error is shown even though there is no one to show it to"
        );
        assert!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z"))
                .is_none(),
            "a key is stored even though nothing was asked"
        );
    }

    /// **Do not ask an inactive tab; fall to the failure display** (#1942 review P2).
    ///
    /// What `navigate_to_path`, used for the reopen, moves is **the pane's active tab**, so asking
    /// after the switch would make another tab jump to the archive with the key that was answered.
    #[test]
    fn a_backgrounded_tab_gets_the_failure_instead_of_the_prompt() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        // The one that failed is the second tab. Build the request, then switch to the first.
        let tab_idx = state.ui.pane_manager.panes[0].add_tab(encrypted_archive_path());
        let request = password_request(&state, 0, tab_idx);
        state.ui.pane_manager.panes[0].switch_tab(0);

        with_modal_pump(&mut state, |_, window| unsafe {
            DirectoryListingController::open_archive_password(window, request)
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            0,
            "must not ask for a key on behalf of an inactive tab"
        );
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            1,
            "if it does not ask, it must fall to the same way of showing the failure as when it \
             did not ask"
        );
    }

    /// **If aborted, show the error as before.** Returning silently would leave "Loading…" with
    /// nothing happening.
    #[test]
    fn cancelling_the_prompt_falls_back_to_the_normal_error() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(None);

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        assert_eq!(dialogs.archive_password_calls.lock().unwrap().len(), 1);
        assert!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z"))
                .is_none(),
            "a key is stored even though it was aborted"
        );
        let reported: Vec<String> = dialogs
            .error_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, message)| message.clone())
            .collect();
        assert!(
            reported.contains(
                &crate::presentation::error_notification::ErrorPresenter::localize(
                    &AppError::ArchivePasswordRequired("secret.7z".to_string())
                )
            ),
            "if aborted, the failure should be reported as before: {reported:?}"
        );
    }

    /// The state where the left and right panes both failed on the same encrypted archive (the
    /// reachability condition of #1961).
    ///
    /// The pinned folder at startup opens the same place in both panes (#1472), so if that is an
    /// encrypted archive, **the failure for the same archive arrives independently per pane**.
    /// Views are plugged into both panes in order to look even at what the opposite pane was shown.
    fn dual_pane_password_state() -> (
        WindowState,
        Arc<crate::tests::mocks::MockDialogService>,
        Arc<std::sync::Mutex<ViewPlaceholder>>,
    ) {
        use crate::presentation::windows::window_state::pane_test_support::{
            attach_mock_list_view_observed_on, create_test_state_observing_dialogs,
            push_second_pane,
        };

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        push_second_pane(&mut state);
        attach_mock_list_view(&mut state);
        let (_, other_placeholder) = attach_mock_list_view_observed_on(&mut state, 1);
        (state, dialogs, other_placeholder)
    }

    /// **Posts** the key prompt (delivery is up to the caller's `with_modal_pump` / the on-show
    /// hook).
    fn post_password_prompt(window: HWND, request: ArchivePasswordRequest) {
        let posted = crate::presentation::windows::main_window::app_message::try_post_app_message(
            window,
            AppMessage::ShowModalDialog(ModalDialogKind::ArchivePassword {
                request: Box::new(request),
            }),
        );
        assert!(posted.is_ok(), "the scaffold did not capture the post");
    }

    /// **Ask about the same archive only once** (#1961).
    ///
    /// The two are queued at the same time, and the first modal loop delivers the second one on
    /// the spot. That means merely "checking before opening whether the key is already stored"
    /// misses it — the first has not stored the key yet. Here the on-show hook builds that shape
    /// (the second arrives while the first is open) and pins it down.
    #[test]
    fn the_same_archive_is_asked_about_once_across_panes() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        // While the first is open, deliver the accumulated posts (the same as the product's modal
        // loop).
        dialogs.set_archive_password_on_show(crate::tests::modal_pump::deliver_pending);

        with_modal_pump(&mut state, |state, window| {
            // Queue the right pane's one first (i.e. it arrives while the left is open).
            let other = password_request(state, 1, 0);
            post_password_prompt(window, other);
            let mine = password_request(state, 0, 0);
            unsafe { DirectoryListingController::open_archive_password(window, mine) };
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "the same key for the same archive is being entered twice"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z")),
            Some("hunter2".to_string()),
            "the entered key is not stored"
        );
        // **The waiting pane is reopened too.** This test state has no archive provider at all
        // (`Vec::new()` in `pane_test_support`), so the reopen fails in both the left and the
        // right, and each failure is reported one by one. If the follower were silently dropped,
        // this would be only one, and in the product the opposite pane would stay stuck on
        // "Loading…" (the shape #897 closed).
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            2,
            "the waiting pane was not reopened"
        );
    }

    /// **If aborted, show the failure to the waiting pane too. But notify only once** (#1961).
    ///
    /// Without showing it, the opposite pane would stay stuck on "Loading…" (the shape #897
    /// closed). On the other hand, notifying per pane would pop up two message boxes for the same
    /// failure of the same archive.
    #[test]
    fn cancelling_the_shared_prompt_shows_both_panes_but_notifies_once() {
        let (mut state, dialogs, other_placeholder) = dual_pane_password_state();
        dialogs.push_archive_password_result(None);
        dialogs.set_archive_password_on_show(crate::tests::modal_pump::deliver_pending);
        // Make the opposite pane a shape that is **trying to display that archive** (the same as
        // the pinned folder at startup — it switches to the error display only when the failed
        // path matches the displayed path, #897).
        show_archive_in_pane(&mut state, 1);

        with_modal_pump(&mut state, |state, window| {
            let other = password_request(state, 1, 0);
            post_password_prompt(window, other);
            let mine = password_request(state, 0, 0);
            unsafe { DirectoryListingController::open_archive_password(window, mine) };
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "it asked twice even though it was aborted"
        );
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            1,
            "the same failure of the same archive is notified once per pane"
        );
        assert!(
            matches!(
                &*other_placeholder.lock().unwrap(),
                ViewPlaceholder::Error { .. }
            ),
            "the waiting pane is left behind on \"Loading\""
        );
    }

    /// **The failure of a listing that missed the answer reopens without asking** (#1961 /
    /// PR#1971 review P1).
    ///
    /// The opposite pane's listing started running at the same time as the left's, so it runs to
    /// the end without the key. Even when only the delivery of that failure came after the input
    /// was committed, asking again would make the user enter the same key twice.
    ///
    /// **Go through from the entry point** (`handle_list_dir_complete` → post → delivery). If only
    /// the delivery were hit, it would stay green without looking at where the material that
    /// decides "was it running at the moment the key was stored" is built.
    #[test]
    fn a_listing_that_missed_the_answer_reopens_without_asking() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        // The right pane's listing started at the same time as the left's and is still running at
        // the time of the answer.
        let left = JobId::from_raw(1);
        let right = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(left);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .in_flight_listing = Some(right);

        // The left fails first → prompt → `hunter2` is committed.
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: left,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });
        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "premise: it was asked only once, on the left"
        );

        // The right's failure comes back here (the one that ran to the end without the key).
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: right,
                    pane_index: 1,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "the same key is asked again for a listing that missed the answer"
        );
        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z")),
            Some("hunter2".to_string()),
            "the late-returning failure collaterally erases the correct key"
        );
    }

    /// **An abort is also a settlement** (#1961 / PR#1971 review P1).
    ///
    /// A listing of the same archive that is still running at the moment of the abort has run to
    /// the end with the key from before the abort. If the same question were raised again when
    /// that failure arrives late, the user who once answered "not needed" would be asked again,
    /// and on declining the error notification would also appear twice (the very symptom of
    /// #1961). It falls to **display only, without asking again**.
    ///
    /// This is a **different route** from the follower that arrived during the modal (the side
    /// queued into `waiting`), so it cannot be pinned down by
    /// `cancelling_the_shared_prompt_shows_both_panes_but_notifies_once`, which looks at that one.
    #[test]
    fn a_listing_that_missed_the_cancellation_is_shown_without_asking_again() {
        let (mut state, dialogs, other_placeholder) = dual_pane_password_state();
        dialogs.push_archive_password_result(None);
        // The opposite pane is also a shape that is **trying to display that archive** (unless the
        // failed listing is for the displayed path, it does not switch to the error display,
        // #897).
        show_archive_in_pane(&mut state, 1);

        let left = JobId::from_raw(1);
        let right = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(left);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .in_flight_listing = Some(right);

        // The left fails → prompt → abort. The right's job is still running.
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: left,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });
        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "premise: it asked only once, on the left, and was aborted"
        );
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            1,
            "premise: the abort was notified once"
        );

        // The right's failure arrives late.
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: right,
                    pane_index: 1,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "even though it was aborted, the late-arriving failure asks for the same archive's key \
             again"
        );
        assert_eq!(
            dialogs.error_calls.lock().unwrap().len(),
            1,
            "the same failure of the same archive is notified twice"
        );
        assert!(
            matches!(
                &*other_placeholder.lock().unwrap(),
                ViewPlaceholder::Error { .. }
            ),
            "the pane that was reached late is left behind on \"Loading\""
        );
    }

    /// **If the reopened destination comes back with "key required" again, ask this time**
    /// (#1961).
    ///
    /// If this were an unconditional reuse, in the shape where `ArchivePasswordRequired` keeps
    /// coming back while a key is stored — an empty key is a legitimate stored value, but handed
    /// to the provider it comes back as "key required" — the listing and the reopen would **loop
    /// forever**. What stops it is job identity: what is noted is only the job that was running at
    /// the moment the key was stored, and the new job the reopen submits is not on it.
    ///
    /// **Go through from the entry point** (`handle_list_dir_complete`). If the mark were set
    /// directly and only the delivery hit, it would stay green without ever passing through what
    /// clears the mark.
    #[test]
    fn the_reopen_that_fails_again_is_asked_about() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        // Two rounds' worth: the first (left) and the second (right) after the reopen fails.
        dialogs.push_archive_password_result(Some(String::new()));
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        let left = JobId::from_raw(1);
        let right = JobId::from_raw(2);
        let reopened = JobId::from_raw(3);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(left);
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .in_flight_listing = Some(right);

        // The left fails → prompt → an empty key is committed (it is stored, but the provider
        // returns "key required" for it). The right's job is noted.
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: left,
                    pane_index: 0,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        // The right's failure (the noted one) → reopen without asking.
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: right,
                    pane_index: 1,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });
        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "premise: the noted one is reopened without asking"
        );

        // That reopen's job comes back with "key required" again. **Unless it asks here, it does
        // not stop.**
        state.ui.pane_manager.panes[1]
            .active_tab_mut()
            .in_flight_listing = Some(reopened);
        with_modal_pump(&mut state, |state, window| {
            DirectoryListingController::handle_list_dir_complete(
                state,
                window,
                ListDirCompletion {
                    job_id: reopened,
                    pane_index: 1,
                    path: encrypted_archive_path(),
                    result: Err(AppError::ArchivePasswordRequired("secret.7z".to_string())),
                },
            )
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            2,
            "even the failure of the reopen is reused (it keeps looping without a chance to ask)"
        );
    }

    /// **When asking again after a wrong key, drop the key that did not pass and then ask** (the
    /// discipline of #1397).
    ///
    /// If it were not dropped, the wrong key would stick to that archive and both the listing and
    /// the preview would keep failing. The place where it is dropped was moved from the time of
    /// posting to just before asking (#1961), so it is pinned down here.
    #[test]
    fn the_rejected_password_is_dropped_just_before_asking_again() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        // It ends with an abort (if it were answered, the stored key would be overwritten and
        // whether it was dropped could not be seen).
        dialogs.push_archive_password_result(None);
        state.services.archive_password.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(PathBuf::from(
                r"C:\secret.7z",
            )),
            Some("wrong".to_string()),
        );

        with_modal_pump(&mut state, |state, window| {
            let mut request = password_request(state, 0, 0);
            request.retry = true;
            unsafe { DirectoryListingController::open_archive_password(window, request) };
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "premise: it is asking"
        );
        assert!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z"))
                .is_none(),
            "the key that did not pass remains in the stored keys"
        );
    }

    /// **Do not drop it at the time of posting** (#1961).
    ///
    /// If it were dropped, even the **correct key** of another pane that asked about the same
    /// archive first would be erased — when the re-listings of the left and right come out of
    /// step, the failure on the side that returned late collaterally erases it. Once erased, it
    /// becomes an ask-again, and the side that had not yet reopened also loses its key and fails.
    #[test]
    fn a_late_retry_failure_keeps_the_password_another_pane_just_stored() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        // The state where the key that another pane answered earlier is stored.
        state.services.archive_password.set(
            &crate::domain::archive_identity::ArchiveIdentity::physical(PathBuf::from(
                r"C:\secret.7z",
            )),
            Some("right".to_string()),
        );

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // A late-returning "wrong key" failure. Only the **post** is looked at, so delivery is not
        // pumped.
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: encrypted_archive_path(),
                result: Err(AppError::ArchivePasswordIncorrect("secret.7z".to_string())),
            },
        );

        assert_eq!(
            state
                .services
                .archive_password
                .password_for(Path::new(r"C:\secret.7z")),
            Some("right".to_string()),
            "the key answered earlier is collaterally erased by the late-returning failure"
        );
        assert!(
            dialogs.archive_password_calls.lock().unwrap().is_empty(),
            "premise: this is only a post, and nothing has been asked yet"
        );
    }

    /// **Archive identity is compared with the same comparator as the custodian** (#958 / #1961).
    ///
    /// If it went back to `PathBuf`'s `==`, a different spelling would make it a different thing,
    /// and the same archive would be asked about twice.
    #[test]
    fn the_same_archive_spelled_differently_still_waits_for_the_open_prompt() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        dialogs.set_archive_password_on_show(crate::tests::modal_pump::deliver_pending);

        with_modal_pump(&mut state, |state, window| {
            let mut other = password_request(state, 1, 0);
            other.archive = crate::domain::archive_identity::ArchiveIdentity::physical(
                PathBuf::from(r"c:\SECRET.7z"),
            );
            post_password_prompt(window, other);
            let mine = password_request(state, 0, 0);
            unsafe { DirectoryListingController::open_archive_password(window, mine) };
        });

        assert_eq!(
            dialogs.archive_password_calls.lock().unwrap().len(),
            1,
            "the same archive that differs only in spelling is treated as a different one"
        );
    }

    /// **Contrast: a different archive is asked separately.** If merged too much, the second
    /// archive could not be opened without ever being asked for a key.
    #[test]
    fn a_different_archive_still_gets_its_own_prompt() {
        let (mut state, dialogs, _) = dual_pane_password_state();
        dialogs.push_archive_password_result(Some("hunter2".to_string()));
        dialogs.push_archive_password_result(Some("swordfish".to_string()));
        dialogs.set_archive_password_on_show(crate::tests::modal_pump::deliver_pending);

        with_modal_pump(&mut state, |state, window| {
            let mut other = password_request(state, 1, 0);
            other.archive = crate::domain::archive_identity::ArchiveIdentity::physical(
                PathBuf::from(r"C:\another.7z"),
            );
            other.archive_name = "another.7z".to_string();
            post_password_prompt(window, other);
            let mine = password_request(state, 0, 0);
            unsafe { DirectoryListingController::open_archive_password(window, mine) };
        });

        let asked: Vec<String> = dialogs
            .archive_password_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        assert_eq!(
            asked,
            vec!["secret.7z".to_string(), "another.7z".to_string()],
            "even a different archive is merged (it could not be opened without being asked for a \
             key)"
        );
    }

    /// Puts the active tab of `pane_idx` into a state where it is **trying to display** the
    /// encrypted archive.
    ///
    /// The failure display (#897) switches only "when the failed listing was for the displayed
    /// path", so unless this is aligned, the placeholder check would be vacuous.
    fn show_archive_in_pane(state: &mut WindowState, pane_idx: usize) {
        state.ui.pane_manager.panes[pane_idx]
            .active_tab_mut()
            .navigator
            .set_current_path_for_test(encrypted_archive_path());
    }

    /// **Contrast: a failure at a place that is not an archive does not ask.** If the predicate
    /// were too broad, even a permission error on a local folder would bring up a password
    /// prompt.
    #[test]
    fn a_non_archive_failure_never_prompts() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state_observing_dialogs;

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        attach_mock_list_view(&mut state);
        dialogs.push_archive_password_result(Some("hunter2".to_string()));

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from(r"C:\denied")),
                result: Err(AppError::PermissionDenied(r"C:\denied".to_string())),
            },
        );

        assert!(
            dialogs.archive_password_calls.lock().unwrap().is_empty(),
            "a password is asked for a failure that is not an archive's"
        );
    }

    /// When the listing of the displayed cloud folder fails with "certainly does not exist", it
    /// triggers the check for moving to an ancestor **without showing an error**. On Graph /
    /// Dropbox / Box / WebDAV / SFTP / FTP, listing a deleted folder fails with the equivalent of
    /// a 404, so a modal used to appear here at present.
    #[test]
    fn a_missing_cloud_folder_falls_back_instead_of_alerting() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state_observing_dialogs, gd_path, next_probe, probing_fs,
            show_gdrive_folder,
        };

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        enable_role_resolve_jobs(&mut state);
        attach_mock_list_view(&mut state);
        let (probe, rx, _gate) = probing_fs(&["id3"]);
        show_gdrive_folder(&mut state, FOLDER3, probe);

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND(std::ptr::null_mut()),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: gd_path(FOLDER3),
                result: Err(AppError::PathNotFound("id3".to_string())),
            },
        );

        assert_eq!(next_probe(&rx).path, PathBuf::from("id3"));
        assert!(
            dialogs.error_calls.lock().unwrap().is_empty(),
            "if it is merely that the folder itself vanished, no error is shown and it moves to an \
             ancestor"
        );
    }

    /// Contrast: for **undeterminable** cases (expired authentication, lost connection), the error
    /// is shown as before and no check is triggered. If this were suppressed too, merely an
    /// expired token would mean "no response, nothing happens".
    #[test]
    fn an_auth_failure_on_a_cloud_folder_still_alerts() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state_observing_dialogs, existence_probe_in_flight, gd_path, probing_fs,
            show_gdrive_folder,
        };

        let (mut state, dialogs) = create_test_state_observing_dialogs(Arc::new(
            crate::tests::mocks::MockFileSystem::new(vec![]),
        ));
        enable_role_resolve_jobs(&mut state);
        attach_mock_list_view(&mut state);
        let (probe, _rx, gate) = probing_fs(&["id3"]);
        let held = gate.lock().unwrap();
        show_gdrive_folder(&mut state, FOLDER3, probe);

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // The notification became a post of `AppMessage::NotifyUser` (#1957), so pump until it is
        // delivered and observe.
        crate::tests::modal_pump::with_modal_pump(&mut state, |s, w| {
            DirectoryListingController::handle_list_dir_complete(
                s,
                w,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: gd_path(FOLDER3),
                    result: Err(AppError::Unauthorized),
                },
            );
        });

        assert!(
            !dialogs.error_calls.lock().unwrap().is_empty(),
            "undeterminable is notified as a failure"
        );
        assert!(
            !existence_probe_in_flight(&state, 0),
            "when undeterminable, it does not move away from the displayed folder"
        );
        drop(held);
    }

    /// The material that a listing navigation puts on the request (#2265) carries **both** the
    /// settings and the active tab's temporary override. Fails when: the override is dropped (the
    /// search results' "Show hidden files" toggle stops taking effect on a re-listing) / the
    /// settings are dropped (per-folder settings stop taking effect on the listing).
    #[test]
    fn tab_visibility_source_carries_config_and_tab_override() {
        let mut state = create_test_state();
        let folder = VirtualPath::from_physical(PathBuf::from(r"C:\pics"));
        let mut config = crate::domain::config::AppConfig::default();
        config.set_folder_show_hidden(folder.to_canonical_url(), true);
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));

        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        let pane = &mut state.ui.pane_manager.panes[0];
        let idx = pane.add_tab(search.clone());
        pane.set_active_tab_index(idx);
        pane.active_tab_mut().show_hidden_override = Some((search.to_canonical_url(), true));

        let source = DirectoryListingController::tab_visibility_source(&state, 0);
        assert!(
            source.resolve(&search).show_hidden,
            "the active tab's temporary override is not on the material"
        );
        assert!(
            source.resolve(&folder).show_hidden,
            "the per-folder settings are not on the material"
        );
    }

    #[test]
    fn resolve_saved_view_mode_skips_search_even_with_global_default_grid() {
        use crate::presentation::itemviews::item_list_view::ViewMode;
        let mut state = create_test_state();
        // Make the global default Grid (#535 review: this must not be applied to search://).
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                view_mode: Some("grid".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));

        // An ordinary folder receives the global default Grid.
        let folder = VirtualPath::from_physical(PathBuf::from("C:\\pics"));
        assert_eq!(
            DirectoryListingController::resolve_saved_view_mode(&state, &folder, None),
            Some(ViewMode::Grid)
        );
        // search:// is a temporary view, so the default Grid is not applied and it is always None
        // (i.e. it does not disturb Details / the Location column / the gate).
        let search = VirtualPath::from_string("search://file:///C:/pics?q=report");
        assert!(
            search.search_base().is_some(),
            "search:// must be constructed"
        );
        assert_eq!(
            DirectoryListingController::resolve_saved_view_mode(&state, &search, None),
            None
        );
    }

    /// When moving to a folder whose saved visible columns include the "Status" column, the sync
    /// status resolution gate goes up **at the time of the first streaming batch** (#1105).
    ///
    /// If it waited until the listing completes (`apply_items_to_pane` →
    /// `seed_roles_updater_for_pane`), the cells would stay empty the whole time. It is the same
    /// reason the thumbnail gate (#535) is updated on the first batch.
    #[test]
    fn handle_list_dir_partial_enables_sync_status_gate_for_a_folder_with_the_status_column() {
        let mut state = create_test_state();
        let target = VirtualPath::from_physical(PathBuf::from("C:\\target"));
        let mut config = crate::domain::config::AppConfig::default();
        config.set_folder_visible_columns(
            target.to_canonical_url(),
            vec!["name".into(), "status".into()],
        );
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        attach_mock_list_view_with_viewport(&mut state, 5);
        enable_role_resolve_jobs(&mut state);
        let fs = state.services.file_system.clone();

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("a.txt"), mk_item("b.txt")],
                nav: Some(nav_commit("C:\\target", fs, NavKind::Push)),
            },
        );

        assert!(
            sync_status_role_submitted(&state, 0),
            "the resolution of the \"Status\" column must be submitted at the time of the first \
             batch"
        );
    }

    /// The other direction: when moving to a folder without the "Status" column, the gate goes
    /// down at the time of the first batch (#1105). If the old folder's gate remained, shell I/O
    /// per visible item would keep running even though there is no column.
    #[test]
    fn handle_list_dir_partial_disables_sync_status_gate_for_a_folder_without_the_status_column() {
        let mut state = create_test_state();
        attach_mock_list_view_with_viewport(&mut state, 5);
        enable_role_resolve_jobs(&mut state);
        let fs = state.services.file_system.clone();
        // Build the state where the gate was up in the source folder.
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        state.ui.roles_updater.set_column_roles(
            view_id,
            vec![crate::application::roles_updater::RoleKind::SyncStatus],
        );

        // Move to a folder with no saved settings = default display (which does not include the
        // "Status" column).
        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("a.txt"), mk_item("b.txt")],
                nav: Some(nav_commit("C:\\plain", fs, NavKind::Push)),
            },
        );

        assert!(
            icon_role_submitted(&state, 0),
            "icon resolution is submitted as before (confirming the premise of the gate check)"
        );
        assert!(
            !sync_status_role_submitted(&state, 0),
            "for a folder without the column, nothing is submitted at the time of the first batch"
        );
    }

    /// A first batch whose job_id matches commits the navigator early (`begin_navigation`), sets
    /// `streaming_listing`, and swaps the model. It shows the discriminating power of the check
    /// (i.e. the normal route).
    #[test]
    fn handle_list_dir_partial_first_batch_early_commits() {
        let mut state = create_test_state();
        let model_items = attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("a.txt"), mk_item("b.txt")],
                nav: Some(nav_commit("C:\\target", fs, NavKind::Push)),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        // On the arrival of the first batch the navigator has been committed early to the
        // destination (#557).
        assert_eq!(
            tab.navigator.get_current_path().as_physical_path().unwrap(),
            &PathBuf::from("C:\\target")
        );
        // The streaming tracking is set for that job.
        assert_eq!(tab.streaming_listing, Some(job));
        // The model has been swapped to the batch contents.
        let names: Vec<_> = model_items
            .lock()
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(names, vec!["a.txt".to_string(), "b.txt".to_string()]);
    }

    /// Even if an old job's batch arrives late after a new navigation started, it is discarded and
    /// neither the navigator nor the model is polluted (the core of the split-brain regression).
    #[test]
    fn handle_list_dir_partial_discards_stale_job() {
        let mut state = create_test_state();
        let model_items = attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();

        // It is currently waiting for the new job job_new (the old job job_old has been replaced).
        let job_old = JobId::from_raw(1);
        let job_new = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job_new);

        let path_before = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        // The batch of the old job job_old arrives late.
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job_old,
                pane_index: 0,
                items: vec![mk_item("stale.txt")],
                nav: Some(nav_commit("C:\\stale", fs, NavKind::Push)),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        // The navigator has not been committed early to the old path (current path unchanged).
        assert_eq!(tab.navigator.get_current_path(), &path_before);
        // The streaming tracking is not set (the old job was discarded).
        assert_eq!(tab.streaming_listing, None);
        // in_flight stays the new job.
        assert_eq!(tab.in_flight_listing, Some(job_new));
        // No stale items went into the model.
        assert!(model_items.lock().unwrap().is_empty());
    }

    /// Even if an old job's completion notification arrives late, it is discarded and the
    /// navigator is not committed to the old result.
    #[test]
    fn handle_list_dir_complete_discards_stale_job() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job_old = JobId::from_raw(1);
        let job_new = JobId::from_raw(2);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job_new);

        let path_before = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .clone();

        // The completion result of the old job job_old (destination C:\stale) arrives late.
        let stale_path = VirtualPath::from_physical(PathBuf::from("C:\\stale"));
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job_old,
                pane_index: 0,
                path: stale_path.clone(),
                result: Ok(PreparedListing {
                    path: stale_path,
                    fs,
                    items: vec![mk_item("stale.txt")],
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        // The old result is discarded; the navigator stays at the current path and in_flight stays
        // the new job.
        assert_eq!(tab.navigator.get_current_path(), &path_before);
        assert_eq!(tab.in_flight_listing, Some(job_new));
    }

    /// The first listing of a new tab (`NavKind::Settle`) must also be registered in the address
    /// history (#2013).
    ///
    /// If the registration check stayed narrowed to `Push` only, a place opened in a new tab would
    /// never appear in the address bar's history dropdown.
    #[test]
    fn handle_list_dir_complete_registers_a_settled_tab_in_the_address_history() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        let settled_path = VirtualPath::from_physical(PathBuf::from("C:\\settled"));
        let canonical = settled_path.to_canonical_url();

        assert!(
            !state
                .services
                .history_manager
                .get_history()
                .unwrap()
                .contains(&canonical),
            "if it is already included before registration, it cannot be confirmed that this \
             completion registered it"
        );

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: settled_path.clone(),
                result: Ok(PreparedListing {
                    path: settled_path,
                    fs,
                    items: vec![],
                    kind: NavKind::Settle,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert!(
            state
                .services
                .history_manager
                .get_history()
                .unwrap()
                .contains(&canonical),
            "Settle (the first listing of a new tab) must also be registered in the address history"
        );
    }

    /// The completion of a `Settle` that reached a hidden tab is also registered in the address
    /// history (PR#2058 review).
    ///
    /// If a background tab is activated and a Settle is submitted, and the user switches to
    /// another tab before it completes, the job survives and the completion reaches the hidden
    /// tab. If only a visible tab were registered, the mark would be dropped but that place would
    /// not appear in the history, and even on reactivation it would never be registered because
    /// it is a `Replace`. What is registered is **that tab's** location, not the location of the
    /// visible tab.
    #[test]
    fn handle_list_dir_complete_registers_a_settled_listing_that_lands_on_a_hidden_tab() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let hidden_path = VirtualPath::from_physical(PathBuf::from("C:\\hidden"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(hidden_path.clone());
        assert_ne!(
            state.ui.pane_manager.panes[0].active_tab_index(),
            hidden,
            "premise: the added tab is hidden"
        );
        let job = JobId::from_raw(1);
        {
            let tab = &mut state.ui.pane_manager.panes[0].tabs[hidden];
            tab.in_flight_listing = Some(job);
            tab.deferred_settle = true;
        }
        let visible_canonical = state.ui.pane_manager.panes[0]
            .active_tab()
            .navigator
            .get_current_path()
            .to_canonical_url();

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: hidden_path.clone(),
                result: Ok(PreparedListing {
                    path: hidden_path.clone(),
                    fs,
                    items: vec![],
                    kind: NavKind::Settle,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        let history = state.services.history_manager.get_history().unwrap();
        assert!(
            history.contains(&hidden_path.to_canonical_url()),
            "the completion of a Settle that reached a hidden tab also puts that tab's location \
             in the history"
        );
        assert!(
            !history.contains(&visible_canonical),
            "what is registered is the location of the completed tab, not the location of the \
             visible tab"
        );
        assert!(
            !state.ui.pane_manager.panes[0].tabs[hidden].deferred_settle,
            "registration is done, so the mark is dropped"
        );
    }

    /// The synchronous listing at startup skips a `--new-window` argument that may name a file
    /// (#3153, `Tab::file_opens_parent`) and hands it to the reopen after the HWND is settled,
    /// whose `Settle` asks the FS on the worker.
    ///
    /// Fails when: the tab is listed here — a file is listed as a folder, and a remote argument is
    /// listed inside `WM_CREATE`, where an unreachable server holds the window back.
    #[test]
    fn apply_initial_listing_skips_a_new_window_argument_tab() {
        let mut state =
            create_test_state_with_fs(Arc::new(crate::tests::mocks::MockFileSystem::new(vec![
                "C:\\",
            ])));
        let (items, placeholder) = attach_mock_list_view_observed(&mut state);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.deferred_settle = true;
            tab.file_opens_parent = true;
        }

        DirectoryListingController::apply_initial_listing(&mut state, 0);

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(
            tab.initial_listing_failed,
            "the tab should be handed to the reopen after the HWND is settled"
        );
        assert!(
            tab.deferred_settle && tab.file_opens_parent,
            "the reopen must still be the Settle that asks the kind"
        );
        // `MockFileSystem` returns one `dummy.txt` for a folder that could be listed.
        assert!(
            items.lock().unwrap().iter().all(|i| i.name != "dummy.txt"),
            "the argument must not be listed synchronously"
        );
        assert_eq!(*placeholder.lock().unwrap(), ViewPlaceholder::Loading);
    }

    /// The background tab's mark `deferred_settle` (#2054) is dropped **when the listing
    /// succeeds** and kept on failure (PR#2058 review P2). If it were dropped on failure, the F5
    /// after a NAS outage would become a `Replace` and that place would end up not in the history.
    #[test]
    fn handle_list_dir_complete_drops_the_deferred_settle_mark_only_on_success() {
        // `(deferred_settle, file_opens_parent)` after the completion. The `--new-window`
        // argument mark (#3153) follows the same rule: a failed first listing keeps asking on the
        // retry, a landed one never asks again.
        fn mark_after(result: Result<(), AppError>) -> (bool, bool) {
            let mut state = create_test_state();
            let fs = state.services.file_system.clone();
            let window = HWND(std::ptr::null_mut());

            let job = JobId::from_raw(1);
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.deferred_settle = true;
            tab.file_opens_parent = true;
            let path = VirtualPath::from_physical(PathBuf::from("C:\\bg"));

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: path.clone(),
                    result: result.map(|()| PreparedListing {
                        path,
                        fs,
                        items: vec![],
                        kind: NavKind::Settle,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );
            let tab = state.ui.pane_manager.panes[0].active_tab();
            (tab.deferred_settle, tab.file_opens_parent)
        }

        assert_eq!(
            mark_after(Err(AppError::PermissionDenied("C:\\bg".to_string()))),
            (true, true),
            "on failure the mark is kept (the next re-listing becomes a retry of the history \
             registration)"
        );
        assert_eq!(
            mark_after(Ok(())),
            (false, false),
            "on success the mark is dropped (later F5s are Replace)"
        );
    }

    /// The completion of a `Settle` does not move the focus (#2054). By contrast, a `Push` does.
    ///
    /// Activating a background tab protects "keeping the hand on the address field or the tree"
    /// with `TabFocus::KeepUnlessHidden` (the merge of #1712 and the drag dwell of #1498). Because
    /// the first listing became a `Settle`, the `kind != Replace` condition would pull it to the
    /// list at the very moment the listing completes, so focus adjustment is limited to
    /// `Push | Back | Forward`, where the location moved.
    #[test]
    fn handle_list_dir_complete_leaves_focus_alone_for_a_settled_listing() {
        fn set_focus_calls_after(kind: NavKind) -> usize {
            let mut state = create_test_state();
            let fs = state.services.file_system.clone();
            let window = HWND(std::ptr::null_mut());

            let lv = crate::tests::mocks::MockListView::new();
            let calls = lv.calls.clone();
            state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let path = VirtualPath::from_physical(PathBuf::from("C:\\landed"));

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                window,
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: path.clone(),
                    result: Ok(PreparedListing {
                        path,
                        fs,
                        items: vec![],
                        kind,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            let calls = calls.lock().unwrap();
            calls.iter().filter(|c| *c == "set_focus").count()
        }

        assert_eq!(
            set_focus_calls_after(NavKind::Push),
            1,
            "contrast: a Push, where the location moved, pulls the focus to the list on completion"
        );
        assert_eq!(
            set_focus_calls_after(NavKind::Settle),
            0,
            "Settle does not overwrite the focus at the time of opening / activation \
             (KeepUnlessHidden)"
        );
    }

    // ─── Drive memory (#1350) ────────────────────────────────────────────

    /// When an ordinary navigation (`Push`) is committed, it must be recorded for the drive of
    /// that tab's current path.
    #[test]
    fn ok_completion_records_drive_dir() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        let path = VirtualPath::from_physical(PathBuf::from("C:\\foo"));

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: vec![],
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            state.services.history_manager.drive_dir('C'),
            Some("C:\\foo".to_string())
        );
    }

    /// Even for a completion that reached a hidden tab, it must be recorded for the drive of that
    /// tab's location (the same convention as [`register_visited_location`], which does not care
    /// whether the tab is visible).
    #[test]
    fn ok_completion_records_drive_dir_for_hidden_tab() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let hidden_path = VirtualPath::from_physical(PathBuf::from("C:\\hidden"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(hidden_path.clone());
        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0].tabs[hidden].in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: hidden_path.clone(),
                result: Ok(PreparedListing {
                    path: hidden_path,
                    fs,
                    items: vec![],
                    kind: NavKind::Settle,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            state.services.history_manager.drive_dir('C'),
            Some("C:\\hidden".to_string())
        );
    }

    /// The deferred first listing of a background tab (the `Settle` of `deferred_settle`, when a
    /// tab from tab restore, a tab set, or one opened in the background is displayed for the first
    /// time) is not recorded. The user only switched to look, and this keeps it in line with the
    /// second and later switches of the same tab (`Replace`).
    #[test]
    fn deferred_first_listing_does_not_record_drive_dir() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());
        state
            .services
            .history_manager
            .record_drive_dir('C', r"C:\Work".to_string())
            .unwrap();

        let path = VirtualPath::from_physical(PathBuf::from(r"C:\Old"));
        let job = JobId::from_raw(1);
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.deferred_settle = true;
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: vec![],
                    kind: NavKind::Settle,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(
            state.services.history_manager.drive_dir('C'),
            Some(r"C:\Work".to_string()),
            "the deferred first listing does not overwrite the memory"
        );
    }

    /// A re-listing of the same path (`Replace`) is not recorded. It would only retrace the
    /// already recorded value on every re-listing, with no meaningful update.
    #[test]
    fn replace_completion_does_not_record() {
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        let path = VirtualPath::from_physical(PathBuf::from("C:\\"));

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: vec![],
                    kind: NavKind::Replace,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(state.services.history_manager.drive_dir('C'), None);
    }

    /// When a marked job fails with `PathNotFound`, the memory is erased and the active tab is set
    /// aside to the root (no error notification is shown). The set-aside destination is checked by
    /// the path of the submitted listing request — "something was submitted" alone would miss a
    /// regression that heads for the remembered place again.
    #[test]
    fn failed_drive_memory_listing_falls_back_to_root() {
        let mut state = create_test_state();
        let requested = crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(&mut state);
        let window = HWND(std::ptr::null_mut());

        state
            .services
            .history_manager
            .record_drive_dir('C', "C:\\gone".to_string())
            .unwrap();

        let job = JobId::from_raw(1);
        let root = VirtualPath::from_physical(PathBuf::from("C:\\"));
        {
            let tab = state.ui.pane_manager.panes[0].active_tab_mut();
            tab.in_flight_listing = Some(job);
            tab.pending_drive_fallback = Some(
                crate::presentation::windows::window_state::tab::PendingDriveFallback {
                    job,
                    root: root.clone(),
                    drive: 'C',
                    remembered: "C:\\gone".to_string(),
                },
            );
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\gone")),
                result: Err(AppError::PathNotFound("C:\\gone".to_string())),
            },
        );

        assert_eq!(
            state.services.history_manager.drive_dir('C'),
            None,
            "the broken memory is erased"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "the set-aside navigation to the root is submitted (it does not fall to the error \
             display)"
        );
        let path = requested
            .recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT)
            .expect("the set-aside listing should be submitted");
        assert_eq!(path, root, "the set-aside destination is the drive's root");
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_drive_fallback
                .is_none(),
            "the mark has been consumed"
        );
    }

    /// Fails the listing of the remembered place with a set-aside mark (`L:\share`) with `err`,
    /// and returns (what remains of the memory, whether the set-aside listing was submitted). If
    /// `hidden`, the marked tab is made a hidden tab, and if `locked`, that tab is locked (#1395).
    /// `memory_now` is the value of the record at the time the failure arrived; if it is anything
    /// other than `L:\share`, it is the situation where another tab updated the record during the
    /// listing.
    fn fail_marked_drive_listing(
        err: AppError,
        hidden: bool,
        locked: bool,
        memory_now: &str,
    ) -> (Option<String>, bool) {
        let mut state = create_test_state();
        let _rx = crate::presentation::windows::window_state::pane_test_support::attach_listing_job_manager(&mut state);
        let window = HWND(std::ptr::null_mut());
        state
            .services
            .history_manager
            .record_drive_dir('L', memory_now.to_string())
            .unwrap();
        let tab_idx = if hidden {
            state.ui.pane_manager.panes[0]
                .add_tab(VirtualPath::from_physical(PathBuf::from(r"C:\")))
        } else {
            state.ui.pane_manager.panes[0].active_tab_index()
        };
        let job = JobId::from_raw(1);
        {
            let tab = &mut state.ui.pane_manager.panes[0].tabs[tab_idx];
            tab.in_flight_listing = Some(job);
            tab.attrs.locked = locked;
            tab.pending_drive_fallback = Some(
                crate::presentation::windows::window_state::tab::PendingDriveFallback {
                    job,
                    root: VirtualPath::from_physical(PathBuf::from(r"L:\")),
                    drive: 'L',
                    remembered: r"L:\share".to_string(),
                },
            );
        }

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from(r"L:\share")),
                result: Err(err),
            },
        );

        let tab = &state.ui.pane_manager.panes[0].tabs[tab_idx];
        assert!(tab.pending_drive_fallback.is_none(), "the mark is consumed");
        (
            state.services.history_manager.drive_dir('L'),
            tab.in_flight_listing.is_some(),
        )
    }

    /// The table of set-aside conditions. The set-aside (a re-listing at the root) happens only
    /// when "certainly missing, active, and not locked". The memory is erased for "certainly
    /// missing" and "no permission" (so as not to be trapped in a remembered place that can
    /// permanently not be entered). For a failure where one cannot say it is certainly missing,
    /// such as a lost connection, it does not set aside so as not to make the user wait for a
    /// timeout again in the root's listing, and the memory is not lost over a transient drop.
    ///
    /// It is erased only **when the record is still the value that was tried**. If another tab
    /// updated the record on the same drive during the listing ("updated by another tab"), that is
    /// a new valid record, so it is kept (PR#2287 P2).
    #[test]
    fn failed_drive_memory_listing_falls_back_only_when_missing_active_and_unlocked() {
        let not_found = || AppError::PathNotFound(r"L:\share".to_string());
        let tried = r"L:\share";
        let cases = [
            (
                "lost connection",
                AppError::Io(std::io::Error::other("network name is no longer available")),
                false,
                false,
                tried,
                Some(r"L:\share".to_string()),
                false,
            ),
            (
                "no permission",
                AppError::PermissionDenied(r"L:\share".to_string()),
                false,
                false,
                tried,
                None,
                false,
            ),
            ("hidden tab", not_found(), true, false, tried, None, false),
            ("locked", not_found(), false, true, tried, None, false),
            ("missing", not_found(), false, false, tried, None, true),
            (
                "updated by another tab",
                not_found(),
                false,
                false,
                r"L:\new",
                Some(r"L:\new".to_string()),
                true,
            ),
        ];
        for (label, err, hidden, locked, memory_now, memory, fell_back) in cases {
            let (actual_memory, actual_fell_back) =
                fail_marked_drive_listing(err, hidden, locked, memory_now);
            assert_eq!(actual_memory, memory, "{label}: memory");
            assert_eq!(
                actual_fell_back, fell_back,
                "{label}: set-aside to the root"
            );
        }
    }

    /// A failure without the mark does not set aside and proceeds, as before, to the error
    /// notification route (no listing is resubmitted).
    #[test]
    fn failed_listing_without_marker_reports_as_before() {
        let mut state = create_test_state();
        let (_items, placeholder) = attach_mock_list_view_observed(&mut state);
        let window = HWND(std::ptr::null_mut());

        let job = JobId::from_raw(1);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // Unless the failed listing is for **the displayed path itself**, `report_listing_failure`
        // does not fall to the error display (if it merely failed while trying to move to another
        // place, the displayed listing is intact, so nothing is laid over it). The default tab is
        // displaying `C:\`, so the failure is addressed to it.
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                result: Err(AppError::PermissionDenied("C:\\".to_string())),
            },
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_none(),
            "it does not set aside, so no new listing is submitted"
        );
        match &*placeholder.lock().unwrap() {
            ViewPlaceholder::Error { .. } => {}
            other => panic!("expected Error placeholder, got {other:?}"),
        }
    }

    // ─── Selection restore (#1049) ────────────────────────────────────────────────

    use crate::presentation::windows::window_state::tab::PendingSelection;

    /// The currently selected row of the active tab.
    fn selected(state: &WindowState) -> Option<i32> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_selected_item_index())
    }

    /// Ties the hint to `job` and sets it on the active tab.
    fn set_hint(state: &mut WindowState, job: JobId, name: Option<&str>, index: Option<i32>) {
        set_hint_restore(
            state,
            job,
            SelectionRestore {
                path: None,
                name: name.map(str::to_string),
                index,
                ..Default::default()
            },
        );
    }

    fn set_hint_restore(state: &mut WindowState, job: JobId, restore: SelectionRestore) {
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .pending_selection = Some(PendingSelection { job, restore });
    }

    /// Builds an observable view that holds `items` as its model. The restore target is identified
    /// by the **display order after the model is applied**, so the check is made through the model
    /// rather than the bare `Vec`.
    fn lv_with(items: Vec<FileItem>) -> crate::tests::mocks::MockListView {
        let lv = crate::tests::mocks::MockListView::new();
        crate::presentation::components::specs::ListViewOperation::set_model(
            &lv,
            Box::new(FileItemModel::new(items)),
        );
        lv
    }

    fn restore_of(path: Option<&str>, name: Option<&str>, index: Option<i32>) -> SelectionRestore {
        SelectionRestore {
            path: path.map(PathBuf::from),
            name: name.map(str::to_string),
            index,
            ..Default::default()
        }
    }

    /// The name takes priority over the index. Even if the sort order changes, it returns to the
    /// same item (the core of following after a rename).
    #[test]
    fn restore_prefers_name_over_index() {
        let lv = lv_with(vec![mk_item("a.txt"), mk_item("m.txt"), mk_item("z.txt")]);
        // The position is the one from before the rename (the top) and disagrees with the name.
        let strategy = SelectionStrategy::Restore(restore_of(None, Some("z.txt"), Some(0)));
        assert_eq!(strategy.resolve_in_view(&lv), 2);
    }

    /// When there are several rows with the same name (the recursive search results of
    /// `search://`), it is identified by the **real path**. Looking up by name alone jumps to the
    /// first match, and a cursor that had the second item selected would move to the first
    /// (PR #1053 review P2).
    #[test]
    fn restore_disambiguates_same_name_rows_by_path() {
        let mut first = mk_item("report.txt");
        first.path = PathBuf::from("C:\\docs\\2025\\report.txt");
        let mut second = mk_item("report.txt");
        second.path = PathBuf::from("C:\\docs\\2026\\report.txt");
        let lv = lv_with(vec![first, second]);

        let strategy = SelectionStrategy::Restore(restore_of(
            Some("C:\\docs\\2026\\report.txt"),
            Some("report.txt"),
            Some(1),
        ));
        assert_eq!(
            strategy.resolve_in_view(&lv),
            1,
            "it must stay on the second item (the row whose path matches)"
        );
    }

    /// Even if the path is gone, it follows if it can be found by name (a rename; the old path
    /// disappears on renaming).
    #[test]
    fn restore_falls_back_to_name_when_path_is_gone() {
        let lv = lv_with(vec![parent_dir_item(), mk_item("a.txt"), mk_item("z.txt")]);
        // Right after `b.txt` was renamed to `z.txt`: the old path is gone, and the hint's name is
        // the one after the rename.
        let strategy =
            SelectionStrategy::Restore(restore_of(Some("C:\\b.txt"), Some("z.txt"), Some(1)));
        assert_eq!(strategy.resolve_in_view(&lv), 2);
    }

    /// If both the path and the name are gone, it falls to the position. The index of the deleted
    /// row points at the **next row** that moved up, so it becomes "the next row is selected",
    /// the same as Explorer.
    #[test]
    fn restore_falls_back_to_next_row_when_row_is_gone() {
        // Before the deletion it was [a, b, c]. The listing after `b.txt` (index 1) is deleted.
        let lv = lv_with(vec![mk_item("a.txt"), mk_item("c.txt")]);
        let strategy =
            SelectionStrategy::Restore(restore_of(Some("C:\\b.txt"), Some("b.txt"), Some(1)));
        assert_eq!(
            strategy.resolve_in_view(&lv),
            1,
            "the next row that moved up (c.txt) must be selected"
        );
    }

    /// If the last row is deleted, it clamps to the row just before. The old implementation
    /// dropped an out-of-range index to 0, so deleting the last row jumped all the way to the top
    /// (`..`).
    #[test]
    fn restore_clamps_to_last_row_when_tail_is_gone() {
        let lv = lv_with(vec![parent_dir_item(), mk_item("a.txt")]);
        let strategy = SelectionStrategy::Restore(restore_of(None, Some("b.txt"), Some(2)));
        assert_eq!(strategy.resolve_in_view(&lv), 1);
    }

    /// If the hint is empty (initial display, etc.), it is the top as before.
    #[test]
    fn restore_defaults_to_first_row_without_hint() {
        let lv = lv_with(vec![parent_dir_item(), mk_item("a.txt")]);
        assert_eq!(
            SelectionStrategy::Restore(SelectionRestore::default()).resolve_in_view(&lv),
            0
        );
    }

    /// The core of #1049: even if the `set_model` of the first streaming batch collapses the
    /// selection to the first row, the final cursor must settle on the row of the restore hint's
    /// name.
    ///
    /// It passes only with an implementation that uses the hint taken before submission. With an
    /// implementation that re-reads the selection from the listing on completion (the old
    /// `Restore(lv.get_selected_item_index())`), the value collapsed to 0 by the first batch is
    /// mistaken for the "original position" and the cursor returns to `..`.
    #[test]
    fn selection_survives_streaming_set_model() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());
        let job = JobId::from_raw(7);

        // Build the situation where a refresh was submitted from a state with the cursor on
        // `b.txt`.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        set_hint(&mut state, job, Some("b.txt"), Some(2));

        // The first batch (arrival order, partial listing). `set_model` collapses the selection to
        // the top here.
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("c.txt"), mk_item("b.txt")],
                nav: None,
            },
        );
        // It is not left collapsed; it is put back on `b.txt` in the batch (index 1 in arrival
        // order).
        assert_eq!(
            selected(&state),
            Some(1),
            "the selection collapsed by the first batch must be regained on the spot"
        );

        // The listing completes. The final model is already sorted in display order: [.., b.txt,
        // c.txt].
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                result: Ok(PreparedListing {
                    path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                    fs,
                    items: vec![parent_dir_item(), mk_item("b.txt"), mk_item("c.txt")],
                    kind: NavKind::Replace,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        assert_eq!(selected(&state), Some(1), "must stay on the row of `b.txt`");
        // The hint is used up in one go.
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_selection
                .is_none()
        );
    }

    /// After a rename the sort order changes. If it can be looked up again by the name after the
    /// rename, it follows even if the row moves.
    #[test]
    fn restore_follows_renamed_row_across_reorder() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let job = JobId::from_raw(8);

        // The re-listing right after `b.txt` (index 1 before the rename) was renamed to `z.txt`.
        set_hint(&mut state, job, Some("z.txt"), Some(1));

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt"), mk_item("z.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(
            selected(&state),
            Some(2),
            "it must have moved to the row of the name after the rename"
        );
    }

    /// **Return to the correct row even in a folder with a non-default sort** (PR #1053 review
    /// P2).
    ///
    /// The items that come to `apply_items_to_pane` are in the listing side's Name ascending
    /// order, but `build_list_model` applies the saved sort (#478) to the model and changes the
    /// display order. If the restore target were decided on the items' side, an order such as Size
    /// ascending would select a different row.
    #[test]
    fn restore_uses_display_order_under_non_default_sort() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        // This folder is set to be displayed in "size ascending" order.
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                sort_role: Some("size".to_string()),
                sort_descending: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));

        // Name ascending (listing order): a(100), b(1), c(50) / size ascending (display order):
        // b, c, a
        let sized = |name: &str, size: u64| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(format!("C:\\{name}")),
                crate::domain::file_system::FileType::File,
                size,
                None,
                0,
            )
        };
        let items = vec![sized("a.txt", 100), sized("b.txt", 1), sized("c.txt", 50)];
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            restore_of(Some("C:\\b.txt"), Some("b.txt"), Some(1)),
        );

        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
            .expect("apply should succeed");

        // In display order `b.txt` is at the top. Deciding by the items-side index (1) would
        // select `c.txt`.
        assert_eq!(
            selected(&state),
            Some(0),
            "in the size-ascending display the row of `b.txt` (the top) must be selected"
        );
    }

    /// For a folder whose saved group criterion is metadata, a full scan is issued on **listing
    /// completion** even if the sort is by name (#2570).
    ///
    /// Fails when: the listing-completion route does not look at the group criterion (if it
    /// decided by the sort alone, even opening with a saved grouping would leave every item stuck
    /// at "no value").
    #[test]
    fn listing_with_saved_metadata_group_submits_scan() {
        use crate::presentation::windows::window_state::pane_test_support::{
            ScanProbe, attach_scan_probe, wait_until_jobs_idle,
        };

        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let probe = ScanProbe::new(&[], false);
        attach_scan_probe(&mut state, &probe);
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                group_role: Some("artist".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());
        let job = JobId::from_raw(22);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                result: Ok(PreparedListing {
                    path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                    fs,
                    items: vec![parent_dir_item(), mk_item("b.txt"), mk_item("c.txt")],
                    kind: NavKind::Replace,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(
            tab.list_view
                .as_ref()
                .is_some_and(|lv| !lv.current_sort().has_metadata_role()),
            "premise: the sort is not by metadata"
        );
        assert!(
            tab.metadata_scan.is_some(),
            "a scan for grouping is issued on listing completion"
        );
        wait_until_jobs_idle(&state);
        let mut asked = probe.asked();
        asked.sort();
        assert_eq!(asked, vec!["b.txt", "c.txt"], "`..` is not read");
    }

    /// For a folder whose saved sort specification is metadata, a full scan of the not-yet-scanned
    /// items is submitted on **listing completion**. It is not submitted on an intermediate
    /// streaming batch (a partial listing in arrival order) (#1385 / #533).
    ///
    /// Fails when: the listing-completion route does not call `ensure_metadata_scan` (even opening
    /// with a saved sort leaves the values incomplete and the items unsorted) / it is called on
    /// intermediate batches too (it scans the model in the middle of the listing and discards it
    /// on the next batch).
    #[test]
    fn saved_metadata_sort_scans_on_listing_completion() {
        use crate::presentation::windows::window_state::pane_test_support::{
            ScanProbe, attach_scan_probe, wait_until_jobs_idle,
        };

        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let probe = ScanProbe::new(&[], false);
        attach_scan_probe(&mut state, &probe);
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                sort_role: Some("title".to_string()),
                sort_descending: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.services.config_repository = Some(Arc::new(FixedConfigStore(config)));
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());
        let job = JobId::from_raw(21);
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);

        // First batch: a model with the saved sort (metadata) is built, but no scan is triggered.
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: vec![mk_item("c.txt"), mk_item("b.txt")],
                nav: None,
            },
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .is_some_and(|lv| lv.current_sort().has_metadata_role()),
            "premise: the intermediate batch's model has the saved metadata sort"
        );
        assert_eq!(
            state.ui.pane_manager.panes[0].active_tab().metadata_scan,
            None,
            "no scan in the middle of streaming"
        );

        // The listing completes.
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                result: Ok(PreparedListing {
                    path: VirtualPath::from_physical(PathBuf::from("C:\\")),
                    fs,
                    items: vec![parent_dir_item(), mk_item("b.txt"), mk_item("c.txt")],
                    kind: NavKind::Replace,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .metadata_scan
                .is_some(),
            "a full scan of the not-yet-scanned items is submitted on listing completion"
        );
        wait_until_jobs_idle(&state);
        let mut asked = probe.asked();
        asked.sort();
        assert_eq!(asked, vec!["b.txt", "c.txt"], "`..` is not read");
    }

    /// If config's `group_role` names a metadata role (`artist`, etc.), it groups by that role
    /// (#2570). Fails when: the resolver function drops a metadata role to `None`.
    #[test]
    fn a_metadata_group_role_in_config_resolves_to_that_role() {
        let mk = |role: &str| {
            FixedConfigStore(crate::domain::config::AppConfig {
                view_defaults: Some(crate::domain::config::ViewProperties {
                    group_role: Some(role.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            })
        };
        let path = VirtualPath::from_physical(PathBuf::from(r"C:\work"));
        assert_eq!(
            DirectoryListingController::resolve_group_from_repo(&mk("artist"), &path, None),
            Some(SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist
            ))
        );
        assert_eq!(
            DirectoryListingController::resolve_group_from_repo(&mk("type"), &path, None),
            Some(SortRole::Type)
        );
        let mut state = create_test_state();
        state.services.config_repository = Some(Arc::new(mk("artist")));
        assert_eq!(
            DirectoryListingController::resolve_saved_group_role(&state, &path, None),
            Some(SortRole::Metadata(
                crate::domain::item_metadata::MetadataField::Artist
            ))
        );
    }

    /// The saved secondary keys (#1462 `sort_then`) come back, secondary keys included, into the
    /// model built on reopening. Even if the primary key is the default (name ascending), the
    /// order is not the default when a secondary key exists, so the application must not be
    /// skipped.
    #[test]
    fn saved_secondary_sort_keys_are_restored_into_the_model() {
        let state = create_test_state();
        let config = crate::domain::config::AppConfig {
            view_defaults: Some(crate::domain::config::ViewProperties {
                sort_role: Some("name".to_string()),
                sort_descending: Some(false),
                sort_then: Some(vec!["size:desc".to_string()]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let path = VirtualPath::from_physical(PathBuf::from(r"C:\work"));

        let saved = DirectoryListingController::resolve_sort_from_repo(
            &FixedConfigStore(config),
            &path,
            None,
        );
        let model = DirectoryListingController::build_list_model(
            vec![mk_item("a.txt"), mk_item("b.txt")],
            &path,
            saved,
            None,
            RowDecorators::collect(&state),
        );

        let expected = SortSpec::single(SortRole::Name, false).toggled_secondary(SortRole::Size);
        let expected = expected.toggled_secondary(SortRole::Size);
        assert_eq!(
            saved,
            Some(expected),
            "the secondary keys must be resolved from the settings"
        );
        assert_eq!(
            model.sort_spec(),
            expected,
            "the secondary keys must be applied to the model"
        );
    }

    // ---- Keeping marks and the scroll position across a refresh (#1407)
    // --------------------------
    //
    // A full re-listing swaps the whole model with `set_model`, and there both the check set and
    // the scroll position are lost. They are restored by piggybacking on the restore hint (#1049).

    /// The real paths of the checked rows of the active tab (in display order).
    fn checked_paths(state: &WindowState) -> Vec<PathBuf> {
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .map(|lv| lv.checked_paths())
            .unwrap_or_default()
    }

    /// A hint whose marks are built from the paths of the rows `mk_item` makes (`C:\<name>`).
    fn restore_with_marks(marks: &[&str], index: Option<i32>) -> SelectionRestore {
        SelectionRestore {
            index,
            checked_paths: marks
                .iter()
                .map(|n| PathBuf::from(format!("C:\\{n}")))
                .collect(),
            ..Default::default()
        }
    }

    /// Marks remain on a re-listing of the same folder. They come back **only for the items that
    /// remain**, and the marks of vanished items are dropped because their names are not found.
    #[test]
    fn marks_survive_a_same_folder_refresh() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        // Before the re-listing, [a, b, c] were marked, and `b.txt` vanished externally.
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            restore_with_marks(&["a.txt", "b.txt", "c.txt"], Some(1)),
        );

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt"), mk_item("c.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(
            checked_paths(&state),
            vec![PathBuf::from("C:\\a.txt"), PathBuf::from("C:\\c.txt")],
            "keep the marks of remaining items / drop the marks of vanished items"
        );
    }

    /// On a re-listing of search results, **marks do not spread to a same-named file in another
    /// place** (PR#1648 review P2).
    ///
    /// `search://` flattens several folders, so rows with the same name line up. If the carry-over
    /// key were the name, marking just one and pressing F5 would check both, and the following
    /// delete/move would target more files than intended. It is pinned down together with the
    /// pure part (`checks_restore_does_not_spread_to_same_named_rows_elsewhere`) on the route that
    /// includes the round trip of the hint too.
    #[test]
    fn marks_do_not_spread_to_same_named_rows_on_a_search_refresh() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);

        let at = |dir: &str| {
            let mut item = mk_item("report.txt");
            item.path = PathBuf::from(format!("C:\\docs\\{dir}\\report.txt"));
            item
        };
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            SelectionRestore {
                index: Some(2),
                checked_paths: [PathBuf::from("C:\\docs\\2026\\report.txt")]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
        );

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), at("2025"), at("2026")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert_eq!(
            checked_paths(&state),
            vec![PathBuf::from("C:\\docs\\2026\\report.txt")],
            "only the one of 2026 was marked. It must not spread to the 2025 side"
        );
    }

    /// Marks also remain on a re-listing where the caller names the destination (#1407).
    ///
    /// The rename following on a watch-buffer overflow (#546) and the completion of a file
    /// operation call `refresh_pane` with a `target_name`, so the cursor policy is `Name` rather
    /// than `Restore`. **If the mark restoration hung off the cursor policy, only this route
    /// would fail** — it is still the same folder being reopened, so the two must work
    /// independently.
    #[test]
    fn marks_survive_a_refresh_that_names_its_cursor_target() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            restore_with_marks(&["a.txt"], Some(1)),
        );

        // A re-listing that followed the rename `b.txt` → `z.txt` (the destination is named).
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt"), mk_item("z.txt")],
            Some("z.txt"),
            true,
        )
        .expect("apply should succeed");

        assert_eq!(
            selected(&state),
            Some(2),
            "the cursor goes to the named row"
        );
        assert_eq!(
            checked_paths(&state),
            vec![PathBuf::from("C:\\a.txt")],
            "marks must remain regardless of the cursor policy"
        );
    }

    /// **A re-listing without a hint (a transition to another folder) does not carry marks
    /// over.**
    ///
    /// Only `navigate_refresh` (same folder) takes the carry-over, so on a transition there is no
    /// `pending_selection`, and the checks that `set_model` dropped stay dropped. If this breaks,
    /// marks the user never made would land on same-named files at the destination (the target of
    /// file operations would shift).
    #[test]
    fn marks_are_not_carried_without_a_hint() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        // Build the state where marks were set before the transition (no hint is set, equivalent
        // to Push/Back/Forward).
        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt")],
            None,
            true,
        )
        .expect("apply should succeed");
        state.ui.pane_manager.panes[0]
            .active_tab()
            .list_view
            .as_ref()
            .expect("the plugged-in view")
            .toggle_selection(1);
        assert_eq!(checked_paths(&state), vec![PathBuf::from("C:\\a.txt")]);

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        assert!(
            checked_paths(&state).is_empty(),
            "a re-listing without a hint must not restore the marks"
        );
    }

    /// The scroll position is restored too. If it were not, even with the cursor row correct,
    /// `ensure_visible` would become a **minimal scroll from offset 0**, and the cursor row would
    /// stick to the edge of the screen.
    #[test]
    fn scroll_position_survives_a_same_folder_refresh() {
        let mut state = create_test_state();
        // A window that shows only 5 rows. The cursor is on row 12, and the window is 10..15 (the
        // cursor is in the middle of the window).
        let viewport = attach_mock_list_view_with_viewport(&mut state, 5);
        *viewport.lock().unwrap() = Some((10, 15));

        let items: Vec<FileItem> = std::iter::once(parent_dir_item())
            .chain((1..20).map(|i| mk_item(&format!("f{i:02}.txt"))))
            .collect();
        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            SelectionRestore {
                name: Some("f12.txt".to_string()),
                index: Some(12),
                scroll_offset: Some(10),
                ..Default::default()
            },
        );

        DirectoryListingController::apply_items_to_pane(&mut state, 0, items, None, true)
            .expect("apply should succeed");

        assert_eq!(
            selected(&state),
            Some(12),
            "the cursor is on the row of the same file"
        );
        assert_eq!(
            *viewport.lock().unwrap(),
            Some((10, 15)),
            "the window must also stay at the same position as before the re-listing (if not \
             restored, it would be 8..13 = the cursor at the bottom edge)"
        );
    }

    /// **The ordering contract** while an instant filter (#642) is applied (#1407).
    ///
    /// - The restoration of marks and scroll comes **before the filter is re-applied**.
    ///   `set_filter` notes "the full selection as if there were no filter" by stable ID, so if
    ///   they are restored first, the marks of rows hidden by the narrowing also get onto the
    ///   note. If restored afterward, only the visible rows' worth can be restored.
    /// - The restoration of the cursor comes **after the filter is re-applied**. The hint's
    ///   `index` was taken from the post-filter display, so applying it to the unfiltered model
    ///   points at a different row when the cursor item has vanished, and if that row is hidden by
    ///   the re-application right after, the cursor itself is lost.
    ///
    /// The order itself is checked because the mock's `set_filter` **does not hide rows** (it only
    /// sets a flag). If the check looked at the resulting index, the two index spaces that differ
    /// in the real view would coincide through the mock, and it would stay green even if the order
    /// were swapped.
    #[test]
    fn filter_is_reapplied_between_the_marks_and_the_cursor() {
        use crate::presentation::windows::window_state::OmnibarController;
        use crate::tests::mocks::{MockAddressBar, MockListView};

        let mut state = create_test_state();
        let lv = MockListView::new();
        let calls = lv.calls.clone();
        state.ui.pane_manager.panes[0].active_tab_mut().list_view = Some(Box::new(lv));

        // Put it in a state where an instant filter is applied in the current folder (the match
        // term is `a`).
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
        OmnibarController::activate(&mut state, HWND(std::ptr::null_mut()));
        crate::presentation::components::specs::AddressBarOperation::set_path(&address_bar, "a");

        set_hint_restore(
            &mut state,
            JobId::from_raw(1),
            SelectionRestore {
                name: Some("a1.txt".to_string()),
                index: Some(1),
                checked_paths: [PathBuf::from("C:\\a1.txt")].into_iter().collect(),
                scroll_offset: Some(0),
                ..Default::default()
            },
        );

        DirectoryListingController::apply_items_to_pane(
            &mut state,
            0,
            vec![parent_dir_item(), mk_item("a1.txt"), mk_item("b1.txt")],
            None,
            true,
        )
        .expect("apply should succeed");

        let calls = calls.lock().unwrap();
        let at = |needle: &str| {
            calls
                .iter()
                .position(|c| c.starts_with(needle))
                .unwrap_or_else(|| panic!("`{needle}` was not called: {calls:?}"))
        };
        assert!(
            at("set_model") < at("set_checks_by_path"),
            "the mark restoration comes after the model swap: {calls:?}"
        );
        assert!(
            at("set_checks_by_path") < at("set_filter"),
            "the mark restoration comes before the filter re-application: {calls:?}"
        );
        assert!(
            at("set_filter") < at("set_selected_item"),
            "the cursor restoration comes after the filter re-application: {calls:?}"
        );
    }

    /// The cross-boundary landing point (#1408) is reflected **even on an inactive tab**.
    ///
    /// An inactive tab does not go through `apply_items_to_pane`, so if the route that consumes
    /// the landing point existed only there, a user who switches tabs right after moving to the
    /// neighboring folder would return to a tab whose cursor is still on `..` (and moreover, at
    /// the next listing it would be discarded as a job mismatch and never land). This is the
    /// **opposite treatment** of dropping `pending_selection` on a hidden tab.
    #[test]
    fn a_hidden_tab_still_lands_on_the_first_file_after_crossing() {
        use crate::presentation::windows::window_state::tab::PendingAdvanceLanding;
        use crate::tests::mocks::ui_mock::MockListView;

        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let dest = VirtualPath::from_physical(PathBuf::from("C:\\dest"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(dest.clone());
        assert_ne!(
            hidden,
            state.ui.pane_manager.panes[0].active_tab_index(),
            "premise: the second tab is inactive"
        );
        let mock = MockListView::new();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        let job = JobId::from_raw(7);
        state.ui.pane_manager.panes[0].tabs[hidden].in_flight_listing = Some(job);
        state.ui.pane_manager.panes[0].tabs[hidden].pending_advance_landing =
            Some(PendingAdvanceLanding {
                job,
                landing: AdvanceLanding::FirstFile,
                origin: AdvanceOrigin::User,
            });

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: dest.clone(),
                result: Ok(PreparedListing {
                    path: dest,
                    fs,
                    items: vec![
                        parent_dir_item(),
                        folder_item("sub"),
                        mk_item("first.txt"),
                        mk_item("second.txt"),
                    ],
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        let focused = state.ui.pane_manager.panes[0].tabs[hidden]
            .list_view
            .as_ref()
            .and_then(|lv| lv.get_focused_item_index());
        assert_eq!(
            focused,
            Some(2),
            "even on a hidden tab it must land on the first **file** (a row that is neither `..` \
             nor a folder)"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs[hidden]
                .pending_advance_landing
                .is_none(),
            "the used landing point must not be left"
        );
    }

    /// If the natural sort (#1357) is switched during a listing, it re-sorts **even on an
    /// inactive tab**.
    ///
    /// An inactive tab does not go through `apply_items_to_pane` and goes straight to
    /// `build_list_model`, and `build_list_model` does not re-sort when the saved sort is the
    /// default (Name ascending). Unless it is re-sorted here, the model becomes "order from the
    /// old mode, check keys from the new mode", which not only displays wrongly but also breaks
    /// the sorted-state premise that the subsequent differential insertion depends on (`order` is
    /// sorted by the current comparison function).
    #[test]
    fn hidden_tab_resorts_when_the_natural_sort_mode_changed_mid_listing() {
        use crate::application::name_sort::NaturalSortGuard;
        use crate::tests::mocks::ui_mock::MockListView;

        // At the time of receipt natural sort is ON. Build the mismatch that the worker sorted
        // with it OFF.
        let _guard = NaturalSortGuard::set(true);
        let mut state = create_test_state();
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        // Plug the mock into the second tab (inactive).
        let dest = VirtualPath::from_physical(PathBuf::from("C:\\dest"));
        let hidden = state.ui.pane_manager.panes[0].add_tab(dest.clone());
        assert_ne!(
            hidden,
            state.ui.pane_manager.panes[0].active_tab_index(),
            "premise: the second tab is inactive"
        );
        let mock = MockListView::new();
        let model_items = mock.model_items.clone();
        state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(mock));

        let job = JobId::from_raw(7);
        state.ui.pane_manager.panes[0].tabs[hidden].in_flight_listing = Some(job);

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: dest.clone(),
                result: Ok(PreparedListing {
                    path: dest,
                    fs,
                    // An order sorted with natural sort OFF (plain lexicographic order).
                    items: vec![
                        parent_dir_item(),
                        mk_item("img1.png"),
                        mk_item("img10.png"),
                        mk_item("img2.png"),
                    ],
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(false),
                }),
            },
        );

        let names: Vec<String> = model_items
            .lock()
            .unwrap()
            .iter()
            .map(|i| i.name.clone())
            .collect();
        assert_eq!(
            names,
            vec!["..", "img1.png", "img2.png", "img10.png"],
            "it must re-sort in the mode at the time of receipt (natural sort ON)"
        );
    }

    /// A hint from another job is discarded at the entrance of the completion notification. If the
    /// user moved to another folder right after a refresh was submitted, the cursor must not be
    /// sent to "the original folder's position" at the destination.
    #[test]
    fn stale_hint_is_discarded_on_completion() {
        let mut state = create_test_state();
        attach_mock_list_view(&mut state);
        let fs = state.services.file_system.clone();
        let window = HWND(std::ptr::null_mut());

        let job_refresh = JobId::from_raw(1);
        let job_nav = JobId::from_raw(2);
        // A state where the refresh's hint remains while waiting for the transition job to another
        // folder.
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job_nav);
        set_hint(&mut state, job_refresh, Some("b.txt"), Some(2));

        let dest = VirtualPath::from_physical(PathBuf::from("C:\\dest"));
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            window,
            ListDirCompletion {
                job_id: job_nav,
                pane_index: 0,
                path: dest.clone(),
                result: Ok(PreparedListing {
                    path: dest,
                    fs,
                    items: vec![parent_dir_item(), mk_item("b.txt"), mk_item("x.txt")],
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: Some(true),
                }),
            },
        );

        // At the destination it starts from the top. Even if a same-named `b.txt` exists, it does
        // not jump there.
        assert_eq!(selected(&state), Some(0));
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .pending_selection
                .is_none()
        );
    }

    // ─── Role resolution during a streaming listing (#1121) ───────────────────────────

    /// Displays the source folder's listing with only `rows` rows visible and leaves the role
    /// resolution already seeded. The common premise of the tests that then stream the first batch
    /// of `job`. The return value is an observation handle for the visible-range window.
    fn seeded_previous_folder(state: &mut WindowState, rows: usize) -> ViewportHandle {
        let items: Vec<FileItem> = (0..50)
            .map(|i| mk_item(&format!("old_{i:02}.txt")))
            .collect();
        seed_list_with_viewport(state, items, rows)
    }

    /// Streams the destination's first batch (`items`).
    fn stream_first_batch(state: &mut WindowState, job: JobId, items: Vec<FileItem>) {
        let fs = state.services.file_system.clone();
        state.ui.pane_manager.panes[0]
            .active_tab_mut()
            .in_flight_listing = Some(job);
        DirectoryListingController::handle_list_dir_partial(
            state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items,
                nav: Some(nav_commit("C:\\target", fs, NavKind::Push)),
            },
        );
    }

    /// The core of #1121 (first half): at the time of the first batch's `set_model`, the role
    /// resolution layer must also be re-seeded and **the source folder's in-flight jobs canceled**.
    ///
    /// If they were left, `view_id` is per-tab and unchanging, so when the old folder's resolution
    /// result arrives `mark_resolved` returns true, and `apply_resolved_icon` runs on an unrelated
    /// row of the new model whose stable ID matches (submissions for rows that do not exist in the
    /// new model also stay alive).
    #[test]
    fn streaming_first_batch_cancels_roles_of_the_previous_folder() {
        let mut state = create_test_state();
        let _viewport = seeded_previous_folder(&mut state, 5);
        assert!(
            icon_role_submitted(&state, 10),
            "premise: the visible range + buffer (0..15) has been submitted for the source"
        );

        // The destination's first batch is only 3 items.
        stream_first_batch(
            &mut state,
            JobId::from_raw(7),
            (0..3).map(|i| mk_item(&format!("new_{i}.txt"))).collect(),
        );

        // Not a single submission for a stable ID that does not exist in the new model remains.
        for stale in 3..15 {
            assert!(
                !icon_role_submitted(&state, stale),
                "the source folder's in-flight (stable ID {stale}) remains"
            );
        }
        // Submissions have been made for the new rows.
        for fresh in 0..3 {
            assert!(
                icon_role_submitted(&state, fresh),
                "nothing was submitted for the first batch's row (stable ID {fresh})"
            );
        }
    }

    /// The core of #1121 (second half): the first batch must also clear the source's `resolved`.
    ///
    /// If it remained, the same stable ID at the destination would be regarded as "already
    /// resolved" and submission suppressed, and the placeholder icon would stay fixed until the
    /// re-seed at listing completion (the other half of the harm, paired with the wrong icon).
    #[test]
    fn streaming_first_batch_clears_resolved_of_the_previous_folder() {
        let mut state = create_test_state();
        let _viewport = seeded_previous_folder(&mut state, 5);

        // Build the state where the resolution of stable ID 1 completed at the source (in-flight →
        // resolved).
        let view_id = state.ui.pane_manager.panes[0].active_tab().view_id;
        let job_id = crate::presentation::windows::window_state::pane_test_support::in_flight_job(
            &state,
            1,
            crate::application::roles_updater::RoleKind::Icon,
        );
        RolesController::handle_role_resolved(
            &mut state,
            crate::application::job_manager::RoleResolvedPayload {
                job_id,
                view_id,
                index: 1,
                kind: crate::application::roles_updater::RoleKind::Icon,
                value: crate::application::roles_updater::RoleValue::Icon(
                    crate::application::item_model::IconRef::plain(42),
                ),
            },
        );
        assert!(
            !icon_role_submitted(&state, 1),
            "premise: a resolved one is out of in-flight"
        );

        stream_first_batch(
            &mut state,
            JobId::from_raw(7),
            (0..3).map(|i| mk_item(&format!("new_{i}.txt"))).collect(),
        );

        assert!(
            icon_role_submitted(&state, 1),
            "the stable ID that was resolved at the source was not re-submitted at the destination \
             (resolved remains)"
        );
    }

    /// Rows appended by a later batch must also be registered in the resolution layer and
    /// submitted if they are within the visible range (#1121).
    ///
    /// If the appended rows were not registered, `roles_updater`'s items would stay as the first
    /// batch, and since `padded_range` is clamped by the item count, rows on the tail side would
    /// never be submitted no matter how far one scrolls.
    #[test]
    fn streaming_appended_rows_get_roles_submitted() {
        let mut state = create_test_state();
        let viewport = attach_mock_list_view_with_viewport(&mut state, 5);
        enable_role_resolve_jobs(&mut state);
        let job = JobId::from_raw(3);

        // The first batch, 5 items.
        stream_first_batch(
            &mut state,
            job,
            (0..5).map(|i| mk_item(&format!("a{i:02}.txt"))).collect(),
        );
        // A later batch, 20 items (nav is carried only on the first).
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: (5..25).map(|i| mk_item(&format!("a{i:02}.txt"))).collect(),
                nav: None,
            },
        );

        // The window is still the top 5 rows, so what is submitted right after the append is the
        // visible range + buffer (0..15).
        assert!(
            icon_role_submitted(&state, 14),
            "the later batch's row was not registered in the resolution layer"
        );
        assert!(
            !icon_role_submitted(&state, 24),
            "outside the buffer is not submitted yet"
        );

        // Scrolling to the end submits there too (evidence that the appended rows are in items).
        *viewport.lock().unwrap() = Some((20, 25));
        RolesController::update_roles_viewport_for_active_tab(&mut state, 0);
        assert!(
            icon_role_submitted(&state, 24),
            "nothing was submitted for the appended row that appeared by scrolling"
        );
    }

    /// The registration of appended rows must be keyed by the **stable ID** (#1121). If the
    /// display index were substituted, after the saved sort is applied or after `append_items`
    /// (the real model's stable ID = source index does not match the display index), the
    /// resolution result would be applied to a different row (the misapplication #548 avoided).
    #[test]
    fn streaming_appended_rows_are_keyed_by_stable_id() {
        let mut state = create_test_state();
        // Make the stable ID the display index + 1000 so that a mix-up between the two can be
        // observed.
        let _viewport = attach_mock_list_view_with_viewport_and_stable_base(&mut state, 5, 1000);
        enable_role_resolve_jobs(&mut state);
        let job = JobId::from_raw(4);

        stream_first_batch(
            &mut state,
            job,
            (0..5).map(|i| mk_item(&format!("a{i:02}.txt"))).collect(),
        );
        DirectoryListingController::handle_list_dir_partial(
            &mut state,
            ListDirPartial {
                job_id: job,
                pane_index: 0,
                items: (5..25).map(|i| mk_item(&format!("a{i:02}.txt"))).collect(),
                nav: None,
            },
        );

        // The appended rows of the visible range + buffer (display 0..15) are registered under
        // stable IDs 1000..1015.
        assert!(
            icon_role_submitted(&state, 1014),
            "the appended rows were not registered under stable IDs"
        );
        assert!(
            !icon_role_submitted(&state, 14),
            "the display index is used as the key instead of the stable ID"
        );
    }

    /// Submission must also happen at the destination of the programmatic scroll caused by the
    /// first batch's selection restore (#1049).
    ///
    /// In #1116, because "`roles_updater` during streaming points at the source", submission here
    /// was **deliberately avoided** (an exception in `docs/dev/specs/ui/listview.md`). A
    /// regression test that, since #1121 the first batch re-seeds, that exception is no longer
    /// needed.
    #[test]
    fn streaming_first_batch_submits_roles_after_selection_scroll() {
        let mut state = create_test_state();
        let viewport = attach_mock_list_view_with_viewport(&mut state, 5);
        enable_role_resolve_jobs(&mut state);
        let job = JobId::from_raw(9);

        // The row to restore is at the end of the first batch (29th in arrival order).
        // `ensure_visible` moves the window to the end.
        set_hint(&mut state, job, Some("a29.txt"), None);
        stream_first_batch(
            &mut state,
            job,
            (0..30).map(|i| mk_item(&format!("a{i}.txt"))).collect(),
        );

        assert_eq!(
            *viewport.lock().unwrap(),
            Some((25, 30)),
            "the window must have moved to the end by the selection-restore scroll"
        );
        assert!(
            icon_role_submitted(&state, 29),
            "nothing was submitted for the restore-target row that appeared after the scroll"
        );
    }

    /// The behavior of the side that reads out the cursor memory (#1405).
    mod cursor_memory {
        use super::*;
        use crate::domain::config::{AppConfig, NavigationConfig, SavedCursorPosition};

        fn physical(path: &str) -> VirtualPath {
            VirtualPath::from_physical(PathBuf::from(path))
        }

        /// A `SelectionRestore` that returns the item of the remembered name.
        fn remember(state: &WindowState, path: &VirtualPath, name: &str, index: Option<i32>) {
            state.services.history_manager.record_cursor(
                path.to_canonical_url(),
                SavedCursorPosition {
                    name: name.to_string(),
                    index,
                    scroll_offset: None,
                },
            );
        }

        fn focused_name(state: &WindowState) -> String {
            let lv = state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("list_view should be attached");
            let index = lv
                .get_focused_item_index()
                .expect("a selection should be resolved");
            lv.item_at(index as usize)
                .expect("focused index should resolve to an item")
                .name
        }

        /// A listing entered from another place (equivalent to Push/Back) returns the cursor to the
        /// row of the remembered name.
        ///
        /// **The layout is arranged so that the default sort / first-match does not pass.** The
        /// items have `a.txt` at the top in the default (name ascending), so a mutation where the
        /// memory has no effect and it falls to index 0 (`a.txt`) fails this test.
        #[test]
        fn back_restores_the_remembered_cursor() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\dest");
            remember(&state, &dest, "b.txt", None);
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Push,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(focused_name(&state), "b.txt");
        }

        /// If the remembered item has vanished, it clamps to the remembered index (the existing
        /// `Restore` fallback takes effect as it is).
        #[test]
        fn missing_item_falls_back_to_remembered_index() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\dest");
            remember(&state, &dest, "ghost.txt", Some(2));
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt"), mk_item("c.txt")],
                        kind: NavKind::Push,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(
                focused_name(&state),
                "c.txt",
                "the remembered name is not found, so it should clamp to index 2"
            );
        }

        /// `target_name` (an explicit specification such as for a cross-boundary destination) takes
        /// priority over the memory.
        #[test]
        fn go_up_target_name_wins_over_memory() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\dest");
            remember(&state, &dest, "b.txt", None);
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Push,
                        target_name: Some("a.txt".to_string()),
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(
                focused_name(&state),
                "a.txt",
                "if target_name is specified it takes priority over the memory"
            );
        }

        /// An empty `target_name` (the "select the top" that the route for opening a folder from
        /// the listing passes) is not a naming, so the memory wins. With no memory, it is the top
        /// as before.
        ///
        /// Fails when: an empty `target_name` is counted as "named" and the memory is not looked
        /// up (a regression found in verification on a real machine; with the most commonly used
        /// way in — Enter / double-click from the listing — the memory never took effect), or the
        /// memory is looked up but `Index(0)` wins first.
        #[test]
        fn empty_target_name_yields_to_memory() {
            for (remembered, expected) in [(true, "b.txt"), (false, "a.txt")] {
                let mut state = create_test_state();
                attach_mock_list_view_observed(&mut state);
                let dest = physical("C:\\dest");
                if remembered {
                    remember(&state, &dest, "b.txt", None);
                }
                let job = JobId::from_raw(1);
                state.ui.pane_manager.panes[0]
                    .active_tab_mut()
                    .in_flight_listing = Some(job);
                let fs = state.services.file_system.clone();

                DirectoryListingController::handle_list_dir_complete(
                    &mut state,
                    HWND(std::ptr::null_mut()),
                    ListDirCompletion {
                        job_id: job,
                        pane_index: 0,
                        path: dest.clone(),
                        result: Ok(PreparedListing {
                            path: dest,
                            fs,
                            items: vec![mk_item("a.txt"), mk_item("b.txt")],
                            kind: NavKind::Push,
                            target_name: Some(String::new()),
                            target_path: None,
                            sorted_natural: Some(true),
                        }),
                    },
                );

                assert_eq!(
                    focused_name(&state),
                    expected,
                    "remembered={remembered}: an empty target_name yields to the memory, and without \
                     it, the top"
                );
            }
        }

        /// A re-listing of the same path (`Replace`) does not look at the memory (it is outside
        /// the scope of `pending_selection`).
        #[test]
        fn replace_ignores_memory() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\");
            remember(&state, &dest, "b.txt", None);
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Replace,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(
                focused_name(&state),
                "a.txt",
                "Replace does not look at the memory, so it should fall to the default (the first \
                 row)"
            );
        }

        /// If the setting `remember_cursor_positions` is off, the memory is ignored.
        #[test]
        fn disabled_setting_ignores_memory() {
            let mut state = create_test_state();
            state.services.config_repository = Some(Arc::new(FixedConfigStore(AppConfig {
                navigation: Some(NavigationConfig {
                    blank_double_click_go_up: None,
                    remember_drive_dirs: None,
                    double_click: None,
                    remember_cursor_positions: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            })));
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\dest");
            remember(&state, &dest, "b.txt", None);
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Push,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(
                focused_name(&state),
                "a.txt",
                "if the setting is off, the memory should be ignored and it should fall to the \
                 default (the first row)"
            );
        }

        /// The memory is also applied to a completion that reached a hidden tab (the first listing
        /// of a background tab, a completion before switching).
        #[test]
        fn hidden_tab_completion_applies_memory() {
            let mut state = create_test_state();
            let dest = physical("C:\\hidden");
            remember(&state, &dest, "b.txt", None);
            let hidden = state.ui.pane_manager.panes[0].add_tab(dest.clone());
            assert_ne!(
                state.ui.pane_manager.panes[0].active_tab_index(),
                hidden,
                "premise: the added tab is hidden"
            );
            let lv = crate::tests::mocks::MockListView::new();
            state.ui.pane_manager.panes[0].tabs[hidden].list_view = Some(Box::new(lv));
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0].tabs[hidden].in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Push,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            let lv = state.ui.pane_manager.panes[0].tabs[hidden]
                .list_view
                .as_ref()
                .expect("hidden tab keeps its list_view");
            let index = lv
                .get_focused_item_index()
                .expect("hidden tab should resolve a selection too");
            assert_eq!(
                lv.item_at(index as usize)
                    .expect("index should resolve")
                    .name,
                "b.txt",
                "the remembered cursor should be applied even on a hidden tab"
            );
        }

        /// A redirected launch argument (#3147) focuses the row whose path matches `target_path`,
        /// even when an earlier row has the same display name (two MEGA nodes of one name), and
        /// over a remembered cursor for that folder.
        ///
        /// Fails when: the completion matches `target_name` alone (the first same-named row is
        /// focused) or lets the memory win over the argument's own target.
        #[test]
        fn redirected_argument_focuses_the_target_path_over_a_same_named_row() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\mega");
            remember(&state, &dest, "other.txt", None);
            let job = JobId::from_raw(1);
            state.ui.pane_manager.panes[0]
                .active_tab_mut()
                .in_flight_listing = Some(job);
            let fs = state.services.file_system.clone();
            let mut first = mk_item("same.txt");
            first.path = PathBuf::from("C:\\mega\\handle-1");
            let mut second = mk_item("same.txt");
            second.path = PathBuf::from("C:\\mega\\handle-2");

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("other.txt"), first, second],
                        kind: NavKind::Settle,
                        target_name: Some("same.txt".to_string()),
                        target_path: Some(PathBuf::from("C:\\mega\\handle-2")),
                        sorted_natural: Some(true),
                    }),
                },
            );

            let lv = state.ui.pane_manager.panes[0]
                .active_tab()
                .list_view
                .as_ref()
                .expect("list_view should be attached");
            let index = lv
                .get_focused_item_index()
                .expect("a selection should be resolved");
            assert_eq!(
                lv.item_at(index as usize)
                    .expect("focused index should resolve to an item")
                    .path,
                PathBuf::from("C:\\mega\\handle-2")
            );
        }

        /// The deferred first listing of a background tab (`Settle`, #2054) returns to the
        /// remembered cursor (#3054). This is the listing a tab restored at startup in the
        /// background gets when it is first switched to; if `Settle` were excluded from the
        /// memory lookup like `Replace`, the tab would land on the first row (`..`).
        #[test]
        fn settled_first_listing_restores_remembered_cursor() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let dest = physical("C:\\ca");
            remember(&state, &dest, "b.txt", None);
            let job = JobId::from_raw(1);
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.deferred_settle = true;
                tab.in_flight_listing = Some(job);
            }
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Settle,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(focused_name(&state), "b.txt");
        }

        /// The same first listing still restores the remembered cursor when its completion lands
        /// on a tab that is hidden again (switched to, then away before the listing finished)
        /// (#3054). The hidden-tab branch applies the memory separately from the visible one.
        #[test]
        fn settled_first_listing_restores_remembered_cursor_on_a_hidden_tab() {
            let mut state = create_test_state();
            let dest = physical("C:\\ca");
            remember(&state, &dest, "b.txt", None);
            let hidden = state.ui.pane_manager.panes[0].add_tab(dest.clone());
            assert_ne!(
                state.ui.pane_manager.panes[0].active_tab_index(),
                hidden,
                "premise: the restored tab is hidden"
            );
            let job = JobId::from_raw(1);
            {
                let tab = &mut state.ui.pane_manager.panes[0].tabs[hidden];
                tab.list_view = Some(Box::new(crate::tests::mocks::MockListView::new()));
                tab.deferred_settle = true;
                tab.in_flight_listing = Some(job);
            }
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: dest.clone(),
                    result: Ok(PreparedListing {
                        path: dest,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Settle,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            let lv = state.ui.pane_manager.panes[0].tabs[hidden]
                .list_view
                .as_ref()
                .expect("hidden tab keeps its list_view");
            let index = lv
                .get_focused_item_index()
                .expect("hidden tab should resolve a selection too");
            assert_eq!(
                lv.item_at(index as usize)
                    .expect("index should resolve")
                    .name,
                "b.txt"
            );
        }

        /// A deferred first listing whose spelling the `Settle` corrected (an 8.3 short name
        /// expanded by `canonical_physical`) still finds the memory saved under the spelling it
        /// was requested with (#3054, PR#3131 review). The memory is keyed by the short name
        /// because the tab showed it that way when the session was saved.
        #[test]
        fn settled_first_listing_finds_the_memory_under_the_requested_spelling() {
            let mut state = create_test_state();
            attach_mock_list_view_observed(&mut state);
            let short = physical("C:\\PROGRA~1\\ca");
            let long = physical("C:\\Program Files\\ca");
            remember(&state, &short, "b.txt", None);
            let job = JobId::from_raw(1);
            {
                let tab = state.ui.pane_manager.panes[0].active_tab_mut();
                tab.deferred_settle = true;
                tab.in_flight_listing = Some(job);
            }
            let fs = state.services.file_system.clone();

            DirectoryListingController::handle_list_dir_complete(
                &mut state,
                HWND(std::ptr::null_mut()),
                ListDirCompletion {
                    job_id: job,
                    pane_index: 0,
                    path: short,
                    result: Ok(PreparedListing {
                        path: long,
                        fs,
                        items: vec![mk_item("a.txt"), mk_item("b.txt")],
                        kind: NavKind::Settle,
                        target_name: None,
                        target_path: None,
                        sorted_natural: Some(true),
                    }),
                },
            );

            assert_eq!(focused_name(&state), "b.txt");
        }

        /// The synchronous first listing at startup (`apply_initial_listing`) also returns to the
        /// remembered cursor.
        #[test]
        fn apply_initial_listing_restores_remembered_cursor() {
            let fs = Arc::new(crate::tests::mocks::MockFileSystem::new(vec!["C:\\"]));
            fs.set_directory_listing(
                PathBuf::from("C:\\"),
                vec![mk_item("a.txt"), mk_item("b.txt")],
            );
            let mut state = create_test_state_with_fs(fs);
            let current = state.ui.pane_manager.panes[0].get_current_path().clone();
            remember(&state, &current, "b.txt", None);
            attach_mock_list_view_observed(&mut state);

            DirectoryListingController::apply_initial_listing(&mut state, 0);

            assert_eq!(focused_name(&state), "b.txt");
        }
    }
}
