use crate::application::job_manager::ExpansionTarget;
use crate::domain::auth::{AuthConfig, ServiceType};
use crate::domain::config::AppConfig;
use crate::domain::error::AppError;
use crate::presentation::keyboard::KeyboardHandler;
use crate::presentation::panels::PanelHost;
use crate::presentation::windows::window_state::cascade_dest_menu::{self, CascadeDestController};
use crate::presentation::windows::window_state::{
    CommandSequenceController, DirWatcherController, DirectoryListingController,
    FileExecuteController, FolderBarController, MetadataSortController, NavigationController,
    PaneLifecycleController, RolesController, StatusUiController,
};
use crate::presentation::windows::window_state::{
    DialogPathCompletionController, OmnibarController, PreviewAdvanceController, WindowOpen,
    WindowState, file_operation_controller::FileOperationController,
    folder_size_controller::FolderSizeController, preview_controller::PreviewController,
    tree_controller::TreeController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};

/// The display name of a service kind in logs.
fn service_log_label(service: ServiceType) -> &'static str {
    match service {
        ServiceType::SharePoint => "SharePoint",
        ServiceType::OneDriveBusiness => "OneDrive for Business",
        ServiceType::OneDrivePersonal => "OneDrive Personal",
        ServiceType::GoogleDrive => "Google Drive",
        ServiceType::Dropbox => "Dropbox",
        ServiceType::Box => "Box",
        ServiceType::PCloud => "pCloud",
    }
}

/// Clears the cloud FS handle that corresponds to a service kind.
/// SharePoint and OneDrive for Business share authentication, so on a SharePoint failure both are
/// cleared.
fn clear_service_fs(state: &mut WindowState, service: ServiceType) {
    let cloud_fs = &state.services.cloud_fs;
    match service {
        ServiceType::SharePoint => {
            cloud_fs.set_sharepoint(None);
            cloud_fs.set_onedrive_business(None);
        }
        ServiceType::OneDriveBusiness => cloud_fs.set_onedrive_business(None),
        ServiceType::OneDrivePersonal => cloud_fs.set_onedrive_personal(None),
        ServiceType::GoogleDrive => cloud_fs.set_google_drive(None),
        ServiceType::Dropbox => cloud_fs.set_dropbox(None),
        ServiceType::Box => cloud_fs.set_box_storage(None),
        ServiceType::PCloud => cloud_fs.set_pcloud(None),
    }
}

/// The descriptor of one cloud service of the bring-your-own-credentials kind (Google Drive /
/// Box).
///
/// These do not ship an official secret, and the user-registered `client_id` (config.toml) and
/// `client_secret` (DPAPI store, falling back to the plain text in config.toml) can be swapped while running. At a settings change, the
/// processing ([`apply_byo_credentials`]) that reads the credentials again from both sources and
/// applies them to the running [`AuthService`](crate::application::auth_service::AuthService)
/// takes the per-service differences from here (#792. About 40 lines x 2, nearly identical for
/// GD/Box, were gathered into one descriptor-driven function).
struct ByoCredentialsSpec {
    /// The authentication service kind. The key for getting the `AuthService`, the log display
    /// name and the FS clearing.
    service: ServiceType,
    /// Takes `client_id` out of `AppConfig` (`None` if not set).
    client_id_from_config: fn(&AppConfig) -> Option<String>,
    /// The `client_secret` key of the DPAPI secret store.
    secret_key: &'static str,
    /// Takes the plain-text `client_secret` left in config.toml (`None` if not set). It stays
    /// there only while the move to DPAPI failed (#3107), and is the fallback of the DPAPI value.
    legacy_secret_from_config: fn(&AppConfig) -> Option<String>,
    /// Builds an `AuthConfig` from `(client_id, client_secret)`.
    make_config: fn(Option<String>, Option<String>) -> AuthConfig,
}

/// The list of definitions of BYO credentials services (Google Drive -> Box; the order in which
/// [`on_settings_changed`] applies them).
fn byo_credentials_specs() -> [ByoCredentialsSpec; 2] {
    use crate::infrastructure::auth::dpapi_secret_store::{
        SECRET_KEY_BOX_CLIENT_SECRET, SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET,
    };
    [
        ByoCredentialsSpec {
            service: ServiceType::GoogleDrive,
            client_id_from_config: |c| c.google_drive.as_ref().and_then(|g| g.client_id.clone()),
            secret_key: SECRET_KEY_GOOGLE_DRIVE_CLIENT_SECRET,
            legacy_secret_from_config: |c| {
                c.google_drive
                    .as_ref()
                    .and_then(|g| g.client_secret.clone())
            },
            make_config: AuthConfig::for_google_drive,
        },
        ByoCredentialsSpec {
            service: ServiceType::Box,
            client_id_from_config: |c| c.box_storage.as_ref().and_then(|b| b.client_id.clone()),
            secret_key: SECRET_KEY_BOX_CLIENT_SECRET,
            legacy_secret_from_config: |c| {
                c.box_storage.as_ref().and_then(|b| b.client_secret.clone())
            },
            make_config: AuthConfig::for_box,
        },
    ]
}

/// For one BYO credentials service, reads again the `client_id` of config.toml and the
/// `client_secret` (DPAPI store first, then the plain text of config.toml) and swaps the settings of the running `AuthService` (no
/// restart needed).
///
/// Only when the credentials actually changed, the whole session tied to the old OAuth client
/// (the saved token / refresh token, the cloud FS handle) is discarded to prompt a sign-in again.
/// The old token is tied to the old client, so if it is changed to another client, operations and
/// the refresh after expiry would fail as they are. The refresh timer keeps running: its next tick
/// finds no session and does nothing (#3142).
fn apply_byo_credentials(
    hwnd: HWND,
    state: &mut WindowState,
    config: &AppConfig,
    spec: &ByoCredentialsSpec,
) {
    let Some(auth) = state.services.auth_services.get(spec.service) else {
        return;
    };
    let client_id = (spec.client_id_from_config)(config);
    // DPAPI first; the plain text of config.toml only when DPAPI holds no copy (#3107).
    let legacy = (spec.legacy_secret_from_config)(config);
    let secret = crate::infrastructure::auth::dpapi_secret_store::load_or_legacy(
        &crate::infrastructure::auth::dpapi_secret_store::DpapiSecretStore::with_key(
            spec.secret_key,
        ),
        legacy.as_deref(),
    );
    let new_config = (spec.make_config)(client_id, secret);

    // Judge whether the credentials actually changed before swapping them.
    let (old_id, old_secret) = auth.current_credentials();
    let credentials_changed =
        old_id != new_config.client_id || old_secret != new_config.client_secret;

    auth.update_config(new_config);

    if credentials_changed {
        // Discard the whole session tied to the old credentials to prompt a sign-in again
        // (the same cleanup as handle_gd_logout / handle_box_logout).
        if let Err(e) = auth.logout() {
            log::error!(
                "{} logout on credentials change failed: {e}",
                service_log_label(spec.service)
            );
        }
        clear_service_fs(state, spec.service);
        // Swapping the credentials is the same as signing out: an operation in which **the user
        // explicitly** gives up that account. The tabs that were open are set aside to Home
        // (#1593).
        crate::presentation::windows::window_state::FsInvalidationController::invalidate_logged_out(
            state,
            hwnd,
            spec.service,
        );
        StatusUiController::update_status_bar(state);
        log::info!(
            "{} credentials changed; cleared session and stale token",
            service_log_label(spec.service)
        );
    }
}

/// One key per authentication instance: the services whose instance gets a session-lost listener
/// (#3151) and is refreshed by the background refresh timer (#3142). SharePoint and OneDrive for
/// Business share one instance, which reports and is refreshed as SharePoint: that key's failure
/// handling clears both file systems.
pub(super) const AUTH_INSTANCE_KEYS: [ServiceType; 6] = [
    ServiceType::SharePoint,
    ServiceType::OneDrivePersonal,
    ServiceType::GoogleDrive,
    ServiceType::Dropbox,
    ServiceType::Box,
    ServiceType::PCloud,
];

/// Lets a session lost by an **on-demand** token refresh reach the windows (#3151).
///
/// The on-demand refresh runs deep inside a file system on a worker thread, so it cannot reach a
/// window itself. Each authentication instance is given a listener that posts
/// `AppMessage::OnDemandSessionLost` to **every** window, and each tears the session down in
/// itself ([`handle_on_demand_session_lost`]). Every window rather than one that relays it to the
/// others: a relay (the primary) could close between the post and its handling, and then no
/// window would ever hear of the loss — the next `get_access_token` finds no token and announces
/// nothing (#3151 review).
pub fn register_session_lost_listeners(
    auth_services: &crate::application::auth_services::AuthServices,
) {
    for service in AUTH_INSTANCE_KEYS {
        if let Some(auth) = auth_services.get(service) {
            auth.set_session_lost_listener(Box::new(move |cause| {
                announce_session_lost(service, cause)
            }));
        }
    }
}

/// Posts a session lost by an on-demand refresh to every window. With no window open there is
/// nobody to tell: a window built later reads the dropped token when it draws its icons. The
/// cause is logged here, on the worker thread, because the message does not carry it.
fn announce_session_lost(service: ServiceType, cause: &AppError) {
    use crate::presentation::windows::main_window::app_message::AppMessage;
    log::warn!(
        "{} session lost while in use; the session is dropped: {}",
        service_log_label(service),
        cause
    );
    crate::presentation::windows::window_registry::broadcast(|| {
        AppMessage::OnDemandSessionLost(service)
    });
}

/// Whether `auth` holds a usable session — then a loss reported for it, on demand or by the
/// background refresh (#3161), is stale (a new sign-in landed between the drop and its handling)
/// and must not tear the session down.
fn session_is_live(auth: Option<&crate::application::auth_service::AuthService>) -> bool {
    auth.is_some_and(|a| a.is_authenticated().unwrap_or(false))
}

/// The receiving side of [`AppMessage::OnDemandSessionLost`] (#3151), run by **every** window:
/// clears the service's file system and redraws this window's status bar (every window gets its
/// own message, so nothing is relayed), unless the session is live again by now.
///
/// [`AppMessage::OnDemandSessionLost`]: crate::presentation::windows::main_window::app_message::AppMessage::OnDemandSessionLost
///
/// # Safety
/// Unsafe because it dereferences the raw `WindowState` pointer.
unsafe fn handle_on_demand_session_lost(
    state_ptr: *mut WindowState,
    service: ServiceType,
) -> LRESULT {
    if state_ptr.is_null() {
        return LRESULT(0);
    }
    let state = unsafe { &mut *state_ptr };
    if session_is_live(state.services.auth_services.get(service).as_deref()) {
        log::info!(
            "{} session was lost on demand but is live again; nothing to tear down",
            service_log_label(service)
        );
        return LRESULT(0);
    }
    // The refresh timer is not touched: it runs on every window for every service and finds no
    // token here until the user signs in again, in any window (#3142).
    clear_service_fs(state, service);
    StatusUiController::update_status_bar(state);
    LRESULT(0)
}

/// The common processing when a token refresh fails. It derives the FS to clear from the service
/// kind. The refresh timer keeps running: it is shared by every service, and its next tick finds
/// no session for this one and does nothing (#3142). The route of the background refresh; an
/// on-demand one goes through [`handle_on_demand_session_lost`] instead (#3151).
///
/// # Safety
/// Unsafe because it uses Win32 APIs and raw pointers.
unsafe fn handle_token_refresh_failed(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    service: ServiceType,
    err: &AppError,
) -> LRESULT {
    log::error!(
        "{} background token refresh failed: {}",
        service_log_label(service),
        err
    );

    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };
        // The refresh reports a failure only after dropping the token it was for, so a session
        // live by now is a new sign-in that landed between the drop and this handling: the report
        // is stale, and tearing down would clear the live session's file system and turn the other
        // windows' icons off while the token reads "connected" (#3161). With no state there is
        // nothing to check against, and the loss is announced as before.
        if session_is_live(state.services.auth_services.get(service).as_deref()) {
            log::info!(
                "{} background refresh failed but the session is live again; nothing to tear down",
                service_log_label(service)
            );
            return LRESULT(0);
        }
        clear_service_fs(state, service);
        // **The tabs are not set aside** here (#1593). Unlike a sign-out or a credentials swap,
        // this is not the user's intention and can also happen on a temporary network hiccup. If
        // the location that was open were folded away on its own, the user would have to navigate
        // back by hand after signing in again. Even while the old FS is still held, the token is
        // gone, so operations stop with an authentication error.
        // The icon disappears automatically in update_state() when the cloud connection state
        // changes
        StatusUiController::update_status_bar(state);
    }
    // The cleared file system and the lost token are shared, so the other windows' icons must
    // follow too; only the window that ran the refresh (the primary one, or the window promoted
    // to primary if it closed meanwhile) gets here (#3141).
    crate::presentation::windows::window_state::FsInvalidationController::notify_session_lost(
        hwnd, service,
    );
    LRESULT(0)
}

/// # Safety
///
/// This function is unsafe because it handles Win32 application messages and raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    // #685: the single dispatch after consolidation. Every message is carried by WM_APP_DISPATCH,
    // and here the ownership is reclaimed and branched with a single match. The exhaustiveness
    // check of the match turns a missed handler into a compile error.
    use crate::presentation::windows::main_window::app_message::{
        AppMessage, InfoPaneAction, WM_APP_DISPATCH, from_lparam,
    };
    if msg == WM_APP_DISPATCH {
        // Reclaim first: the Box is reclaimed unconditionally before the null check, which
        // prevents a box leak structurally.
        let app_msg = unsafe { from_lparam(lparam) };
        // If it is a modal counted by a sequence of built-in commands (#1536), note the value to
        // compare against before delivery. The mark is attached by the posting side
        // (`try_post_app_message`).
        let counted_modal = (wparam.0
            == crate::presentation::windows::main_window::app_message::WPARAM_COUNTED_MODAL)
            .then(|| unsafe {
                CommandSequenceController::on_counted_modal_opening(hwnd, state_ptr)
            });
        match app_msg {
            AppMessage::FileOpComplete(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_file_op_complete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        *payload,
                    );
                    // The sequence of built-in commands (#1536) is waiting for the job to complete.
                    // It advances only after seeing even the re-enumeration that the completion
                    // handling submitted, so the review is placed **after** the completion
                    // handling.
                    CommandSequenceController::schedule_check(unsafe { &mut *state_ptr }, hwnd);
                }
            }
            AppMessage::FileOpProgress(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_file_op_progress(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            AppMessage::FileOpCancel { job_id } => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_file_op_cancel(
                        unsafe { &mut *state_ptr },
                        job_id,
                    );
                }
            }
            AppMessage::ListDirComplete(completion) => {
                if !state_ptr.is_null() {
                    DirectoryListingController::handle_list_dir_complete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        completion,
                    );
                    // The sequence (#1536) also waits for the completion of the re-enumeration (so
                    // that the next step does not act on the old list).
                    CommandSequenceController::schedule_check(unsafe { &mut *state_ptr }, hwnd);
                    // The reload noted because of a WPD plugging or unplugging that arrived during
                    // the enumeration (#2758).
                    crate::presentation::windows::window_state::WpdDeviceController::resume_deferred(
                        unsafe { &mut *state_ptr },
                    );
                }
            }
            AppMessage::ListDirPartial(partial) => {
                if !state_ptr.is_null() {
                    DirectoryListingController::handle_list_dir_partial(
                        unsafe { &mut *state_ptr },
                        partial,
                    );
                }
            }
            AppMessage::RoleResolved(payload) => {
                if !state_ptr.is_null() {
                    RolesController::handle_role_resolved(unsafe { &mut *state_ptr }, payload);
                }
            }
            AppMessage::SortDone(completion) => {
                if !state_ptr.is_null() {
                    RolesController::handle_sort_done(unsafe { &mut *state_ptr }, completion);
                }
            }
            AppMessage::MetadataScanned(completion) => {
                if !state_ptr.is_null() {
                    MetadataSortController::handle_scanned(unsafe { &mut *state_ptr }, completion);
                }
            }
            AppMessage::PreviewReady(payload) => {
                if !state_ptr.is_null() {
                    PreviewController::handle_preview_ready(unsafe { &mut *state_ptr }, payload);
                }
            }
            AppMessage::InfoMetadataReady(payload) => {
                if !state_ptr.is_null() {
                    PreviewController::handle_info_metadata_ready(
                        unsafe { &mut *state_ptr },
                        payload,
                    );
                }
            }
            AppMessage::InfoLinksReady(payload) => {
                if !state_ptr.is_null() {
                    PreviewController::handle_info_links_ready(unsafe { &mut *state_ptr }, payload);
                }
            }
            AppMessage::ShortcutResolved(payload) => {
                if !state_ptr.is_null() {
                    FileExecuteController::handle_shortcut_resolved(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            AppMessage::DuplicateNameResolved(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_duplicate_name_resolved(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            AppMessage::FolderSizeUpdate(payload) => {
                if !state_ptr.is_null() {
                    FolderSizeController::handle_update(unsafe { &mut *state_ptr }, payload);
                }
            }
            AppMessage::FolderSizeCacheChecked(result) => {
                if !state_ptr.is_null() {
                    FolderSizeController::handle_stale_checked(unsafe { &mut *state_ptr }, result);
                }
            }
            AppMessage::FolderSizeCacheDiscarded(keys) => {
                if !state_ptr.is_null() {
                    FolderSizeController::discard_cached_rows(unsafe { &mut *state_ptr }, &keys);
                }
            }
            // The enumeration result of one level of child folders. The destination is decided by
            // the `target` that the job carries (in #825 the breadcrumb flyout came to ride on the
            // same job, lane and notification route as the tree expansion).
            AppMessage::TreeExpandComplete(completion) => {
                if !state_ptr.is_null() {
                    // The borrow is made per branch. The flyout side runs the modal loop of a
                    // popup, so it must not be entered with any `&mut WindowState` kept alive
                    // (#1725).
                    match completion.target {
                        ExpansionTarget::TreeNode(node) => {
                            TreeController::handle_tree_expansion_complete(
                                unsafe { &mut *state_ptr },
                                hwnd,
                                node,
                                completion.job_id,
                                completion.result,
                            );
                        }
                        ExpansionTarget::BreadcrumbFlyout => unsafe {
                            OmnibarController::on_breadcrumb_children_ready(
                                hwnd,
                                completion.job_id,
                                completion.result,
                            );
                        },
                        // The subfolder completion while editing a path (#1377). The candidates
                        // are only fed to the dropdown and no modal is run, so `&mut WindowState`
                        // can be passed as it is.
                        ExpansionTarget::PathCompletion => {
                            OmnibarController::on_path_completion_ready(
                                unsafe { &mut *state_ptr },
                                completion.job_id,
                                completion.result,
                            );
                        }
                        // The cascade destination menu (#1359). It only puts the result into the
                        // inbox and posts to the popup; it runs no modal and does not re-enter.
                        ExpansionTarget::CascadeDestMenu => {
                            CascadeDestController::on_ready(
                                unsafe { &mut *state_ptr },
                                completion.job_id,
                                completion.result,
                            );
                        }
                        // The completion of the move / destination dialogs (#2317). It is checked
                        // against the note and taken out by value, and sent synchronously to the
                        // dialog after the borrow is closed.
                        ExpansionTarget::DialogPathCompletion => {
                            let forward = DialogPathCompletionController::on_ready(
                                unsafe { &mut *state_ptr },
                                completion.job_id,
                                completion.result,
                            );
                            if let Some((dialog, listing)) = forward {
                                unsafe {
                                    DialogPathCompletionController::forward(dialog, &listing)
                                };
                            }
                        }
                        // The "parent's list" read when the preview advance reached the end
                        // (#1408). It is not drawn into the pane; it is used only to choose one
                        // neighboring folder and move there.
                        ExpansionTarget::PreviewSibling => {
                            PreviewAdvanceController::on_siblings_ready(
                                unsafe { &mut *state_ptr },
                                hwnd,
                                completion.job_id,
                                completion.result,
                            );
                        }
                    }
                }
            }
            AppMessage::VirtualMoveDelete(payload) => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_virtual_move_delete(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        payload,
                    );
                }
            }
            // --- Failure of the collection of virtual entries (#1521) ---
            AppMessage::VirtualEntriesFailed => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_virtual_entries_failed(unsafe {
                        &mut *state_ptr
                    });
                }
            }
            // --- Items the collection of virtual entries left out for their name (#3235) ---
            AppMessage::VirtualEntriesOmitted { count, example } => {
                if !state_ptr.is_null() {
                    FileOperationController::handle_virtual_entries_omitted(
                        unsafe { &mut *state_ptr },
                        count,
                        &example,
                    );
                }
            }
            // --- Scan result of the item-state overlay (#479) ---
            AppMessage::OverlayStatesScanned { dir_key, states } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::OverlayController::handle_scanned(
                        unsafe { &mut *state_ptr },
                        dir_key,
                        *states,
                    );
                }
            }
            // --- Free disk space in the status bar (#1192) ---
            AppMessage::DiskSpaceProbed { query, value } => {
                if !state_ptr.is_null() {
                    StatusUiController::handle_disk_space_probed(
                        unsafe { &mut *state_ptr },
                        query,
                        value,
                    );
                }
            }
            // --- Content of the Home screen (#681) ---
            AppMessage::HomeContentLoaded {
                pane_index,
                content,
            } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::HomeController::handle_loaded(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        pane_index,
                        *content,
                    );
                }
            }
            // --- Local folder watching (#536/#537) ---
            AppMessage::FsChanged { pane_index } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    // If the displayed folder itself was gone by an external delete / rename, fall
                    // back to the nearest ancestor and skip the differential application (#552).
                    // If it is alive, proceed to the differential application as before.
                    if !DirWatcherController::handle_self_deletion(state, hwnd, pane_index) {
                        DirWatcherController::apply_fs_events(state, hwnd, pane_index);
                    }
                }
            }
            // The per-item stat of watch events (#1206) has finished. The differential update is
            // applied with the metadata taken in the background.
            AppMessage::FsEventsStatted(result) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    DirWatcherController::handle_fs_events_statted(state, hwnd, result);
                }
            }
            // The background re-matching of the following (#2250) of a search result list has
            // finished.
            AppMessage::SearchEventsRematched(result) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    DirWatcherController::handle_search_events_rematched(state, hwnd, result);
                }
            }
            // The background existence check (#1198) of the displayed folder has finished. Moves to
            // an ancestor only if it was gone.
            AppMessage::FolderExistenceProbed {
                pane_index,
                path,
                fallback,
            } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    DirWatcherController::handle_existence_probed(
                        state, hwnd, pane_index, path, fallback,
                    );
                }
            }
            // --- Drive cycling: the readiness query finished (#3046) ---
            AppMessage::DriveCycleResolved { seq, target } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::NavigationController::finish_cycle_drive(
                        state, hwnd, seq, target,
                    );
                }
            }
            // The watch policy changed because of a removal (#1495). The windows other than the
            // requesting one re-establish the watches.
            AppMessage::ReapplyWatchPolicy { resync } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    DirWatcherController::reapply_watch_policy(state, hwnd);
                    if resync {
                        DirWatcherController::resync_after_resume(state, hwnd);
                    }
                }
            }
            // The right-click on the drive bar / tree (#1495). One of the entry points of removal.
            AppMessage::EjectDriveRequested { drive } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::EjectController::start(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        drive,
                    );
                }
            }
            // Mounting / unmounting a folder to a drive letter (#1414). All entry points merge
            // here.
            AppMessage::MountFolderRequested { folder, letter } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::DriveMountController::mount(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        folder,
                        letter,
                    );
                }
            }
            AppMessage::UnmountDriveRequested { letter } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::DriveMountController::unmount(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        letter,
                    );
                }
            }
            // Disconnecting a network drive (#1378). All entry points merge here.
            AppMessage::DisconnectNetworkDriveRequested {
                letter,
                force,
                expected,
            } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::NetworkDriveController::disconnect(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        letter,
                        force,
                        expected.as_deref(),
                    );
                }
            }
            AppMessage::NetworkDriveDisconnectFinished {
                letter,
                remote,
                force,
                result,
            } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::NetworkDriveController::on_disconnect_finished(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        letter,
                        remote,
                        force,
                        result,
                    );
                }
            }
            // Another window set up / removed a `subst` (#1414). The same resync as for
            // `WM_DEVICECHANGE`.
            AppMessage::DrivesChanged => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::main_window::lifecycle::refresh_drive_views(
                        unsafe { &mut *state_ptr },
                        hwnd,
                    );
                }
            }
            AppMessage::DriveUnmounted { letter, target } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::DriveMountController::on_unmounted(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        letter,
                        target,
                    );
                }
            }
            // Another window released or replaced a shared connection / cloud file system (#3058),
            // or a cloud sign-in state changed there (#3141).
            AppMessage::HeldFsChanged { change } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::FsInvalidationController::apply(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        &change,
                    );
                }
            }
            AppMessage::DriveEjectFinished {
                drive,
                label,
                letters,
                result,
            } => {
                if !state_ptr.is_null() {
                    crate::presentation::windows::window_state::EjectController::on_finished(
                        unsafe { &mut *state_ptr },
                        hwnd,
                        drive,
                        &label,
                        &letters,
                        result,
                    );
                }
            }
            AppMessage::TreeFsChanged => {
                if !state_ptr.is_null() {
                    unsafe {
                        TreeController::handle_tree_fs_change(&mut *state_ptr, hwnd);
                    }
                }
            }
            // The per-item stat (#1206) of the watch events on the tree side has finished.
            AppMessage::TreeFsEventsStatted(result) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    TreeController::handle_tree_fs_events_statted(state, hwnd, result);
                }
            }

            // --- Authentication (#687: gathered into common processing driven by ServiceType) ---
            AppMessage::LoginSuccess(service) => on_login_success(hwnd, state_ptr, service),
            AppMessage::LoginError(service, err) => on_login_error(hwnd, state_ptr, service, &err),
            AppMessage::TokenRefreshed(service) => on_token_refreshed(state_ptr, service),
            AppMessage::TokenRefreshFailed(service, err) => unsafe {
                handle_token_refresh_failed(hwnd, state_ptr, service, &err);
            },
            AppMessage::OnDemandSessionLost(service) => unsafe {
                handle_on_demand_session_lost(state_ptr, service);
            },

            // --- Synchronous messages (SendMessage) ---
            AppMessage::KeyEvent { vkey } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    unsafe {
                        KeyboardHandler::handle_app_key_event(state, hwnd, vkey);
                    }
                }
            }
            AppMessage::CloseTab {
                pane_index,
                tab_index,
            } => {
                if !state_ptr.is_null() {
                    unsafe {
                        PaneLifecycleController::close_tab(
                            &mut *state_ptr,
                            hwnd,
                            pane_index,
                            LPARAM(tab_index as isize),
                        );
                    }
                }
            }
            AppMessage::TabSelected {
                pane_index,
                tab_index,
            } => on_tab_selected(hwnd, state_ptr, pane_index, tab_index),
            AppMessage::TabMenuCommand {
                pane_index,
                tab_index,
                action,
            } => {
                if !state_ptr.is_null() {
                    use crate::presentation::keyboard::tab_ops;
                    use crate::presentation::windows::main_window::app_message::{
                        ModalDialogKind, TabMenuAction, post_app_message,
                    };
                    let state = unsafe { &mut *state_ptr };
                    match action {
                        TabMenuAction::Duplicate => unsafe {
                            tab_ops::duplicate_tab(state, hwnd, pane_index, tab_index);
                        },
                        TabMenuAction::Close(range) => unsafe {
                            tab_ops::close_tabs_in_range(state, hwnd, pane_index, tab_index, range);
                        },
                        TabMenuAction::ToggleLock => {
                            tab_ops::toggle_tab_lock(state, pane_index, tab_index);
                        }
                        TabMenuAction::Transfer(mode) => unsafe {
                            tab_ops::transfer_tab(state, hwnd, pane_index, tab_index, mode, None);
                        },
                        TabMenuAction::Rename => {
                            if let Some(path) = state
                                .ui
                                .pane_manager
                                .panes
                                .get(pane_index)
                                .and_then(|pane| pane.tabs.get(tab_index))
                                .map(|tab| tab.navigator.get_current_path().clone())
                            {
                                post_app_message(
                                    hwnd,
                                    AppMessage::ShowModalDialog(ModalDialogKind::TabRename {
                                        path,
                                    }),
                                );
                            }
                        }
                        TabMenuAction::SetColor(color) => {
                            if let Some(path) = state
                                .ui
                                .pane_manager
                                .panes
                                .get(pane_index)
                                .and_then(|pane| pane.tabs.get(tab_index))
                                .map(|tab| tab.navigator.get_current_path().clone())
                            {
                                tab_ops::set_tab_color(state, &path, color);
                            }
                        }
                    }
                }
            }
            AppMessage::NewTab { pane_index } => {
                if !state_ptr.is_null() {
                    unsafe {
                        crate::presentation::keyboard::tab_ops::open_new_tab_in_pane(
                            &mut *state_ptr,
                            hwnd,
                            pane_index,
                        );
                    }
                }
            }
            AppMessage::ReopenClosedTab { pane_index } => {
                if !state_ptr.is_null() {
                    unsafe {
                        crate::presentation::keyboard::tab_ops::reopen_closed_tab(
                            &mut *state_ptr,
                            hwnd,
                            pane_index,
                        );
                    }
                }
            }
            AppMessage::TabDragHoverSwitch {
                pane_index,
                tab_index,
            } => {
                if !state_ptr.is_null() {
                    unsafe {
                        crate::presentation::keyboard::tab_ops::switch_tab_for_drag_hover(
                            &mut *state_ptr,
                            hwnd,
                            pane_index,
                            tab_index,
                        );
                    }
                }
            }
            AppMessage::TabReordered {
                pane_index,
                from_index,
                to_index,
            } => {
                if !state_ptr.is_null() {
                    unsafe {
                        PaneLifecycleController::reorder_tab(
                            &mut *state_ptr,
                            pane_index,
                            from_index,
                            to_index,
                        );
                    }
                }
            }

            AppMessage::TabDroppedOnPane {
                from_pane,
                tab_index,
                to_pane,
                target,
            } => {
                if !state_ptr.is_null() {
                    use crate::presentation::keyboard::tab_ops;
                    // The mapping (validating the destination, drop target -> `TransferMode` /
                    // insertion position) is cut out into the pure function `drop_transfer` (so
                    // that its answers match those of the listing side).
                    if let Some((mode, insert_at)) =
                        tab_ops::drop_transfer(from_pane, to_pane, target)
                    {
                        unsafe {
                            tab_ops::transfer_tab(
                                &mut *state_ptr,
                                hwnd,
                                from_pane,
                                tab_index,
                                mode,
                                insert_at,
                            );
                        }
                    }
                }
            }

            // Carrying a tab to the right end of the list to split into 2 panes (#1497). The mark
            // lives outside `WindowState`, so even when there is no pane (`state_ptr` is null) it
            // is still removed.
            AppMessage::TabSplitHover { screen_pt } => {
                use crate::presentation::components::split_drop_overlay;
                use crate::presentation::keyboard::tab_ops;
                if !state_ptr.is_null() {
                    let state = unsafe { &*state_ptr };
                    if let Some(rect) = tab_ops::split_drop_preview(state, hwnd, screen_pt) {
                        split_drop_overlay::show(hwnd, rect, &state.ui.theme_state.theme);
                        return Some(LRESULT(1));
                    }
                }
                split_drop_overlay::hide();
            }
            AppMessage::TabDroppedToSplit {
                from_pane,
                tab_index,
                screen_pt,
            } => {
                use crate::presentation::keyboard::tab_ops;
                crate::presentation::components::split_drop_overlay::hide();
                if !state_ptr.is_null()
                    && tab_ops::split_drop_preview(unsafe { &*state_ptr }, hwnd, screen_pt)
                        .is_some()
                {
                    unsafe {
                        tab_ops::split_tab_to_new_pane(&mut *state_ptr, hwnd, from_pane, tab_index);
                    }
                }
            }

            // The arms that open a popup do not pass `&mut *state_ptr` (#1725). The handler runs a
            // modal loop, and meanwhile another `AppMessage` re-enters by making a
            // `&mut WindowState` from the same `state_ptr`. The division of the borrow into
            // sections is held by `popup_host`.
            AppMessage::ShowCommandOverflow { x, y } => unsafe {
                StatusUiController::show_command_overflow(hwnd, x, y);
            },
            AppMessage::ShowPopupMenu(kind) => unsafe {
                use crate::presentation::windows::main_window::app_message::PopupMenuKind;
                match kind {
                    PopupMenuKind::PreviewEncoding => PreviewController::open_encoding_menu(hwnd),
                    PopupMenuKind::PreviewContext => PreviewController::open_context_menu(hwnd),
                    PopupMenuKind::ArchiveEncoding => {
                        crate::presentation::windows::window_state::ArchiveEncodingController::open_menu(hwnd)
                    }
                    PopupMenuKind::UserCommandLauncher => {
                        crate::presentation::windows::window_state::UserCommandController::open_launcher(hwnd)
                    }
                    PopupMenuKind::TagQuickAssign => {
                        crate::presentation::windows::window_state::TagController::open_quick_popup(hwnd)
                    }
                    PopupMenuKind::NavHistory => {
                        crate::presentation::windows::window_state::history_popup::open(hwnd)
                    }
                    PopupMenuKind::ClipboardHistory => {
                        crate::presentation::windows::window_state::clipboard_history_popup::open(hwnd)
                    }
                    PopupMenuKind::FilterPreset => {
                        crate::presentation::windows::window_state::filter_preset_menu::open(hwnd)
                    }
                    PopupMenuKind::Sort => {
                        crate::presentation::windows::window_state::sort_menu::open(hwnd)
                    }
                    PopupMenuKind::Group => {
                        crate::presentation::windows::window_state::group_menu::open(hwnd)
                    }
                    PopupMenuKind::SavedFilter(purpose) => {
                        crate::presentation::windows::window_state::saved_filter_menu::open(hwnd, purpose)
                    }
                    PopupMenuKind::TabSet(purpose) => {
                        crate::presentation::windows::window_state::tab_set_menu::open(hwnd, purpose)
                    }
                }
            },
            AppMessage::ShowMountLetterMenu { folder } => unsafe {
                crate::presentation::windows::window_state::DriveMountController::open_letter_popup(
                    hwnd, folder,
                );
            },
            AppMessage::ShowOpenWithMenu(request) => unsafe {
                crate::presentation::windows::window_state::open_with_menu::open(hwnd, request);
            },
            // The arm that opens a modal dialog does not pass `&mut *state_ptr` either, for the
            // same reason (#1940). Each handler receives only `hwnd` (and the values fixed at the
            // time of the press) and splits the borrow by itself into 3 stages: "before opening
            // / during the modal / after closing".
            AppMessage::ShowModalDialog(kind) => unsafe {
                open_modal_dialog(hwnd, state_ptr, kind);
            },
            // The arm of the notification does not pass `&mut *state_ptr` either (#1957).
            // `MessageBoxW` is not a modal loop of our own, but inside the OS it dispatches the
            // already posted `AppMessage` to the `wnd_proc` of the same thread, so the way
            // borrows overlap does not change.
            AppMessage::NotifyUser(notification) => unsafe {
                notify_user(hwnd, state_ptr, notification);
            },
            AppMessage::ShowMarkPresetMenu(request) => unsafe {
                crate::presentation::windows::window_state::mark_preset_menu::open(hwnd, request);
            },

            // --- Breadcrumb (#676) ---
            AppMessage::BreadcrumbSegmentClicked { segment_index } => {
                if !state_ptr.is_null() {
                    unsafe {
                        OmnibarController::on_breadcrumb_segment_clicked(
                            &mut *state_ptr,
                            hwnd,
                            segment_index,
                        );
                    }
                }
            }
            AppMessage::DialogPathCompletion(request) => {
                if !state_ptr.is_null() {
                    DialogPathCompletionController::on_request(unsafe { &mut *state_ptr }, request);
                }
            }
            // The enumeration request of the cascade destination menu (#1359). It is dispatched
            // from inside the modal loop of the popup, but here it only submits and runs no modal.
            AppMessage::CascadeDestListing { key } => {
                if !state_ptr.is_null() {
                    CascadeDestController::on_listing_request(unsafe { &mut *state_ptr }, key);
                }
            }
            AppMessage::BreadcrumbEditRequested => {
                if !state_ptr.is_null() {
                    unsafe {
                        OmnibarController::activate_edit(&mut *state_ptr, hwnd);
                    }
                }
            }
            AppMessage::BreadcrumbFlyoutRequested {
                segment_index,
                x,
                y,
            } => {
                // It opens a popup, so `&mut *state_ptr` is not passed (#1725).
                unsafe {
                    OmnibarController::on_breadcrumb_flyout_requested(hwnd, segment_index, x, y);
                }
            }

            AppMessage::BreadcrumbContextMenuRequested {
                segment_index,
                x,
                y,
            } => {
                // Only here `&mut *state_ptr` is not passed (review P2 of #1714). The handler runs
                // the modal loop of a popup, and meanwhile another `AppMessage` re-enters by making
                // a `&mut WindowState` from the same `state_ptr`. The handler itself takes the
                // borrow again from `GWLP_USERDATA` and holds it in short sections.
                unsafe {
                    OmnibarController::on_breadcrumb_context_menu_requested(
                        hwnd,
                        segment_index,
                        x,
                        y,
                    );
                }
            }

            AppMessage::FolderBarActivated {
                index,
                generation,
                new_tab,
            } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    FolderBarController::on_activated(state, hwnd, index, generation, new_tab);
                }
            }

            AppMessage::FolderBarContextMenuRequested {
                index,
                generation,
                x,
                y,
            } => {
                // It runs the modal loop of a popup, so `&mut *state_ptr` is not passed (#1714 /
                // #1725. The handler takes the borrow sections again with
                // `popup_host::with_state`).
                unsafe {
                    FolderBarController::on_context_menu_requested(hwnd, index, generation, x, y);
                }
            }

            AppMessage::FolderBarOverflowRequested { generation, x, y } => {
                // Same as above (opens a popup).
                unsafe {
                    FolderBarController::on_overflow_requested(hwnd, generation, x, y);
                }
            }

            AppMessage::RegisteredFoldersChanged => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    FolderBarController::sync(state);
                }
            }

            AppMessage::CloudBookmarksChanged => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    TreeController::refresh_cloud_roots(state);
                }
            }

            AppMessage::UpdateAvailable(release) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    on_update_available(state, release);
                }
            }

            AppMessage::RemoteEditSaved { id, hash } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::RemoteEditController::on_saved(
                        state, hwnd, id, hash,
                    );
                }
            }

            AppMessage::RemoteEditProcessExited { id, hash } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::RemoteEditController::on_process_exit(
                        state, hwnd, id, hash,
                    );
                }
            }

            AppMessage::TagSweepFinished(keys) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::TagController::finish_sweep(
                        state, hwnd, keys,
                    );
                }
            }

            AppMessage::ConfigLoadFailed {
                failure,
                backup_dir,
            } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    on_config_load_failed(state, failure, backup_dir);
                }
            }
            AppMessage::ResidentApplyFailed(failures) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    on_resident_apply_failures(state, failures);
                }
            }
            AppMessage::ToastsFlushRequested => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    if let Some(toast) = state.ui.toast_manager.as_mut() {
                        toast.flush_pending();
                    }
                }
            }
            // Storing to the tray from the hotkey (#2192). If the icon disappeared between the post
            // and the delivery (that is, unless it is `Hide`), the window is not hidden — a window
            // with no way to bring it back is not created. The same judgment as the `WM_CLOSE` arm
            // goes through the same `hide_to_tray` (with the config save).
            //
            // A window held by a modal (`EnableWindow(FALSE)`) is not hidden either. × / minimize
            // are user input and do not reach a disabled window, but an already posted
            // `AppMessage` does (`job_ui_delegate.rs`). With several windows, if a window that is
            // not in front leaves an overwrite confirmation or the settings dialog open, only that
            // window gets hidden and the dialog floats on the screen (`SW_HIDE` does not cascade to
            // owned popups, #2200).
            AppMessage::HideToTrayRequested => {
                use crate::presentation::windows::resident::CloseDisposition;
                use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
                if CloseDisposition::current() == CloseDisposition::Hide
                    && unsafe { IsWindowEnabled(hwnd) }.as_bool()
                {
                    unsafe { super::lifecycle::hide_to_tray(hwnd, state_ptr) };
                }
            }

            // --- One-off ---
            // The job list (#2019). It is a **modeless window**, so it is not put in the line of
            // `ShowModalDialog`. Neither the opening side nor the updating side is passed
            // `&mut WindowState`, and each function divides the borrow by itself (the same
            // practice as `open_modal_dialog`).
            AppMessage::ShowJobList => unsafe {
                open_job_list(hwnd, state_ptr);
            },
            AppMessage::RefreshJobList => unsafe {
                refresh_job_list(hwnd, state_ptr);
            },
            AppMessage::SyncTree => {
                if !state_ptr.is_null() {
                    unsafe {
                        // An explicit tree sync request: resyncs all Panels by force even for the
                        // same URL.
                        PanelHost::reload(&mut *state_ptr, hwnd);
                    }
                }
            }
            AppMessage::ApplyTheme => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::apply_theme_all(state, hwnd);
                }
            }
            AppMessage::PublishJumpList => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::JumpListController::refresh(state);
                }
            }
            AppMessage::PreviewHandlerSettled => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::PreviewController::on_handler_settled(
                        state,
                    );
                }
            }
            AppMessage::InfoPaneAction(action) => {
                use crate::presentation::windows::window_state::TagController;
                if let InfoPaneAction::AddTag { screen_x, screen_y } = action {
                    // The popup runs a modal loop. It is opened **before making a
                    // `&mut WindowState`** (`with_state` takes the borrow again per section,
                    // #1725).
                    unsafe { TagController::open_quick_popup_at(hwnd, Some((screen_x, screen_y))) };
                } else if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    match action {
                        InfoPaneAction::SelectTab(tab) => {
                            crate::presentation::windows::window_state::PreviewController::select_tab(
                                state, hwnd, tab,
                            );
                        }
                        InfoPaneAction::OpenTag(id) => TagController::open_tag(state, hwnd, &id),
                        InfoPaneAction::RemoveTag(id) => {
                            TagController::handle_unassign_tag(state, &id);
                        }
                        InfoPaneAction::AddTag { .. } => {}
                    }
                }
            }
            AppMessage::PreviewWindow(event) => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::PreviewController::on_window_event(
                        state, hwnd, event,
                    );
                }
            }
            AppMessage::SettingsChanged => on_settings_changed(hwnd, state_ptr),
            AppMessage::AdvanceCommandSequence => {
                if !state_ptr.is_null() {
                    CommandSequenceController::advance(unsafe { &mut *state_ptr }, hwnd);
                }
            }
            // The completion action (#1460). The borrow is closed before opening (the same division
            // of sections as `open_job_list`).
            AppMessage::CheckFinishAction => unsafe {
                open_finish_action_countdown(hwnd, state_ptr);
            },
            // Calling attention (#2669). Restoring from minimized re-enters `wnd_proc` through a
            // synchronous `WM_SIZE`, so the borrow is closed before applying (the same division of
            // sections as `open_finish_action_countdown`).
            AppMessage::RequestAttention(reason) => unsafe {
                request_attention(hwnd, state_ptr, reason);
            },
            AppMessage::FinishActionNotice { message } => {
                if !state_ptr.is_null() {
                    use crate::presentation::components::toast_notification::ToastOptions;
                    let state = unsafe { &mut *state_ptr };
                    if let Some(toast) = &mut state.ui.toast_manager {
                        toast.show(ToastOptions::warning(message));
                    }
                }
            }
            AppMessage::RunUserCommandAlias { alias } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::windows::window_state::UserCommandController::run_by_alias(
                        state, &alias, hwnd,
                    );
                }
            }
            AppMessage::SettingsImported => on_settings_imported(hwnd, state_ptr),
            AppMessage::TabDecorationsChanged { keys, text_changed } => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::keyboard::tab_ops::apply_decorations_here(
                        state,
                        &keys,
                        text_changed,
                    );
                }
            }
            AppMessage::MigemoDictionaryLoaded => {
                // The dictionary arrived during a search (#864). The query may have been reset to
                // its last 1 character for what was typed during loading, so it is evaluated again
                // from the sequence of keystrokes.
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    crate::presentation::keyboard::KeyboardHandler::on_migemo_dictionary_loaded(
                        state,
                    );
                }
            }
            AppMessage::AuthDialogClosed => {
                if !state_ptr.is_null() {
                    let state = unsafe { &mut *state_ptr };
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::restore_active_pane_focus(state);
                }
            }

            // --- External integration IPC (#487) ---
            // Only `NewWindow` (#798) builds a window, so it cannot go into the
            // `&mut WindowState` of `on_ipc_command`. The interpretation of paths (a borrow
            // section) and the section that builds are separated, giving the same form as
            // `OpenWindow`.
            AppMessage::IpcCommand(
                crate::infrastructure::single_instance::IpcCommand::NewWindow(paths),
            ) => {
                if !state_ptr.is_null() {
                    let open = {
                        let state = unsafe { &*state_ptr };
                        ipc_new_window_open(state, &paths)
                    };
                    unsafe { open_window(hwnd, state_ptr, open) };
                }
            }
            AppMessage::IpcCommand(command) => {
                if !state_ptr.is_null() {
                    unsafe {
                        on_ipc_command(&mut *state_ptr, hwnd, command);
                    }
                }
            }

            // --- Multiple windows (#798) ---
            AppMessage::OpenWindow(open) => unsafe { open_window(hwnd, state_ptr, open) },
        }
        // If it is a modal counted by a sequence of built-in commands (#1536), report that it
        // closed (= the delivery returned). The mark is attached by the posting side
        // (`try_post_app_message`). It is placed here rather than inside each arm because this is
        // the only exit that every arm opening a modal passes through without omission.
        //
        // **The state is taken again here, not reused from the entrance** (#3047). The window can
        // be closed inside the modal (`WM_CLOSE` is processed by the nested message loop of a
        // dialog, including the shell's own), and `WM_DESTROY` then frees the `WindowState`;
        // `state_ptr` was read before that and would point at freed memory.
        if let Some(mark) = counted_modal {
            let live =
                unsafe { crate::presentation::windows::window_state::popup_host::state_of(hwnd) }
                    .map_or(std::ptr::null_mut(), |state| state as *mut WindowState);
            unsafe { CommandSequenceController::on_counted_modal_delivered(hwnd, live, mark) };
        }
        return Some(LRESULT(0));
    }

    /// Builds a new window (the delivery destination of [`AppMessage::OpenWindow`], #798).
    ///
    /// The borrow has 3 stages (the same form as `popup_host`): **1. before building**, take out
    /// the `Arc` of the shared services by value and close the borrow -> **2. while building**,
    /// zero borrows (the messages that the `WM_CREATE` of the new window delivers synchronously to
    /// this window may be processed normally) -> **3. after building**, do nothing (bringing it to
    /// the front is done by the `WS_VISIBLE` of `CreateWindowExW`).
    ///
    /// # Safety
    /// Call it from the UI thread, when `state_ptr` is the `GWLP_USERDATA` of `hwnd`.
    unsafe fn open_window(hwnd: HWND, state_ptr: *mut WindowState, open: WindowOpen) {
        // --- 1. Before building ---
        if state_ptr.is_null() {
            return;
        }
        let Some(shared) = (unsafe { &*state_ptr }).services.shared.clone() else {
            log::warn!("OpenWindow: no shared services (headless state); ignored");
            return;
        };
        // --- 2. Building: zero borrows ---
        match crate::presentation::windows::main_window::MainWindow::new(
            &crate::presentation::window_title::window_title(),
            shared,
            open,
            crate::presentation::windows::main_window::Placement::CascadeFrom(hwnd),
        ) {
            Ok(_window) => {}
            Err(e) => log::error!("Failed to open a new window: {e:?}"),
        }
    }

    /// The common dispatch of a sign-in success: dispatches to the success handler per service
    /// kind. SharePoint / OneDrive Personal have their own handlers because they have specific
    /// processing such as enabling OneDrive Business at the same time and registering sites, while
    /// GD / Dropbox / Box are gathered into the service-independent `on_simple_cloud_login` (#779).
    /// OneDrive for Business is included in the SharePoint sign-in, so a standalone LoginSuccess
    /// never arrives.
    fn on_login_success(hwnd: HWND, state_ptr: *mut WindowState, service: ServiceType) {
        // The authentication service is shared, so the other windows are signed in too, but only
        // this window handles `LoginSuccess`; their cloud status icons follow by the post (#3141).
        crate::presentation::windows::window_state::FsInvalidationController::notify_signed_in(
            hwnd, service,
        );
        match service {
            ServiceType::SharePoint => on_sp_login_success(hwnd, state_ptr),
            ServiceType::OneDrivePersonal => on_odp_login_success(hwnd, state_ptr),
            // GD / Dropbox / Box / pCloud are gathered into one service-independent route (#779).
            ServiceType::GoogleDrive
            | ServiceType::Dropbox
            | ServiceType::Box
            | ServiceType::PCloud => on_simple_cloud_login(hwnd, state_ptr, service),
            ServiceType::OneDriveBusiness => {
                log::warn!(
                    "LoginSuccess(OneDriveBusiness) is unexpected; SharePoint login covers Business"
                );
            }
        }
    }

    /// The common processing of a sign-in failure: shows the real `AppError` through the
    /// `ErrorPresenter` with the per-service title attached. After showing it, the focus returns
    /// to the active pane.
    fn on_login_error(
        hwnd: HWND,
        state_ptr: *mut WindowState,
        service: ServiceType,
        err: &AppError,
    ) {
        // fl! requires a key literal at compile time, so the title is resolved by branching on the
        // service kind.
        let title = match service {
            ServiceType::SharePoint | ServiceType::OneDriveBusiness => {
                crate::fl!("error-sp-login-title")
            }
            ServiceType::OneDrivePersonal => crate::fl!("error-odp-login-title"),
            ServiceType::GoogleDrive => crate::fl!("error-gd-login-title"),
            ServiceType::Dropbox => crate::fl!("error-dropbox-login-title"),
            ServiceType::Box => crate::fl!("error-box-login-title"),
            ServiceType::PCloud => crate::fl!("error-pcloud-login-title"),
        };
        if state_ptr.is_null() {
            log::error!("{}: {}", title, err);
            return;
        }
        // The notification is delegated to [`notify_user`] (#1957). If a `&mut *state_ptr` were
        // made here and `notify` called, then when it appears as a modal the re-entered `wnd_proc`
        // would overlap the `&mut WindowState` it makes from the same `state_ptr`. **This function
        // takes a `*mut WindowState`, so the backtracking of `tests/modal_dialog_borrow_test.rs`
        // stops here** — it may stop because the function splits the borrow by itself, and if it
        // held the borrow without splitting, that premise would collapse.
        unsafe {
            notify_user(
                hwnd,
                state_ptr,
                crate::presentation::windows::main_window::app_message::UserNotification {
                    title,
                    message: crate::presentation::error_notification::ErrorPresenter::localize(err),
                    severity: Some(err.severity()),
                },
            );
        }
        // After it closes, **take it again** and carry on. The `state_ptr` argument is not reused
        // because a `Blocking` notification appears as a modal — if the `wnd_proc` re-entered in
        // the meantime destroyed the window, `GWLP_USERDATA` is null, and it can stop there (the
        // module comment of `popup_host::state_of`).
        use crate::presentation::windows::window_state::{LayoutController, popup_host};
        if let Some(state) = unsafe { popup_host::state_of(hwnd) } {
            LayoutController::restore_active_pane_focus(state);
        }
    }

    /// The notification when a new release is found (#803). It only shows a toast that opens the
    /// release page on click, and does not download or self-update.
    ///
    /// "It was the latest version" and "the fetch failed" are not notified (they are not an
    /// operation the user requested, so the user is told only when there is a new version). The
    /// display time is made longer than the default to prevent it from being overlooked.
    fn on_update_available(
        state: &mut WindowState,
        release: crate::domain::update_check::ReleaseInfo,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        /// The display time (ms) of the update notification toast. The default 3 seconds is easy to
        /// miss.
        const UPDATE_TOAST_DURATION_MS: u32 = 10_000;

        let Some(toast) = &mut state.ui.toast_manager else {
            log::info!(
                "update available ({}) but the toast manager is not ready",
                release.tag
            );
            return;
        };
        toast.show(
            ToastOptions::info(crate::fl!("toast-update-available", version = release.tag))
                .with_duration(UPDATE_TOAST_DURATION_MS)
                .with_click_uri(release.html_url),
        );
    }

    /// Notifies that the settings file could not be read and the whole fell back to the default
    /// (#1290).
    ///
    /// Without it, "I wrote it but it has no effect" cannot be told apart from a bug in the
    /// implementation. The default 3 seconds is not enough to notice, so it is shown longer, as
    /// with the update notification (#803). The text is short to keep the toast at a length that
    /// can be read through (at the time of #855 the width was fixed and a single line fell to an
    /// ellipsis when it overflowed; since #2772 it wraps), i.e. the details of the failure are left
    /// in the warn log.
    fn on_config_load_failed(
        state: &mut WindowState,
        failure: crate::domain::config::ConfigLoadFailure,
        backup_dir: Option<String>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        /// The display time (ms) of the settings fallback notification.
        const CONFIG_TOAST_DURATION_MS: u32 = 10_000;

        let Some(toast) = &mut state.ui.toast_manager else {
            log::warn!(
                "config fell back to defaults ({failure:?}) but the toast manager is not ready"
            );
            return;
        };
        let mut options = ToastOptions::warning(crate::fl!("toast-config-load-failed"))
            .with_duration(CONFIG_TOAST_DURATION_MS);
        // Open the folder, not the set-aside destination itself. There is no association for
        // `.invalid`, and trying to open the file directly turns into the "choose a program to
        // open the file" prompt.
        if let Some(dir) = backup_dir {
            options = options.with_click_uri(dir);
        }
        toast.show(options);
    }

    /// The common processing of a token refresh success: log output + status bar update.
    fn on_token_refreshed(state_ptr: *mut WindowState, service: ServiceType) {
        log::info!(
            "{} token refreshed successfully in background",
            service_log_label(service)
        );
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            StatusUiController::update_status_bar(state);
        }
    }

    fn on_sp_login_success(hwnd: HWND, state_ptr: *mut WindowState) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state.services.auth_services.get(ServiceType::SharePoint);
            if let Some(auth) = auth_opt {
                use crate::infrastructure::onedrive_filesystem::{
                    OneDriveFileSystem, OneDriveType,
                };
                use crate::infrastructure::sharepoint_filesystem::SharePointFileSystem;
                use std::sync::Arc;
                // SharePoint and OneDrive for Business share the same authentication, so enable
                // both
                state
                    .services
                    .cloud_fs
                    .set_sharepoint(Some(Arc::new(SharePointFileSystem::new(auth.clone()))));
                state.services.cloud_fs.set_onedrive_business(Some(Arc::new(
                    OneDriveFileSystem::new(auth.clone(), OneDriveType::Business),
                )));
                StatusUiController::update_ui_state(state);
                // Refresh the OneDrive tree nodes with the latest authentication state
                TreeController::refresh_onedrive_root_children(state);
                // Expand Personal/Business of the OneDrive root node again
                {
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::ONEDRIVE_ROOT_PATH;
                    let od_root =
                        VirtualPath::Physical(std::path::PathBuf::from(ONEDRIVE_ROOT_PATH));
                    if let Some(h_od) =
                        TreeController::find_tree_item_by_virtual_path(state, &od_root)
                    {
                        TreeController::populate_onedrive_root_children(state, hwnd, h_od);
                    }
                }
                // Business pending navigation: get the root URL with the API and navigate
                use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
                if let Some(OneDrivePending::Business) =
                    state.ui.tree_view_state.pending_onedrive_nav.take()
                    && let Some(auth) = state.services.auth_services.get(ServiceType::SharePoint)
                {
                    use crate::infrastructure::onedrive_filesystem::{
                        OneDriveFileSystem, OneDriveType,
                    };
                    let odb_fs = OneDriveFileSystem::new(auth, OneDriveType::Business);
                    let root_url_opt = crate::infrastructure::async_utils::block_on_async(
                        odb_fs.get_drive_root_url(),
                    )
                    .ok()
                    .and_then(|r| r.ok());
                    if let Some(root_url) = root_url_opt {
                        let vpath =
                            crate::domain::virtual_path::VirtualPath::OneDrive { url: root_url };
                        let active_idx = state.ui.pane_manager.active_pane_index();
                        NavigationController::navigate_to_path(
                            state, hwnd, active_idx, vpath, None,
                        );
                    }
                }
                // Process the SharePoint site registration pending, if there is one
                if let Some((url, label)) = state.ui.tree_view_state.pending_sharepoint_site.take()
                {
                    let label_opt = if label.is_empty() || label == url {
                        None
                    } else {
                        Some(label)
                    };
                    state
                        .services
                        .registered_folder_manager
                        .add_with_label(url, label_opt);
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::save_config(state, None);
                    FolderBarController::notify_changed();
                    // Expand again via the dummy of the SP root
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::SHAREPOINT_ROOT_PATH;
                    use std::path::PathBuf;
                    let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
                    if let Some(h_sp) =
                        TreeController::find_tree_item_by_virtual_path(state, &sp_root)
                    {
                        TreeController::populate_sharepoint_root_children(state, hwnd, h_sp);
                    }
                }
                // If the sign-in came from selecting the SP root node, expand the SP root
                if state.ui.tree_view_state.pending_sharepoint_root_expand {
                    state.ui.tree_view_state.pending_sharepoint_root_expand = false;
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::SHAREPOINT_ROOT_PATH;
                    use std::path::PathBuf;
                    let sp_root = VirtualPath::Physical(PathBuf::from(SHAREPOINT_ROOT_PATH));
                    if let Some(h_sp) =
                        TreeController::find_tree_item_by_virtual_path(state, &sp_root)
                    {
                        TreeController::populate_sharepoint_root_children(state, hwnd, h_sp);
                    }
                }
                use crate::presentation::windows::window_state::LayoutController;
                LayoutController::restore_active_pane_focus(state);
                // The background refresh needs nothing here: the refresh timer every window sets
                // at creation picks the new session up (#3142).
            }
        }
    }

    fn on_odp_login_success(hwnd: HWND, state_ptr: *mut WindowState) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };
            let auth_opt = state
                .services
                .auth_services
                .get(ServiceType::OneDrivePersonal);
            if let Some(auth) = auth_opt {
                use crate::infrastructure::onedrive_filesystem::{
                    OneDriveFileSystem, OneDriveType,
                };
                use std::sync::Arc;
                state.services.cloud_fs.set_onedrive_personal(Some(Arc::new(
                    OneDriveFileSystem::new(auth.clone(), OneDriveType::Personal),
                )));
                StatusUiController::update_ui_state(state);
                // Refresh the OneDrive tree nodes with the latest authentication state
                TreeController::refresh_onedrive_root_children(state);
                // Expand Personal/Business of the OneDrive root node again
                {
                    use crate::domain::virtual_path::VirtualPath;
                    use crate::presentation::windows::window_state::tree_controller::ONEDRIVE_ROOT_PATH;
                    let od_root =
                        VirtualPath::Physical(std::path::PathBuf::from(ONEDRIVE_ROOT_PATH));
                    if let Some(h_od) =
                        TreeController::find_tree_item_by_virtual_path(state, &od_root)
                    {
                        TreeController::populate_onedrive_root_children(state, hwnd, h_od);
                    }
                }
                // Personal pending navigation
                use crate::presentation::windows::window_state::tree_view_state::OneDrivePending;
                if let Some(OneDrivePending::Personal) =
                    state.ui.tree_view_state.pending_onedrive_nav.take()
                {
                    use crate::domain::virtual_path::VirtualPath;
                    let vpath = VirtualPath::OneDrive {
                        url: "https://onedrive.live.com".to_string(),
                    };
                    let active_idx = state.ui.pane_manager.active_pane_index();
                    NavigationController::navigate_to_path(state, hwnd, active_idx, vpath, None);
                }
                use crate::presentation::windows::window_state::LayoutController;
                LayoutController::restore_active_pane_focus(state);
                // The refresh timer every window sets at creation picks the new session up
                // (#3142).
            }
        }
    }

    /// The common processing of a sign-in success for Google Drive / Dropbox / Box (#779).
    ///
    /// Only the FS construction is service-specific (the concrete `FileSystem` types differ and
    /// cannot be made into a table); from there on it is one service-independent route: UI update
    /// -> for ID-based (GD/Box), load the children of the tree root -> pending navigation
    /// (matching `service_type`) or navigate to the root -> restore the focus -> the token refresh
    /// timer. The root VirtualPath and `id_based` are taken from the descriptor of the unified
    /// scheme registry, which eliminates the hand-written root reconstruction and the per-variant
    /// filter.
    fn on_simple_cloud_login(hwnd: HWND, state_ptr: *mut WindowState, service: ServiceType) {
        if state_ptr.is_null() {
            return;
        }
        let state = unsafe { &mut *state_ptr };
        let Some(auth) = state.services.auth_services.get(service) else {
            return;
        };
        use std::sync::Arc;
        // Only the FS construction is service-specific (the concrete FileSystem types differ, so it
        // cannot be made into a table).
        match service {
            ServiceType::GoogleDrive => {
                use crate::infrastructure::google_drive_filesystem::google_drive_filesystem;
                // The export formats (#1885) are received from the shared cell that the vault
                // holds. If the default were passed here, the setting would stop taking effect from
                // the moment of signing in again.
                let export_formats = state.services.cloud_fs.google_export_formats();
                state
                    .services
                    .cloud_fs
                    .set_google_drive(Some(Arc::new(google_drive_filesystem(
                        auth.clone(),
                        export_formats,
                    ))));
            }
            ServiceType::Dropbox => {
                use crate::infrastructure::dropbox_filesystem::DropboxFileSystem;
                state
                    .services
                    .cloud_fs
                    .set_dropbox(Some(Arc::new(DropboxFileSystem::new(auth.clone()))));
            }
            ServiceType::Box => {
                use crate::infrastructure::box_filesystem::BoxFileSystem;
                state
                    .services
                    .cloud_fs
                    .set_box_storage(Some(Arc::new(BoxFileSystem::new(auth.clone()))));
            }
            ServiceType::PCloud => {
                use crate::infrastructure::pcloud_filesystem::PCloudFileSystem;
                state
                    .services
                    .cloud_fs
                    .set_pcloud(Some(Arc::new(PCloudFileSystem::new(auth.clone()))));
            }
            other => {
                log::warn!("on_simple_cloud_login called with unsupported service {other:?}");
                return;
            }
        }
        StatusUiController::update_ui_state(state);

        // The root VirtualPath / id_based are taken from the descriptor of the unified scheme
        // registry (#777/#779, which eliminates the double management by hand-written
        // reconstruction).
        let descriptor = crate::application::navigator::descriptor_for_service(service)
            .expect("simple cloud service is registered");
        let root = (descriptor
            .root_vpath
            .expect("cloud descriptor always has root_vpath"))();

        // ID-based (Google Drive / Box) loads the children of the root node and expands the tree.
        // URL-based (Dropbox) leaves the level under the root lazily expanded (the existing
        // behavior).
        if descriptor.id_based
            && let Some(h_root) = TreeController::find_tree_item_by_virtual_path(state, &root)
        {
            let path = root.to_path_buf();
            TreeController::populate_tree_children(state, hwnd, h_root, &path);
        }

        // If there is a pending navigation from the address bar history, go there; otherwise go to
        // the root. The matching is judged by service_type (which abolishes the per-variant match,
        // #779).
        let nav_target = state
            .ui
            .tree_view_state
            .pending_cloud_nav
            .take()
            .filter(|p| p.service_type() == Some(service))
            .unwrap_or(root);
        let active_idx = state.ui.pane_manager.active_pane_index();
        // Drawing and tree sync are gathered in handle_list_dir_complete.
        NavigationController::navigate_to_path(state, hwnd, active_idx, nav_target, None);

        use crate::presentation::windows::window_state::LayoutController;
        LayoutController::restore_active_pane_focus(state);
        // The refresh timer every window sets at creation picks the new session up (#3142).
    }

    fn on_tab_selected(
        hwnd: HWND,
        state_ptr: *mut WindowState,
        pane_idx: usize,
        new_tab_index: usize,
    ) {
        if !state_ptr.is_null() {
            let state = unsafe { &mut *state_ptr };

            if let Some(pane) = state.ui.pane_manager.panes.get_mut(pane_idx) {
                let active_tab_index = pane.active_tab_index();
                if new_tab_index < pane.tabs.len() && new_tab_index != active_tab_index {
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(false);
                    }
                    pane.set_active_tab_index(new_tab_index);
                    if let Some(lv) = &pane.active_tab().list_view {
                        lv.set_visible(true);
                    }

                    state.ui.pane_manager.set_active_pane_index(pane_idx);

                    if let Err(e) = NavigationController::refresh_pane(state, pane_idx, None) {
                        log::error!("Failed to refresh pane {}: {}", pane_idx, e);
                    }

                    // The swap between Home (#681) and the list is also done at once, without
                    // waiting for the enumeration to complete.
                    crate::presentation::windows::window_state::HomeController::sync(
                        state, hwnd, pane_idx,
                    );

                    // The active URL changes with the tab switch, so all Panels are notified at
                    // once without waiting for the enumeration to complete (the behavior is aligned
                    // with the keyboard Ctrl+PageUp/Down route).
                    PanelHost::url_changed(state, hwnd);

                    // Re-establish the watch on the folder displayed by the tab after the switch
                    // (#536).
                    DirWatcherController::reattach_watcher(state, hwnd, pane_idx);

                    unsafe {
                        use crate::presentation::windows::window_state::LayoutController;
                        LayoutController::restore_active_pane_focus(state);

                        let mut rect = windows::Win32::Foundation::RECT::default();
                        let _ =
                            windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
                        crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                            hwnd,
                            state,
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                        );
                    }
                } else if pane_idx != state.ui.pane_manager.active_pane_index() {
                    // When a tab of another pane is clicked, only the active pane is switched
                    state.ui.pane_manager.set_active_pane_index(pane_idx);
                    // A pane switch is also a change of the active URL. Notify all Panels.
                    PanelHost::url_changed(state, hwnd);
                    use crate::presentation::windows::window_state::LayoutController;
                    LayoutController::restore_active_pane_focus(state);
                }
            }
        }
    }

    /// The settings were imported as a whole (#1504).
    ///
    /// Before [`on_settings_changed`](Self::on_settings_changed), **it rebuilds the in-memory
    /// holders from the disk**. Unlike the OK of the settings dialog, with an import the history,
    /// bookmarks, pins and tags are correct on the side of the imported file rather than "the
    /// values this session currently holds", so without reading them again only those would revert
    /// at the next save (see the doc of `LayoutController::reload_from_config`).
    ///
    /// The tree is rebuilt unconditionally. The rebuilding of `on_settings_changed` happens only
    /// when the enabling/disabling of a cloud changed, and the bookmarks and Pinned sections are
    /// out of its scope — **those are what change most on an import**, so it is rebuilt without
    /// looking at whether anything changed (it is a one-time operation the user explicitly
    /// triggered, so the cost of the tree being collapsed again may be paid).
    fn on_settings_imported(hwnd: HWND, state_ptr: *mut WindowState) {
        log::info!("Reapplying settings after import");
        if state_ptr.is_null() {
            return;
        }
        {
            let state = unsafe { &mut *state_ptr };
            use crate::presentation::windows::window_state::LayoutController;
            // The tab decorations (#1437) are shared by all windows, so the content changes on the
            // re-read only in the window that processes this first. That window delivers the
            // places that changed to all windows (the later windows see no difference).
            let decorations_before = state.services.tab_decoration_manager.to_config();
            LayoutController::reload_from_config(state);
            let decorations_after = state.services.tab_decoration_manager.to_config();
            if decorations_before != decorations_after {
                let keys: std::collections::BTreeSet<String> = decorations_before
                    .into_iter()
                    .chain(decorations_after)
                    .map(|entry| entry.path)
                    .collect();
                crate::presentation::keyboard::tab_ops::propagate_decorations(
                    state,
                    keys.into_iter().collect(),
                    true,
                );
            }
            use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
            MainWindowInitializer::rebuild_tree_roots(state);
        }
        on_settings_changed(hwnd, state_ptr);
        // Redraw the tag badges and the content of the lists with the imported side.
        let state = unsafe { &mut *state_ptr };
        PanelHost::reload(state, hwnd);
    }

    fn on_settings_changed(hwnd: HWND, state_ptr: *mut WindowState) {
        if state_ptr.is_null() {
            return;
        }
        let state = unsafe { &mut *state_ptr };

        let config = if let Some(repo) = &state.services.config_repository {
            repo.load()
        } else {
            return;
        };

        // The key bindings, gestures and the launch modifiers of the incremental search
        // (#1409). It only swaps the one table per process, so the result is the same even if all
        // windows do the same thing (the last one wins). No differential check is interposed — the
        // merge only rebuilds a table of a few hundred entries, and runs only as many times as
        // there are windows per save of the settings. The default of the layout (#1529) is judged
        // and applied when not yet decided, as at startup (it is not saved — fixing the saved
        // value is the job of startup, and writing it here would conflict with the saving of the
        // settings). Rebuild it **before** the `apply_theme_all` below. The tooltips of the command
        // bar are re-established there and derive the key notation from this table (#2372).
        {
            let mut config = config.clone();
            crate::infrastructure::keyboard_layout::fill_if_missing(&mut config);
            crate::presentation::keyboard::binding::reload_from_config(&config);
        }
        // The layout of the command bar (`[command_bar]`, #2604). It is taken from the same
        // version **right after** the table is rebuilt — the buttons of user-defined commands
        // hold the slot of the table as their id, so if the versions drift, the button that was
        // pressed resolves to a different alias. If the layout is the same, the band does
        // nothing.
        if let Some(tb) = state.ui.ui_components.toolbar.as_mut() {
            tb.set_layout(crate::presentation::keyboard::binding::command_bar());
        }

        // Rebuild the tree roots only when the enabling/disabling of a cloud changed (#639).
        // So that the tree is not collapsed every time by a change of only the theme / font /
        // language, it is limited to when there is a difference. The judgment iterates the cloud
        // descriptors of the unified scheme registry and matches whether the tree root of each
        // service (the descriptor's `root_vpath`) is in item_map (i.e. the current display state)
        // against the enabled/disabled state in the settings (the descriptor's `enabled`) (#779,
        // which eliminates the 5 per-variant any() calls).
        //
        // The sections hidden from the tree (#2999) are compared with the set the current model
        // was built with — not with what the tree shows, because WSL / Cloud / Synced folders /
        // Tags can also be absent for reasons of their own (0 items, disabled). Turning
        // `[tags] enabled` on or off is compared the same way (#3031).
        {
            if TreeController::tree_roots_need_rebuild(state, &config) {
                use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
                MainWindowInitializer::rebuild_tree_roots(state);
                // The rebuild drops the current location's highlight, and a section that appears
                // again may hold the current location, so realign (it skips an ancestor that is
                // still absent).
                TreeController::sync_tree_with_current_path(state, hwnd);
            }
        }

        // Applying the export formats of Google native formats (#1885). **It only swaps the
        // content of the cell** — the live FS instances look at the same cell, so there is no need
        // to rebuild the slot (rebuilding would break the same-FS judgment by `Arc::ptr_eq` for
        // as many tabs as are open). No differential check is interposed because the write is one
        // `RwLock` operation and there is nothing to look up again.
        state
            .services
            .cloud_fs
            .set_google_export_formats(config.google_export_formats());

        // Applying the external index (Everything, #651). It only swaps the content of the switch —
        // the per-tab registries look at the same handle, so they are not rebuilt.
        state
            .services
            .cloud_fs
            .set_everything_search_enabled(config.everything_search_enabled());

        // Applying the natural-order sort (#1357). The differential check, the application to all
        // panes, all tabs and the tree, and the invalidation of the background sort in progress
        // are handled by `apply_natural_sort`.
        crate::presentation::windows::window_state::ViewSettingsController::apply_natural_sort(
            state,
            config.natural_sort_enabled(),
        );

        // Applying the always-on auto-fit (#1829). The differential check, the application to all
        // panes and all tabs, and looking up the saved widths again when it falls to off are
        // handled by `apply_auto_fit_columns`.
        crate::presentation::windows::window_state::ViewSettingsController::apply_auto_fit_columns(
            state,
            config.auto_fit_columns_enabled(),
        );

        // Applying the auto-hiding of columns (#1422). The differential check and the
        // recalculation for all panes and all tabs are handled by `apply_auto_hide_columns`.
        crate::presentation::windows::window_state::ViewSettingsController::apply_auto_hide_columns(
            state,
            config.auto_hide_columns_enabled(),
        );

        // Applying the parallel execution (#1475). The flag is read at submission, so it takes
        // effect from later submissions.
        if let Some(jm) = &state.services.job_manager {
            jm.set_parallel_transfers(config.parallel_transfers());
            // The policy of the Virtual Trash (#1434). It is read at submission, like the parallel
            // execution. The Undo of what has already been set aside is possible even if it is
            // switched off here, because the record holds the set-aside destination.
            jm.set_virtual_trash(
                crate::domain::virtual_trash::VirtualTrashPolicy::from_config(
                    &config,
                    crate::infrastructure::app_paths::virtual_trash_dir(),
                    state.services.file_system.clone(),
                ),
            );
        }
        // The retained count of the persistent operation log (#1449). It takes effect from later
        // records.
        crate::infrastructure::operation_log_repository::OperationLogWriter::global()
            .set_max_entries(config.operation_log_max_entries());

        // Applying the budget of the network reachability probe (#1376). It is read at every
        // enumeration, so it takes effect from later navigations.
        crate::infrastructure::network_reachability::set_timeout_ms(
            config.network_reachability_timeout_ms(),
        );

        // Applying the tuning of the auto refresh (#1375). The debounce window is handed over in
        // full when the watcher thread is created, and the exclusions and thresholds are looked at
        // only when the watch is attached, so applying them includes **re-establishing the watch
        // when they change**. Pausing is session state, so it is not touched here (it does not
        // resume by itself on the OK of the settings).
        if state.ui.watch.apply_config(&config) {
            crate::presentation::windows::window_state::DirWatcherController::reapply_watch_policy(
                state, hwnd,
            );
        }

        // Applying the exclusions of the automatic loading of the preview (#1471). When they
        // change, this includes showing again what is currently displayed under the new exclusions
        // (it does not take effect only after choosing again).
        crate::presentation::windows::window_state::PreviewController::apply_config(state, &config);

        // Applying the always-hidden patterns (#1457). They are dropped at enumeration, so when
        // they change, applying them includes re-enumerating all panes and refetching the tree node
        // of the current folder of each pane. The temporary lift is session state, so it is not
        // touched here.
        if state.ui.global_hide.apply_config(&config) {
            for pane_index in 0..state.ui.pane_manager.panes.len() {
                let _ = NavigationController::refresh_pane(state, pane_index, None);
            }
            TreeController::reload_current_folder_nodes(state, hwnd);
        }

        // Applying the tuning of icon fetching (#1374). Icons that are already resolved remain
        // under the old policy unless they are fetched again, so applying it includes **fetching
        // the tree roots and all panes again when it changes**. The tree roots (drives, pins) hold
        // icons fetched synchronously on the UI thread and are not fetched again by the role
        // resolution of the visible nodes, so a rebuild is needed.
        if crate::presentation::windows::window_state::RolesController::apply_icon_tuning(
            state, &config,
        ) {
            use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
            MainWindowInitializer::rebuild_tree_roots(state);
            for pane_index in 0..state.ui.pane_manager.panes.len() {
                crate::presentation::windows::window_state::RolesController::seed_role_items_for_pane(
                    state, pane_index,
                );
            }
        }

        // Applying the migemo dictionary (#864). The dictionary is not reloaded unless it changed,
        // so passing through here on a settings change unrelated to migemo costs nothing.
        {
            let migemo_config = config.migemo.clone().unwrap_or_default();
            state.ui.migemo.apply_config(
                migemo_config.is_enabled(),
                migemo_config.dict_path.as_ref().map(std::path::Path::new),
            );
        }

        // The matching mode of the incremental search (#1469). If the query is not empty, the
        // matcher is rebuilt.
        state.ui.search_state.set_match_mode(
            crate::application::incremental_matcher::IncrementalMatchMode::from_config(
                config.incremental_search.as_ref(),
            ),
        );
        // If the mode changed during a search and the matcher was rebuilt, the highlight is also
        // swapped to the new matcher.
        crate::presentation::windows::window_state::SearchController::sync_highlight(state);

        // Immediate application of the theme and font
        let current_dpi = state.ui.theme_state.theme.dpi;
        let new_theme = crate::presentation::theme::Theme::new(&config.theme);
        state.ui.theme_state.theme = new_theme;
        state.ui.theme_state.update_dpi(current_dpi);
        use crate::presentation::windows::window_state::LayoutController;
        LayoutController::apply_theme_all(state, hwnd);

        // Switching the dual pane
        let want_dual = config.window.is_dual_pane;
        let have_dual = state.ui.pane_manager.panes.len() > 1;
        if want_dual != have_dual {
            PaneLifecycleController::set_dual_mode(state, want_dual, hwnd);
        }

        // Switching the tree view
        let want_tree = config.window.show_tree_view;
        let have_tree = state.ui.layout_state.show_tree_view;
        if want_tree != have_tree {
            state.ui.layout_state.show_tree_view = want_tree;
            if !want_tree {
                // Dismiss the filter of the tree that disappears (#1447).
                crate::presentation::windows::window_state::OmnibarController::dismiss_tree_filter_for_hidden_tree(
                    state, hwnd,
                );
                // Release the lock of the tree selection too (#1898).
                crate::presentation::windows::window_state::TreeController::release_lock_without_realign(
                    state,
                );
                state.ui.layout_state.last_focused_pane =
                    crate::presentation::windows::window_state::FocusedPane::ListView;
            }
        }

        // The display switch of the toolbar / status bar (#1505). The values are copied and then
        // passed through `apply_bar_visibility` — the recalculation of the layout below alone is
        // not enough, because the extension of Mica and the bottom margin of toasts must follow.
        state.ui.layout_state.show_toolbar = config.window.show_toolbar;
        state.ui.layout_state.show_folder_bar = config.window.show_folder_bar;
        // The bookmarks panel (settings dialog) edits a private draft and applies it to the shared
        // manager in `after_save`, right before this notification reaches all windows on OK
        // (#3002). The folder bar (#1431) is then checked against the generation and rebuilt.
        FolderBarController::sync(state);
        state.ui.layout_state.show_status_bar = config.window.show_status_bar;
        LayoutController::apply_bar_visibility(state, hwnd);

        // Recalculate the layout
        unsafe {
            let mut rect = windows::Win32::Foundation::RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
            crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                hwnd,
                state,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
        }

        // When the tree view was shown, sync it with the current path (a forced resync even for the
        // same URL)
        if want_tree && !have_tree {
            PanelHost::reload(state, hwnd);
        } else if !want_tree {
            LayoutController::restore_active_pane_focus(state);
        }

        // Immediate application of a language change
        let new_lang = config.language.clone();
        let old_lang = state.ui.theme_state.language.clone();
        if new_lang != old_lang {
            state.ui.theme_state.language = new_lang.clone();
            if let Err(e) = crate::infrastructure::i18n::change_language(new_lang) {
                log::error!("Failed to change language: {}", e);
            } else {
                // Rebuild the display strings that are kept in place with the new locale. **What to
                // rebuild is gathered in `LocaleController::reapply`** (#1667) — if a procedure
                // were added directly here, the next person who adds an `fl!` to a permanent
                // display would leave the same stale text behind.
                crate::presentation::windows::window_state::LocaleController::reapply(state);
            }
        }

        // Immediate application of the BYO credentials of Google Drive / Box. The client_id of
        // config.toml and the client_secret (DPAPI store first, plain-text fallback) are read again and the running
        // AuthService is swapped (no restart needed). Only when the credentials actually changed,
        // the session and old token tied to the old client are discarded to prompt a sign-in
        // again (#792. About 40 lines x 2, nearly identical for GD/Box, were gathered into one
        // service-descriptor-driven function).
        for spec in byo_credentials_specs().iter() {
            apply_byo_credentials(hwnd, state, &config, spec);
        }

        // Apply whether the Jump List shows "Recent" (#799). Without waiting for a restart, the
        // history that is already published also disappears in the republish right after this
        // (the effect of turning it off shows up at once).
        state.services.jump_list_recent_enabled = config.jump_list_recent_enabled();
        crate::presentation::windows::window_state::JumpListController::refresh(state);

        // Whether "go up" during an instant filter takes 2 steps (#1442). It is a cache so that the
        // config is not read again at every keystroke, so it is copied here on every change.
        state.ui.ui_components.filter_clear_on_go_up = config.filter_clear_on_go_up();

        // The 3 toggles of cursor movement (#1482). Copied with the same function as at startup.
        state.ui.ui_components.apply_cursor_navigation(&config);

        // Applying resident operation (#1441). It is one thing per process, so with this
        // notification delivered to all windows it is called as many times as there are windows,
        // but `apply` is idempotent (it applies only the difference to the OS). Failures (a hotkey
        // held by another application, a handwritten value in the config that does not pass
        // validation) are reported with a toast — a log alone cannot tell "I wrote it but it has
        // no effect" apart from a bug in the implementation (the same reason as #1290). So that
        // the same toast does not appear as many times as there are windows, only the primary
        // window shows it.
        {
            let failures = crate::presentation::windows::resident::apply(&config);
            if crate::presentation::windows::window_registry::is_primary(hwnd) {
                on_resident_apply_failures(state, failures);
            }
        }

        // Notify all Panels of the settings change (a foothold equivalent to Dolphin's
        // Panel::readSettings).
        PanelHost::refresh_settings(state, hwnd);
    }

    /// Turns the failures of `resident::apply` into toasts (#1441). The text is short because the
    /// toast has a fixed width and a single line (#855), i.e. the details of the reason remain in
    /// the warn log on the `apply` side.
    fn on_resident_apply_failures(
        state: &mut WindowState,
        failures: Vec<crate::presentation::windows::resident::ApplyFailure>,
    ) {
        use crate::presentation::components::toast_notification::ToastOptions;
        use crate::presentation::windows::resident::ApplyFailure;
        for failure in failures {
            let message = match &failure {
                ApplyFailure::HotkeyInvalid { value, reason } => {
                    log::warn!("[resident] hotkey {value:?} rejected: {reason:?}");
                    crate::fl!("toast-hotkey-invalid", value = value.as_str())
                }
                ApplyFailure::HotkeyRegisterFailed { chord } => {
                    crate::fl!("toast-hotkey-register-failed", chord = chord.as_str())
                }
                ApplyFailure::TrayIconFailed => {
                    log::warn!("[resident] tray icon could not be added");
                    crate::fl!("toast-tray-icon-failed")
                }
            };
            let Some(toast) = &mut state.ui.toast_manager else {
                log::warn!("[resident] {message} (toast manager not ready)");
                continue;
            };
            toast.show(ToastOptions::warning(message));
        }
    }

    /// Executes an external integration IPC command (#487). Both the startup arguments of the first
    /// instance itself and the requests received from the second instance are processed through
    /// this same route.
    ///
    /// The received path is not necessarily a local physical path, and strings with a scheme such
    /// as `https://…` / `gdrive://` / `sftp://` also come in through the same entrance. The
    /// conversion to `VirtualPath` is gathered in
    /// [`crate::infrastructure::single_instance::virtual_path_from_arg`] (#1078), and
    /// `VirtualPath::from_physical` must not be called directly here.
    ///
    /// # Safety
    /// Unsafe because it performs Win32 window operations (creating a new tab, bringing to the
    /// front).
    unsafe fn on_ipc_command(
        state: &mut WindowState,
        hwnd: HWND,
        command: crate::infrastructure::single_instance::IpcCommand,
    ) {
        use crate::infrastructure::single_instance::IpcCommand;
        use crate::presentation::windows::window_state::file_ops_properties::FilePropertiesController;

        match command {
            // Open each folder in a new tab.
            //
            // A non-physical argument (`wpd://` / `sftp://` / `gdrive://` / `file://` / `shell:` …)
            // lands here whether it is a folder or a file, because the sender has no FS to ask
            // (#1078). Its tab's first listing asks the FS on the worker, and a file opens its
            // parent with the file focused instead (#3147). Which arguments pay that lookup is
            // decided by `arg_kind_unknown`. `--new-window` tabs carry the same decision through
            // `StartupTab::file_opens_parent` (#3153).
            IpcCommand::ShowFolders(paths) => {
                let pane_index = state.ui.pane_manager.active_pane_index();
                for path in paths {
                    let vpath = arg_to_vpath(state, pane_index, &path);
                    unsafe {
                        if crate::infrastructure::single_instance::arg_kind_unknown(&path, &vpath) {
                            NavigationController::open_argument_in_new_tab(
                                state, hwnd, pane_index, vpath,
                            );
                        } else {
                            NavigationController::open_path_in_new_tab(
                                state, hwnd, pane_index, vpath, None, None,
                            );
                        }
                    }
                }
                unsafe { bring_to_front(hwnd) };
            }
            // Open the parent folder and select the target item. If there is no parent (directly
            // under a drive, a pseudo path, the root of a service, etc.), open it as it is (the
            // branching is gathered in `show_items_target`, #1073 / #1078).
            IpcCommand::ShowItems(paths) => {
                let pane_index = state.ui.pane_manager.active_pane_index();
                for path in paths {
                    let (vpath, target_name) = {
                        // The judgment of the archive component looks at the real entity (through
                        // the router). The borrow is closed here before proceeding to the
                        // `open_path_in_new_tab` below (which takes the whole state).
                        let nav = &state.ui.pane_manager.panes[pane_index]
                            .active_tab()
                            .navigator;
                        crate::infrastructure::single_instance::show_items_target(&path, |vp| {
                            nav.is_archive_file(vp)
                        })
                    };
                    unsafe {
                        NavigationController::open_path_in_new_tab(
                            state,
                            hwnd,
                            pane_index,
                            vpath,
                            target_name,
                            None,
                        );
                    }
                }
                unsafe { bring_to_front(hwnd) };
            }
            // Open the property sheet of each item (the shell's properties verb). The
            // interpretation of paths with a scheme and the resolution of the FS are on the
            // controller side (#1078 / #1123). The sheets are posted (#3170), so they open after
            // the window is brought to the front, and come up above it.
            IpcCommand::ShowItemProperties(paths) => {
                for path in paths {
                    FilePropertiesController::handle_show_arg_properties(state, &path, hwnd);
                }
                unsafe { bring_to_front(hwnd) };
            }
            // A second launch with no arguments: only bring the existing window to the front.
            IpcCommand::Activate => unsafe { bring_to_front(hwnd) },
            // The arm of `handle` receives it first (it builds a window, so it cannot go into the
            // `&mut WindowState`).
            IpcCommand::NewWindow(_) => {
                log::warn!("IpcCommand::NewWindow reached on_ipc_command; ignored");
            }
        }
    }

    /// Reduces `--new-window <paths>` (#798) to the sequence of tabs to build the window with. With
    /// no paths, it is the startup decision of the config ([`WindowOpen::Startup`]). The
    /// interpretation of paths is the same [`arg_to_vpath`] as for `ShowFolders` (`https://` /
    /// `gdrive://` also come in through the same entrance). File arguments are settled on the first
    /// listing of their tab (#3153).
    fn ipc_new_window_open(state: &WindowState, paths: &[std::path::PathBuf]) -> WindowOpen {
        use crate::presentation::windows::window_state::startup_tabs::{StartupTab, StartupTabs};
        if paths.is_empty() {
            return WindowOpen::Startup;
        }
        let pane_index = state.ui.pane_manager.active_pane_index();
        let tabs: Vec<_> = paths
            .iter()
            .map(|path| {
                let vpath = arg_to_vpath(state, pane_index, path);
                let kind_unknown =
                    crate::infrastructure::single_instance::new_window_arg_kind_unknown(
                        path, &vpath,
                    );
                StartupTab::argument(vpath, kind_unknown)
            })
            .collect();
        WindowOpen::Tabs(StartupTabs {
            tabs,
            active_index: 0,
        })
    }

    /// Converts one argv / IPC path to a `VirtualPath` (#1078 / #1199).
    ///
    /// The judgment of the archive component cannot be decided by the extension alone (a
    /// directory named `foo.zip`, a directory `assets.zip/` inside a ZIP), so a predicate that
    /// looks at the real entity is passed through the router.
    fn arg_to_vpath(
        state: &WindowState,
        pane_index: usize,
        path: &std::path::Path,
    ) -> crate::domain::virtual_path::VirtualPath {
        let nav = &state.ui.pane_manager.panes[pane_index]
            .active_tab()
            .navigator;
        crate::infrastructure::single_instance::virtual_path_from_arg(path, |vp| {
            nav.is_archive_file(vp)
        })
    }

    /// Brings the existing window to the front. If it is stored in the tray (hidden), it is
    /// shown, and if it is minimized, it is restored and then brought to the very front (the merge
    /// point is `resident::bring_to_front`, #1441).
    ///
    /// # Safety
    /// Unsafe because it performs Win32 window operations.
    unsafe fn bring_to_front(hwnd: HWND) {
        unsafe { crate::presentation::windows::resident::bring_to_front(hwnd) }
    }

    None
}

/// The delivery destination of [`AppMessage::ShowModalDialog`] (#1940).
///
/// **`&mut WindowState` is not passed to any handler.** The moment it is passed, this function
/// stays holding the borrow, and it overlaps the `&mut WindowState` that the `wnd_proc`
/// re-entered during the modal loop makes from `GWLP_USERDATA` (the module comment of
/// `popup_host`: "fixing the inside of a function does not close it if the caller holds it").
/// Each handler divides the borrow into sections by itself.
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null. Call it from the UI thread.
/// Tests catch the post and call here directly (`crate::tests::modal_pump`), so it is
/// `pub(crate)`.
pub(crate) unsafe fn open_modal_dialog(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    kind: crate::presentation::windows::main_window::app_message::ModalDialogKind,
) {
    use crate::presentation::command_handler::file_ops::FileOpsHandler;
    use crate::presentation::command_handler::network::NetworkHandler;
    use crate::presentation::command_handler::view::ViewHandler;
    use crate::presentation::keyboard::KeyboardHandler;
    use crate::presentation::windows::main_window::app_message::ModalDialogKind as Kind;
    use crate::presentation::windows::window_state::{
        DuplicateFinderController, FilePropertiesController, FileVerifyController,
        FolderSyncController, TagController, TransferReportController, TreeController,
        folder_compare_controller::FolderCompareController,
    };

    unsafe {
        match kind {
            Kind::Settings => ViewHandler::open_settings(hwnd),
            Kind::ShortcutHelp => ViewHandler::open_shortcut_help(hwnd),
            Kind::About => ViewHandler::open_about(hwnd),
            Kind::NotificationHistory => open_notification_history(hwnd, state_ptr),
            Kind::OperationLog { entries } => open_operation_log(hwnd, state_ptr, entries),
            Kind::UndoHistory => open_undo_history(hwnd, state_ptr),
            Kind::VirtualTrash => open_virtual_trash(hwnd, state_ptr),
            Kind::FileTypeSummary { all, selected } => {
                open_file_type_summary(hwnd, state_ptr, *all, selected.map(|s| *s))
            }
            Kind::SettingsExport => ViewHandler::open_settings_export(hwnd),
            Kind::SettingsImport => ViewHandler::open_settings_import(hwnd),
            Kind::ExitConfirm {
                restore_focus_to_address_bar,
            } => KeyboardHandler::confirm_exit(hwnd, restore_focus_to_address_bar),
            Kind::ApplyViewPropsConfirm { current, fs } => {
                FileOperationController::confirm_apply_view_props(hwnd, current, fs)
            }
            Kind::RecycleBinShellOp(op) => FileOperationController::run_recycle_bin_shell_op(hwnd, op),
            Kind::UnblockConfirm { fs, items } => {
                FilePropertiesController::confirm_unblock(hwnd, fs, items)
            }
            Kind::BulkEditConfirm { plan } => {
                crate::presentation::windows::window_state::FileExecuteController::confirm_bulk_edit_and_run(
                    hwnd, *plan,
                )
            }
            Kind::ShellLaunch(launch) => {
                crate::presentation::windows::window_state::FileExecuteController::run_shell_launch(
                    hwnd, launch,
                )
            }
            Kind::RemoteEditUpload { id, hash } => {
                crate::presentation::windows::window_state::RemoteEditController::confirm_upload(
                    hwnd, id, hash,
                )
            }
            Kind::UserCommandPrompt { plan } => {
                crate::presentation::windows::window_state::UserCommandController::prompt_and_run(
                    hwnd, *plan,
                )
            }
            Kind::TransferConfirm { request } => {
                FileOperationController::confirm_transfer_and_submit(hwnd, *request)
            }
            Kind::DuplicateConfirm {
                items,
                fs,
                pane_index,
            } => FileOperationController::confirm_duplicate_and_submit(hwnd, items, fs, pane_index),
            Kind::TagSweepConfirm { changes } => TagController::confirm_sweep_and_apply(hwnd, changes),
            Kind::TagManage => TagController::open_manage(hwnd),
            Kind::TagRules => TagController::open_rules(hwnd),
            Kind::GoTo => KeyboardHandler::open_goto(hwnd),
            Kind::SmbConnect {
                initial,
                navigate_to,
            } => NetworkHandler::open_smb_connect(hwnd, initial, navigate_to.as_deref()),
            Kind::CloudLoginConfirm(request) => {
                crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator
                    ::confirm_and_login(hwnd, request)
            }
            Kind::MapNetworkDrive { prefill } => {
                crate::presentation::windows::window_state::NetworkDriveController::open_map_dialog(
                    hwnd,
                    prefill.as_deref(),
                )
            }
            Kind::ConfirmForceDisconnect { letter, remote } => {
                crate::presentation::windows::window_state::NetworkDriveController::confirm_force_disconnect(
                    hwnd, letter, &remote,
                )
            }
            Kind::SmbConnections => NetworkHandler::open_smb_connections(hwnd),
            Kind::SftpConnect { host, port, user } => {
                NetworkHandler::open_sftp_connect(hwnd, host.as_deref(), port, user.as_deref())
            }
            Kind::FtpConnect {
                host,
                port,
                user,
                secure,
            } => NetworkHandler::open_ftp_connect(
                hwnd,
                host.as_deref(),
                port,
                user.as_deref(),
                secure,
            ),
            Kind::WebDavConnect {
                host,
                port,
                path,
                user,
                secure,
            } => NetworkHandler::open_webdav_connect(
                hwnd,
                host.as_deref(),
                port,
                path.as_deref(),
                user.as_deref(),
                secure,
            ),
            Kind::S3Connect {
                host,
                port,
                path,
                access_key_id,
                secure,
            } => NetworkHandler::open_s3_connect(
                hwnd,
                host.as_deref(),
                port,
                path.as_deref(),
                access_key_id.as_deref(),
                secure,
            ),
            Kind::SeafileConnect {
                host,
                port,
                user,
                secure,
            } => NetworkHandler::open_seafile_connect(
                hwnd,
                host.as_deref(),
                port,
                user.as_deref(),
                secure,
            ),
            Kind::MegaConnect { user } => NetworkHandler::open_mega_connect(hwnd, user.as_deref()),
            Kind::ConnectionsManage => NetworkHandler::open_connections_manage(hwnd),
            Kind::CloudManage => NetworkHandler::open_cloud_manage(hwnd),
            Kind::SharepointSite => TreeController::open_sharepoint_site(hwnd),
            Kind::TransferReport { pending, report } => {
                TransferReportController::open_report(hwnd, *pending, *report)
            }
            Kind::Split { request } => FileOperationController::open_split_dialog(hwnd, *request),
            Kind::Join {
                first_part,
                default_name,
                dest_dir,
                active_fs,
            } => FileOperationController::open_join_dialog(
                hwnd,
                first_part,
                default_name,
                dest_dir,
                active_fs,
            ),
            Kind::Extract { request } => {
                FileOperationController::open_extract_dialog(hwnd, *request)
            }
            Kind::Compress { request } => {
                FileOperationController::open_compress_dialog(hwnd, *request)
            }
            Kind::DuplicateName {
                item,
                fs,
                pane_index,
            } => FileOperationController::open_duplicate_name(hwnd, *item, fs, pane_index),
            Kind::TransferDestination {
                is_move,
                dest_pane_index,
                initial,
                sources,
                rename_from,
                tag_keys,
            } => FileOperationController::open_transfer_destination(
                hwnd,
                is_move,
                dest_pane_index,
                initial,
                sources,
                rename_from,
                tag_keys,
            ),
            Kind::CreateLinks {
                dest_pane_index,
                initial,
                sources,
            } => FileOperationController::open_create_links(hwnd, dest_pane_index, initial, sources),
            Kind::RenameItem {
                path,
                current_name,
                fs,
                old_key,
            } => FileOperationController::open_rename_dialog(hwnd, path, current_name, fs, old_key),
            Kind::BatchRename {
                items,
                active_fs,
                tag_keys,
            } => FileOperationController::open_batch_rename_dialog(hwnd, items, active_fs, tag_keys),
            Kind::DeleteConfirm {
                sources,
                names,
                permanent,
                tag_keys,
                summary,
            } => FileOperationController::open_delete_confirm(
                hwnd, sources, names, permanent, tag_keys, summary,
            ),
            Kind::RegisteredFolders => FileOpsHandler::open_registered_folders(hwnd),
            Kind::TransferToRegisteredFolder {
                is_move,
                active_index,
                sources,
                tag_keys,
            } => FileOperationController::open_transfer_to_registered_folder(
                hwnd,
                is_move,
                active_index,
                sources,
                tag_keys,
            ),
            Kind::TransferCascadeMenu {
                is_move,
                active_index,
                sources,
                tag_keys,
            } => cascade_dest_menu::open(
                hwnd,
                cascade_dest_menu::CascadeTransfer {
                    is_move,
                    active_index,
                    sources,
                    tag_keys,
                },
            ),
            Kind::ArchivePassword { request } => {
                DirectoryListingController::open_archive_password(hwnd, *request)
            }
            Kind::ArchivePasswordEntry { archive } => {
                crate::presentation::windows::window_state::ArchivePasswordController::open_entry(
                    hwnd, archive,
                )
            }
            Kind::SyncPreview { pending } => FolderSyncController::open_preview(hwnd, *pending),
            Kind::FileVerify { pending } => FileVerifyController::open_result(hwnd, *pending),
            Kind::ChecksumCreate { request } => {
                crate::presentation::windows::window_state::ChecksumController::open_create(
                    hwnd, *request,
                )
            }
            Kind::BulkCreateFiles { request } => {
                crate::presentation::windows::window_state::BulkCreateController::open(
                    hwnd, *request,
                )
            }
            Kind::ChecksumVerify { pending } => {
                crate::presentation::windows::window_state::ChecksumController::open_verify_result(
                    hwnd, *pending,
                )
            }
            Kind::ImageReencodeConfirm { fs, items, turn } => {
                crate::presentation::windows::window_state::ImageRotateController::confirm_reencode(
                    hwnd, fs, items, turn,
                )
            }
            Kind::TextConvert { pending } => {
                crate::presentation::windows::window_state::TextConvertController::open(
                    hwnd, *pending,
                )
            }
            Kind::DuplicateResult { pending } => {
                DuplicateFinderController::open_result(hwnd, *pending)
            }
            Kind::DuplicateOptions => DuplicateFinderController::open_options(hwnd),
            Kind::ExportList { request } => {
                crate::presentation::windows::window_state::ListExportController::open(
                    hwnd, *request,
                )
            }
            Kind::FolderCompare => FolderCompareController::open_compare_dialog(hwnd),
            Kind::CreateDir { prefer_move } => {
                FileOperationController::open_create_dir(hwnd, prefer_move)
            }
            Kind::ExcludeTransfer { is_move } => {
                FileOperationController::open_transfer_excluding(hwnd, is_move)
            }
            Kind::SimilarSort { request } => {
                FileOperationController::open_similar_sort(hwnd, *request)
            }
            Kind::AttributeChange { active_fs, items } => {
                FilePropertiesController::open_attribute_change(hwnd, active_fs, items)
            }
            Kind::TimestampChange {
                active_fs,
                items,
                focused,
            } => FilePropertiesController::open_timestamp_change(hwnd, active_fs, items, focused),
            Kind::TabSetSave => {
                crate::presentation::windows::window_state::tab_set_controller::TabSetController::handle_save(hwnd)
            }
            Kind::TabSetDelete(name) => {
                crate::presentation::windows::window_state::tab_set_controller::TabSetController::handle_delete(hwnd, name)
            }
            Kind::TabRename { path } => {
                crate::presentation::keyboard::tab_ops::rename_tab(hwnd, path)
            }
        }
    }
}

/// The delivery destination of [`AppMessage::NotifyUser`] (#1957).
///
/// The borrow has 2 stages (the same form as `popup_host`; there is no result to bring back,
/// so there is no "after closing"):
///
/// 1. **Before showing** — decide the route, and if it is a toast, show it on the spot and finish
///    (a toast only does `CreateWindowExW` and does not dispatch messages, i.e. it does not
///    re-enter). If it goes to a modal, take out the `Arc` **by value** and close the borrow.
/// 2. **During the modal** — zero borrows. The re-entered `AppMessage` may be processed
///    normally.
///
/// The judgment of the route is taken from `ErrorPresenter::routes_to_toast` because, if it were
/// copied out here, then when it drifted from the `notify_parts` side the modal would be opened
/// **while still holding the borrow**.
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null.
pub(crate) unsafe fn notify_user(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    notification: crate::presentation::windows::main_window::app_message::UserNotification,
) {
    use crate::presentation::error_notification::ErrorPresenter;

    let crate::presentation::windows::main_window::app_message::UserNotification {
        title,
        message,
        severity,
    } = notification;
    if state_ptr.is_null() {
        log::error!("{title}: {message}");
        return;
    }
    // Stage 1.
    let dialog_service = {
        let state = unsafe { &mut *state_ptr };
        if ErrorPresenter::routes_to_toast(severity, state.ui.toast_manager.is_some()) {
            ErrorPresenter::notify_parts(
                state.services.dialog_service.as_ref(),
                state.ui.toast_manager.as_mut(),
                Some(hwnd),
                &title,
                &message,
                severity,
            );
            return;
        }
        state.services.dialog_service.clone()
    };
    // Stage 2. No borrow is alive.
    ErrorPresenter::notify_parts(
        dialog_service.as_ref(),
        None,
        Some(hwnd),
        &title,
        &message,
        severity,
    );
}

/// Opens the list of the notification history (#1411).
///
/// **The borrow of `WindowState` is not carried into the modal loop** (the same convention as
/// #1725). `run_modal_loop` dispatches the messages it does not consume itself, so an
/// `AppMessage` that arrives while it is open makes another `&mut WindowState` from
/// `GWLP_USERDATA`. Dividing the borrow into three sections is the same form as `popup_host`, and
/// here:
///
/// 1. **Before opening** — take out the rows and the UI font **by value** (the borrow is closed
///    at this block).
/// 2. **During the modal** — zero borrows. The re-entered `AppMessage` may be processed
///    normally.
/// 3. **After closing** — touch nothing (this screen only reads and has no result to bring back).
///
/// This function takes `hwnd` and a raw pointer because the moment a `&mut WindowState` is taken
/// as an argument, **the caller stays holding it** (#1725's "fixing the inside of a function does
/// not close it").
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null.
unsafe fn open_notification_history(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::notification_history_dialog as history_dialog;

    if state_ptr.is_null() {
        return;
    }
    // Stage 1. `ui_font` is `Copy` and the rows are copies of `String`, so both become values
    // that do not borrow `WindowState`.
    let (rows, ui_font) = {
        let state = unsafe { &*state_ptr };
        let rows = state
            .ui
            .toast_manager
            .as_ref()
            .map(|toast| history_dialog::rows_for(toast.history()))
            .unwrap_or_default();
        (rows, state.ui.theme_state.ui_font.unwrap_or_default())
    };
    // Stage 2. No borrow is alive.
    history_dialog::show(hwnd, rows, ui_font);
}

/// The operation log (#1449). The division of the borrow is the same as for
/// [`open_notification_history`], and only the UI font is taken from `WindowState`. The records
/// (`entries`) are what the writer thread finished reading and carried over, and here no file is
/// touched (see the arm of `IDM_TOOLS_OPERATION_LOG`).
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null.
unsafe fn open_operation_log(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    entries: Vec<crate::application::operation_log::OperationLogEntry>,
) {
    use crate::infrastructure::operation_log_repository::OperationLogWriter;
    use crate::presentation::components::operation_log::{LogLabels, newest_rows};

    if state_ptr.is_null() {
        return;
    }
    // Stage 1. `ui_font` is `Copy`.
    let ui_font = {
        let state = unsafe { &*state_ptr };
        state.ui.theme_state.ui_font.unwrap_or_default()
    };
    let writer = OperationLogWriter::global();
    // The wording is resolved with the current locale **at every opening** (#1652).
    let labels = LogLabels {
        forward: &crate::fl!("operation-log-origin-forward"),
        undo: &crate::fl!("operation-log-origin-undo"),
        redo: &crate::fl!("operation-log-origin-redo"),
        succeeded: &crate::fl!("job-list-outcome-succeeded"),
        incomplete: &crate::fl!("job-list-outcome-incomplete"),
        failed: &crate::fl!("job-list-outcome-failed"),
        cancelled: &crate::fl!("job-list-outcome-cancelled"),
        target_many: &|first, count| {
            crate::fl!("operation-log-target-many", first = first, count = count)
        },
        destination: &|path| crate::fl!("operation-log-detail-destination", path = path),
        items_heading: &|count| crate::fl!("operation-log-detail-items", count = count),
        truncated: &|count| {
            crate::fl!(
                "operation-log-detail-truncated",
                count = count,
                limit = crate::application::operation_log::MAX_SUBJECT_ITEMS
            )
        },
    };
    // Even when recording is stopped (retained count 0), the past records that remain are shown.
    let max = match writer.max_entries() {
        0 => usize::MAX,
        n => n,
    };
    let rows = newest_rows(&entries, max, &labels);
    // Stage 2. No borrow is alive.
    crate::presentation::dialogs::operation_log_dialog::show(hwnd, rows, ui_font);
}

/// The undo history (#1463). When the user chooses and closes, that step is undone.
///
/// The division of the borrow is the same as for [`open_notification_history`], with one more
/// section after closing. What comes back is only the id of the step, and whether it may be
/// undone is judged again by
/// [`UndoController::start_selective_undo`](crate::presentation::windows::window_state::UndoController::start_selective_undo)
/// **against the current history** — even if the history moved because of a completion
/// notification that arrived during the modal, a step different from the one that was seen is not
/// undone.
unsafe fn open_undo_history(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::undo_history_dialog as history_dialog;

    if state_ptr.is_null() {
        return;
    }
    // Stage 1. The rows and `ui_font` (`Copy`) are values that do not borrow `WindowState`.
    let (rows, ui_font) = {
        let state = unsafe { &*state_ptr };
        (
            history_dialog::rows_for(&state.ui.undo.undo_stack),
            state.ui.theme_state.ui_font.unwrap_or_default(),
        )
    };
    // Stage 2. No borrow is alive.
    let Some(ids) = history_dialog::show(hwnd, rows, ui_font) else {
        return;
    };
    // Stage 3. This is after leaving the modal, so this is the only mutable borrow.
    let state = unsafe { &mut *state_ptr };
    crate::presentation::windows::window_state::UndoController::start_selective_undo(
        state, hwnd, ids,
    );
}

/// The restore screen of the Virtual Trash (#2714). After it closes, the button that was pressed
/// is executed.
///
/// The division of the borrow is the same as for [`open_undo_history`], with one more section only
/// for permanent deletion — the confirmation dialog (a modal) is shown after the screen closes, in
/// a section that does not borrow `WindowState`. The copies of the rows and the set-aside units
/// are owned values made in stage 1, and the returned indices are looked up in this same copy
/// (even if another deletion adds a set-aside unit during the modal, a unit that was not seen is
/// neither restored nor deleted).
unsafe fn open_virtual_trash(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::components::virtual_trash as vt;
    use crate::presentation::dialogs::virtual_trash_dialog::{self as dialog, VirtualTrashChoice};
    use crate::presentation::windows::window_state::FileOperationController;

    if state_ptr.is_null() {
        return;
    }
    // Stage 1. The FS and the fonts are owned values / `Copy`. The set-aside folder is local,
    // next to the exe, so it may be read here (the same treatment as `handle_go_virtual_trash`
    // doing the existence check on the UI thread).
    let (local_fs, ui_font, h_font, dialog_service) = {
        let state = unsafe { &*state_ptr };
        (
            state.services.file_system.clone(),
            state.ui.theme_state.ui_font.unwrap_or_default(),
            state.ui.theme_state.h_font.unwrap_or_default(),
            state.services.dialog_service.clone(),
        )
    };
    let root = crate::infrastructure::app_paths::virtual_trash_dir();
    let entries = crate::application::virtual_trash_catalog::list_entries(local_fs.as_ref(), &root);
    let rows = vt::trash_rows(&entries, &|t| {
        t.map(|t| {
            chrono::DateTime::<chrono::Local>::from(t)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
    });
    // Stage 2. No borrow is alive.
    let Some(choice) = dialog::show(hwnd, rows.clone(), !entries.is_empty(), ui_font) else {
        return;
    };
    let (paths, names) = match choice {
        VirtualTrashChoice::Restore(selected) => {
            // Stage 3. This is after leaving the modal, so this is the only mutable borrow.
            let state = unsafe { &mut *state_ptr };
            FileOperationController::submit_virtual_trash_restore(
                state,
                hwnd,
                vt::restore_groups(&entries, &rows, &selected),
                local_fs,
            );
            return;
        }
        VirtualTrashChoice::OpenFolder => {
            let state = unsafe { &mut *state_ptr };
            FileOperationController::open_virtual_trash_folder(state, hwnd);
            return;
        }
        VirtualTrashChoice::Discard(selected) => vt::discard_targets(&entries, &rows, &selected),
        VirtualTrashChoice::EmptyAll => vt::empty_all_targets(&entries, &rows),
    };
    // Stage 3 (permanent deletion). The confirmation is a modal, so no borrow is made yet. It
    // asks even when there is only cleanup without names (a unit that has only a manifest) — the
    // confirmation dialog does not appear if the names are empty, so the names of the units fill
    // in.
    let names = if names.is_empty() {
        paths
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect()
    } else {
        names
    };
    if !dialog_service.show_delete_confirm_dialog(hwnd, &names, h_font, true, None) {
        return;
    }
    // Stage 4.
    let state = unsafe { &mut *state_ptr };
    FileOperationController::submit_virtual_trash_discard(state, hwnd, paths, root, local_fs);
}

/// Builds the current rows of the job list (#2019 / #2020).
///
/// The material comes from 3 places — only the `JobManager` knows whether a job is waiting or
/// running ([`list_jobs`]), only the `pending_op_labels` on the UI side, noted at submission,
/// hold the summary of the targets, and only the `job_history` (#2020) holds completed jobs.
/// `WindowState` is borrowed only inside this function, and what is returned is owned values — so
/// that no borrow remains while the rows are pushed into the window.
///
/// [`list_jobs`]: crate::application::job_manager::JobManager::list_jobs
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null. Call it from the UI thread.
unsafe fn job_list_snapshot(
    state_ptr: *mut WindowState,
) -> crate::presentation::components::job_list::JobListSnapshot {
    use crate::presentation::components::job_history::{OutcomeLabels, history_rows};
    use crate::presentation::components::job_list::{JobListLabels, JobListSnapshot, job_rows};
    use crate::presentation::windows::window_state::file_operation_logic::FileOperationLogic;

    if state_ptr.is_null() {
        return JobListSnapshot::default();
    }
    let state = unsafe { &*state_ptr };
    // The wording is resolved with the current locale **at every call** (#1652; the same treatment
    // as `rows_for`).
    let outcome_labels = OutcomeLabels {
        succeeded: &crate::fl!("job-list-outcome-succeeded"),
        incomplete: &crate::fl!("job-list-outcome-incomplete"),
        failed: &crate::fl!("job-list-outcome-failed"),
        cancelled: &crate::fl!("job-list-outcome-cancelled"),
    };
    let completed = history_rows(&state.ui.job_history, &outcome_labels);
    let Some(jm) = state.services.job_manager.as_ref() else {
        return JobListSnapshot {
            active: Vec::new(),
            completed,
        };
    };
    let labels = JobListLabels {
        queued: &crate::fl!("job-list-status-queued"),
        running: &crate::fl!("job-list-status-running"),
        cancelling: &crate::fl!("job-list-status-cancelling"),
    };
    JobListSnapshot {
        active: job_rows(
            &jm.list_jobs(),
            &state.ui.pending_op_labels,
            &labels,
            &FileOperationLogic::get_operation_name,
        ),
        completed,
    }
}

/// Opens the job list (the delivery destination of [`AppMessage::ShowJobList`], #2019).
///
/// The same division of sections as [`open_notification_history`]: the borrow of `WindowState` is
/// closed **before opening**. The rows and the font are owned values / `Copy`, so no borrow is
/// carried into the call that creates the window.
///
/// [`AppMessage::ShowJobList`]: crate::presentation::windows::main_window::app_message::AppMessage::ShowJobList
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null. Call it from the UI thread.
unsafe fn open_job_list(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::job_list_dialog;

    if state_ptr.is_null() {
        return;
    }
    // Stage 1. The borrow is closed at this block.
    let rows = unsafe { job_list_snapshot(state_ptr) };
    let ui_font = {
        let state = unsafe { &*state_ptr };
        state.ui.theme_state.ui_font.unwrap_or_default()
    };
    // Stage 2. No borrow is alive.
    job_list_dialog::open(hwnd, rows, ui_font);
}

/// Opens the countdown of the completion action (the delivery destination of
/// [`AppMessage::CheckFinishAction`], #1460).
///
/// The situation can change between the post and the delivery, so the reservation and "all
/// windows have settled" are checked once more here. If it is already open, nothing is done.
///
/// [`AppMessage::CheckFinishAction`]: crate::presentation::windows::main_window::app_message::AppMessage::CheckFinishAction
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null. Call it from the UI thread.
unsafe fn open_finish_action_countdown(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::finish_action_countdown_dialog;
    use crate::presentation::windows::finish_action;

    if state_ptr.is_null() {
        return;
    }
    let action = finish_action::reservation();
    if !action.is_reserved() || !finish_action::all_idle() {
        return;
    }
    // Stage 1. `ui_font` is `Copy`.
    let ui_font = {
        let state = unsafe { &*state_ptr };
        state.ui.theme_state.ui_font.unwrap_or_default()
    };
    // Stage 2. No borrow is alive.
    finish_action_countdown_dialog::open(hwnd, action, ui_font);
}

/// Applies the call for attention (the delivery destination of
/// [`AppMessage::RequestAttention`], #2669).
///
/// A post from a settled transition does not sound if the next job (a move to a new folder, the
/// next step of a sequence) was submitted before delivery — the completion of that job posts
/// it again.
///
/// **The borrow of `WindowState` is closed before applying.** Restoring from minimized
/// (`ShowWindow`) sends a synchronous `WM_SIZE`, and the handler in `layout.rs` makes a
/// `&mut WindowState` from the same `state_ptr` — entering while holding a borrow would overlap a
/// shared reference and a mutable reference.
///
/// [`AppMessage::RequestAttention`]: crate::presentation::windows::main_window::app_message::AppMessage::RequestAttention
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null. Call it from the UI thread.
unsafe fn request_attention(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    reason: crate::presentation::windows::attention::AttentionReason,
) {
    use crate::presentation::windows::{attention, finish_action};

    if state_ptr.is_null() || !attention::should_apply(reason, finish_action::window_busy(hwnd)) {
        return;
    }
    // Stage 1. The settings are taken out by value (`AppConfig` does not borrow `WindowState`).
    let config = {
        let state = unsafe { &*state_ptr };
        state
            .services
            .config_repository
            .as_ref()
            .map(|repo| repo.load())
            .unwrap_or_default()
    };
    // Stage 2. No borrow is alive.
    attention::apply(hwnd, &config, reason);
}

/// Rebuilds the rows of the job list and pushes them in (the delivery destination of
/// [`AppMessage::RefreshJobList`], #2019).
///
/// The rows go only to the list that **this window** owns (#2938). If it is not open, nothing is
/// done — a post that was left right after closing can still arrive.
///
/// [`AppMessage::RefreshJobList`]: crate::presentation::windows::main_window::app_message::AppMessage::RefreshJobList
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null. Call it from the UI thread.
unsafe fn refresh_job_list(hwnd: HWND, state_ptr: *mut WindowState) {
    use crate::presentation::dialogs::job_list_dialog;

    if job_list_dialog::active_for(hwnd).is_none() {
        return;
    }
    let rows = unsafe { job_list_snapshot(state_ptr) };
    job_list_dialog::set_rows_for(hwnd, rows);
}

/// Opens the file type summary (the delivery destination of
/// [`ModalDialogKind::FileTypeSummary`], #1467).
///
/// The aggregation is already done on the posting side, so only the font is taken from
/// `WindowState` here. It opens after the taking is finished (the same division of sections as
/// [`open_notification_history`]).
///
/// [`ModalDialogKind::FileTypeSummary`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::FileTypeSummary
///
/// # Safety
///
/// `state_ptr` must point to a valid `WindowState` or be null. Call it from the UI thread.
unsafe fn open_file_type_summary(
    hwnd: HWND,
    state_ptr: *mut WindowState,
    all: crate::application::file_type_summary::FileTypeSummary,
    selected: Option<crate::application::file_type_summary::FileTypeSummary>,
) {
    use crate::presentation::dialogs::file_type_summary_dialog;

    if state_ptr.is_null() {
        return;
    }
    // Stage 1. `ui_font` is `Copy`, so it becomes a value that does not borrow `WindowState`.
    let ui_font = {
        let state = unsafe { &*state_ptr };
        state.ui.theme_state.ui_font.unwrap_or_default()
    };
    // Stage 2. No borrow is alive.
    file_type_summary_dialog::show(hwnd, all, selected, ui_font);
}

#[cfg(test)]
mod tests {
    use super::handle;
    use crate::domain::auth::ServiceType;
    use crate::domain::error::AppError;
    use crate::presentation::windows::main_window::app_message::{AppMessage, WM_APP_DISPATCH};
    use crate::presentation::windows::window_state::fs_invalidation_controller::take_posted_for_test;
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

    /// The window that receives the message; the test ledger of open windows also lists `HWND(2)`.
    const ORIGIN: HWND = HWND(1 as _);
    const OTHER: HWND = HWND(2 as _);

    /// Delivers `message` to [`handle`] as the message loop would (`WM_APP_DISPATCH` carrying the
    /// boxed message) for a window whose state is already gone (null), and returns the changes
    /// posted to the other windows in `Debug` form.
    fn dispatch(message: AppMessage) -> Vec<(HWND, String)> {
        take_posted_for_test();
        let lparam = LPARAM(Box::into_raw(Box::new(message)) as isize);
        unsafe {
            handle(
                ORIGIN,
                WM_APP_DISPATCH,
                WPARAM(0),
                lparam,
                std::ptr::null_mut(),
            )
        };
        take_held_fs_changes()
    }

    /// Takes the changes posted to the other windows so far, in `Debug` form.
    fn take_held_fs_changes() -> Vec<(HWND, String)> {
        take_posted_for_test()
            .into_iter()
            .map(|(hwnd, message)| match message {
                AppMessage::HeldFsChanged { change } => (hwnd, format!("{change:?}")),
                _ => panic!("only HeldFsChanged is posted"),
            })
            .collect()
    }

    /// **A sign-in is announced to the other windows** (#3141). Only the window that ran the
    /// sign-in handles `LoginSuccess`; if the post is dropped from that handler (or moved behind
    /// its state checks), the other windows' cloud status icons stay off.
    #[test]
    fn login_success_announces_the_sign_in_to_the_other_windows() {
        assert_eq!(
            dispatch(AppMessage::LoginSuccess(ServiceType::Dropbox)),
            vec![(OTHER, "SignedIn(Dropbox)".to_string())]
        );
    }

    /// **A session lost to a failed background token refresh is announced to the other windows**
    /// (#3141). Only the window that ran the refresh handles `TokenRefreshFailed`.
    #[test]
    fn token_refresh_failure_announces_the_lost_session_to_the_other_windows() {
        let err = AppError::AuthenticationError(crate::domain::error::ErrorDetail::key(
            "error-detail-token-refresh-failed",
        ));
        assert_eq!(
            dispatch(AppMessage::TokenRefreshFailed(ServiceType::Box, err)),
            vec![(OTHER, "SessionLost(Box)".to_string())]
        );
    }

    /// Delivers `TokenRefreshFailed` for Dropbox to [`handle`] for a window holding a Dropbox file
    /// system, whose authentication service is `auth`. Returns whether the file system is still
    /// held and what was posted to the other windows.
    fn deliver_dropbox_refresh_failure(
        auth: std::sync::Arc<crate::application::auth_service::AuthService>,
    ) -> (bool, Vec<(HWND, String)>) {
        use crate::application::auth_services::AuthServices;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockFileSystem;
        use std::sync::Arc;
        let mut state = create_test_state();
        let mut services = AuthServices::new();
        services.insert(ServiceType::Dropbox, auth);
        state.services.auth_services = Arc::new(services);
        state
            .services
            .cloud_fs
            .set_dropbox(Some(Arc::new(MockFileSystem::new(vec![]))));
        let err = AppError::AuthenticationError(crate::domain::error::ErrorDetail::key(
            "error-detail-token-refresh-failed",
        ));

        take_posted_for_test();
        let message = AppMessage::TokenRefreshFailed(ServiceType::Dropbox, err);
        let lparam = LPARAM(Box::into_raw(Box::new(message)) as isize);
        unsafe { handle(ORIGIN, WM_APP_DISPATCH, WPARAM(0), lparam, &mut state) };
        let posted = take_held_fs_changes();
        let held = state
            .services
            .cloud_fs
            .fs_for_service(ServiceType::Dropbox)
            .is_some();
        (held, posted)
    }

    /// **A background refresh failure handled after a new sign-in is stale** (#3161). The refresh
    /// reports only after dropping its own token, so a live session here is a new one; tearing it
    /// down would clear its file system and turn the other windows' icons off while the token
    /// still reads "connected".
    #[test]
    fn token_refresh_failure_after_a_new_sign_in_leaves_the_session_alone() {
        use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
        assert_eq!(
            deliver_dropbox_refresh_failure(auth_service_with_token("new", ServiceType::Dropbox)),
            (true, vec![])
        );
    }

    /// The control of the test above (#3161): with no session the failure tears it down — the
    /// file system is cleared and the other windows are told. Catches a check written backwards.
    #[test]
    fn token_refresh_failure_without_a_session_tears_it_down() {
        use crate::tests::mocks::cloud_auth_mock::auth_service_logged_out;
        assert_eq!(
            deliver_dropbox_refresh_failure(auth_service_logged_out(ServiceType::Dropbox)),
            (false, vec![(OTHER, "SessionLost(Dropbox)".to_string())])
        );
    }

    /// **A session lost on demand is not relayed** (#3151 review). It is posted to every window,
    /// so each tears it down in itself; a relay would send the other windows a second
    /// `SessionLost` — and, were the relay the only route, a relay window that closed before
    /// handling it would leave every other window unaware of the loss.
    #[test]
    fn on_demand_session_lost_is_not_relayed_to_the_other_windows() {
        assert_eq!(
            dispatch(AppMessage::OnDemandSessionLost(ServiceType::GoogleDrive)),
            vec![]
        );
    }

    /// **An on-demand loss that arrives after a new sign-in is stale** (#3151 self-review). If
    /// the check said "lost" for a signed-in service, the receiver would clear the file system
    /// of a live session while its icon still read "connected".
    #[test]
    fn on_demand_loss_is_stale_only_while_the_session_is_live() {
        use crate::tests::mocks::cloud_auth_mock::{
            auth_service_logged_out, auth_service_with_token,
        };
        let live = auth_service_with_token("at", ServiceType::GoogleDrive);
        let gone = auth_service_logged_out(ServiceType::GoogleDrive);
        assert!(super::session_is_live(Some(&live)));
        assert!(!super::session_is_live(Some(&gone)));
        assert!(!super::session_is_live(None));
    }

    /// **Every authentication instance gets exactly one session-lost listener** (#3151). A
    /// service left out keeps every window's icon lit after an on-demand refresh fails; listing
    /// OneDrive for Business too would register a second listener on the instance it shares with
    /// SharePoint (ignored, with a warning). The match is exhaustive, so a new service does not
    /// compile here until it is placed.
    #[test]
    fn every_auth_instance_reports_a_lost_session_once() {
        fn has_own_instance(service: ServiceType) -> bool {
            match service {
                ServiceType::SharePoint
                | ServiceType::OneDrivePersonal
                | ServiceType::GoogleDrive
                | ServiceType::Dropbox
                | ServiceType::Box
                | ServiceType::PCloud => true,
                ServiceType::OneDriveBusiness => false,
            }
        }
        for service in [
            ServiceType::SharePoint,
            ServiceType::OneDriveBusiness,
            ServiceType::OneDrivePersonal,
            ServiceType::GoogleDrive,
            ServiceType::Dropbox,
            ServiceType::Box,
            ServiceType::PCloud,
        ] {
            assert_eq!(
                super::AUTH_INSTANCE_KEYS
                    .iter()
                    .filter(|&&s| s == service)
                    .count(),
                usize::from(has_own_instance(service)),
                "{service:?}"
            );
        }
    }
}
