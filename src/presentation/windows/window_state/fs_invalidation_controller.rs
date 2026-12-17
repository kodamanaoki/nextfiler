//! The sweep of tabs that hold an invalidated file system (#1593).
//!
//! Disconnecting/deleting a connection (#1329) and logging out of the cloud are both operations
//! that "release a [`FileSystem`](crate::domain::FileSystem) the app held", but **what is released
//! is only the holder's cache/slot**, and an `Arc` that was already handed out cannot be
//! invalidated. Each tab has its own [`Navigator`](crate::application::navigator::Navigator) and
//! keeps holding its `current_fs`, so if left alone it stays put in a place that should have been
//! released.
//!
//! This is the **only sweep entrance** for that: it scans all panes x all tabs and sets the
//! matching tabs aside to Home. By having connections and the cloud go through the same entrance,
//! the wiring prevents the situation where only one is fixed and the same hole remains (the
//! acceptance criterion of #1593).
//!
//! # The UI side of the two-stage defense
//!
//! The invalidation itself is handled by
//! [`FileSystem::retire`](crate::domain::FileSystem::retire) (connection file systems) and
//! `AuthService::logout` (cloud), which **make operations from an `Arc` still held fail**. This
//! takes care, on top of that, of "not leaving the screen in a place where nothing can be
//! operated". Either one alone is not enough: with retire alone the tab stays put in a broken
//! place, and with the sweep alone it does not reach the `Arc` held by a running job or the
//! connection session a transfer returns.
//!
//! # Sign-in state across windows
//!
//! The post that carries a sweep to the other windows ([`HeldFsChange`]) also carries the cloud
//! sign-in state changes that move no tab — a sign-in and a session lost to a failed token
//! refresh. The receiving window refreshes its cloud status icons for those (#3141), as it does
//! after sweeping for a sign-out. A sign-in and a sign-out of OneDrive / Microsoft 365 also reset
//! the tree's OneDrive nodes, whose labels and paths depend on the sign-in (#3152); a lost
//! session leaves them, like the tabs.

use super::tab::Tab;
use super::{NavigationController, StatusUiController, TreeController, WindowState};
use crate::application::removable_drives::drive_letter_of_path;
use crate::domain::auth::ServiceType;
use crate::domain::connection_profile::ConnectionProfile;
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::dialogs::connect_flow;
use std::path::{Component, Path, PathBuf};
use windows::Win32::Foundation::HWND;

/// What was invalidated.
#[derive(Debug, Clone)]
pub enum FsInvalidation {
    /// The endpoint of a connection file system (disconnect, delete, replacement by an edit.
    /// #1329).
    ///
    /// Several can be invalidated by one operation (a disconnect and a delete can be done one
    /// after another while the dialog is open), so they are received together.
    Endpoints(Vec<ConnectionProfile>),
    /// A cloud service (sign-out).
    ///
    /// When **one operation drops two kinds**, like the Microsoft 365 sign-out, call it once per
    /// kind (SharePoint and OneDrive for Business are opened as separate places).
    CloudService(ServiceType),
    /// The release of a drive letter set up with `subst` (#1414). `target` is the real folder
    /// before the release.
    ///
    /// Unlike the other kinds, **the place itself has not vanished** (the same folder remains at
    /// its real path), so the set-aside destination is not Home but the same place reread as the
    /// real path ([`destination`](Self::destination)).
    UnmountedDrive { letter: char, target: PathBuf },
}

impl FsInvalidation {
    /// Whether `path` points at the target of this invalidation.
    ///
    /// A search result (`search://`) is **judged by its base**. If the base is an invalidated
    /// connection, a tab that opened that search result is also showing a place where nothing can
    /// be operated (the scan is done by the base's FS).
    fn matches(&self, path: &VirtualPath) -> bool {
        let target = path.search_base().unwrap_or(path);
        match self {
            // The assembly of identity is left to each holder's `endpoint_profile` (#1329).
            // Copying the rule here would drift for an identity like S3's, which includes even
            // the access key ID.
            Self::Endpoints(gone) => connect_flow::endpoint_profile_of(target)
                .is_some_and(|open| gone.iter().any(|g| opened_on(g, &open))),
            // The cloud is looked up by the pure discriminator on the `VirtualPath` side (#777).
            // OneDrive's Personal / Business are separated by URL, so this separates
            // automatically too.
            Self::CloudService(service) => target.service_type() == Some(*service),
            // Inside an archive too, it is a target if the archive file is on that drive (a
            // multi-level nest is followed to the outermost).
            Self::UnmountedDrive { letter, .. } => {
                outermost_physical(target).and_then(drive_letter_of_path) == Some(*letter)
            }
        }
    }

    /// The set-aside destination of a tab that was a target.
    ///
    /// For a released drive (#1414), it is **the same place**, with the path on the drive reread
    /// as the real folder. Inside an archive, the archive file is reread. A form that cannot be
    /// reread (a search result) falls to Home — even if the search's base is swapped, the
    /// already-scanned results remain at the old path.
    fn destination(&self, path: &VirtualPath) -> VirtualPath {
        match self {
            Self::UnmountedDrive { letter, target } => rebase_onto_target(path, *letter, target)
                .unwrap_or_else(FsInvalidationController::home),
            Self::Endpoints(_) | Self::CloudService(_) => FsInvalidationController::home(),
        }
    }
}

/// Whether the open place `open` belongs to the released / reconnected endpoint `gone`.
///
/// The basis is a match of identity ([`ConnectionProfile::same_endpoint`]). The exception is a
/// **path that omits the account** — S3 omitting the access key ID (`s3://host/bucket`, #2877),
/// Seafile omitting the user (`seafile://host/…`), MEGA omitting the sign-in name (`mega:///…`,
/// #2885) — which the holder reads as "if the endpoint has exactly one registration, that one"
/// (each `resolve`). If only identity were compared here, it would not match depending on whether
/// the account is present, and that tab alone would slip out of both the set-aside and the
/// rebinding. A place where there are several registrations and which one cannot be decided is
/// also a place that cannot be resolved, so it may be swept in.
fn opened_on(gone: &ConnectionProfile, open: &ConnectionProfile) -> bool {
    use crate::infrastructure::{mega_filesystem, s3_filesystem, seafile_filesystem};
    if gone.same_endpoint(open) {
        return true;
    }
    let account_optional = [
        s3_filesystem::scheme_str(true),
        s3_filesystem::scheme_str(false),
        seafile_filesystem::scheme_str(true),
        seafile_filesystem::scheme_str(false),
        mega_filesystem::MEGA_SCHEME,
    ]
    .contains(&open.scheme.as_str());
    account_optional
        && open.path.is_none()
        && gone.scheme == open.scheme
        && gone.host == open.host
        && gone.port == open.port
}

/// If `path` is a place of a reconnected endpoint, returns the form with the user rewritten to
/// that registration's user (#2886). `None` if there is nothing to rewrite.
///
/// Identity is checked with [`ConnectionProfile::same_endpoint`] (which does not include the
/// user). The user can be rewritten only for SFTP / FTP / WebDAV, whose identity does not include
/// the user, and that decision lives in [`VirtualPath::with_connection_user`]. A search result is
/// checked by its base, and the base is rewritten.
fn with_reconnected_user(
    path: &VirtualPath,
    reconnected: &[ConnectionProfile],
) -> Option<VirtualPath> {
    let open = connect_flow::endpoint_profile_of(path.search_base().unwrap_or(path))?;
    let now = reconnected.iter().find(|r| r.same_endpoint(&open))?;
    path.with_connection_user(now.username.as_deref().unwrap_or(""))
}

/// Turns the key of a per-location setting (a canonical URL) into the URL rewritten by
/// [`with_reconnected_user`] (#2886). `None` if there is nothing to rewrite.
///
/// Parsing (`VirtualPath::from_string`) is limited to URLs of the reconnected scheme and URLs of
/// search results (`search://`). Settings exist for all folders, and there is no reason to
/// re-parse unrelated keys. A search result can carry a tab decoration if its base is that
/// connection (the key begins with `search://`, and the base's scheme does not appear at the
/// start), so it is parsed and judged by its base.
fn reconnected_location_key(key: &str, reconnected: &[ConnectionProfile]) -> Option<String> {
    let scheme = key.split_once("://")?.0;
    if scheme != "search" && !reconnected.iter().any(|r| r.scheme == scheme) {
        return None;
    }
    with_reconnected_user(&VirtualPath::from_string(key), reconnected).map(|p| p.to_canonical_url())
}

/// The outermost physical path, following archives out to the outside. `None` if it is neither a
/// physical path nor an archive.
fn outermost_physical(path: &VirtualPath) -> Option<&Path> {
    match path {
        VirtualPath::Physical(p) => Some(p),
        VirtualPath::Archive { archive_path, .. } => outermost_physical(archive_path),
        _ => None,
    }
}

/// Rereads a path on `letter:` as under `target` (#1414). Inside an archive, the location of the
/// archive file is reread and the internal path is left as it is. `None` for a form that is not
/// on `letter:` or cannot be reread.
fn rebase_onto_target(path: &VirtualPath, letter: char, target: &Path) -> Option<VirtualPath> {
    match path {
        VirtualPath::Physical(p) => {
            if drive_letter_of_path(p) != Some(letter) {
                return None;
            }
            // `E:\a\b` → `target\a\b`. Directly under the drive (`E:\`) it is the real folder
            // itself.
            let mut rebased = target.to_path_buf();
            rebased.extend(
                p.components()
                    .skip_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir)),
            );
            Some(VirtualPath::Physical(rebased))
        }
        VirtualPath::Archive {
            archive_path,
            internal_path,
        } => Some(VirtualPath::Archive {
            archive_path: Box::new(rebase_onto_target(archive_path, letter, target)?),
            internal_path: internal_path.clone(),
        }),
        _ => None,
    }
}

/// A change to the shared file systems that **every window** applies to its own tabs (#3058).
///
/// The connection holders and the authentication services live in `SharedServices`, so releasing
/// or replacing one of them affects the tabs of all windows alike, but each window's tabs are only
/// reachable through that window's `WindowState`. The window where the operation happened applies
/// the change to itself and posts it to the others as [`AppMessage::HeldFsChanged`]; the receiving
/// side is [`FsInvalidationController::apply`].
///
/// The kinds that change a cloud sign-in state (a sign-out, a sign-in, a lost session) also make
/// the receiving window refresh its cloud status icons (#3141), and a sign-in or sign-out of
/// OneDrive / Microsoft 365 resets its tree's OneDrive nodes (#3152).
///
/// [`AppMessage::HeldFsChanged`]: crate::presentation::windows::main_window::app_message::AppMessage::HeldFsChanged
#[derive(Debug, Clone)]
pub enum HeldFsChange {
    /// Connections were disconnected or deleted (set aside to Home).
    Disconnected(Vec<ConnectionProfile>),
    /// A cloud service was signed out of (set aside to Home; SharePoint also drops OneDrive for
    /// Business, see [`FsInvalidationController::invalidate_logged_out`]).
    LoggedOut(ServiceType),
    /// Endpoints were re-registered (#2877; rebound in place).
    Reconnected(Vec<ConnectionProfile>),
    /// A cloud service was signed in to (#3141). No tab moves; the window refreshes its cloud
    /// status icons, which read the shared authentication service, and for OneDrive / Microsoft
    /// 365 it resets the tree's OneDrive nodes, which were listed with the sign-in placeholders
    /// (#3152).
    SignedIn(ServiceType),
    /// A cloud service's session was lost by a failed background token refresh (#3141). Unlike
    /// [`LoggedOut`](Self::LoggedOut) the tabs stay put (the reason is in
    /// `handle_token_refresh_failed`); the window only refreshes its cloud status icons.
    SessionLost(ServiceType),
}

/// The windows other than `origin` among `all` (the destinations of a [`HeldFsChange`]). The
/// origin applies the change itself, so posting to it too would sweep its tabs twice.
fn broadcast_targets(all: Vec<HWND>, origin: HWND) -> Vec<HWND> {
    all.into_iter().filter(|&hwnd| hwnd != origin).collect()
}

/// The open main windows. Tests have no real windows, so they stand in a list of their own (the
/// ledger is process-wide and shared by the tests running in parallel).
fn open_windows() -> Vec<HWND> {
    #[cfg(not(test))]
    return crate::presentation::windows::window_registry::all();
    #[cfg(test)]
    return tests::OPEN_WINDOWS.with(|windows| windows.borrow().clone());
}

/// Posts `message` to `hwnd`. Tests keep it instead — a test handle is not a window of this
/// process — and deliver it to a second `WindowState` themselves.
fn deliver(
    hwnd: HWND,
    message: crate::presentation::windows::main_window::app_message::AppMessage,
) {
    #[cfg(not(test))]
    crate::presentation::windows::main_window::app_message::post_app_message(hwnd, message);
    #[cfg(test)]
    tests::POSTED.with(|posted| posted.borrow_mut().push((hwnd, message)));
}

/// Takes what this thread's tests have posted so far, with its destination. For tests outside
/// this module that drive a sender through its real entry (`app_messages::handle`, #3141); the
/// open windows they see are the same two as here (the origin `HWND(1)` and another `HWND(2)`).
#[cfg(test)]
pub(crate) fn take_posted_for_test() -> Vec<(
    HWND,
    crate::presentation::windows::main_window::app_message::AppMessage,
)> {
    tests::POSTED.with(|posted| std::mem::take(&mut *posted.borrow_mut()))
}

pub struct FsInvalidationController;

impl FsInvalidationController {
    /// Sets aside, **in every window**, the tabs that have one of the disconnected / deleted
    /// connections open (#1329, #3058). `window` is the window where the operation happened.
    pub fn invalidate_connections(
        state: &mut WindowState,
        window: HWND,
        gone: Vec<ConnectionProfile>,
    ) {
        if gone.is_empty() {
            return;
        }
        Self::post_to_other_windows(window, &HeldFsChange::Disconnected(gone.clone()));
        Self::invalidate(state, window, &FsInvalidation::Endpoints(gone));
    }

    /// Applies a [`HeldFsChange`] that another window posted (the receiving side of
    /// [`AppMessage::HeldFsChanged`]).
    ///
    /// The per-location settings of a reconnected endpoint are shared, and the window where the
    /// reconnection happened has already carried them over, so they are not touched again here.
    ///
    /// [`AppMessage::HeldFsChanged`]: crate::presentation::windows::main_window::app_message::AppMessage::HeldFsChanged
    pub fn apply(state: &mut WindowState, window: HWND, change: &HeldFsChange) {
        match change {
            HeldFsChange::Disconnected(gone) => {
                Self::invalidate(state, window, &FsInvalidation::Endpoints(gone.clone()));
            }
            HeldFsChange::LoggedOut(service) => {
                Self::sweep_logged_out(state, window, *service);
                // The cloud status icons read the shared authentication service, but only a
                // status-bar refresh redraws them, and the sweep refreshes nothing when this
                // window's active tab is elsewhere (#3141).
                StatusUiController::update_status_bar(state);
            }
            HeldFsChange::Reconnected(reconnected) => {
                Self::rebind_in_place(state, reconnected, None);
            }
            HeldFsChange::SignedIn(service) => {
                StatusUiController::update_status_bar(state);
                // The window that signed in rebuilds its own OneDrive nodes in
                // `on_*_login_success`; this one still shows the sign-in placeholders (#3152).
                TreeController::refresh_onedrive_root_after_auth_change(state, window, *service);
            }
            HeldFsChange::SessionLost(_) => {
                // The tree is left as it is, like the tabs (see `handle_token_refresh_failed`).
                StatusUiController::update_status_bar(state);
            }
        }
    }

    /// Tells the other windows that `service` was signed in to in `window`, so that their cloud
    /// status icons (#3141) and, for OneDrive / Microsoft 365, their tree's OneDrive nodes
    /// (#3152) follow. The window where it happened refreshes its own.
    pub fn notify_signed_in(window: HWND, service: ServiceType) {
        Self::post_to_other_windows(window, &HeldFsChange::SignedIn(service));
    }

    /// Tells the other windows that `service`'s session was lost in `window` by a failed token
    /// refresh, so that their cloud status icons follow (#3141). The window where it happened
    /// refreshes its own.
    pub fn notify_session_lost(window: HWND, service: ServiceType) {
        Self::post_to_other_windows(window, &HeldFsChange::SessionLost(service));
    }

    /// Posts `change` to every window other than `origin`.
    fn post_to_other_windows(origin: HWND, change: &HeldFsChange) {
        use crate::presentation::windows::main_window::app_message::AppMessage;
        for other in broadcast_targets(open_windows(), origin) {
            deliver(
                other,
                AppMessage::HeldFsChanged {
                    change: change.clone(),
                },
            );
        }
    }

    /// Sets aside **all tabs** that have the invalidated file system open (the destination is
    /// [`FsInvalidation::destination`]; Home except for a released drive).
    ///
    /// The active tab goes through an ordinary navigation (with a listing), while a background tab
    /// only has its current location reset without listing
    /// ([`Navigator::relocate_without_listing`]). A background tab is not displayed, so listing it
    /// would only throw the result away, and `refresh_pane` lists it again when it is switched to.
    ///
    /// For each pane, the background tabs are processed first and then the active tab is moved. If
    /// reversed, the background tabs would be touched after the active tab's navigation
    /// (submitting an asynchronous listing) had intervened, which would intersect with the state
    /// synchronization that presupposes "which tab is active" (showing/hiding the Home view and
    /// re-attaching the watch).
    ///
    /// **A tab whose current location is another place and that is moving into the invalidated
    /// target** is also picked up (by the request destination `in_flight_listing_path`), its
    /// listing is discarded and the move canceled, and it is **kept at the move origin regardless
    /// of kind** (#2889). The move origin is still a valid place, so it is not set aside. Even for
    /// a released drive (#1414), the destination is not reread as the real path and continued —
    /// merely keeping it closes the hole of landing in a released place.
    ///
    /// The real harm has been confirmed for connections (disconnect/delete): their listing runs on
    /// the released FS, and `retire` does not take away a session on loan, so it can run to
    /// completion — the late-arriving completion sets the retired FS as the current FS. The
    /// connection management dialog is modal, but the listing of a large folder that started
    /// before the dialog was opened keeps running until after it is closed (measured with 60,000
    /// items on SFTP).
    ///
    /// If the canceled tab is active, its current location is listed again. If the current
    /// location is a search result (`search://`), the search scan is redone (it lost its listing
    /// while still showing "Loading…", and there is no route to reset the remaining model).
    ///
    /// **This window only.** A connection or a cloud service is shared by all windows, so those
    /// go through [`invalidate_connections`](Self::invalidate_connections) /
    /// [`invalidate_logged_out`](Self::invalidate_logged_out), which reach the other windows too
    /// (#3058).
    ///
    /// [`Navigator::relocate_without_listing`]:
    ///     crate::application::navigator::Navigator::relocate_without_listing
    pub fn invalidate(state: &mut WindowState, window: HWND, invalidation: &FsInvalidation) {
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let active_index = state.ui.pane_manager.panes[pane_index].active_tab_index();
            let hits: Vec<usize> = state.ui.pane_manager.panes[pane_index]
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, tab)| invalidation.matches(tab.navigator.get_current_path()))
                .map(|(index, _)| index)
                .collect();
            // A tab moving into this target from another place. A late-arriving completion would
            // set the released place and FS in `commit_navigation` (for a connection it is already
            // retired, and every later operation becomes `FileSystemRetired`). The move is
            // canceled and it is kept at the current location — the move origin is still a valid
            // place.
            let moving_in = Self::tabs_moving_into(state, pane_index, invalidation, &hits);
            for &tab_index in &moving_in {
                log::info!(
                    "tab {tab_index} of pane {pane_index} was moving into an invalidated file \
                     system; the move is cancelled"
                );
                Self::discard_listing_on_old_fs(state, pane_index, tab_index);
            }

            for tab_index in hits.iter().copied().filter(|&i| i != active_index) {
                let dest = invalidation.destination(
                    state.ui.pane_manager.panes[pane_index].tabs[tab_index]
                        .navigator
                        .get_current_path(),
                );
                Self::relocate_background_tab(
                    state,
                    pane_index,
                    tab_index,
                    dest,
                    "was open on an invalidated file system",
                );
            }

            if hits.contains(&active_index) {
                let dest = invalidation.destination(
                    state.ui.pane_manager.panes[pane_index].tabs[active_index]
                        .navigator
                        .get_current_path(),
                );
                log::info!(
                    "pane {pane_index} was open on an invalidated file system; going to {}",
                    dest.to_string_lossy()
                );
                NavigationController::navigate_to_path_as_fallback(
                    state, window, pane_index, dest, None,
                );
            } else if moving_in.contains(&active_index) {
                // It lost its listing while still showing "Loading…", so the current location it
                // stayed at is listed again. A background tab is listed by `refresh_pane` when
                // switched to.
                NavigationController::navigate_refresh(state, pane_index, None);
            }
        }
    }

    /// Sets aside the tabs that have the logged-out service open (the cloud-facing entrance of
    /// [`invalidate`](Self::invalidate)).
    ///
    /// `SharePoint` **sweeps OneDrive for Business together with it**. One authentication opens
    /// both, so a sign-out drops two kinds at once (clearing the cloud FS handles merges them in
    /// the same way). They are separate things as opened "places", so the judgment is run per kind.
    ///
    /// The merge is put in this one place because there are two sign-out routes, the menu and a
    /// settings change. If each caller merged on its own, they would drift apart in the form of
    /// one forgetting to sweep OneDrive.
    ///
    /// The sweep reaches **every window** (#3058): the authentication service is shared, so the
    /// tabs of the other windows lose their token just the same. The settings-change route depends
    /// on this — every window receives `SettingsChanged`, but only the first one to handle it sees
    /// the credentials change.
    pub fn invalidate_logged_out(state: &mut WindowState, window: HWND, service: ServiceType) {
        Self::post_to_other_windows(window, &HeldFsChange::LoggedOut(service));
        Self::sweep_logged_out(state, window, service);
    }

    /// The sweep of [`invalidate_logged_out`](Self::invalidate_logged_out) for this window only.
    ///
    /// It also resets the tree's OneDrive nodes, which were built while signed in (#3152). Every
    /// sign-out route — the menus, a credentials change, and the post the other windows receive —
    /// comes through here, so none of them can forget it.
    fn sweep_logged_out(state: &mut WindowState, window: HWND, service: ServiceType) {
        Self::invalidate(state, window, &FsInvalidation::CloudService(service));
        if service == ServiceType::SharePoint {
            Self::invalidate(
                state,
                window,
                &FsInvalidation::CloudService(ServiceType::OneDriveBusiness),
            );
        }
        TreeController::refresh_onedrive_root_after_auth_change(state, window, service);
    }

    /// Resets one background tab to `dest` (without listing).
    ///
    /// **The cleanup of the set-aside lives in this one place.** A sweep that differs only in its
    /// destination (resetting to the archive root by an archive encoding specification, #1502)
    /// also goes through the same entrance — the "discard the in-progress listing" below is the
    /// kind of hole that, if omitted, lets a late-arriving completion roll the current location
    /// back (#1593 review P1), and copying it always breaks in one place or the other. `reason` is
    /// the reason for the set-aside, shown only in the log.
    pub(in crate::presentation::windows::window_state) fn relocate_background_tab(
        state: &mut WindowState,
        pane_index: usize,
        tab_index: usize,
        dest: VirtualPath,
        reason: &str,
    ) {
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let Some(tab) = pane.tabs.get_mut(tab_index) else {
            return;
        };
        log::info!(
            "background tab {tab_index} of pane {pane_index} {reason}; relocating to {}",
            dest.to_string_lossy()
        );
        tab.navigator.relocate_without_listing(dest);
        // The in-progress listing is discarded right after the reset (the reason is in
        // `discard_listing_on_old_fs`).
        Self::discard_listing_on_old_fs(state, pane_index, tab_index);

        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let Some(tab) = pane.tabs.get_mut(tab_index) else {
            return;
        };
        // The queued restore/follow hints belong to the place before the set-aside. If left, the
        // Home listing after switching would pick them up and select an unrelated item or start
        // an in-place edit (#884 / #1049).
        tab.select_after_op = None;
        tab.pending_selection = None;
        tab.pending_inline_rename = None;
        // The label is updated when a listing completes, but a background tab is not listed, so it
        // is rebuilt here.
        pane.refresh_tab_label(tab_index);
    }

    /// Rebinds **all tabs** that have a connection open that was reconnected to the same endpoint
    /// (#2877) to the new instance, keeping the same place.
    ///
    /// The holder retires the old instance on re-registration (an operation from an `Arc` still
    /// held becomes `FileSystemRetired`). The place has not vanished just because it was
    /// reconnected, so unlike the disconnect/delete [`invalidate`](Self::invalidate), the tabs are
    /// not set aside to Home and are made to hold the re-fetched FS instead. If the FS being held
    /// is already the current instance (no replacement happened on the re-registration), nothing
    /// is done.
    ///
    /// A background tab is only rebound and has its in-progress listing discarded (`refresh_pane`
    /// lists it with the new FS when it is switched to). The active tab is rebound and then listed
    /// again. In both, the in-progress listing is discarded first — if the completion of a listing
    /// that started on the old FS arrives later, `commit_navigation` puts `current_fs` back to the
    /// old instance (the same type as #1593 review P1). The reason it is discarded even for the
    /// active tab is that `navigate_refresh` skips submission when a listing is in progress.
    ///
    /// - **A tab of a search result (`search://`) is rebound when its base was replaced.** It
    ///   becomes a target by being judged by its base, and the search FS is rebuilt on every
    ///   resolution, so the comparison looks through it to the base it walks
    ///   (`Navigator::rebind_current_fs`). The old search FS holds a retired base, so the
    ///   rebinding itself is needed, and if it is active, the search is redone. A reconnection
    ///   that kept the cached instance leaves it alone (#3058) — every connection made through a
    ///   connect dialog comes here, and is posted to every window.
    /// - If a tab whose current location is this connection had a move to another place running,
    ///   that move is canceled and becomes a re-listing of the current location. Conversely, **a
    ///   tab whose current location is another place and that is moving into this connection** is
    ///   also picked up (by the request destination `in_flight_listing_path`), and if its listing
    ///   runs on the replaced instance (`in_flight_listing_fs`), the listing is discarded and the
    ///   move canceled — a late-arriving completion would set the retired FS as the current FS. A
    ///   move already reading the current instance is left alone (#3058): the reconnection is
    ///   posted to every window, and the other windows' moves were not started under the modal
    ///   dialog.
    /// - **When reconnected with a changed user** (SFTP / FTP / WebDAV; #2886), among all tabs'
    ///   current locations and histories and the closed tabs' records, the user of this
    ///   connection's places is rewritten to the new user
    ///   ([`follow_reconnected_user`](Self::follow_reconnected_user)). With rebinding alone, the
    ///   real thing works with the new credentials while the address field, the labels and "Back"
    ///   keep showing the old user.
    ///
    /// The rebinding reaches **every window** (#3058): the holder is shared, so the tabs of the
    /// other windows hold the retired instance just the same. The per-location settings are shared
    /// too, and are carried over once, here.
    pub fn rebind_reconnected(
        state: &mut WindowState,
        window: HWND,
        reconnected: &[ConnectionProfile],
    ) {
        Self::rebind_everywhere(state, window, reconnected, None);
    }

    /// The variant of [`rebind_reconnected`](Self::rebind_reconnected) for the caller
    /// (`navigate_after_connect`) that moves the active tab of `pane_index` right afterward.
    ///
    /// For that tab it goes only as far as rebinding and discarding the old listing, and does not
    /// list again. The move that follows cancels it right away, so it would only submit a remote
    /// listing (a full scan if it is a search-result tab) and discard it.
    /// The other windows have no tab about to move, so they get the plain rebinding.
    pub fn rebind_reconnected_before_navigation(
        state: &mut WindowState,
        window: HWND,
        reconnected: &[ConnectionProfile],
        pane_index: usize,
    ) {
        Self::rebind_everywhere(state, window, reconnected, Some(pane_index));
    }

    fn rebind_everywhere(
        state: &mut WindowState,
        window: HWND,
        reconnected: &[ConnectionProfile],
        navigating_pane: Option<usize>,
    ) {
        if reconnected.is_empty() {
            return;
        }
        // The per-location settings are read by the tab labels (decoration) and the re-listing
        // (view settings), so they are moved before the tabs — of this window and, since the
        // posted change is handled later, of the other windows too.
        Self::carry_over_location_settings(state, reconnected);
        Self::post_to_other_windows(window, &HeldFsChange::Reconnected(reconnected.to_vec()));
        Self::rebind_in_place(state, reconnected, navigating_pane);
    }

    /// Rebinds this window's tabs (the per-location settings are the caller's job).
    fn rebind_in_place(
        state: &mut WindowState,
        reconnected: &[ConnectionProfile],
        navigating_pane: Option<usize>,
    ) {
        if reconnected.is_empty() {
            return;
        }
        let target = FsInvalidation::Endpoints(reconnected.to_vec());
        for pane_index in 0..state.ui.pane_manager.panes.len() {
            let active_index = state.ui.pane_manager.panes[pane_index].active_tab_index();
            // Following of the displayed user (#2886) is applied to **all tabs**, before the
            // rebinding — a tab whose current location is another place also shows the old user on
            // "Back" if its history holds a place of this connection.
            let relabeled: Vec<usize> = state.ui.pane_manager.panes[pane_index]
                .tabs
                .iter_mut()
                .enumerate()
                .filter_map(|(index, tab)| {
                    Self::follow_reconnected_user(tab, reconnected).then_some(index)
                })
                .collect();
            for &tab_index in &relabeled {
                state.ui.pane_manager.panes[pane_index].refresh_tab_label(tab_index);
            }
            let rebound: Vec<usize> = state.ui.pane_manager.panes[pane_index]
                .tabs
                .iter_mut()
                .enumerate()
                .filter(|(_, tab)| target.matches(tab.navigator.get_current_path()))
                .filter_map(|(index, tab)| tab.navigator.rebind_current_fs().then_some(index))
                .collect();
            for &tab_index in &rebound {
                log::info!(
                    "tab {tab_index} of pane {pane_index} was open on a re-registered endpoint; \
                     rebound to the current instance"
                );
                Self::discard_listing_on_old_fs(state, pane_index, tab_index);
            }
            // A tab moving into this connection from another place. It cannot be picked up by the
            // current location, but if its listing is running on the old instance, a late-arriving
            // completion would set the retired FS in `commit_navigation`. A listing already on the
            // current instance is left to finish (#3058): a reconnection that kept the cached
            // instance is posted to every window too, and must not undo their moves.
            let moving_in: Vec<usize> =
                Self::tabs_moving_into(state, pane_index, &target, &rebound)
                    .into_iter()
                    .filter(|&index| {
                        !Self::listing_runs_on_current_instance(
                            &state.ui.pane_manager.panes[pane_index].tabs[index],
                        )
                    })
                    .collect();
            for &tab_index in &moving_in {
                log::info!(
                    "tab {tab_index} of pane {pane_index} was moving into a re-registered \
                     endpoint; the move is cancelled"
                );
                Self::discard_listing_on_old_fs(state, pane_index, tab_index);
            }
            // An active tab where only the current location's user changed is also listed again
            // (the address field is rebuilt from the current location when the listing completes).
            let touched_active = rebound.contains(&active_index)
                || moving_in.contains(&active_index)
                || relabeled.contains(&active_index);
            if touched_active && navigating_pane != Some(pane_index) {
                NavigationController::navigate_refresh(state, pane_index, None);
            }
        }
        state
            .ui
            .pane_manager
            .closed_tabs_mut()
            .rewrite_paths(|path| with_reconnected_user(path, reconnected));
    }

    /// Carries the **per-location settings** of the reconnected endpoint over to the new user's URL
    /// (#2886).
    ///
    /// The targets are the three that `location_match_key` bundles — the tab color and name
    /// (#1437), the per-folder view (#478), and the cursor position memory (#1405). All of them
    /// key on a canonical URL that includes the user, so the moment the current location is
    /// rewritten they come off the open tabs. A value already at the destination is not
    /// overwritten.
    ///
    /// **Tags (assignments and rule scopes) are not carried.** They are data attached to files,
    /// not places, and the Undo records also hold the same key (changing the key needs to go
    /// through the mechanism of `tag_follow`).
    fn carry_over_location_settings(state: &WindowState, reconnected: &[ConnectionProfile]) {
        let rekey = |key: &str| reconnected_location_key(key, reconnected);
        let services = &state.services;
        if services.tab_decoration_manager.rekey(rekey) {
            super::LayoutController::persist_tab_decorations(state);
        }
        // The cursor memory is an in-memory LRU, and only the open tabs' share is saved at exit.
        services.history_manager.rekey_cursor_memory(rekey);
        if let Some(repo) = &services.config_repository {
            let mut config = repo.load();
            if config.rekey_folder_views(rekey)
                && let Err(e) = repo.save(&config)
            {
                log::error!("Failed to save config: {:?}", e);
            }
        }
    }

    /// Rewrites the places of the reconnected endpoint in the tab's current location and history
    /// to the new user (#2886). Returns `true` **if the current location changed** (the target for
    /// rebuilding the label and the address field).
    ///
    /// The temporary override for showing hidden files on search results (#835) keys on the
    /// current location's canonical URL, so the key is moved together with the current location —
    /// if it were not, it would lapse the moment of the rewrite and the display would revert.
    fn follow_reconnected_user(tab: &mut Tab, reconnected: &[ConnectionProfile]) -> bool {
        let before = tab.navigator.get_current_path().to_canonical_url();
        tab.navigator
            .rewrite_paths(|path| with_reconnected_user(path, reconnected));
        let after = tab.navigator.get_current_path().to_canonical_url();
        if before == after {
            return false;
        }
        if let Some((key, _)) = tab.show_hidden_override.as_mut()
            && *key == before
        {
            *key = after.clone();
        }
        // #3411: The remembered view of the search follows in the same way.
        if let Some(memory) = tab.search_view.as_mut()
            && memory.key == before
        {
            memory.key = after;
        }
        true
    }

    /// Among the tabs of `pane_index`, those other than `excluded` whose in-progress listing's
    /// request destination hits `target` (tabs whose current location is another place and that
    /// are moving into `target`).
    fn tabs_moving_into(
        state: &WindowState,
        pane_index: usize,
        target: &FsInvalidation,
        excluded: &[usize],
    ) -> Vec<usize> {
        state.ui.pane_manager.panes[pane_index]
            .tabs
            .iter()
            .enumerate()
            .filter(|(index, _)| !excluded.contains(index))
            .filter(|(_, tab)| Self::listing_heads_into(tab, target))
            .map(|(index, _)| index)
            .collect()
    }

    /// Whether the in-progress listing's request destination hits `target` (the request
    /// destination is noted as a pair with the `JobId`, and a stale note of another job is not
    /// looked at).
    fn listing_heads_into(tab: &Tab, target: &FsInvalidation) -> bool {
        match (&tab.in_flight_listing, &tab.in_flight_listing_path) {
            (Some(job), Some((id, requested))) if job == id => target.matches(requested),
            _ => false,
        }
    }

    /// Whether the in-progress listing still runs on the instance its request destination resolves
    /// to now (#3058). Unknown (no note, a stale note of another job, or the file system already
    /// dropped) counts as not current, so the move is cancelled as before.
    fn listing_runs_on_current_instance(tab: &Tab) -> bool {
        match (
            &tab.in_flight_listing,
            &tab.in_flight_listing_path,
            &tab.in_flight_listing_fs,
        ) {
            (Some(job), Some((path_job, requested)), Some((fs_job, fs)))
                if job == path_job && job == fs_job =>
            {
                fs.upgrade()
                    .is_some_and(|fs| tab.navigator.is_current_instance(requested, fs.as_ref()))
            }
            _ => false,
        }
    }

    /// Discards the listing the tab had running on the old FS and the items that hold the old FS
    /// (the cleanup shared by the set-aside of #1593 and the rebinding of #2877).
    ///
    /// **Discards the in-progress listing.** `handle_list_dir_complete` looks up all panes x all
    /// tabs by job_id and applies it, so if a listing that started earlier arrives later,
    /// `commit_navigation` runs even on a hidden tab and **puts `current_path` / `current_fs` back
    /// to the old connection** (running I/O is allowed to run to completion by convention, so this
    /// completion does happen in practice). It is the same cleanup as when `request_navigation`
    /// submits a new listing, and the job side is stopped too — there is no reason to keep
    /// reading a released FS.
    fn discard_listing_on_old_fs(state: &mut WindowState, pane_index: usize, tab_index: usize) {
        let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_index) else {
            return;
        };
        let Some(tab) = pane.tabs.get_mut(tab_index) else {
            return;
        };
        let view_id = tab.view_id;
        let cancelled = tab.in_flight_listing.take();
        tab.streaming_listing = None;
        // Align the tab's spinner (#679) with the current in-flight (what was dropped above
        // disappears).
        pane.sync_tab_loading();

        if let Some(job) = cancelled
            && let Some(jm) = state.services.job_manager.as_ref()
        {
            jm.request_cancel(job);
        }

        // The role items' `entry_fs` (#1445) also holds the old FS, so it is discarded from the
        // resolution layer too. The next listing re-seeds it.
        match state.services.job_manager.as_ref() {
            Some(jm) => state
                .ui
                .roles_updater
                .clear(view_id, |id| jm.request_cancel(id)),
            None => state.ui.roles_updater.clear(view_id, |_| {}),
        }
    }

    fn home() -> VirtualPath {
        VirtualPath::from_string(crate::infrastructure::home_root_filesystem::HOME_ROOT_PATH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::FileSystem;
    use crate::presentation::windows::window_state::pane_test_support::{
        create_test_state, enable_role_resolve_jobs,
    };
    use crate::tests::mocks::MockFileSystem;
    use std::sync::Arc;

    use crate::presentation::windows::main_window::app_message::AppMessage;

    /// The window where the operation happens and a second window of the same process.
    const ORIGIN: HWND = HWND(1 as _);
    const OTHER: HWND = HWND(2 as _);

    thread_local! {
        /// The open windows that [`open_windows`] reports to the code under test.
        pub(super) static OPEN_WINDOWS: std::cell::RefCell<Vec<HWND>> =
            std::cell::RefCell::new(vec![ORIGIN, OTHER]);
        /// What [`deliver`] would have posted, with its destination (#3058).
        pub(super) static POSTED: std::cell::RefCell<Vec<(HWND, AppMessage)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Takes what was posted so far.
    fn take_posted() -> Vec<(HWND, AppMessage)> {
        POSTED.with(|posted| std::mem::take(&mut *posted.borrow_mut()))
    }

    /// Delivers what was posted to `OTHER` to `other` as its message loop would (the receiving
    /// arm of `main_window::app_messages`). Nothing may be addressed to the origin, which has
    /// applied the change itself.
    fn deliver_posted(other: &mut WindowState) {
        for (hwnd, message) in take_posted() {
            assert_eq!(hwnd, OTHER, "only the other window is posted to");
            let AppMessage::HeldFsChanged { change } = message else {
                panic!("only HeldFsChanged is posted");
            };
            FsInvalidationController::apply(other, OTHER, &change);
        }
    }

    /// A window whose background tab has `path` open with its own instance.
    fn window_with_background_tab_on(
        path: VirtualPath,
    ) -> (WindowState, usize, Arc<dyn FileSystem>) {
        let mut state = create_test_state();
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let tab = state.ui.pane_manager.panes[0].add_tab(path.clone());
        open_tab_on(&mut state, tab, path, fs.clone());
        (state, tab, fs)
    }

    /// **Disconnecting a connection in one window sets aside the tabs of the other windows too**
    /// (#3058; #3026 J-22). The holders are shared, so a second window's tab on the same server
    /// holds a retired instance just the same. Without the post, the second window keeps showing
    /// the server (even `refresh` lists it again from the holder's cache).
    #[test]
    fn disconnect_sweeps_the_tabs_of_every_window() {
        take_posted();
        let (mut origin, origin_tab, _) = window_with_background_tab_on(sftp("nas.local", 22));
        let (mut other, other_tab, released) = window_with_background_tab_on(sftp("nas.local", 22));

        FsInvalidationController::invalidate_connections(
            &mut origin,
            ORIGIN,
            vec![sftp_profile("nas.local", 22)],
        );
        deliver_posted(&mut other);

        assert_eq!(
            current_path_of(&origin, origin_tab),
            FsInvalidationController::home()
        );
        assert_eq!(
            current_path_of(&other, other_tab),
            FsInvalidationController::home(),
            "the second window's tab is set aside too"
        );
        assert!(!Arc::ptr_eq(&current_fs_of(&other, other_tab), &released));
    }

    /// **Signing out in one window sets aside the tabs of the other windows too** (#3058),
    /// including the OneDrive for Business tabs that a Microsoft 365 sign-out drops with
    /// SharePoint. The settings-change route relies on this: only the first window to handle
    /// `SettingsChanged` sees the credentials change.
    #[test]
    fn sign_out_sweeps_the_tabs_of_every_window() {
        take_posted();
        let mut origin = create_test_state();
        let business = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user/Documents".to_string(),
        };
        let (mut other, other_tab, _) = window_with_background_tab_on(business.clone());
        assert_eq!(business.service_type(), Some(ServiceType::OneDriveBusiness));

        FsInvalidationController::invalidate_logged_out(
            &mut origin,
            ORIGIN,
            ServiceType::SharePoint,
        );
        deliver_posted(&mut other);

        assert_eq!(
            current_path_of(&other, other_tab),
            FsInvalidationController::home(),
            "the second window's OneDrive for Business tab is set aside too"
        );
    }

    /// **Re-registering an endpoint in one window rebinds the tabs of the other windows too**
    /// (#3058), in place. The per-location settings are shared and carried over once by the
    /// window where it happened, so a receiving window leaves them alone.
    #[test]
    fn reconnect_rebinds_the_tabs_of_every_window() {
        use crate::domain::tag::TagColor;
        take_posted();
        let mut origin = create_test_state();
        let (mut other, other_tab, retired) =
            window_with_background_tab_on(sftp_as("nas.local", "alice", "/"));
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        other.ui.pane_manager.panes[0]
            .sftp_connections
            .inject_for_test("nas.local", 22, current.clone());
        let alice = sftp_as("nas.local", "alice", "/").to_canonical_url();
        other
            .services
            .tab_decoration_manager
            .set_color(&alice, Some(TagColor::Red));

        FsInvalidationController::rebind_reconnected(
            &mut origin,
            ORIGIN,
            &[sftp_profile_as("nas.local", "bob")],
        );
        deliver_posted(&mut other);

        assert_eq!(
            current_path_of(&other, other_tab),
            sftp_as("nas.local", "bob", "/"),
            "the second window's tab stays in place and follows the new user"
        );
        assert!(!Arc::ptr_eq(&current_fs_of(&other, other_tab), &retired));
        assert!(Arc::ptr_eq(&current_fs_of(&other, other_tab), &current));
        assert_eq!(
            other
                .services
                .tab_decoration_manager
                .get(&alice)
                .and_then(|d| d.color),
            Some(TagColor::Red),
            "a receiving window does not carry the settings over a second time"
        );
    }

    /// A window whose cloud status icons show every service as connected — the stale state a
    /// window is left in when it misses a refresh. The test state's authentication services hold
    /// no service, so a refresh turns every icon off.
    fn window_with_stale_cloud_icons() -> WindowState {
        use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
        let mut state = create_test_state();
        state.ui.ui_components.cloud_status_icons =
            Some(CloudStatusIcons::detached_for_test([true; 6]));
        state
    }

    fn cloud_icons_of(state: &WindowState) -> [bool; 6] {
        state
            .ui
            .ui_components
            .cloud_status_icons
            .as_ref()
            .expect("the test window has cloud status icons")
            .connected()
    }

    /// **Signing out in one window refreshes the cloud status icons of the other windows**
    /// (#3141). The other window's active tab is local, so the sweep moves nothing there and
    /// nothing else refreshes its status bar; without the refresh in `apply` the icon keeps
    /// showing the service as connected.
    #[test]
    fn sign_out_refreshes_the_cloud_status_icons_of_every_window() {
        take_posted();
        let mut origin = create_test_state();
        let mut other = window_with_stale_cloud_icons();

        FsInvalidationController::invalidate_logged_out(
            &mut origin,
            ORIGIN,
            ServiceType::GoogleDrive,
        );
        deliver_posted(&mut other);

        assert_eq!(cloud_icons_of(&other), [false; 6]);
    }

    /// **Signing in in one window lights the cloud status icon in the other windows** (#3141).
    /// Only the window that ran the sign-in handles `LoginSuccess`; the other window reads the
    /// shared, now signed-in authentication service only when the post makes it refresh.
    #[test]
    fn sign_in_lights_the_cloud_status_icon_of_every_window() {
        use crate::application::auth_services::AuthServices;
        use crate::presentation::components::cloud_status_icons::CloudStatusIcons;
        use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
        take_posted();
        let mut other = create_test_state();
        let mut signed_in = AuthServices::new();
        signed_in.insert(
            ServiceType::Dropbox,
            auth_service_with_token("token", ServiceType::Dropbox),
        );
        other.services.auth_services = Arc::new(signed_in);
        other.ui.ui_components.cloud_status_icons =
            Some(CloudStatusIcons::detached_for_test([false; 6]));

        FsInvalidationController::notify_signed_in(ORIGIN, ServiceType::Dropbox);
        deliver_posted(&mut other);

        assert_eq!(
            cloud_icons_of(&other),
            [false, false, false, true, false, false],
            "the Dropbox icon (the fourth) is lit"
        );
    }

    /// **Losing a session to a failed token refresh in one window turns the cloud status icon off
    /// in the other windows** (#3141). Only the primary window runs the background refresh and
    /// handles `TokenRefreshFailed`.
    #[test]
    fn session_loss_refreshes_the_cloud_status_icons_of_every_window() {
        take_posted();
        let mut other = window_with_stale_cloud_icons();

        FsInvalidationController::notify_session_lost(ORIGIN, ServiceType::Dropbox);
        deliver_posted(&mut other);

        assert_eq!(cloud_icons_of(&other), [false; 6]);
    }

    /// A window whose tree has the OneDrive root expanded with its children listed under the
    /// authentication state of that moment (the Personal sign-in placeholder) — the state a
    /// sign-in or sign-out elsewhere leaves stale (#3152). Returns the window and the root node.
    fn window_with_listed_onedrive_root() -> (WindowState, usize) {
        use crate::domain::file_system::{FileItem, FileType};
        use crate::infrastructure::onedrive_root_filesystem::{
            ONEDRIVE_PERSONAL_PATH, ONEDRIVE_ROOT_PATH,
        };
        use crate::presentation::components::specs::TreeViewOperation;
        use crate::tests::mocks::MockTreeView;
        let dir = |name: &str, path: &str| {
            FileItem::new(
                name.to_string(),
                PathBuf::from(path),
                FileType::Directory,
                0,
                None,
                0,
            )
        };
        let mut state = create_test_state();
        let tree = MockTreeView::new(vec![dir("OneDrive", ONEDRIVE_ROOT_PATH)]);
        let root = tree.root_nodes()[0];
        let children =
            tree.set_children(root, vec![dir("OneDrive Personal", ONEDRIVE_PERSONAL_PATH)]);
        tree.expand_node(root);
        let item_map = &mut state.ui.tree_view_state.item_map;
        item_map.insert(root, VirtualPath::from_string(ONEDRIVE_ROOT_PATH));
        item_map.insert(
            children[0],
            VirtualPath::from_string(ONEDRIVE_PERSONAL_PATH),
        );
        state.ui.tree_view_state.view = Some(Box::new(tree));
        (state, root)
    }

    /// Whether the OneDrive root is back to unlisted, so that the next expansion lists its
    /// children under the current authentication state.
    fn onedrive_root_is_unlisted(state: &WindowState, root: usize) -> bool {
        let tree = state.ui.tree_view_state.view.as_ref().expect("a test tree");
        !tree.is_node_loaded(root)
            && tree.node_children(root).is_empty()
            && state.ui.tree_view_state.item_map.len() == 1
    }

    /// **Signing in to OneDrive in one window resets the OneDrive tree nodes of the other
    /// windows** (#3152). Only the window that signed in rebuilds its own in
    /// `on_odp_login_success`; without the reset in `apply`, the other window keeps the sign-in
    /// placeholder, and selecting it does nothing because the service is already signed in.
    #[test]
    fn sign_in_resets_the_onedrive_tree_root_of_other_windows() {
        take_posted();
        let (mut other, root) = window_with_listed_onedrive_root();

        FsInvalidationController::notify_signed_in(ORIGIN, ServiceType::OneDrivePersonal);
        deliver_posted(&mut other);

        assert!(onedrive_root_is_unlisted(&other, root));
    }

    /// **Signing out of OneDrive resets the OneDrive tree nodes of every window, the one where it
    /// happened included** (#3152). Before, no window did: they all kept the signed-in user's
    /// node and real URL.
    #[test]
    fn sign_out_resets_the_onedrive_tree_root_of_every_window() {
        take_posted();
        let (mut origin, origin_root) = window_with_listed_onedrive_root();
        let (mut other, other_root) = window_with_listed_onedrive_root();

        FsInvalidationController::invalidate_logged_out(
            &mut origin,
            ORIGIN,
            ServiceType::OneDrivePersonal,
        );
        deliver_posted(&mut other);

        assert!(
            onedrive_root_is_unlisted(&origin, origin_root),
            "the window that signed out"
        );
        assert!(
            onedrive_root_is_unlisted(&other, other_root),
            "the other window"
        );
    }

    /// The Microsoft 365 sign-in and sign-out report as SharePoint, whose authentication also
    /// opens OneDrive for Business, so they reset the OneDrive nodes too (#3152).
    #[test]
    fn microsoft365_sign_in_and_out_reset_the_onedrive_tree_root() {
        take_posted();
        let (mut signed_in, signed_in_root) = window_with_listed_onedrive_root();
        FsInvalidationController::notify_signed_in(ORIGIN, ServiceType::SharePoint);
        deliver_posted(&mut signed_in);
        assert!(
            onedrive_root_is_unlisted(&signed_in, signed_in_root),
            "sign-in"
        );

        let (mut origin, origin_root) = window_with_listed_onedrive_root();
        FsInvalidationController::invalidate_logged_out(
            &mut origin,
            ORIGIN,
            ServiceType::SharePoint,
        );
        take_posted();
        assert!(onedrive_root_is_unlisted(&origin, origin_root), "sign-out");
    }

    /// A sign-in state change of a service the OneDrive nodes are not built from leaves them
    /// listed: resetting them would collapse an expanded OneDrive root for nothing (#3152).
    #[test]
    fn other_services_leave_the_onedrive_tree_root_listed() {
        take_posted();
        let (mut other, root) = window_with_listed_onedrive_root();
        FsInvalidationController::notify_signed_in(ORIGIN, ServiceType::Dropbox);
        deliver_posted(&mut other);
        assert!(!onedrive_root_is_unlisted(&other, root), "Dropbox sign-in");

        let (mut origin, origin_root) = window_with_listed_onedrive_root();
        FsInvalidationController::invalidate_logged_out(&mut origin, ORIGIN, ServiceType::Dropbox);
        take_posted();
        assert!(
            !onedrive_root_is_unlisted(&origin, origin_root),
            "Dropbox sign-out"
        );
    }

    /// Locks the tree selection (#1898) on the OneDrive root's first child, or on the root itself
    /// with `on_root`, and returns whether the lock survives a OneDrive sign-in in another window.
    fn lock_survives_a_sign_in_elsewhere(on_root: bool) -> bool {
        take_posted();
        let (mut other, root) = window_with_listed_onedrive_root();
        {
            let tree = other.ui.tree_view_state.view.as_ref().expect("a test tree");
            let target = if on_root {
                root
            } else {
                tree.node_children(root)[0]
            };
            tree.select_node(target);
        }
        other.ui.tree_view_state.locked = true;

        FsInvalidationController::notify_signed_in(ORIGIN, ServiceType::OneDrivePersonal);
        deliver_posted(&mut other);

        assert!(onedrive_root_is_unlisted(&other, root));
        TreeController::is_locked(&other)
    }

    /// **A reset that removes the node the tree selection is locked on clears the lock** (#3152,
    /// #1898), as a diff that removes it does. Left locked, the tree would stop following the pane
    /// with the selection moved up to the OneDrive root, and Enter would open the root.
    #[test]
    fn a_reset_that_removes_the_locked_node_clears_the_tree_lock() {
        assert!(!lock_survives_a_sign_in_elsewhere(false));
    }

    /// A lock on the OneDrive root itself survives the reset: the root stays, so the lock still
    /// has its target (the control of the test above).
    #[test]
    fn a_lock_on_the_onedrive_root_itself_survives_the_reset() {
        assert!(lock_survives_a_sign_in_elsewhere(true));
    }

    /// **A session lost to a failed token refresh leaves the OneDrive tree nodes listed** (#3152),
    /// like the tabs: it is not the user's intention and can follow a temporary network hiccup
    /// (`handle_token_refresh_failed`). Pins that `SessionLost` is not folded into the `SignedIn`
    /// arm.
    #[test]
    fn session_loss_leaves_the_onedrive_tree_root_listed() {
        take_posted();
        let (mut other, root) = window_with_listed_onedrive_root();
        FsInvalidationController::notify_session_lost(ORIGIN, ServiceType::OneDrivePersonal);
        deliver_posted(&mut other);
        assert!(!onedrive_root_is_unlisted(&other, root));
    }

    /// A sign-in and a lost session are posted to every other window and not to the one where
    /// they happened, which has refreshed its own icons (#3141).
    #[test]
    fn sign_in_and_session_loss_are_posted_to_the_other_windows_only() {
        for (notify, expected) in [
            (
                FsInvalidationController::notify_signed_in as fn(HWND, ServiceType),
                "SignedIn(Box)",
            ),
            (
                FsInvalidationController::notify_session_lost,
                "SessionLost(Box)",
            ),
        ] {
            take_posted();
            notify(ORIGIN, ServiceType::Box);
            let posted = take_posted();
            assert_eq!(posted.len(), 1, "one post for one other window");
            let (hwnd, AppMessage::HeldFsChanged { change }) = &posted[0] else {
                panic!("only HeldFsChanged is posted");
            };
            assert_eq!(*hwnd, OTHER);
            assert_eq!(format!("{change:?}"), expected);
        }
    }

    /// The window where the operation happened is not among the destinations — it applies the
    /// change itself, and a post to it would sweep its tabs a second time.
    #[test]
    fn broadcast_targets_exclude_the_origin() {
        let (a, b, c) = (HWND(1 as _), HWND(2 as _), HWND(3 as _));
        assert_eq!(broadcast_targets(vec![a, b, c], b), vec![a, c]);
        assert_eq!(broadcast_targets(vec![b], b), Vec::<HWND>::new());
    }

    /// Puts the tab `tab_index` into a state where it has `path` open with `fs`.
    fn open_tab_on(
        state: &mut WindowState,
        tab_index: usize,
        path: VirtualPath,
        fs: Arc<dyn FileSystem>,
    ) {
        let nav = &mut state.ui.pane_manager.panes[0].tabs[tab_index].navigator;
        nav.set_current_path_for_test(path);
        nav.set_current_fs_for_test(fs);
    }

    /// When a background tab is set aside, the `entry_fs` (#1445) that the tab's role items hold is
    /// also discarded from the resolution layer. Without calling `roles_updater.clear`, the
    /// archive FS's `Arc` would remain in the items, and this fails.
    #[test]
    fn background_relocation_drops_role_items_holding_the_filesystem() {
        use crate::application::roles_updater::{RoleEntryFs, RoleItem};
        let mut state = create_test_state();
        let held: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(&mut state, background, sftp("nas.local", 22), held.clone());
        let view_id = state.ui.pane_manager.panes[0].tabs[background].view_id;
        state.ui.roles_updater.set_items(
            view_id,
            vec![RoleItem {
                index: 0,
                path: "a.zip/p.png".into(),
                file_type: crate::domain::file_system::FileType::File,
                name: "p.png".into(),
                is_virtual: true,
                thumb_size: 96,
                entry_fs: Some(RoleEntryFs(held.clone())),
                remote_icon_mime: None,
            }],
            |_| {},
        );
        assert!(state.ui.roles_updater.has_view(view_id));
        let before = Arc::strong_count(&held);

        FsInvalidationController::relocate_background_tab(
            &mut state,
            0,
            background,
            FsInvalidationController::home(),
            "test",
        );

        assert!(!state.ui.roles_updater.has_view(view_id));
        assert!(
            Arc::strong_count(&held) < before,
            "the FS the items held must be released"
        );
    }

    fn current_fs_of(state: &WindowState, tab_index: usize) -> Arc<dyn FileSystem> {
        state.ui.pane_manager.panes[0].tabs[tab_index]
            .navigator
            .get_current_fs()
    }

    fn current_path_of(state: &WindowState, tab_index: usize) -> VirtualPath {
        state.ui.pane_manager.panes[0].tabs[tab_index]
            .navigator
            .get_current_path()
            .clone()
    }

    /// **A background tab lets go of the FS it was holding, on the spot** (the main point of
    /// #1593).
    ///
    /// What is checked is not only the path but down to the identity of the `Arc`. If the path has
    /// become Home but the old FS is still held, running jobs and later operations can keep using
    /// it — the very defect "an invalidated FS remains in a background tab" would remain.
    #[test]
    fn background_tab_on_an_invalidated_endpoint_lets_go_of_its_filesystem() {
        let mut state = create_test_state();
        let released: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            released.clone(),
        );
        assert_ne!(
            background, 0,
            "the set-aside target is the background tab (the active one stays 0)"
        );

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert_eq!(
            current_path_of(&state, background),
            FsInvalidationController::home(),
            "the background tab is set aside to Home"
        );
        assert!(
            !Arc::ptr_eq(&current_fs_of(&state, background), &released),
            "must not keep holding the FS of the released connection"
        );
    }

    /// **The result of a listing that started just before the set-aside does not, arriving later,
    /// pull the tab back to the old connection** (PR#1601 review P1).
    ///
    /// `handle_list_dir_complete` looks up all panes x all tabs by job_id and applies it, so
    /// `commit_navigation` runs even on a hidden tab and puts `current_path` / `current_fs` back
    /// to the result's. Running I/O is allowed to run to completion by convention (an acceptance
    /// criterion), so this completion does happen in practice. **If the set-aside had not dropped
    /// the in-flight, this is where the old FS would be revived.**
    ///
    /// What is checked is not "`in_flight_listing` is None" but **the result of actually feeding
    /// in the completion**. With the former alone, it would slip through if the check changed to a
    /// condition other than job_id.
    #[test]
    fn a_listing_that_finishes_after_the_sweep_cannot_pull_the_tab_back() {
        use crate::application::job_manager::ListDirCompletion;
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::presentation::windows::window_state::{
            DirectoryListingController, NavigationController,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // submitting a listing needs a JobManager
        let released: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            released.clone(),
        );

        // Build the state where a listing is running just before the set-aside by actually
        // submitting a job (hardcoding the job_id would make the counterpart of the check not the
        // real one). Submission is done against the active tab, so bring it to the front once and
        // then return it to the background. The completion notification goes via `HWND`, so it is
        // not delivered automatically in tests, and the in-flight stays set.
        state.ui.pane_manager.panes[0].set_active_tab_index(background);
        NavigationController::navigate_refresh(&mut state, 0, None);
        let job = state.ui.pane_manager.panes[0].tabs[background]
            .in_flight_listing
            .expect("a listing should have been submitted");
        state.ui.pane_manager.panes[0].set_active_tab_index(0);

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        // The listing that started before the disconnect has now returned successfully.
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND::default(),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: sftp("nas.local", 22),
                result: Ok(PreparedListing {
                    path: sftp("nas.local", 22),
                    fs: released.clone(),
                    items: Vec::new(),
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: None,
                }),
            },
        );

        assert_eq!(
            current_path_of(&state, background),
            FsInvalidationController::home(),
            "a late-arriving listing result must not return the tab to the old connection"
        );
        assert!(
            !Arc::ptr_eq(&current_fs_of(&state, background), &released),
            "a late-arriving listing result must not make it hold the old FS again"
        );
    }

    /// Tabs unrelated to the invalidation are not touched. Since all tabs are scanned, whether
    /// others get swept in is pinned down explicitly.
    #[test]
    fn tabs_elsewhere_are_left_alone() {
        let mut state = create_test_state();
        let untouched: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let other = state.ui.pane_manager.panes[0].add_tab(sftp("other.local", 22));
        open_tab_on(
            &mut state,
            other,
            sftp("other.local", 22),
            untouched.clone(),
        );

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert_eq!(current_path_of(&state, other), sftp("other.local", 22));
        assert!(Arc::ptr_eq(&current_fs_of(&state, other), &untouched));
    }

    /// Makes `fs` the current instance of the reconnected endpoint (in place of the holder's
    /// re-registration).
    fn reconnect(state: &mut WindowState, host: &str, port: u16, fs: Arc<dyn FileSystem>) {
        state.ui.pane_manager.panes[0]
            .sftp_connections
            .inject_for_test(host, port, fs);
    }

    /// **A background tab reconnected to the same endpoint holds the new instance, keeping the
    /// same place** (#2877).
    ///
    /// The old instance has already been retired by the holder, so if it were kept, the listing on
    /// switching would become `FileSystemRetired`. Unlike a disconnect, the place has not
    /// vanished, so it is not set aside to Home.
    #[test]
    fn background_tab_on_a_reconnected_endpoint_is_rebound_in_place() {
        let mut state = create_test_state();
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            retired.clone(),
        );
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile("nas.local", 22)],
        );

        assert_eq!(
            current_path_of(&state, background),
            sftp("nas.local", 22),
            "it was merely reconnected, so the place is not moved"
        );
        assert!(
            Arc::ptr_eq(&current_fs_of(&state, background), &current),
            "must not keep holding the retired old instance"
        );
    }

    /// **A listing that started on the old instance just before the rebinding does not, arriving
    /// later, return the tab to the old instance** (#2877; the same type as the set-aside's
    /// PR#1601 review P1). It is checked by actually feeding in the completion.
    #[test]
    fn a_listing_on_the_old_instance_that_finishes_after_the_rebind_cannot_restore_it() {
        use crate::application::job_manager::ListDirCompletion;
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::presentation::windows::window_state::{
            DirectoryListingController, NavigationController,
        };

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // submitting a listing needs a JobManager
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            retired.clone(),
        );
        // Build the state where a listing is running on the old instance by actually submitting a
        // job.
        state.ui.pane_manager.panes[0].set_active_tab_index(background);
        NavigationController::navigate_refresh(&mut state, 0, None);
        let job = state.ui.pane_manager.panes[0].tabs[background]
            .in_flight_listing
            .expect("a listing should have been submitted");
        state.ui.pane_manager.panes[0].set_active_tab_index(0);
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile("nas.local", 22)],
        );

        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND::default(),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: sftp("nas.local", 22),
                result: Ok(PreparedListing {
                    path: sftp("nas.local", 22),
                    fs: retired.clone(),
                    items: Vec::new(),
                    kind: NavKind::Replace,
                    target_name: None,
                    target_path: None,
                    sorted_natural: None,
                }),
            },
        );

        assert!(
            Arc::ptr_eq(&current_fs_of(&state, background), &current),
            "a late-arriving listing result must not make it hold the old instance again"
        );
    }

    /// **A move into a reconnected endpoint that already reads the instance the holder kept is
    /// not cancelled** (#3058 PR review P2). A reconnection with the same user and credentials
    /// keeps the cached instance, and it is posted to every window: cancelling here would undo
    /// another window's move to a place that is still valid.
    #[test]
    fn a_tab_moving_into_a_reconnected_endpoint_keeps_a_listing_on_the_current_instance() {
        use crate::application::job_manager::JobId;

        let mut state = create_test_state();
        let local = VirtualPath::from_string("C:\\work");
        let background = state.ui.pane_manager.panes[0].add_tab(local.clone());
        open_tab_on(
            &mut state,
            background,
            local,
            Arc::new(MockFileSystem::new(vec![])),
        );
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());
        // The move to SFTP is already reading the instance the holder kept.
        let job = JobId::from_raw(4243);
        let tab = &mut state.ui.pane_manager.panes[0].tabs[background];
        tab.in_flight_listing = Some(job);
        tab.in_flight_listing_path = Some((job, sftp("nas.local", 22)));
        tab.in_flight_listing_fs = Some((job, Arc::downgrade(&current)));

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile("nas.local", 22)],
        );

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[background].in_flight_listing,
            Some(job),
            "a move on the instance that was kept is not cancelled"
        );
    }

    /// **A tab moving into this connection from another place also discards the listing on the
    /// old instance** (#2877 PR review P2). The current location is still the move origin, so
    /// narrowing by the current location alone would miss it, and a late-arriving completion would
    /// set the retired FS as the current FS in `commit_navigation`. The counterpart of the test
    /// above: the noted file system is the replaced one.
    #[test]
    fn a_tab_moving_into_a_reconnected_endpoint_drops_the_listing_on_the_old_instance() {
        use crate::application::job_manager::{JobId, ListDirCompletion};
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::presentation::windows::window_state::DirectoryListingController;

        let mut state = create_test_state();
        let local = VirtualPath::from_string("C:\\work");
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(local.clone());
        open_tab_on(&mut state, background, local.clone(), local_fs.clone());
        // A listing for a move to SFTP is running on the old instance (the request destination is
        // noted as a pair with the JobId).
        let job = JobId::from_raw(4242);
        let tab = &mut state.ui.pane_manager.panes[0].tabs[background];
        tab.in_flight_listing = Some(job);
        tab.in_flight_listing_path = Some((job, sftp("nas.local", 22)));
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        tab.in_flight_listing_fs = Some((job, Arc::downgrade(&retired)));
        reconnect(
            &mut state,
            "nas.local",
            22,
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile("nas.local", 22)],
        );

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[background].in_flight_listing, None,
            "the listing of the move in progress is running on the old instance, so it is discarded"
        );
        DirectoryListingController::handle_list_dir_complete(
            &mut state,
            HWND::default(),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: sftp("nas.local", 22),
                result: Ok(PreparedListing {
                    path: sftp("nas.local", 22),
                    fs: retired.clone(),
                    items: Vec::new(),
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: None,
                }),
            },
        );
        assert_eq!(
            current_path_of(&state, background),
            local,
            "the move is canceled"
        );
        assert!(
            Arc::ptr_eq(&current_fs_of(&state, background), &local_fs),
            "a late-arriving listing result must not make it hold the retired FS"
        );
    }

    /// **The active tab is rebound and then listed again. The listing that was running on the old
    /// instance is replaced by a new listing** (#2877). `navigate_refresh` skips submission when a
    /// listing is in progress, so if the old listing were left, it would not be listed again and
    /// its completion would put the old instance back.
    #[test]
    fn active_tab_on_a_reconnected_endpoint_relists_on_the_new_instance() {
        use crate::presentation::windows::window_state::NavigationController;

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // submitting a listing needs a JobManager
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(&mut state, 0, sftp("nas.local", 22), retired);
        NavigationController::navigate_refresh(&mut state, 0, None);
        let old_job = state.ui.pane_manager.panes[0]
            .active_tab()
            .in_flight_listing
            .expect("a listing should have been submitted on the old instance");
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile("nas.local", 22)],
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(Arc::ptr_eq(&tab.navigator.get_current_fs(), &current));
        assert_eq!(tab.navigator.get_current_path(), &sftp("nas.local", 22));
        let new_job = tab
            .in_flight_listing
            .expect("a re-listing should have been submitted on the new instance");
        assert_ne!(
            new_job, old_job,
            "the listing on the old instance must not be left"
        );
    }

    /// **A background tab of a search result rooted at a connection is also rebound, and no
    /// listing (search scan) is submitted** (#2877). The old search FS holds a retired base, so it
    /// cannot be kept. On the other hand, the scan of a background tab is left to `refresh_pane`
    /// on switching — running it here would fully scan the remote for a search that is not
    /// displayed.
    #[test]
    fn background_search_tab_rooted_at_a_reconnected_endpoint_is_rebound_without_listing() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let search = VirtualPath::Search {
            base: Box::new(sftp("nas.local", 22)),
            query: Box::new(SearchQuery::new("report")),
        };
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(search.clone());
        open_tab_on(&mut state, background, search.clone(), retired.clone());
        reconnect(
            &mut state,
            "nas.local",
            22,
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile("nas.local", 22)],
        );

        assert_eq!(current_path_of(&state, background), search);
        assert!(
            !Arc::ptr_eq(&current_fs_of(&state, background), &retired),
            "must not keep holding the old search FS that holds the retired base"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs[background]
                .in_flight_listing
                .is_none(),
            "no scan is submitted for a background search tab"
        );
    }

    /// **An active search tab whose base is still the current instance is not searched again**
    /// (#3058, self-review). Every connection made through a connect dialog is passed through the
    /// rebinding and posted to every window, including one that kept the cached instance. The
    /// search FS is rebuilt on every resolution, so comparing it as it is would always report a
    /// change: another window's search would redo its remote scan and lose its results.
    #[test]
    fn an_active_search_tab_on_an_unchanged_base_is_not_searched_again() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // a re-search would be submitted as a job
        let search = VirtualPath::Search {
            base: Box::new(sftp("nas.local", 22)),
            query: Box::new(SearchQuery::new("report")),
        };
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());
        let placeholder: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(&mut state, 0, search.clone(), placeholder);
        // Bind the tab to a search FS built over the current instance, as a listing would.
        assert!(
            state.ui.pane_manager.panes[0].tabs[0]
                .navigator
                .rebind_current_fs()
        );
        let bound = current_fs_of(&state, 0);

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile("nas.local", 22)],
        );

        assert!(
            Arc::ptr_eq(&current_fs_of(&state, 0), &bound),
            "the search FS over the current instance is kept"
        );
        assert!(
            state.ui.pane_manager.panes[0].tabs[0]
                .in_flight_listing
                .is_none(),
            "the search scan is not redone"
        );
    }

    /// **An S3 path that omits the access key ID is also a target of the registration for its
    /// host:port** (#2877). The holder reads that path as "if there is one registration, that
    /// one", so comparing by identity alone would miss it in both the set-aside and the rebinding
    /// and keep holding the retired FS. Another host and another scheme (http) are not swept in.
    #[test]
    fn an_s3_path_without_the_access_key_matches_the_registration_on_its_endpoint() {
        let s3 = |host: &str, user: &str, secure: bool| VirtualPath::S3 {
            host: host.to_string(),
            port: 443,
            user: user.to_string(),
            path: "/bucket".to_string(),
            secure,
        };
        let registered = FsInvalidation::Endpoints(vec![
            crate::infrastructure::s3_filesystem::endpoint_profile("s3.local", 443, "AKIA1", true),
        ]);

        assert!(registered.matches(&s3("s3.local", "AKIA1", true)));
        assert!(registered.matches(&s3("s3.local", "", true)));
        assert!(!registered.matches(&s3("s3.local", "AKIA2", true)));
        assert!(!registered.matches(&s3("other.local", "", true)));
        assert!(!registered.matches(&s3("s3.local", "", false)));
    }

    /// **A Seafile path that omits the user and a MEGA path that omits the sign-in name are also
    /// targets of the registration for their endpoint** (#2885; the same reason as S3). Another
    /// account, another host and another scheme are not swept in.
    #[test]
    fn seafile_and_mega_paths_without_the_account_match_the_registration_on_their_endpoint() {
        use crate::infrastructure::{mega_filesystem, seafile_filesystem};
        let seafile = |host: &str, user: &str, secure: bool| VirtualPath::Seafile {
            host: host.to_string(),
            port: 443,
            user: user.to_string(),
            path: "/repo".to_string(),
            secure,
        };
        let registered = FsInvalidation::Endpoints(vec![seafile_filesystem::endpoint_profile(
            "sf.local",
            443,
            "a@example.com",
            true,
        )]);
        assert!(registered.matches(&seafile("sf.local", "a@example.com", true)));
        assert!(registered.matches(&seafile("sf.local", "", true)));
        assert!(!registered.matches(&seafile("sf.local", "b@example.com", true)));
        assert!(!registered.matches(&seafile("other.local", "", true)));
        assert!(!registered.matches(&seafile("sf.local", "", false)));

        let mega = |user: &str| VirtualPath::Mega {
            user: user.to_string(),
            path: "/AbCd1234".to_string(),
        };
        let registered =
            FsInvalidation::Endpoints(vec![mega_filesystem::endpoint_profile("a@example.com")]);
        assert!(registered.matches(&mega("a@example.com")));
        assert!(registered.matches(&mega("")));
        assert!(!registered.matches(&mega("b@example.com")));
    }

    /// **The active tab of the pane about to be moved is not listed again even when rebound**
    /// (#2877). `navigate_after_connect` submits a move right afterward, so submitting a listing
    /// here would only be canceled (for a search-result tab it would start a full remote scan and
    /// throw it away). The rebinding itself is done.
    #[test]
    fn the_tab_about_to_navigate_is_rebound_without_relisting() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(&mut state, 0, sftp("nas.local", 22), retired);
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected_before_navigation(
            &mut state,
            HWND::default(),
            &[sftp_profile("nas.local", 22)],
            0,
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(Arc::ptr_eq(&tab.navigator.get_current_fs(), &current));
        assert!(
            tab.in_flight_listing.is_none(),
            "it is left to the move that follows, and no re-listing is submitted"
        );
    }

    /// The rebinding applies only to tabs of the reconnected endpoint. Tabs of another endpoint
    /// and tabs already holding the current instance (no replacement happened) are not touched,
    /// in-progress listing included.
    #[test]
    fn rebinding_leaves_other_endpoints_and_current_instances_alone() {
        let mut state = create_test_state();
        let untouched: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let other = state.ui.pane_manager.panes[0].add_tab(sftp("other.local", 22));
        open_tab_on(
            &mut state,
            other,
            sftp("other.local", 22),
            untouched.clone(),
        );
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let up_to_date = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            up_to_date,
            sftp("nas.local", 22),
            current.clone(),
        );
        reconnect(&mut state, "nas.local", 22, current.clone());
        let listing = crate::application::job_manager::JobId::from_raw(4242);
        state.ui.pane_manager.panes[0].tabs[up_to_date].in_flight_listing = Some(listing);

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile("nas.local", 22)],
        );

        assert!(Arc::ptr_eq(&current_fs_of(&state, other), &untouched));
        assert_eq!(current_path_of(&state, other), sftp("other.local", 22));
        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[up_to_date].in_flight_listing,
            Some(listing),
            "the listing of a tab where no replacement happened is not discarded"
        );
    }

    /// The active tab is set aside by an ordinary navigation (i.e. with a listing). The commit is
    /// at listing completion, so what can be observed here is only up to "the move was submitted".
    #[test]
    fn active_tab_on_an_invalidated_endpoint_navigates_away() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // submitting a listing needs a JobManager
        let released: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(&mut state, 0, sftp("nas.local", 22), released);

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .in_flight_listing
                .is_some(),
            "a move (= the Home listing) should have been submitted for the active tab"
        );
    }

    /// Builds the state where, on the tab `tab_index`, the listing for a move to `requested` is
    /// running as `job`.
    fn start_moving_into(
        state: &mut WindowState,
        tab_index: usize,
        job: crate::application::job_manager::JobId,
        requested: VirtualPath,
    ) {
        let tab = &mut state.ui.pane_manager.panes[0].tabs[tab_index];
        tab.in_flight_listing = Some(job);
        tab.in_flight_listing_path = Some((job, requested));
    }

    /// Feeds in the completion of `job`'s listing having finished reading `path` with `fs`.
    fn complete_listing(
        state: &mut WindowState,
        job: crate::application::job_manager::JobId,
        path: VirtualPath,
        fs: Arc<dyn FileSystem>,
    ) {
        use crate::application::job_manager::ListDirCompletion;
        use crate::application::navigator::{NavKind, PreparedListing};
        use crate::presentation::windows::window_state::DirectoryListingController;

        DirectoryListingController::handle_list_dir_complete(
            state,
            HWND::default(),
            ListDirCompletion {
                job_id: job,
                pane_index: 0,
                path: path.clone(),
                result: Ok(PreparedListing {
                    path,
                    fs,
                    items: Vec::new(),
                    kind: NavKind::Push,
                    target_name: None,
                    target_path: None,
                    sorted_natural: None,
                }),
            },
        );
    }

    /// **A background tab moving from another place into the disconnected destination discards the
    /// listing and stays at the move origin** (#2889). Narrowing by the current location alone
    /// would miss it, and the late-arriving completion of a listing that ran to completion on a
    /// session on loan, which `retire` does not take away, sets the retired FS as the current FS
    /// in `commit_navigation` (reproduced on a real SFTP machine).
    #[test]
    fn a_background_tab_moving_into_an_invalidated_endpoint_stays_where_it_is() {
        use crate::application::job_manager::JobId;

        let mut state = create_test_state();
        let local = VirtualPath::from_string("C:\\work");
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(local.clone());
        open_tab_on(&mut state, background, local.clone(), local_fs.clone());
        let job = JobId::from_raw(4243);
        start_moving_into(&mut state, background, job, sftp("nas.local", 22));

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[background].in_flight_listing, None,
            "the listing of the move in progress is running on the released FS, so it is discarded"
        );
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        complete_listing(&mut state, job, sftp("nas.local", 22), retired);
        assert_eq!(
            current_path_of(&state, background),
            local,
            "the move is canceled and it stays at the move origin (it is not set aside to Home)"
        );
        assert!(
            Arc::ptr_eq(&current_fs_of(&state, background), &local_fs),
            "a late-arriving listing result must not make it hold the retired FS"
        );
    }

    /// **The active tab also cancels the move and lists the current location it stayed at again**
    /// (#2889). Merely discarding the move's listing would leave "Loading…" displayed with nothing
    /// coming.
    #[test]
    fn an_active_tab_moving_into_an_invalidated_endpoint_relists_where_it_is() {
        use crate::application::job_manager::JobId;

        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state); // submitting a re-listing needs a JobManager
        let local = VirtualPath::from_string("C:\\work");
        let local_fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(&mut state, 0, local.clone(), local_fs.clone());
        let old_job = JobId::from_raw(4244);
        start_moving_into(&mut state, 0, old_job, sftp("nas.local", 22));

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        let new_job = tab
            .in_flight_listing
            .expect("a re-listing of the current location it stayed at should have been submitted");
        assert_ne!(new_job, old_job, "the move's listing must not be left");
        assert_eq!(
            tab.in_flight_listing_path.as_ref().map(|(_, p)| p),
            Some(&local),
            "what is listed again is the current location, not the move destination"
        );
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        complete_listing(&mut state, old_job, sftp("nas.local", 22), retired);
        assert_eq!(current_path_of(&state, 0), local);
        assert!(Arc::ptr_eq(&current_fs_of(&state, 0), &local_fs));
    }

    /// **A sign-out also goes through the same sweep entrance** (an acceptance criterion of #1593).
    /// If it took a different route from a connection disconnect, only one would be fixed and the
    /// same hole would remain.
    #[test]
    fn cloud_logout_sweeps_background_tabs_the_same_way() {
        let mut state = create_test_state();
        let released: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let cloud = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home/work".to_string(),
        };
        let background = state.ui.pane_manager.panes[0].add_tab(cloud.clone());
        open_tab_on(&mut state, background, cloud, released.clone());

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::CloudService(ServiceType::Dropbox),
        );

        assert_eq!(
            current_path_of(&state, background),
            FsInvalidationController::home()
        );
        assert!(!Arc::ptr_eq(&current_fs_of(&state, background), &released));
    }

    /// **A Microsoft 365 sign-out also sweeps the OneDrive for Business tabs.** One authentication
    /// opens both, so sweeping only SharePoint would leave the OneDrive tabs in a place where
    /// nothing can be operated. Personal OneDrive is a separate account, so it is not swept in.
    #[test]
    fn logging_out_of_microsoft_365_sweeps_both_services_it_covers() {
        let mut state = create_test_state();
        let business = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user/Documents".to_string(),
        };
        let personal = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };
        let business_tab = state.ui.pane_manager.panes[0].add_tab(business.clone());
        open_tab_on(
            &mut state,
            business_tab,
            business,
            Arc::new(MockFileSystem::new(vec![])),
        );
        let personal_tab = state.ui.pane_manager.panes[0].add_tab(personal.clone());
        open_tab_on(
            &mut state,
            personal_tab,
            personal.clone(),
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::invalidate_logged_out(
            &mut state,
            HWND::default(),
            ServiceType::SharePoint,
        );

        assert_eq!(
            current_path_of(&state, business_tab),
            FsInvalidationController::home(),
            "OneDrive for Business, opened with the same authentication, is also set aside"
        );
        assert_eq!(
            current_path_of(&state, personal_tab),
            personal,
            "personal OneDrive is a separate account, so it is not swept in"
        );
    }

    /// The **label** of a set-aside tab is rebuilt too. A background tab is not listed, so unless
    /// it is updated here only the tab bar would keep pointing at the released destination.
    #[test]
    fn a_relocated_background_tab_reports_its_new_name() {
        crate::tests::i18n::init_i18n();
        let mut state = create_test_state();
        let background = state.ui.pane_manager.panes[0].add_tab(sftp("nas.local", 22));
        open_tab_on(
            &mut state,
            background,
            sftp("nas.local", 22),
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::invalidate(
            &mut state,
            HWND::default(),
            &FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]),
        );

        assert_eq!(
            state.ui.pane_manager.panes[0].tabs[background].get_name(),
            crate::fl!("tree-home"),
            "the label should point at the set-aside destination (Home)"
        );
    }

    fn sftp_as(host: &str, user: &str, path: &str) -> VirtualPath {
        VirtualPath::Sftp {
            host: host.to_string(),
            port: 22,
            user: user.to_string(),
            path: path.to_string(),
        }
    }

    fn sftp_profile_as(host: &str, user: &str) -> ConnectionProfile {
        crate::infrastructure::sftp_filesystem::endpoint_profile(host, 22, user)
    }

    /// **For a tab reconnected as a different user, only the places of that connection, among the
    /// current location and the history, get the new user** (#2886). The position, other places
    /// and the places of other connections do not move.
    ///
    /// The rebinding (#2877) swaps only the FS, so if left alone the address field, the labels and
    /// "Back" would keep showing the old user (while the real thing works with the new
    /// credentials).
    #[test]
    fn a_tab_reconnected_as_another_user_shows_the_new_user_in_place_and_history() {
        let mut state = create_test_state();
        let here = sftp_as("nas.local", "alice", "/home/alice");
        let retired: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(here.clone());
        open_tab_on(&mut state, background, here.clone(), retired);
        let elsewhere = sftp_as("other.local", "alice", "/");
        assert!(
            state.ui.pane_manager.panes[0].tabs[background]
                .navigator
                .adopt_history(
                    vec![
                        sftp_as("nas.local", "alice", "/"),
                        physical("C:\\work"),
                        elsewhere.clone(),
                        here,
                    ],
                    3,
                )
        );
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile_as("nas.local", "bob")],
        );

        let nav = &state.ui.pane_manager.panes[0].tabs[background].navigator;
        assert_eq!(
            nav.get_current_path(),
            &sftp_as("nas.local", "bob", "/home/alice"),
            "the path on the server stays as it is, and only the user changes"
        );
        let (stack, index) = nav.get_history();
        assert_eq!(
            stack,
            &[
                sftp_as("nas.local", "bob", "/"),
                physical("C:\\work"),
                elsewhere,
                sftp_as("nas.local", "bob", "/home/alice"),
            ],
            "the history of other connections and of local places is not moved"
        );
        assert_eq!(index, 3);
        assert!(Arc::ptr_eq(&nav.get_current_fs(), &current));
    }

    /// A config store that simply returns what was saved.
    struct MemoryConfigStore(std::sync::Mutex<crate::domain::config::AppConfig>);

    impl crate::domain::config::ConfigStore for MemoryConfigStore {
        fn load(&self) -> crate::domain::config::AppConfig {
            self.0.lock().unwrap().clone()
        }
        fn save(
            &self,
            config: &crate::domain::config::AppConfig,
        ) -> Result<(), Box<dyn std::error::Error>> {
            *self.0.lock().unwrap() = config.clone();
            Ok(())
        }
    }

    /// **When reconnecting as a different user, the per-location settings of that connection (tab
    /// decoration, per-folder view, cursor memory) move to the new user's URL and are saved too**
    /// (#2886). The settings of other connections do not move.
    ///
    /// If they were not moved, the moment the current location is rewritten, the color, name, sort
    /// order and cursor position would come off the open tabs. The path includes a space, to check
    /// that the keys also match across the canonical URL round trip (encoding).
    #[test]
    fn location_settings_on_the_endpoint_move_to_the_new_user() {
        use crate::domain::config::{AppConfig, ConfigStore, ViewProperties};
        use crate::domain::tag::TagColor;

        let mut state = create_test_state();
        let alice = sftp_as("nas.local", "alice", "/home/my docs").to_canonical_url();
        let bob = sftp_as("nas.local", "bob", "/home/my docs").to_canonical_url();
        let other = sftp_as("other.local", "alice", "/").to_canonical_url();
        let store = Arc::new(MemoryConfigStore(std::sync::Mutex::new(AppConfig {
            folder_views: Some(std::collections::BTreeMap::from([
                (
                    alice.clone(),
                    ViewProperties {
                        sort_role: Some("size".to_string()),
                        ..Default::default()
                    },
                ),
                (other.clone(), ViewProperties::default()),
            ])),
            ..Default::default()
        })));
        state.services.config_repository = Some(store.clone());
        let decorations = state.services.tab_decoration_manager.clone();
        decorations.set_color(&alice, Some(TagColor::Red));
        decorations.set_color(&other, Some(TagColor::Blue));
        state.services.history_manager.record_cursor(
            alice.clone(),
            crate::domain::config::SavedCursorPosition {
                name: "a.txt".to_string(),
                index: Some(3),
                scroll_offset: None,
            },
        );

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile_as("nas.local", "bob")],
        );

        assert_eq!(
            decorations.get(&alice),
            None,
            "the old user's decoration is not left"
        );
        assert_eq!(
            decorations.get(&bob).and_then(|d| d.color),
            Some(TagColor::Red)
        );
        assert_eq!(
            decorations.get(&other).and_then(|d| d.color),
            Some(TagColor::Blue),
            "another connection is not moved"
        );
        assert!(
            store
                .load()
                .tab_decorations
                .is_some_and(|entries| entries.iter().any(|e| e.path == bob)),
            "the move of the decoration is saved immediately"
        );
        let saved = store.load();
        assert!(saved.folder_view(&alice).is_none());
        assert_eq!(
            saved.folder_view(&bob).and_then(|p| p.sort_role.as_deref()),
            Some("size")
        );
        assert!(saved.folder_view(&other).is_some());
        let history = &state.services.history_manager;
        assert_eq!(history.remembered_cursor(&alice), None);
        assert_eq!(
            history.remembered_cursor(&bob).and_then(|p| p.index),
            Some(3)
        );
    }

    /// **The color and name of a search-result tab also move to the new URL when the base
    /// connection's user changes** (#2886, PR#2899 review P2). The key begins with `search://…`
    /// and the base's scheme is not at the start, so narrowing by scheme would miss it. The tab
    /// side looks up the decoration with the new URL whose base was rewritten.
    #[test]
    fn a_search_tab_decoration_moves_to_the_new_user() {
        use crate::domain::tag::TagColor;
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let search_on = |user: &str| {
            VirtualPath::Search {
                base: Box::new(sftp_as("nas.local", user, "/home")),
                query: Box::new(SearchQuery::new("report")),
            }
            .to_canonical_url()
        };
        let decorations = state.services.tab_decoration_manager.clone();
        decorations.set_color(&search_on("alice"), Some(TagColor::Green));
        decorations.set_label(&search_on("alice"), Some("報告書".to_string()));

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile_as("nas.local", "bob")],
        );

        assert_eq!(decorations.get(&search_on("alice")), None);
        let moved = decorations
            .get(&search_on("bob"))
            .expect("the search-result tab's decoration should also move to the new user's URL");
        assert_eq!(moved.color, Some(TagColor::Green));
        assert_eq!(moved.label.as_deref(), Some("報告書"));
    }

    /// **An active tab where only the current location's user changed is also listed again**
    /// (#2886). The address field is rebuilt from the current location when the listing
    /// completes, so even if no rebinding happened (even if it already holds the current
    /// instance), unless it is listed again the address field would stay at the old user.
    #[test]
    fn an_active_tab_whose_user_alone_changed_is_relisted() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let current: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        open_tab_on(
            &mut state,
            0,
            sftp_as("nas.local", "alice", "/home"),
            current.clone(),
        );
        reconnect(&mut state, "nas.local", 22, current.clone());

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile_as("nas.local", "bob")],
        );

        let tab = state.ui.pane_manager.panes[0].active_tab();
        assert!(
            Arc::ptr_eq(&tab.navigator.get_current_fs(), &current),
            "premise: no rebinding happened"
        );
        assert_eq!(
            tab.navigator.get_current_path(),
            &sftp_as("nas.local", "bob", "/home")
        );
        assert!(
            tab.in_flight_listing.is_some(),
            "a re-listing should be submitted even if only the user changed"
        );
    }

    /// **For a tab whose current location is another place, the places of that connection in its
    /// history also get the new user** (#2886). Neither the current location nor the FS is moved,
    /// and no listing is done.
    #[test]
    fn the_history_of_a_tab_elsewhere_follows_the_new_user() {
        let mut state = create_test_state();
        enable_role_resolve_jobs(&mut state);
        let here = physical("C:\\work");
        let local: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let background = state.ui.pane_manager.panes[0].add_tab(here.clone());
        open_tab_on(&mut state, background, here.clone(), local.clone());
        assert!(
            state.ui.pane_manager.panes[0].tabs[background]
                .navigator
                .adopt_history(vec![sftp_as("nas.local", "alice", "/"), here.clone()], 1)
        );
        reconnect(
            &mut state,
            "nas.local",
            22,
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile_as("nas.local", "bob")],
        );

        let tab = &state.ui.pane_manager.panes[0].tabs[background];
        assert_eq!(
            tab.navigator.get_history(),
            (&[sftp_as("nas.local", "bob", "/"), here.clone()][..], 1)
        );
        assert_eq!(tab.navigator.get_current_path(), &here);
        assert!(Arc::ptr_eq(&tab.navigator.get_current_fs(), &local));
        assert!(tab.in_flight_listing.is_none(), "no listing is submitted");
    }

    /// **The record of a closed tab is also restored with the new user** (#2886). The record holds
    /// only the location and the history, so unless it is rewritten, the reopened tab would show
    /// the old user.
    #[test]
    fn closed_tab_records_on_the_endpoint_follow_the_new_user() {
        let mut state = create_test_state();
        let here = sftp_as("nas.local", "alice", "/home/alice");
        let tab = state.ui.pane_manager.panes[0].add_tab(here.clone());
        open_tab_on(&mut state, tab, here, Arc::new(MockFileSystem::new(vec![])));
        assert!(state.ui.pane_manager.remove_tab(0, tab));

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile_as("nas.local", "bob")],
        );

        let (_, record) = state
            .ui
            .pane_manager
            .closed_tabs()
            .iter_recent_first()
            .next()
            .expect("the closed tab should be recorded");
        assert_eq!(record.path, sftp_as("nas.local", "bob", "/home/alice"));
        assert!(
            record
                .history
                .iter()
                .all(|p| !matches!(p, VirtualPath::Sftp { user, .. } if user == "alice")),
            "the old user must not be left in the history either: {:?}",
            record.history
        );
    }

    /// **For a search-result tab the base's user changes, and the temporary override for showing
    /// hidden files (#835) follows to the new current location** (#2886). If the key stayed the
    /// old URL, it would lapse the moment of the rewrite.
    #[test]
    fn a_search_tab_follows_the_new_user_with_its_hidden_override() {
        use crate::domain::virtual_path::SearchQuery;

        let mut state = create_test_state();
        let search_on = |user: &str| VirtualPath::Search {
            base: Box::new(sftp_as("nas.local", user, "/home")),
            query: Box::new(SearchQuery::new("report")),
        };
        let background = state.ui.pane_manager.panes[0].add_tab(search_on("alice"));
        open_tab_on(
            &mut state,
            background,
            search_on("alice"),
            Arc::new(MockFileSystem::new(vec![])),
        );
        state.ui.pane_manager.panes[0].tabs[background].show_hidden_override =
            Some((search_on("alice").to_canonical_url(), true));
        reconnect(
            &mut state,
            "nas.local",
            22,
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile_as("nas.local", "bob")],
        );

        let tab = &state.ui.pane_manager.panes[0].tabs[background];
        assert_eq!(tab.navigator.get_current_path(), &search_on("bob"));
        assert_eq!(
            tab.show_hidden_override,
            Some((search_on("bob").to_canonical_url(), true))
        );
    }

    /// The view remembered for a search (#3411) follows the new current location like the hidden
    /// override does; if its key stayed the old URL it would lapse at the rewrite.
    #[test]
    fn a_reconnected_search_keeps_its_remembered_view() {
        use crate::domain::virtual_path::SearchQuery;
        use crate::presentation::windows::window_state::tab::SearchViewMemory;

        let mut state = create_test_state();
        let search_on = |user: &str| VirtualPath::Search {
            base: Box::new(sftp_as("nas.local", user, "/home")),
            query: Box::new(SearchQuery::new("report")),
        };
        let background = state.ui.pane_manager.panes[0].add_tab(search_on("alice"));
        open_tab_on(
            &mut state,
            background,
            search_on("alice"),
            Arc::new(MockFileSystem::new(vec![])),
        );
        state.ui.pane_manager.panes[0].tabs[background].search_view = Some(SearchViewMemory {
            key: search_on("alice").to_canonical_url(),
            view_mode: Some(crate::presentation::itemviews::item_list_view::ViewMode::Grid),
            ..SearchViewMemory::default()
        });
        reconnect(
            &mut state,
            "nas.local",
            22,
            Arc::new(MockFileSystem::new(vec![])),
        );

        FsInvalidationController::rebind_reconnected(
            &mut state,
            HWND::default(),
            &[sftp_profile_as("nas.local", "bob")],
        );

        let tab = &state.ui.pane_manager.panes[0].tabs[background];
        let memory = tab
            .search_view_for(&search_on("bob"))
            .expect("memory follows");
        assert_eq!(
            memory.view_mode,
            Some(crate::presentation::itemviews::item_list_view::ViewMode::Grid)
        );
    }

    /// The check is made by endpoint (which does not include the user), and a different scheme is a
    /// different thing (#2886). S3, whose identity includes the user, is not rewritten.
    #[test]
    fn reconnected_user_matches_by_endpoint_and_skips_identities_with_the_user() {
        use crate::infrastructure::{ftp_filesystem, s3_filesystem, webdav_filesystem};

        let dav = |user: &str| VirtualPath::WebDav {
            host: "dav.local".to_string(),
            port: 443,
            user: user.to_string(),
            path: "/files".to_string(),
            secure: true,
        };
        let davs_as_bob = webdav_filesystem::endpoint_profile("dav.local", 443, "bob", true);
        assert_eq!(
            with_reconnected_user(&dav("alice"), std::slice::from_ref(&davs_as_bob)),
            Some(dav("bob"))
        );
        let plain_as_bob = webdav_filesystem::endpoint_profile("dav.local", 443, "bob", false);
        assert_eq!(
            with_reconnected_user(&dav("alice"), &[plain_as_bob]),
            None,
            "webdav:// and davs:// are different connections"
        );
        let ftp = VirtualPath::Ftp {
            host: "ftp.local".to_string(),
            port: 21,
            user: "alice".to_string(),
            path: "/".to_string(),
            secure: false,
        };
        let anonymous = ftp_filesystem::endpoint_profile("ftp.local", 21, "", false);
        assert!(
            matches!(
                with_reconnected_user(&ftp, &[anonymous]),
                Some(VirtualPath::Ftp { ref user, .. }) if user.is_empty()
            ),
            "changing to anonymous empties the user"
        );
        let s3 = VirtualPath::S3 {
            host: "s3.local".to_string(),
            port: 443,
            user: "AKIAOLD".to_string(),
            path: "/bucket".to_string(),
            secure: true,
        };
        let s3_registration = s3_filesystem::endpoint_profile("s3.local", 443, "AKIAOLD", true);
        assert_eq!(with_reconnected_user(&s3, &[s3_registration]), None);
    }

    fn sftp(host: &str, port: u16) -> VirtualPath {
        VirtualPath::Sftp {
            host: host.to_string(),
            port,
            user: "alice".to_string(),
            path: "/home/alice".to_string(),
        }
    }

    fn sftp_profile(host: &str, port: u16) -> ConnectionProfile {
        crate::infrastructure::sftp_filesystem::endpoint_profile(host, port, "alice")
    }

    #[test]
    fn endpoint_invalidation_matches_only_the_same_endpoint() {
        let invalidation = FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]);
        assert!(invalidation.matches(&sftp("nas.local", 22)));
        assert!(
            !invalidation.matches(&sftp("nas.local", 2222)),
            "a different port is a different connection"
        );
        assert!(!invalidation.matches(&sftp("other.local", 22)));
        assert!(
            !invalidation.matches(&VirtualPath::Physical(std::path::PathBuf::from("C:\\"))),
            "local places are not swept in"
        );
    }

    /// A search result is judged by its **base**. If this is overlooked, only the `search://` tabs
    /// whose base is the invalidated connection slip out of the set-aside.
    #[test]
    fn endpoint_invalidation_matches_a_search_rooted_at_the_endpoint() {
        use crate::domain::virtual_path::SearchQuery;

        let invalidation = FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]);
        let search = VirtualPath::Search {
            base: Box::new(sftp("nas.local", 22)),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(invalidation.matches(&search));

        let elsewhere = VirtualPath::Search {
            base: Box::new(sftp("other.local", 22)),
            query: Box::new(SearchQuery::new("report")),
        };
        assert!(!invalidation.matches(&elsewhere));
    }

    /// The cloud is separated per kind. OneDrive's Personal and Business are separated **by URL**,
    /// so logging out of one does not sweep in the tabs of the other.
    #[test]
    fn cloud_invalidation_matches_only_the_logged_out_service() {
        let sharepoint = VirtualPath::SharePoint {
            url: "https://contoso.sharepoint.com/sites/Team".to_string(),
        };
        let business = VirtualPath::OneDrive {
            url: "https://contoso-my.sharepoint.com/personal/user/Documents".to_string(),
        };
        let personal = VirtualPath::OneDrive {
            url: "https://onedrive.live.com/Documents".to_string(),
        };

        let invalidation = FsInvalidation::CloudService(ServiceType::SharePoint);
        assert!(invalidation.matches(&sharepoint));
        assert!(!invalidation.matches(&business));

        let invalidation = FsInvalidation::CloudService(ServiceType::OneDriveBusiness);
        assert!(invalidation.matches(&business));
        assert!(
            !invalidation.matches(&personal),
            "personal is a separate account, so it is not swept in"
        );
        assert!(!invalidation.matches(&sharepoint));
    }

    /// Connections and the cloud do not sweep each other in (`service_type()` is `None` for a
    /// connection file system, and `endpoint_profile_of` is `None` for the cloud).
    #[test]
    fn cloud_and_endpoint_invalidations_do_not_cross() {
        let dropbox = VirtualPath::Dropbox {
            url: "https://www.dropbox.com/home".to_string(),
        };
        assert!(!FsInvalidation::Endpoints(vec![sftp_profile("nas.local", 22)]).matches(&dropbox));
        assert!(
            !FsInvalidation::CloudService(ServiceType::Dropbox).matches(&sftp("nas.local", 22))
        );
    }

    fn physical(s: &str) -> VirtualPath {
        VirtualPath::Physical(std::path::PathBuf::from(s))
    }

    fn unmounted_e(target: &str) -> FsInvalidation {
        FsInvalidation::UnmountedDrive {
            letter: 'E',
            target: std::path::PathBuf::from(target),
        }
    }

    /// A path on a released drive is reread as **the same place** under the real folder (#1414).
    /// Directly under the drive is the real folder itself, and inside an archive only the
    /// location of the archive file is reread. If the rereading were dropped, tabs that were open
    /// would jump to Home on every release (even though the place remains).
    #[test]
    fn unmounted_drive_paths_are_rebased_onto_the_real_folder() {
        let inv = unmounted_e(r"C:\real\dir");
        assert_eq!(
            inv.destination(&physical(r"E:\a\b")),
            physical(r"C:\real\dir\a\b")
        );
        assert_eq!(inv.destination(&physical(r"E:\")), physical(r"C:\real\dir"));
        assert_eq!(
            inv.destination(&physical(r"e:\a")),
            physical(r"C:\real\dir\a")
        );
        let in_archive = VirtualPath::Archive {
            archive_path: Box::new(physical(r"E:\x.zip")),
            internal_path: std::path::PathBuf::from("inner"),
        };
        assert_eq!(
            inv.destination(&in_archive),
            VirtualPath::Archive {
                archive_path: Box::new(physical(r"C:\real\dir\x.zip")),
                internal_path: std::path::PathBuf::from("inner"),
            }
        );
        // Even if the real folder is a UNC path, it joins in the same form.
        assert_eq!(
            unmounted_e(r"\\srv\share\dir").destination(&physical(r"E:\a")),
            physical(r"\\srv\share\dir\a")
        );
    }

    /// For a network drive disconnect (#1378), the real folder is the share root (`\\srv\share`)
    /// itself. `Z:\a\b` goes to the same place under the share, `Z:\` goes to the share root, and
    /// inside an archive the archive file is reread. If the handling of the root broke, tabs that
    /// were open would jump to Home on every disconnect.
    #[test]
    fn network_drive_paths_are_rebased_onto_the_share() {
        let inv = FsInvalidation::UnmountedDrive {
            letter: 'Z',
            target: std::path::PathBuf::from(r"\\srv\share"),
        };
        assert_eq!(
            inv.destination(&physical(r"Z:\a\b")),
            physical(r"\\srv\share\a\b")
        );
        assert_eq!(inv.destination(&physical(r"Z:\")), physical(r"\\srv\share"));
        let in_archive = VirtualPath::Archive {
            archive_path: Box::new(physical(r"Z:\x.zip")),
            internal_path: std::path::PathBuf::from("inner"),
        };
        assert_eq!(
            inv.destination(&in_archive),
            VirtualPath::Archive {
                archive_path: Box::new(physical(r"\\srv\share\x.zip")),
                internal_path: std::path::PathBuf::from("inner"),
            }
        );
    }

    /// The targets are only those on the released letter (including inside archives and search
    /// bases). Other letters, UNC and connection file systems are not swept in. A form that cannot
    /// be reread (a search result) falls to Home.
    #[test]
    fn unmounted_drive_matches_only_its_letter() {
        let inv = unmounted_e(r"C:\real");
        assert!(inv.matches(&physical(r"E:\a")));
        assert!(inv.matches(&VirtualPath::Archive {
            archive_path: Box::new(physical(r"E:\x.zip")),
            internal_path: std::path::PathBuf::from("inner"),
        }));
        assert!(!inv.matches(&physical(r"D:\a")));
        assert!(!inv.matches(&physical(r"\\srv\share\a")));
        assert!(!inv.matches(&sftp("nas.local", 22)));
        assert_eq!(
            inv.destination(&sftp("nas.local", 22)),
            FsInvalidationController::home()
        );
    }

    /// A background tab that had the released drive open is reset to the real path, and a tab on
    /// another drive does not move.
    #[test]
    fn background_tab_on_an_unmounted_drive_moves_to_the_real_folder() {
        let mut state = create_test_state();
        let fs: Arc<dyn FileSystem> = Arc::new(MockFileSystem::new(vec![]));
        let on_e = state.ui.pane_manager.panes[0].add_tab(physical(r"E:\a"));
        open_tab_on(&mut state, on_e, physical(r"E:\a"), fs.clone());
        let on_d = state.ui.pane_manager.panes[0].add_tab(physical(r"D:\b"));
        open_tab_on(&mut state, on_d, physical(r"D:\b"), fs);
        state.ui.pane_manager.panes[0].set_active_tab_index(0);

        FsInvalidationController::invalidate(&mut state, HWND::default(), &unmounted_e(r"C:\real"));

        assert_eq!(current_path_of(&state, on_e), physical(r"C:\real\a"));
        assert_eq!(
            current_path_of(&state, on_d),
            physical(r"D:\b"),
            "another drive is not moved"
        );
    }
}
