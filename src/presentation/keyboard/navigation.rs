use super::KeyboardHandler;
use crate::application::smb_connection_service::SmbConnectionService;
use crate::domain::auth::ServiceType;
use crate::domain::virtual_path::{VirtualPath, trim_url_body_trailing_slashes, url_scheme};
use crate::infrastructure::smb_filesystem::SmbConnectionManager;
use crate::presentation::dialogs::smb_connect_dialog::SmbConnectInitial;
use crate::presentation::windows::main_window::app_message::ModalDialogKind;
use crate::presentation::windows::window_state::NavigationController;
use crate::presentation::windows::window_state::{
    LayoutController, OmnibarController, WindowState,
};
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, VK_BACK, VK_ESCAPE, VK_RETURN, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::IsChild;

impl KeyboardHandler {
    /// The special tier for `Enter` / `Backspace` / `Tab` / `Esc` (#878). Because they have a
    /// focus-context cascade — coordination with each Omnibar mode, exit confirmation, aborting a
    /// drag and drop, moving the focus between the pane and the address bar — they are handled
    /// here rather than in the fixed chord -> command binding table
    /// ([`binding`](super::binding)). Any other key returns `None`, and
    /// [`dispatch`](KeyboardHandler) leaves it to the binding table.
    pub fn handle_navigation(
        state: &mut WindowState,
        window: HWND,
        vkey: u16,
        shift: bool,
    ) -> Option<LRESULT> {
        match vkey {
            v if v == VK_RETURN.0 => Self::handle_return_key(state, window, shift),
            // Move to the parent regardless of whether Ctrl is held. Ctrl+Backspace in the address
            // bar (delete a word) is now completed by `AddressBarKeyHandler`, so it is no longer
            // forwarded here (#1139). ListView also emits `ILVN_BACKSPACE` independently of Ctrl,
            // so this is aligned with that.
            v if v == VK_BACK.0 => Self::handle_back_key(state, window),
            v if v == VK_TAB.0 => Self::handle_tab_key(state, window, shift),
            v if v == VK_ESCAPE.0 => Self::handle_escape_key(state, window),
            _ => None,
        }
    }

    /// Backspace: moves to the parent folder. The physical key is handled by ListView as
    /// `ILVN_BACKSPACE`, so what mainly reaches here is the synthesized key that the toolbar "↑"
    /// button sends.
    fn handle_back_key(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        NavigationController::navigate_go_up(state, window, active_idx);
        Some(LRESULT(0))
    }

    fn handle_return_key(state: &mut WindowState, window: HWND, shift: bool) -> Option<LRESULT> {
        use crate::presentation::components::omnibar::OmnibarMode;

        // Whether the Omnibar has focus (a judgment common to all modes. The EDIT part of the
        // COMBOBOX is a child window).
        let omnibar_focused = if let Some(ab) = &state.ui.ui_components.address_bar {
            let ab_hwnd = ab.get_handle();
            let focus_hwnd = unsafe { GetFocus() };
            focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() }
        } else {
            false
        };

        // Enter while the Omnibar has focus in a non-Path mode performs the mode-specific
        // confirmation (it is not confirmed as a path or navigated).
        if omnibar_focused {
            match state.ui.ui_components.omnibar_mode {
                // Command palette (#42): runs the selected command.
                OmnibarMode::Command => {
                    OmnibarController::execute_selected_command(state, window);
                    return Some(LRESULT(0));
                }
                // Tab list (#1392): switches to the tab of the selected row.
                OmnibarMode::Tabs => {
                    OmnibarController::execute_selected_tab(state, window);
                    return Some(LRESULT(0));
                }
                // Go to place (#1425): moves to the place of the selected row.
                OmnibarMode::Go => {
                    OmnibarController::execute_selected_go(state, window);
                    return Some(LRESULT(0));
                }
                // Search mode (#649): runs a search with the typed word (navigates to search://).
                OmnibarMode::Search => {
                    OmnibarController::execute_search(state, window);
                    return Some(LRESULT(0));
                }
                // Mark mode (#860): confirms the marks with the pattern being typed.
                OmnibarMode::Mark => {
                    OmnibarController::execute_mark(state, window);
                    return Some(LRESULT(0));
                }
                // Filter mode (#642 / Omnibar #644): moves the focus to the list while keeping the
                // filter, so that the filtered result can be operated with keys (it does not go
                // back to the path mode). Shift+Enter instead moves the current matching word to
                // the list as a held filter (#1347).
                OmnibarMode::Filter => {
                    if shift {
                        OmnibarController::hold_current_query(state, window);
                        return Some(LRESULT(0));
                    }
                    if let Some(pane) = state
                        .ui
                        .pane_manager
                        .panes
                        .get(state.ui.pane_manager.active_pane_index())
                        && let Some(lv) = pane.active_tab().list_view.as_ref()
                    {
                        lv.set_focus();
                    }
                    return Some(LRESULT(0));
                }
                // Tree filter (#1447): moves the focus to the tree while keeping the filter (the
                // same form as Enter of the list's Filter). Shift+Enter is the same (it does not
                // hold).
                OmnibarMode::TreeFilter => {
                    OmnibarController::focus_tree_keeping_filter(state);
                    return Some(LRESULT(0));
                }
                // For a scheme row chosen with the arrow keys in path editing (`sftp://  —
                // description`, #1493), it writes `sftp://` without navigating and moves on to
                // typing the host name. Otherwise it is confirmed as a path by the existing route
                // below.
                OmnibarMode::Edit => {
                    if OmnibarController::accept_scheme_on_enter(state) {
                        return Some(LRESULT(0));
                    }
                }
                // The breadcrumb mode has the COMBOBOX itself hidden and cannot hold focus, so it
                // does not come here (#676).
                OmnibarMode::Breadcrumb => {}
            }
        }

        let mut path_to_navigate = None;

        if omnibar_focused && let Some(ab) = &state.ui.ui_components.address_bar {
            path_to_navigate = Some(ab.get_path());
        }

        if let Some(raw_path) = path_to_navigate {
            // Separate the value handed to the alias judgment from the value resolved as a place
            // (#1894). The former is **unformatted**, and only the latter has whitespace trimmed.
            // The reason is in [`Self::address_bar_inputs`].
            let (alias_candidate, path_str) = Self::address_bar_inputs(&raw_path);

            // Run the alias of a user-defined command immediately on the keystroke (#1538. The
            // equivalent of TC's Alias). The judgment is placed in one spot, in
            // `user_entries::address_input_command`, and here it only "starts it when told so".
            // **The only entry point that allows immediate execution on a keystroke is here (the
            // Omnibar's `Edit`)**, and the go-to dialog ([`open_goto`]), argv / IPC, and the
            // history dropdown do not go through it — because they are entry points that receive a
            // "place", and when an entry point is added, falling in the direction that does not
            // start anything is the safe side.
            //
            // The crux is that the judgment comes **after** the normalization. A 1-character input
            // first receives the drive letter completion (`n` -> `N:\`), leaves the word form, and
            // does not become a start target = the path-first rule is structurally protected.
            //
            //
            // An Enter that does not change the characters (#2420) is excluded. If the display name
            // of the current location (such as `hr` for a SharePoint site) fits the word form and
            // an alias of the same name exists, an intended reload would become a command start.
            //
            // [`open_goto`]: Self::open_goto
            let typed = state.ui.ui_components.omnibar_mode == OmnibarMode::Edit
                && !Self::is_unchanged_address_text(
                    &raw_path,
                    state.ui.ui_components.address_text_origin.as_ref(),
                );
            let alias = if typed {
                use crate::presentation::command_registry::user_entries;
                use crate::presentation::windows::window_state::UserCommandController;
                user_entries::address_input_command(&alias_candidate, || {
                    UserCommandController::config(state)
                })
                .map(|entry| entry.alias)
            } else {
                None
            };
            if let Some(alias) = alias {
                use crate::presentation::windows::window_state::UserCommandController;
                // Fold the mode and return the focus before running (the same order as the
                // palette's `execute_selected_command`). The start is an external process that does
                // not return synchronously, and if the folding came later, a failure toast would
                // appear over the band being edited.
                OmnibarController::deactivate_edit(state, window);
                LayoutController::restore_active_pane_focus(state);
                UserCommandController::run_by_alias(state, &alias, window);
                return Some(LRESULT(0));
            }

            // Expand the folder alias (`/name` `/$label` `~`, #1461). What is passed is the value
            // on the side resolved as a place (after whitespace is trimmed), and the expanded
            // result goes through the subsequent UNC, connection target, and archive branches just
            // like a normal input. An unchanged Enter (#2420) is resolved by the noted location, so
            // it is excluded.
            let path_str = if typed {
                let sources = crate::presentation::location_alias_sources::AppAliasSources::new(
                    state.services.registered_folder_manager.get(),
                );
                match Self::expand_location_alias(&path_str, &sources) {
                    Ok(expanded) => expanded,
                    Err(e) => {
                        // Do not fold the input field (so that the spelling can be fixed and typed
                        // again).
                        NavigationController::show_navigation_error(window, &e);
                        return Some(LRESULT(0));
                    }
                }
            } else {
                path_str
            };

            // For a UNC path (\\server\share), perform an SMB connection check
            if path_str.starts_with(r"\\") || path_str.starts_with("//") {
                match Self::preflight_unc(window, &path_str) {
                    UncPreflight::Proceed => {}
                    UncPreflight::Failed | UncPreflight::DialogPosted => return Some(LRESULT(0)),
                }
            }

            // For a connection scheme (sftp / ftp / webdav / s3 / seafile / mega) that is not
            // connected (the profile / credentials are not saved), guide to the connection dialog
            // (the same position as the UNC auto-connect of SMB). If it can be resolved, navigate
            // as is.
            if let Some(kind) = Self::connect_dialog_for(&path_str, |path| {
                Self::endpoint_is_connected(&state.services, path)
            }) {
                Self::post_modal(window, kind);
                return Some(LRESULT(0));
            }

            let active_idx = state.ui.pane_manager.active_pane_index();
            // An unchanged Enter is resolved by the noted location, not by the display name written
            // to the COMBOBOX (#2420). The display path conversion of GD/Box (below) remains for a
            // display path typed by hand.
            let virtual_path = Self::address_input_target(
                &raw_path,
                state.ui.ui_components.address_text_origin.as_ref(),
                &path_str,
            );

            // When an ID-based cloud (Google Drive / Box) is opened directly with a real
            // VirtualPath (gdrive://... etc.), show the sign-in confirmation dialog if not signed
            // in (#780).
            if Self::confirm_id_based_login(state, window, &virtual_path) {
                return Some(LRESULT(0));
            }

            // Convert the display form "Google Drive/..." / "Box/..." -> the corresponding ID cloud
            // VirtualPath. The address bar shows the human-readable path of address_bar_path(), so
            // it must be resolvable even for an unchanged Enter. The former 2 near-identical blocks
            // of GD/Box are consolidated into a single loop that iterates the id_based descriptors
            // of the unified scheme registry + try_resolve_id_cloud_display (#780). The sign-in
            // confirmation and the invalid path error return immediately as Handled. An unchanged
            // Enter is resolved first by the note in `address_input_target` above (#2420), so what
            // comes here is a display path typed by hand.
            let virtual_path = if matches!(virtual_path, VirtualPath::Physical(_)) {
                let mut converted = None;
                for d in crate::application::navigator::scheme_descriptors()
                    .into_iter()
                    .filter(|d| d.id_based)
                {
                    let Some(service) = d.service_type else {
                        continue;
                    };
                    if state.services.auth_services.get(service).is_none() {
                        continue;
                    }
                    let root = (d
                        .root_vpath
                        .expect("id_based cloud descriptor always has root_vpath"))(
                    );
                    match Self::try_resolve_id_cloud_display(
                        state, window, service, root, &path_str, active_idx,
                    ) {
                        IdCloudResolve::Resolved(vp) => {
                            converted = Some(vp);
                            break;
                        }
                        IdCloudResolve::Handled => return Some(LRESULT(0)),
                        IdCloudResolve::NotApplicable => {}
                    }
                }
                converted.unwrap_or(virtual_path)
            } else {
                virtual_path
            };

            // The initial value of the edit mode is the native notation of address_bar_path()
            // (`C:\work\src.zip\docs`), so left as Physical it would fall to LocalFileSystem
            // (#1212).
            let virtual_path = Self::resolve_native_archive_path(state, active_idx, virtual_path);

            // Drawing, history registration, SharePoint registration, tree sync, and focus are
            // consolidated in handle_list_dir_complete.
            NavigationController::navigate_to_path(state, window, active_idx, virtual_path, None);
            return Some(LRESULT(0));
        }
        None
    }

    /// Resolves an archive-internal path in the native notation typed by hand
    /// (`C:\work\src.zip\docs`) to the archive FS's [`VirtualPath::Archive`]. If passed along as
    /// `Physical`, `FileSystemRouter` would dispatch it to `LocalFileSystem`, enumerate the
    /// archive file as a directory, and fail with `ERROR_DIRECTORY_INVALID`.
    ///
    /// The address bar Enter (#1212) and the go-to dialog (#1217) are both entry points that "go to
    /// that place", so they use [`VirtualPath::from_physical_entering_archives`], which enters the
    /// archive's content root even when the end is the archive file itself (this is the only
    /// difference from the argv / IPC route that selects it as one item from the list). The
    /// judgment of a component is by the real entity, not the extension
    /// ([`Navigator::is_archive_file`](crate::application::navigator::Navigator::is_archive_file)),
    /// so a directory named `foo.zip` is not promoted.
    ///
    /// Anything other than `Physical` (a canonical `archive://` URL, cloud, remote) is returned
    /// as is.
    pub(crate) fn resolve_native_archive_path(
        state: &WindowState,
        active_idx: usize,
        virtual_path: VirtualPath,
    ) -> VirtualPath {
        let VirtualPath::Physical(pb) = &virtual_path else {
            return virtual_path;
        };
        let nav = &state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .navigator;
        VirtualPath::from_physical_entering_archives(pb.clone(), |vp| nav.is_archive_file(vp))
    }

    /// Resolves the display-form path of the address bar ("Google Drive/Folder" etc.) to the ID
    /// cloud VirtualPath of the specified service. The common body of the conversion blocks that
    /// were near-identical for GD/Box (#780).
    ///
    /// - If it is not the root display name of the target service (or under it),
    ///   [`IdCloudResolve::NotApplicable`].
    /// - If it cannot be resolved (an invalid path) or the not-signed-in confirmation was shown,
    ///   [`IdCloudResolve::Handled`] (the caller returns immediately).
    /// - If it could be resolved, [`IdCloudResolve::Resolved`] (navigate to that VirtualPath).
    fn try_resolve_id_cloud_display(
        state: &mut WindowState,
        window: HWND,
        service: ServiceType,
        root_vpath: VirtualPath,
        path_str: &str,
        active_idx: usize,
    ) -> IdCloudResolve {
        let root_display = root_vpath.address_bar_path();
        let prefix = format!("{}/", root_display);
        if path_str != root_display && !path_str.starts_with(&prefix) {
            return IdCloudResolve::NotApplicable;
        }
        let target = if path_str == root_display {
            root_vpath
        } else {
            let tab = state.ui.pane_manager.panes[active_idx].active_tab();
            match resolve_cloud_display_path(
                path_str,
                tab.navigator.get_current_path(),
                tab.list_view.as_deref(),
            ) {
                Some(vp) => vp,
                None => {
                    crate::presentation::error_notification::ErrorPresenter::post_message(
                        window,
                        &crate::fl!("error-invalid-path-title"),
                        &crate::fl!("error-invalid-path", message = path_str),
                    );
                    return IdCloudResolve::Handled;
                }
            }
        };
        if state.services.cloud_fs.fs_for_service(service).is_none() {
            use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
            use crate::presentation::windows::main_window::app_message::{
                CloudLoginRequest, PendingAfterLogin,
            };
            AuthenticationOrchestrator::post_login_confirm(
                window,
                CloudLoginRequest {
                    auth_service: service,
                    login_service: service,
                    label: service.brand_name().to_string(),
                    log_name: service.brand_name(),
                    pending: PendingAfterLogin::CloudNav(target),
                },
            );
            return IdCloudResolve::Handled;
        }
        IdCloudResolve::Resolved(target)
    }

    /// The SMB preparation before moving to a UNC location (`input`) (#1489). **Every entry point
    /// where the user explicitly opens a UNC goes through here** — the address bar, the goto
    /// dialog, and a list row ([`open_directory_listing_item`]). If it were written per entry
    /// point, the route to the credentials dialog would be missing for as many entry points as
    /// there are (before #1489 it existed only in the first two, and a share opened from the
    /// network list ended in a bare error). A tree selection does not go through it (it merely
    /// passes by with the arrow keys and must not stop the UI. The reason is in
    /// `treeview_notify_handler::handle_selection_changed`).
    ///
    /// - A server alone (`\\HOST`) needs no connection. The enumeration of shares runs in the
    ///   background as a list job.
    /// - A share (`\\server\share` and below) is connected by [`Self::ensure_smb_connected`]. If
    ///   credentials are needed, [`ModalDialogKind::SmbConnect`] is posted, and after connecting
    ///   it moves to the depth of `input`.
    /// - Anything else (just `\\`, etc.) notifies that there is no share name.
    ///
    /// [`open_directory_listing_item`]: crate::presentation::windows::listview_notify_handler::open_directory_listing_item
    /// [`ModalDialogKind::SmbConnect`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::SmbConnect
    pub(crate) fn preflight_unc(window: HWND, input: &str) -> UncPreflight {
        let (server, share) = match classify_unc(input) {
            UncTarget::Server => return UncPreflight::Proceed,
            UncTarget::Share { server, share } => (server, share),
            UncTarget::Invalid => {
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("unc-path-missing-share-title"),
                    &crate::fl!("unc-path-missing-share"),
                );
                return UncPreflight::Failed;
            }
        };
        match Self::ensure_smb_connected(window, &server, &share) {
            SmbStep::Connected => UncPreflight::Proceed,
            SmbStep::Failed => UncPreflight::Failed,
            SmbStep::NeedsDialog => {
                // The connection dialog is opened by posting (#1940). After connecting it moves to
                // the depth as typed, so the input is carried along.
                Self::post_modal(
                    window,
                    ModalDialogKind::SmbConnect {
                        initial: SmbConnectInitial {
                            server,
                            share,
                            ..Default::default()
                        },
                        navigate_to: Some(input.to_string()),
                    },
                );
                UncPreflight::DialogPosted
            }
        }
    }

    /// Guarantees the connection to a UNC path.
    /// If not connected, it tries to auto-connect with the saved (DPAPI) credentials if there are
    /// any, and without credentials otherwise ([`SmbConnectionService::auto_connect`], #2478).
    /// It returns [`SmbStep::Connected`] when already connected or when the connection succeeds,
    /// and [`SmbStep::Failed`] when it cannot connect, for example because it is unreachable (the
    /// error has already been presented).
    ///
    /// For an authentication error (ERROR_LOGON_FAILURE / ERROR_ACCESS_DENIED), a wrong share name
    /// (67, and 1244 returned by Samba-based NAS, #2491), and the remnant of a failure right after
    /// that (31, #2497), it returns [`SmbStep::NeedsDialog`] (the classification is
    /// [`needs_connect_dialog`]), and **does not open the connection dialog here** (#1940). This is
    /// in the middle of a route that holds `&mut WindowState`, and `run_modal_loop` would overlap
    /// with that borrow. The dialog is opened at the place the caller posted
    /// [`ModalDialogKind::SmbConnect`] to ([`NetworkHandler::open_smb_connect`]), and the move
    /// after connecting also continues there.
    ///
    /// **The path that finishes with auto-connect alone is left here.** If it were turned into a
    /// post, every time an already-connected share is opened the move would be delayed by one
    /// message.
    ///
    /// [`ModalDialogKind::SmbConnect`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::SmbConnect
    /// [`NetworkHandler::open_smb_connect`]: crate::presentation::command_handler::network::NetworkHandler::open_smb_connect
    /// [`needs_connect_dialog`]: crate::application::smb_connection_service::needs_connect_dialog
    fn ensure_smb_connected(window: HWND, server: &str, share: &str) -> SmbStep {
        // A look-ahead of reachability (#1376). This is the UI thread, and `WNetAddConnection2W`
        // blocks for about 21 seconds against an unreachable server. The look-ahead returns within
        // the budget at most (default 2.5 seconds), so the wait becomes shorter. If unreachable,
        // it only notifies without showing the connection dialog and finishes.
        //
        // In exchange, for a host that is not connected and cannot be judged (name resolution is
        // slow) and a host that refuses 445 (Windows resends SYN for about 2 seconds until the
        // refusal returns), that wait is added before the connection. The judgment is cached per
        // host, so it is not repeated every time one enters again.
        let unc = PathBuf::from(format!(r"\\{server}\{share}"));
        match smb_gate(SmbConnectionManager::is_connected(server, share), || {
            crate::infrastructure::network_reachability::check_path(&unc)
        }) {
            Some(SmbStep::Failed) => {
                crate::presentation::error_notification::ErrorPresenter::post_notify(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &crate::domain::error::AppError::NetworkUnreachable {
                        server: server.to_string(),
                    },
                );
                return SmbStep::Failed;
            }
            Some(step) => return step,
            None => {}
        }

        // Try to auto-connect with the saved credentials if there are any, and without credentials
        // if there are none (or if they are rejected) (#2478. The order of trying and the failures
        // that proceed to without credentials are decided by `auto_connect`).
        match SmbConnectionService::auto_connect(server, share) {
            Ok(()) => {
                log::info!("SMB auto-connect succeeded: \\\\{}\\{}", server, share);
                return SmbStep::Connected;
            }
            Err(e) if crate::application::smb_connection_service::needs_connect_dialog(&e) => {
                // Authentication is needed, the share name is wrong, or it is the remnant of the
                // previous failure -> fall through to the connection dialog
                log::info!(
                    "SMB auto-connect requires credentials: \\\\{}\\{}",
                    server,
                    share
                );
            }
            Err(e) => {
                // Network unreachable, timeout, etc.: an error other than authentication
                crate::presentation::error_notification::ErrorPresenter::post_message(
                    window,
                    &crate::fl!("smb-connect-dialog-title"),
                    &crate::fl!(
                        "unc-connect-failed",
                        message =
                            crate::presentation::error_notification::ErrorPresenter::localize(&e)
                    ),
                );
                return SmbStep::Failed;
            }
        }

        // Credentials are needed. The caller opens the connection dialog by posting (#1940).
        SmbStep::NeedsDialog
    }

    /// Trims the whitespace before and after the input (including tabs and full-width spaces)
    /// before interpreting it as a "place" (#1894).
    ///
    /// Copying and pasting a URL can put whitespace at the start (chat, email, quoted text). If the
    /// whitespace remains, the judgment of "is it the shape of a URL" ([`url_scheme`]) reads the
    /// start of `" https"` as not a letter and returns **`None`**, and an absolute URL is `join`ed
    /// as the name of a child of the current location (it slips through the gate of #1892). What it
    /// ends in is "Invalid file name" — **an error that says not a word about the input having
    /// been a URL**, with even the same symptom as #1892. Not only the rejecting side but also a
    /// **supported pseudo root** such as `home://` falls into the same hole.
    ///
    /// **Apply it after the judgment of the immediate execution of an alias on a keystroke
    /// (#1538).** That gate has the convention of not tidying the string it is given, and if
    /// whitespace were trimmed before it, `np ` would enter the word form and **the branch that
    /// starts an external process would widen depending on the presence of whitespace**. The
    /// tiers are separated: what the gate looks at is the unformatted normalization result, and
    /// what is resolved as a place is the formatted one.
    ///
    /// Making [`url_scheme`] whitespace-tolerant instead is not adopted. That is **the domain's
    /// only rule** for "is it the shape of a URL" (#1302), and loosening it would change the
    /// meaning of the address bar's normalization, the pseudo root judgment, and the unsupported
    /// scheme judgment all at once.
    ///
    /// In exchange, a **name with whitespace at the start or end** (`" foo"`) can no longer be
    /// entered as a relative name. Whitespace in an absolute path (`C:\dir\ foo`) is in the middle
    /// of the string and is not trimmed, so it can be reached that way.
    fn trim_location_input(raw: &str) -> &str {
        raw.trim()
    }

    /// Completes a lone drive letter (`C` / `c:`) to `C:\`. Anything else returns the input as is.
    ///
    /// **The return value is not `trim`med.** The `trim` before measuring the length is so that
    /// "even if there is whitespace before or after `c:`, it is completed", and if even an input
    /// that was not completed were tidied, the set that the address bar's alias judgment (#1538)
    /// looks at would disagree with the caller's normalization. Trimming whitespace at the tier
    /// that interprets it as a place is done by the caller with [`Self::trim_location_input`]
    /// (#1894).
    fn normalize_drive_letter_input(input: &str) -> String {
        let trimmed = input.trim();
        // "C" or "c" -> "C:\"
        if trimmed.len() == 1
            && trimmed
                .chars()
                .next()
                .map(|c| c.is_ascii_alphabetic())
                .unwrap_or(false)
        {
            return format!("{}:\\", trimmed.to_uppercase());
        }
        // "C:" or "c:" -> "C:\"
        if trimmed.len() == 2 {
            let mut chars = trimmed.chars();
            if let (Some(letter), Some(colon)) = (chars.next(), chars.next())
                && letter.is_ascii_alphabetic()
                && colon == ':'
            {
                return format!("{}:\\", letter.to_uppercase());
            }
        }
        input.to_string()
    }

    /// Normalizes the address bar input before passing it to `VirtualPath::from_string`.
    ///
    /// For an input with a scheme (`box://` etc.), so as not to break the scheme separator `://`
    /// by removing trailing slashes, the trailing `/` is removed only from the body after `://`.
    /// An empty body (`box://`) is kept as is, and the root resolution is left to `from_string`
    /// (#773). The removal on the body side is delegated to [`trim_url_body_trailing_slashes`],
    /// so as not to break the hierarchy boundary `!/` of `archive://` (#1203). The handling of the
    /// boundary differs by scheme, so the scheme part is passed too. For anything else (local /
    /// drive letter / UNC), all trailing slashes are removed as before, and a lone drive letter
    /// (`C` / `C:`) is completed to `C:\`.
    fn normalize_address_input(raw: &str) -> String {
        if let Some(body_start) = Self::scheme_prefix_end(raw) {
            let (prefix, body) = raw.split_at(body_start);
            return format!("{}{}", prefix, trim_url_body_trailing_slashes(prefix, body));
        }
        Self::normalize_drive_letter_input(raw.trim_end_matches('/'))
    }

    /// Decides the place resolved when the address field is confirmed (#2420).
    ///
    /// If the raw text matches exactly the text that `refresh_address_drive_bar` wrote
    /// (`origin.0`), it returns the noted location (`origin.1`). This is because the localized
    /// names of Shell's "Desktop" and of sections do not come back through `from_string`, and
    /// become a relative physical path and end in "Path not found". If even one character differs,
    /// it is an input typed by hand, so it is interpreted by `from_string(path_str)` as before.
    fn address_input_target(
        raw: &str,
        origin: Option<&(String, crate::domain::virtual_path::VirtualPath)>,
        path_str: &str,
    ) -> crate::domain::virtual_path::VirtualPath {
        match origin {
            Some((_, target)) if Self::is_unchanged_address_text(raw, origin) => target.clone(),
            _ => crate::domain::virtual_path::VirtualPath::from_string(path_str),
        }
    }

    /// Whether the raw text of the address field is as `refresh_address_drive_bar` wrote it
    /// (unchanged) (#2420). The resolution of the place ([`Self::address_input_target`]) and the
    /// exclusion from the alias judgment draw on the same definition.
    fn is_unchanged_address_text(
        raw: &str,
        origin: Option<&(String, crate::domain::virtual_path::VirtualPath)>,
    ) -> bool {
        origin.is_some_and(|(text, _)| text == raw)
    }

    /// Splits the raw input confirmed in the address bar into the **value handed to the alias
    /// judgment** and the **value resolved as a place** (`(the value handed to the word-form
    /// judgment, the value resolved as a place)`, #1894).
    ///
    /// The former does not have its surrounding whitespace trimmed. If trimmed, `np ` would enter
    /// the word form, and **the branch that starts an external process (#1538) would widen
    /// depending on the presence of whitespace** — that gate has the convention of not tidying the
    /// string it is given, and relies on the caller's normalization and the "excluded" set
    /// matching. The latter goes through [`Self::trim_location_input`]. If it were not trimmed,
    /// `scheme_prefix_end` could not find the scheme, and `" home://"` would turn into `" home:"`
    /// without going through the branch for schemes.
    ///
    /// The role of this function is to **separate them by the return value, not by the order**. If
    /// left to the order of statements, which side of the normalization the judgment was placed on
    /// would show up only inside `handle_return_key`, which needs a `WindowState`, and could not
    /// be measured from a test (#1538 confirmed it by running a control build on a real machine).
    fn address_bar_inputs(raw: &str) -> (String, String) {
        (
            Self::normalize_address_input(raw),
            Self::normalize_address_input(Self::trim_location_input(raw)),
        )
    }

    /// If an attempt is being made to open the location `target` of an ID-based cloud (Google
    /// Drive / Box) and the user is not signed in to that service, post the sign-in confirmation
    /// and return `true` (after signing in, it moves to `target`). The former 2 per-service copies
    /// were consolidated into the single route of is_id_based + fs_for_service + brand_name
    /// (#780). The confirmation of Enter in the address field and of Go to place (#1425) shares
    /// it.
    pub(crate) fn confirm_id_based_login(
        state: &WindowState,
        window: HWND,
        target: &VirtualPath,
    ) -> bool {
        let Some(service) = target.service_type().filter(|_| target.is_id_based()) else {
            return false;
        };
        if state.services.cloud_fs.fs_for_service(service).is_some()
            || state.services.auth_services.get(service).is_none()
        {
            return false;
        }
        use crate::presentation::command_handler::auth_orchestrator::AuthenticationOrchestrator;
        use crate::presentation::windows::main_window::app_message::{
            CloudLoginRequest, PendingAfterLogin,
        };
        AuthenticationOrchestrator::post_login_confirm(
            window,
            CloudLoginRequest {
                auth_service: service,
                login_service: service,
                label: service.brand_name().to_string(),
                log_name: service.brand_name(),
                pending: PendingAfterLogin::CloudNav(target.clone()),
            },
        );
        true
    }

    /// Normalizes the input of the go-to dialog before passing it to resolution.
    ///
    /// Trims the surrounding whitespace ([`Self::trim_location_input`], #1894) and completes a
    /// lone drive letter. Unlike the address bar ([`Self::normalize_address_input`]), trailing
    /// slashes are not removed — this is an entry point that has the `join` of a relative name
    /// ([`Self::is_relative_name_input`]), and the meaning of a spelling such as a lone `/` would
    /// change, so only the handling of whitespace is aligned.
    fn normalize_goto_input(raw: &str) -> String {
        Self::normalize_drive_letter_input(Self::trim_location_input(raw))
    }

    /// Expands the folder alias (#1461) of a normalized place input. If it is not an alias, the
    /// input is returned as is.
    ///
    /// The 2 entry points, the address field and the go-to dialog, call it **right after the
    /// normalization**. What is passed is the value on the side resolved as a place (the second of
    /// [`Self::address_bar_inputs`] / the result of [`Self::normalize_goto_input`]), and the
    /// surrounding whitespace has been trimmed. Volumes are enumerated (I/O) only for `/$label`.
    fn expand_location_alias(
        input: &str,
        sources: &impl crate::application::location_alias::AliasSources,
    ) -> Result<String, crate::domain::error::AppError> {
        use crate::application::location_alias::{AliasOutcome, expand};
        Ok(match expand(input, sources)? {
            AliasOutcome::Expanded(path) => path,
            AliasOutcome::NotAlias => input.to_string(),
        })
    }

    /// Whether the input of the go-to dialog may be `join`ed as the **name of a child of the
    /// current location** (#1892).
    ///
    /// It must not be decided by `Path::is_relative()` alone. On Windows that says only "it is
    /// neither a drive letter nor UNC", and **it answers relative even for a URL with a scheme
    /// such as `https://www.dropbox.com/login`**. If that is `join`ed as the name of a child, the
    /// absolute URL becomes an item name under the current location
    /// (`…/home/folder1/https%3A%2F%2F…`), and the current location's FS returns "not found" —
    /// **an error that says not a word about the input having been a URL**, and fixing the
    /// spelling does not fix it.
    ///
    /// The rule for "is it the shape of a URL" is held only by the domain's [`url_scheme`]
    /// (#1302), so it is excluded by deferring to that. The excluded input is passed to the router
    /// still as `Physical`, and stops at `UnsupportedUrl` / `UnsupportedScheme` (= the same answer
    /// as the address bar and argv).
    ///
    /// The `join` of a relative name itself is kept — direct input of `..` or a child folder name
    /// is the original purpose of this branch, and the guard of #1808 that refuses it under a
    /// sharing link is also inside it.
    fn is_relative_name_input(input: &str) -> bool {
        PathBuf::from(input).is_relative()
            && url_scheme(input).is_none()
            // A server-only `\\HOST` (#1489) is treated as relative by std, but it is a complete
            // place by itself. If `join`ed as a name, it turns into `C:\HOST` or `HOST` inside the
            // current share.
            && crate::domain::virtual_path::unc_server_root(std::path::Path::new(input)).is_none()
    }

    /// If the input is in the `scheme://` form, returns the byte position right after `://` (the
    /// start of the body).
    ///
    /// The judgment of "is it the shape of a URL" itself has its only rule in the domain's
    /// [`url_scheme`] (#1302). If this place had its own rule, a mismatch would arise —
    /// **treated as a URL in the input's normalization but as a physical path in resolution** (or
    /// the reverse). That `C://Users` is treated as a drive letter (not a URL of a `C` scheme) is
    /// also due to that rule.
    fn scheme_prefix_end(s: &str) -> Option<usize> {
        Some(url_scheme(s)?.len() + 3)
    }

    /// `L` ([`menu::IDM_NAV_GOTO`](crate::presentation::components::menu::IDM_NAV_GOTO)):
    /// Opens the go-to dialog and navigates to the input path. To share the SMB connection check of
    /// UNC and the reverse resolution of cloud display paths with [`Self::handle_return_key`]
    /// (Enter), it is left on the keyboard module side and called from the `WM_COMMAND` route
    /// (#878).
    pub(crate) fn request_goto_dialog(window: HWND) {
        // **Post it here instead of opening** (#1940). The caller (the dispatch of `WM_COMMAND`)
        // holds `&mut WindowState`, so running a modal loop here would overlap with the borrow made
        // by the re-entered `wnd_proc`. What opens it is [`Self::open_goto`].
        Self::post_modal(window, ModalDialogKind::GoTo);
    }

    /// Posts a request for a modal dialog (#1940).
    fn post_modal(window: HWND, kind: ModalDialogKind) {
        use crate::presentation::windows::main_window::app_message::{
            AppMessage, post_app_message,
        };
        post_app_message(window, AppMessage::ShowModalDialog(kind));
    }

    /// If the input of a connection scheme (sftp / ftp(s) / webdav / davs / s3(http) /
    /// seafile(http) / mega) is not connected, returns the connection dialog to open, filled with
    /// the values of the input (#2720).
    ///
    /// Shared by the 2 entry points, Enter in the address field and the go-to dialog. Whether it is
    /// connected is left to `is_connected`, and **the kind of the resolution error is not looked
    /// at** — if `resolve` returns `Err`, it guides no matter what it is (so that the guidance
    /// does not break even if the variant that represents unregistered is swapped).
    fn connect_dialog_for(
        input: &str,
        is_connected: impl Fn(&VirtualPath) -> bool,
    ) -> Option<ModalDialogKind> {
        const PREFIXES: [&str; 10] = [
            "sftp://",
            "ftp://",
            "ftps://",
            "webdav://",
            "davs://",
            "s3://",
            "s3http://",
            "seafile://",
            "seafilehttp://",
            "mega://",
        ];
        if !PREFIXES.iter().any(|p| input.starts_with(p)) {
            return None;
        }
        let path = VirtualPath::from_string(input);
        if is_connected(&path) {
            return None;
        }
        let user_opt = |user: String| (!user.is_empty()).then_some(user);
        match path {
            VirtualPath::Sftp {
                host, port, user, ..
            } => Some(ModalDialogKind::SftpConnect {
                host: Some(host),
                port: Some(port),
                user: user_opt(user),
            }),
            VirtualPath::Ftp {
                host,
                port,
                user,
                secure,
                ..
            } => Some(ModalDialogKind::FtpConnect {
                host: Some(host),
                port: Some(port),
                user: user_opt(user),
                secure: Some(secure),
            }),
            VirtualPath::WebDav {
                host,
                port,
                user,
                path,
                secure,
            } => Some(ModalDialogKind::WebDavConnect {
                host: Some(host),
                port: Some(port),
                path: Some(path),
                user: user_opt(user),
                secure: Some(secure),
            }),
            VirtualPath::S3 {
                host,
                port,
                user,
                path,
                secure,
            } => Some(ModalDialogKind::S3Connect {
                host: Some(host),
                port: Some(port),
                path: Some(path),
                access_key_id: user_opt(user),
                secure: Some(secure),
            }),
            VirtualPath::Seafile {
                host,
                port,
                user,
                secure,
                ..
            } => Some(ModalDialogKind::SeafileConnect {
                host: Some(host),
                port: Some(port),
                user: user_opt(user),
                secure: Some(secure),
            }),
            VirtualPath::Mega { user, .. } => Some(ModalDialogKind::MegaConnect {
                user: user_opt(user),
            }),
            _ => None,
        }
    }

    /// Whether the place of that connection type can be resolved with the current saved
    /// connections (the production judgment of [`connect_dialog_for`]).
    ///
    /// [`connect_dialog_for`]: Self::connect_dialog_for
    fn endpoint_is_connected(
        services: &crate::presentation::windows::window_state::WindowServices,
        path: &VirtualPath,
    ) -> bool {
        match path {
            VirtualPath::Sftp {
                host, port, user, ..
            } => services.sftp_connections.resolve(host, *port, user).is_ok(),
            VirtualPath::Ftp {
                host,
                port,
                user,
                secure,
                ..
            } => services
                .ftp_connections
                .resolve(host, *port, user, *secure)
                .is_ok(),
            VirtualPath::WebDav {
                host,
                port,
                user,
                secure,
                ..
            } => services
                .webdav_connections
                .resolve(host, *port, user, *secure)
                .is_ok(),
            VirtualPath::S3 {
                host,
                port,
                user,
                secure,
                ..
            } => services
                .s3_connections
                .resolve(host, *port, user, *secure)
                .is_ok(),
            VirtualPath::Seafile {
                host,
                port,
                user,
                secure,
                ..
            } => services
                .seafile_connections
                .resolve(host, *port, user, *secure)
                .is_ok(),
            // Resolution does not communicate (the resume is the first operation). A connection
            // found to be expired at the first operation becomes `Unauthorized` here and is guided
            // to the connection dialog.
            VirtualPath::Mega { user, .. } => services.mega_connections.resolve(user).is_ok(),
            _ => true,
        }
    }

    /// Opens the go-to dialog (the delivery destination of [`ModalDialogKind::GoTo`], #1940).
    ///
    /// The borrow has 3 segments (the same form as `popup_host`):
    /// 1. **Before opening** — take the current location string, history, folder management, and
    ///    font **by value**.
    /// 2. **During the modal** — zero borrow.
    /// 3. **After closing** — re-acquire, resolve the input as a place, and move. **When this
    ///    segment needs a further modal** (UNC credentials, an unconnected SFTP, etc.), post again
    ///    there and end the segment — opening directly would run a second one inside this loop.
    ///
    /// # Safety
    ///
    /// `window` is the main window, and must be called from the UI thread.
    pub(crate) unsafe fn open_goto(window: HWND) {
        use crate::presentation::windows::window_state::popup_host;

        // Segment 1.
        let Some((current_path_str, history_manager, folders, history, ui_font)) =
            (unsafe { popup_host::state_of(window) }).map(|state| {
                let active_idx = state.ui.pane_manager.active_pane_index();
                (
                    state.ui.pane_manager.panes[active_idx]
                        .active_tab()
                        .navigator
                        .get_current_path()
                        .to_input_default(),
                    state.services.history_manager.clone(),
                    state.services.registered_folder_manager.clone(),
                    state
                        .services
                        .history_manager
                        .get_history()
                        .unwrap_or_default(),
                    state.ui.theme_state.ui_font.unwrap_or_default(),
                )
            })
        else {
            return;
        };
        // Segment 2.
        let dialog = crate::presentation::dialogs::file_operation_dialog::FileOperationDialog::new(
            window,
            history_manager,
            folders,
        )
        .with_path_completion(window)
        // This is an entry point that expands aliases on confirmation, so the completion also
        // expands the parent of an alias (#1461).
        .with_location_aliases();
        let raw_path = dialog
            .show(
                &crate::fl!("op-goto-title"),
                &current_path_str,
                history,
                ui_font,
            )
            .unwrap_or_else(|e| {
                log::error!("FileOperationDialog::show failed: {}", e);
                None
            });
        // Segment 3.
        let Some(state) = (unsafe { popup_host::state_of(window) }) else {
            return;
        };
        let active_idx = state.ui.pane_manager.active_pane_index();
        if let Some(raw_path) = raw_path {
            let target_path = Self::normalize_goto_input(&raw_path);

            // Folder alias (#1461). As with the address field (`handle_return_key`), it is expanded
            // right after the normalization. The expanded result is an absolute place, so it does
            // not fall to the `join` of a relative name below. If nothing matches, the input stays
            // as it is — `/foo` stays relative to the root of the current drive as before.
            let sources = crate::presentation::location_alias_sources::AppAliasSources::new(
                state.services.registered_folder_manager.get(),
            );
            let target_path = match Self::expand_location_alias(&target_path, &sources) {
                Ok(expanded) => expanded,
                Err(e) => {
                    NavigationController::show_navigation_error(window, &e);
                    LayoutController::restore_active_pane_focus(state);
                    return;
                }
            };

            // For a UNC path (\\server\share), perform an SMB connection check
            if target_path.starts_with(r"\\") || target_path.starts_with("//") {
                // The connection dialog is posted again from segment 3 (#1940). If opened here, a
                // second modal would run inside the loop that has just closed.
                match Self::preflight_unc(window, &target_path) {
                    UncPreflight::Proceed => {}
                    UncPreflight::Failed => {
                        LayoutController::restore_active_pane_focus(state);
                        return;
                    }
                    UncPreflight::DialogPosted => return,
                }
            }

            // If it is a connection scheme and not connected, guide to the connection dialog (the
            // same route as handle_return_key).
            if let Some(kind) = Self::connect_dialog_for(&target_path, |path| {
                Self::endpoint_is_connected(&state.services, path)
            }) {
                Self::post_modal(window, kind);
                return;
            }

            let virtual_path = {
                let candidate = crate::domain::virtual_path::VirtualPath::from_string(&target_path);
                if matches!(
                    candidate,
                    crate::domain::virtual_path::VirtualPath::Physical(_)
                ) {
                    // While a cloud (GD / Box) is displayed, a human-readable path such as
                    // "Box/Folder1" can be typed. Try the reverse resolution to a VirtualPath with
                    // an ID chain.
                    let tab = state.ui.pane_manager.panes[active_idx].active_tab();
                    let cloud_resolved = resolve_cloud_display_path(
                        &target_path,
                        tab.navigator.get_current_path(),
                        tab.list_view.as_deref(),
                    );
                    if let Some(vp) = cloud_resolved {
                        vp
                    } else if Self::is_relative_name_input(&target_path) {
                        let name = target_path.clone();
                        let joined = state.ui.pane_manager.panes[active_idx]
                            .active_tab()
                            .navigator
                            .get_current_path()
                            .join(&name);
                        // A child cannot be made by name under a place that has no children (an
                        // opaque sharing link, #1808). If passed through, "another sharing URL"
                        // would be made and the FS would try to resolve it as `/shares/{id}` — it
                        // reaches the user as a failure that fixing the spelling does not fix.
                        // Name it here and stop.
                        let Some(joined) = joined else {
                            NavigationController::show_navigation_error(
                                window,
                                &crate::domain::error::AppError::SharingLinkHasNoChildren(name),
                            );
                            // After stopping on an error, return the focus to the pane (the same
                            // form as the "no share name" case of UNC above).
                            LayoutController::restore_active_pane_focus(state);
                            return;
                        };
                        joined
                    } else {
                        candidate
                    }
                } else {
                    candidate
                }
            };

            // A typed input can be an archive-internal path in the native notation (#1217). The
            // result of the cloud reverse resolution is not Physical, so it passes through, and
            // only the results of an absolute path and a relative join are targets.
            let virtual_path = Self::resolve_native_archive_path(state, active_idx, virtual_path);

            NavigationController::navigate_to_path(state, window, active_idx, virtual_path, None);
        }
        LayoutController::restore_active_pane_focus(state);
    }

    /// `\` ([`menu::IDM_NAV_ROOT`](crate::presentation::components::menu::IDM_NAV_ROOT)):
    /// Moves to the root of the current drive (#878, called from the `WM_COMMAND` route).
    pub(crate) fn navigate_to_drive_root(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        let active_idx = state.ui.pane_manager.active_pane_index();
        let current_path = state.ui.pane_manager.panes[active_idx]
            .active_tab()
            .navigator
            .get_current_path();
        let physical = match &current_path {
            crate::domain::virtual_path::VirtualPath::Physical(p) => Some(p),
            crate::domain::virtual_path::VirtualPath::Archive { archive_path, .. } => {
                archive_path.outermost_physical_path()
            }
            _ => None,
        };
        if let Some(p) = physical
            && let Some(root_path) = p.ancestors().last()
        {
            let root_buf = root_path.to_path_buf();
            let virtual_root = crate::domain::virtual_path::VirtualPath::from_physical(root_buf);
            NavigationController::navigate_to_path(
                state,
                window,
                active_idx,
                virtual_root,
                Some(String::new()),
            );
        }
        Some(LRESULT(0))
    }

    /// `Tab` / `Shift+Tab`: moves the focus to the neighbor in the cycle (#827 / #1532).
    ///
    /// The address bar is a tab stop of the cycle and at the same time the input field of the
    /// filter, command palette, search, and mark (the Omnibar, #644). **Which of the two it is
    /// treated as is decided by the mode** (#1532):
    ///
    /// - Breadcrumb / path editing
    ///   ([`shows_current_path`](crate::presentation::components::omnibar::OmnibarMode::shows_current_path))
    ///   = the form where the band shows the current location. The address bar in this case is a
    ///   member of the cycle, so `Tab` advances to the next tab stop (`Shift+Tab` to the previous).
    /// - Filter / command / search / mark = a temporary input mode called up from a view. `Tab`
    ///   **returns to the calling view** (the behavior since before #827). This is because the
    ///   user wants to operate the filtered result with keys, not to continue the cycle.
    fn handle_tab_key(state: &mut WindowState, window: HWND, shift: bool) -> Option<LRESULT> {
        // Resolve the current location -> decide the next -> move. It is split into 3 tiers because
        // only the middle one (deciding the order) is a rule specific to this application, and
        // both ends are Win32 focus operations (#827). While the candidates of the subfolder
        // completion of path editing (#1377) are open, `Tab` is not the cycle but the confirmation
        // of a candidate (continuing to the completion of the next level). `Shift+Tab` is the
        // reverse-direction cycle as before.
        if !shift
            && OmnibarController::path_completion_open(state)
            && OmnibarController::accept_path_completion(state)
        {
            return Some(LRESULT(0));
        }

        let focus_hwnd = unsafe { GetFocus() };
        let mut current = Self::current_tab_stop(state, focus_hwnd);

        // The Omnibar in a temporary input mode is **outside the cycle**. Return to the calling
        // view, and if the return destination has not been recorded, drop the current location to
        // "not in the cycle" and leave it to the "first pane if unknown" of `step` (the same
        // destination as before #1532).
        if current == Some(TabStop::AddressBar)
            && !state.ui.ui_components.omnibar_mode.shows_current_path()
        {
            if let Some(last_hwnd) = state.ui.last_focused_hwnd {
                unsafe {
                    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                    let _ = SetFocus(Some(last_hwnd));
                }
                return Some(LRESULT(0));
            }
            current = None;
        }

        let cycle = TabCycle::of(state);
        let target = if shift {
            cycle.prev(current)
        } else {
            cycle.next(current)
        };
        if let Some(target) = target {
            Self::focus_tab_stop(state, window, target);
        }
        Some(LRESULT(0))
    }

    /// Where in the cycle the focused `HWND` falls. `None` if it falls nowhere.
    ///
    /// The hit test of a pane **also includes the home view (#681)**. While `home://` is shown,
    /// the list is hidden and the home is in front, so looking only at the list handle would fall
    /// to "nowhere" and the cycle would jump to the start.
    ///
    /// The address bar is a COMBOBOX, and what `GetFocus` returns is the **EDIT child window** of
    /// the input part, so [`IsChild`] is looked at too (#1532). On the `Tab` route this is the only
    /// hit test, and [`handle_tab_key`](Self::handle_tab_key) looks only at whether the current
    /// location is `AddressBar` (for `Enter` / `Esc` the mode-specific processing of the Omnibar is
    /// the main thing, and each has its own judgment).
    fn current_tab_stop(state: &WindowState, focus_hwnd: HWND) -> Option<TabStop> {
        if focus_hwnd.is_invalid() {
            return None;
        }
        if let Some(ab) = &state.ui.ui_components.address_bar {
            let ab_hwnd = ab.get_handle();
            if focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() } {
                return Some(TabStop::AddressBar);
            }
        }
        if let Some(tb) = &state.ui.ui_components.toolbar
            && focus_hwnd == tb.get_handle()
        {
            return Some(TabStop::CommandBar);
        }
        if let Some(fb) = &state.ui.ui_components.folder_bar
            && focus_hwnd == fb.get_handle()
        {
            return Some(TabStop::FolderBar);
        }
        if let Some(tv) = &state.ui.tree_view_state.view
            && focus_hwnd == tv.get_handle()
        {
            return Some(TabStop::Tree);
        }
        // The preview (#1362). The focus is not necessarily on the host itself, but on the EDIT
        // child of the body or the search input field — as with the address bar's COMBOBOX, unless
        // the hit test looks down to the children, it falls to "nowhere" and the cycle jumps to the
        // start. The host owns the judgment (`focus_kind`).
        if let Some(host) = &state.ui.ui_components.preview_host
            && host.focus_kind(focus_hwnd).is_some()
        {
            return Some(TabStop::Preview);
        }
        state
            .ui
            .pane_manager
            .panes
            .iter()
            .position(|pane| {
                let on_list = pane
                    .active_tab()
                    .list_view
                    .as_ref()
                    .is_some_and(|lv| lv.get_handle() == focus_hwnd);
                let on_home = pane
                    .home_view
                    .as_ref()
                    .is_some_and(|hv| hv.handle() == focus_hwnd);
                on_list || on_home
            })
            .map(TabStop::Pane)
    }

    /// Moves the focus to a tab stop of the cycle.
    fn focus_tab_stop(state: &mut WindowState, window: HWND, stop: TabStop) {
        match stop {
            TabStop::AddressBar => {
                // The tab stop is the **path editing mode** (#1532). The default breadcrumb is a
                // pure mouse-only control that has no `set_focus`, so aiming at it would make a tab
                // stop with nothing to type. The entry point is the same `activate_edit` as
                // [`IDM_OMNIBAR_EDIT`](crate::presentation::components::menu::IDM_OMNIBAR_EDIT)
                // (`focus-address-bar`), which also completes pouring in the current path and the
                // focus.
                //
                // No cleanup is needed on leaving. When `set_focus` goes to the next tab stop, the
                // COMBOBOX emits `CBN_KILLFOCUS`, and `OmnibarController::on_edit_focus_lost`
                // returns to the breadcrumb.
                //
                // If an input mode such as the filter is still alive when coming here,
                // `activate_edit` folds it (`dismiss_transient_modes_except`). It is the same
                // treatment as entering from a breadcrumb click or the command palette, and even if
                // entry points increase, the rule "making the address bar a path input cancels the
                // other modes" does not change.
                crate::presentation::windows::window_state::OmnibarController::activate_edit(
                    state, window,
                );
            }
            TabStop::CommandBar => {
                if let Some(tb) = &state.ui.ui_components.toolbar {
                    tb.set_focus();
                }
            }
            TabStop::FolderBar => {
                // On arrival, `WM_SETFOCUS` shows the focus frame on the first item (the same as
                // the command bar).
                if let Some(fb) = &state.ui.ui_components.folder_bar {
                    unsafe {
                        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                        let _ = SetFocus(Some(fb.get_handle()));
                    }
                }
            }
            TabStop::Tree => {
                if let Some(tv) = &state.ui.tree_view_state.view {
                    tv.set_focus();
                }
            }
            TabStop::Preview => {
                // It is enough to move it to the host. While the body is shown, `WM_SETFOCUS` sends
                // it on to the EDIT again (`preview_host`), so the destination is not split by
                // content here.
                if let Some(host) = &state.ui.ui_components.preview_host {
                    unsafe {
                        use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
                        let _ = SetFocus(Some(host.hwnd()));
                    }
                }
            }
            TabStop::Pane(index) => {
                // Performs activation, band notification, and focus to the content view together
                // (including the "hidden list" countermeasure of #1261; see
                // `LayoutController::focus_pane` for details).
                LayoutController::focus_pane(state, window, index);
            }
        }
    }

    fn handle_escape_key(state: &mut WindowState, window: HWND) -> Option<LRESULT> {
        // `Esc` while the Omnibar is in a mode (path editing #676 / instant filter #642 / command
        // palette #42 / search #649 / mark #860 / tab list #1392) only folds that mode and returns
        // to the breadcrumb (the mark is not applied). The exit confirmation is not shown. The
        // correspondence table of the per-mode cleanup is the one exhaustive `match` of
        // `fold_current_mode` (#2225) — if `if`s were lined up here, a miss when adding a mode
        // would not be stopped by the compiler (Tabs was dropped in #1392). If the candidates of
        // the subfolder completion of path editing (#1377) are open, first close only the
        // candidates (path editing continues. Another `Esc` returns to the breadcrumb as before).
        if OmnibarController::dismiss_path_completion_popup(state) {
            return Some(LRESULT(0));
        }
        if OmnibarController::fold_current_mode(state, window) {
            return Some(LRESULT(0));
        }

        // `Esc` while an internal drag and drop (#587) / rubber-band selection (#838) is in
        // progress only aborts the drag (the exit confirmation is not shown). Releasing the capture
        // runs `WM_CAPTURECHANGED` in that view, and `cancel_drag` / `rubber_band::cancel` fold the
        // state. **This filter runs before the view's `WM_KEYDOWN`**, so the `Esc` branch inside
        // the view alone cannot stop the exit confirmation.
        if crate::presentation::itemviews::item_list_view::is_drag_in_progress()
            || crate::presentation::itemviews::item_list_view::is_rubber_band_in_progress()
        {
            unsafe {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            }
            return Some(LRESULT(0));
        }

        // Held filter (#1347): an `Esc` that does not go through a mode (i.e. the list etc. has the
        // focus) only releases the hold and is consumed, if a filter is held. The exit confirmation
        // is not shown — "another Esc" proceeds as before. It is placed after the abort of a drag /
        // rubber-band selection (the rows of the list are not swapped during a drag).
        if OmnibarController::release_held_filter(state, window) {
            return Some(LRESULT(0));
        }

        // Check whether the address bar has the focus
        let is_ab_focus = if let Some(ab) = &state.ui.ui_components.address_bar {
            let focus_hwnd = unsafe { GetFocus() };
            let ab_hwnd = ab.get_handle();
            focus_hwnd == ab_hwnd || unsafe { IsChild(ab_hwnd, focus_hwnd).as_bool() }
        } else {
            false
        };

        // The exit confirmation is **opened by posting** (#1957). This is a context that holds
        // `&mut WindowState`, and `MessageBoxW` also delivers an already-posted `AppMessage` to the
        // `wnd_proc` of the same thread inside the OS, so showing it directly would overlap the
        // exclusive references. **Where `Esc` was pressed** (= where the focus is returned on "No")
        // is fixed at the time of posting.
        crate::presentation::windows::main_window::app_message::post_app_message(
            window,
            crate::presentation::windows::main_window::app_message::AppMessage::ShowModalDialog(
                crate::presentation::windows::main_window::app_message::ModalDialogKind::ExitConfirm {
                    restore_focus_to_address_bar: is_ab_focus,
                },
            ),
        );
        Some(LRESULT(0))
    }

    /// Shows the exit confirmation and closes if accepted (the delivery destination of
    /// [`ModalDialogKind::ExitConfirm`], #1957).
    ///
    /// The borrow has 3 segments (the same form as `popup_host`). The gatekeeper (whether a drag is
    /// in progress, and where the focus is) has been finished in [`Self::handle_escape_key`], and
    /// what remains here is only "ask, and connect the answer to the execution".
    ///
    /// [`ModalDialogKind::ExitConfirm`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::ExitConfirm
    ///
    /// # Safety
    ///
    /// `window` is the main window, and must be called from the UI thread.
    pub unsafe fn confirm_exit(window: HWND, restore_focus_to_address_bar: bool) {
        use crate::presentation::windows::window_state::popup_host;

        // --- 1. Before opening ---
        let Some(dialog_service) = (unsafe { popup_host::state_of(window) })
            .map(|state| state.services.dialog_service.clone())
        else {
            return;
        };
        // --- 2. During the modal: zero borrow ---
        let confirmed = dialog_service.show_confirm_dialog(
            Some(window),
            &crate::fl!("confirmation-title"),
            &crate::fl!("exit-confirmation-message"),
        );
        // --- 3. After closing ---
        if confirmed {
            // Go through the same merge point as × (`WM_CLOSE`) (#1441). If `DestroyWindow` were
            // called directly, only this route would slip past the tray storage and destroy the
            // window. It is a synchronous send, so as with the former `DestroyWindow`, closing
            // finishes here.
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                    window,
                    windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                    None,
                    None,
                );
            }
            return;
        }
        if !restore_focus_to_address_bar {
            return;
        }
        // On "No", return the focus to the address bar.
        if let Some(state) = (unsafe { popup_host::state_of(window) })
            && let Some(ab) = &state.ui.ui_components.address_bar
        {
            ab.set_focus();
        }
    }
}

/// The tab stops of the `Tab` cycle (#827).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum TabStop {
    /// The address bar row (#1532). One row where the breadcrumb and the COMBOBOX overlap, and a
    /// single tab stop (not one per pane).
    AddressBar,
    /// The command bar (the self-drawn single window of #677).
    CommandBar,
    /// The folder bar (#1431). Joins the sequence only while it is shown. Next to the command bar,
    /// as on the screen.
    FolderBar,
    /// The folder tree.
    Tree,
    /// The content view of the `index`-th pane (the list, or the home while `home://` is shown).
    Pane(usize),
    /// The preview pane (#1362). Joins the sequence only while it is shown.
    ///
    /// While the body is shown, the host sends `WM_SETFOCUS` to the body's EDIT, so at the
    /// destination one can scroll, select, and search with `/` as is.
    Preview,
}

/// The sequence of tab stops currently taking part in the cycle (#827 / #1532).
///
/// The order is the screen's reading order — address bar row -> command bar -> left tree -> right
/// pane group — and wraps around from the end to the start. The order of the upper 2 tiers follows
/// the real layout (`MainWindowLayout::layout_header` places the address bar at `top_margin` and
/// the toolbar below it). **An element that is not displayed merely drops out of the sequence**,
/// so "tree hidden", "1 pane", and "bar not created" are not written separately with branches. The
/// relative order of the tree and the pane group is the same as before #827.
///
/// The main loop has no `IsDialogMessage`, so `WS_TABSTOP` has no effect, and this is the only
/// definition of the cycle.
struct TabCycle(Vec<TabStop>);

impl TabCycle {
    fn of(state: &WindowState) -> Self {
        Self::new(
            state.ui.ui_components.address_bar.is_some(),
            state.ui.ui_components.toolbar.is_some() && state.ui.layout_state.show_toolbar,
            state.ui.ui_components.folder_bar.is_some() && state.ui.layout_state.show_folder_bar,
            state.ui.layout_state.show_tree_view && state.ui.tree_view_state.view.is_some(),
            state.ui.pane_manager.panes.len(),
            state.ui.layout_state.preview_visible && state.ui.ui_components.preview_host.is_some(),
        )
    }

    fn new(
        has_address_bar: bool,
        has_command_bar: bool,
        has_folder_bar: bool,
        has_tree: bool,
        pane_count: usize,
        has_preview: bool,
    ) -> Self {
        let mut stops = Vec::with_capacity(pane_count + 4);
        if has_address_bar {
            stops.push(TabStop::AddressBar);
        }
        if has_command_bar {
            stops.push(TabStop::CommandBar);
        }
        if has_folder_bar {
            stops.push(TabStop::FolderBar);
        }
        if has_tree {
            stops.push(TabStop::Tree);
        }
        stops.extend((0..pane_count).map(TabStop::Pane));
        // The preview is at the far right of the screen, so it is at the end of the sequence
        // (#1362). If hidden, it merely drops out, and a "branch for when there is no preview" is
        // not needed.
        if has_preview {
            stops.push(TabStop::Preview);
        }
        Self(stops)
    }

    /// The tab stop after `current`. Wraps around from the end to the start.
    fn next(&self, current: Option<TabStop>) -> Option<TabStop> {
        self.step(current, 1)
    }

    /// The tab stop before `current` (`Shift+Tab`, #1532). Wraps around from the start to the end.
    ///
    /// The more tab stops there are, the farther "I went too far and want to go back one" gets, so
    /// a reverse direction is provided. `Tab` is
    /// [`is_reserved`](super::binding::parse::is_reserved) regardless of the modifiers, so there is
    /// no worry of `Shift+Tab` being taken by `[keybindings]`, and this can remain the only
    /// definition.
    fn prev(&self, current: Option<TabStop>) -> Option<TabStop> {
        self.step(current, -1)
    }

    /// Advances the sequence by `delta` (goes back if negative). The common body of `next` /
    /// `prev`.
    ///
    /// When the current location is not in the cycle (a tab stop that dropped out of the sequence,
    /// such as a collapsed tree / nowhere at all), it starts from the first pane **regardless of
    /// the direction**. This keeps the former "Pane 0 if unknown", so that even now that the
    /// address bar and the command bar are at the start of the sequence, `Tab` / `Shift+Tab` in a
    /// state where the focus was lost does not suddenly enter a band.
    fn step(&self, current: Option<TabStop>, delta: isize) -> Option<TabStop> {
        let len = self.0.len();
        match current.and_then(|c| self.0.iter().position(|&s| s == c)) {
            Some(pos) => {
                let next = (pos as isize + delta).rem_euclid(len as isize) as usize;
                self.0.get(next).copied()
            }
            None => self
                .0
                .iter()
                .find(|s| matches!(s, TabStop::Pane(_)))
                .or_else(|| self.0.first())
                .copied(),
        }
    }
}

/// The result of the UNC auto-connect ([`KeyboardHandler::ensure_smb_connected`]) (#1940).
///
/// The crux is to **return "the connection dialog is needed" as a return value**. If it were
/// opened there, the modal loop would straddle the `&mut WindowState` that the caller holds. When
/// the caller receives `NeedsDialog`, it posts [`ModalDialogKind::SmbConnect`] and ends the
/// processing on the spot.
///
/// [`ModalDialogKind::SmbConnect`]: crate::presentation::windows::main_window::app_message::ModalDialogKind::SmbConnect
enum SmbStep {
    /// Already connected, or connected by an auto-connect without credentials. It may proceed as
    /// is.
    Connected,
    /// Cannot connect, for example because it is unreachable or timed out. The error has already
    /// been presented.
    Failed,
    /// Credentials are needed (or the share name is wrong). The connection dialog must be posted.
    NeedsDialog,
}

/// The result of [`KeyboardHandler::preflight_unc`] (#1489).
pub(crate) enum UncPreflight {
    /// It may move as is (only a server, or connected to the share).
    Proceed,
    /// Cannot connect, or there is no share name. The notification has already been presented.
    Failed,
    /// The connection dialog was posted. The dialog side continues the move, so the caller does
    /// nothing.
    DialogPosted,
}

/// The dispatch of a UNC input (the pure part of [`KeyboardHandler::preflight_unc`], #1489).
#[derive(Debug, PartialEq, Eq)]
enum UncTarget {
    /// A server without a share name (`\\HOST`). No connection is needed.
    Server,
    /// A share root or below it. Connect to this share and then move.
    Share { server: String, share: String },
    /// Neither (just `\\`, etc.).
    Invalid,
}

/// The decomposition is `unc_share_parts` (`Prefix::UNC | VerbatimUNC`). It is aligned to the same
/// function as the judgment the list / tree go through (`unc_share_root`) —
/// `SmbConnectionManager::parse_unc` does not accept `\\?\UNC\…`, and rows such as a pin stopped
/// at "there is no share name".
fn classify_unc(input: &str) -> UncTarget {
    let normalized = input.replace('/', "\\");
    let pb = PathBuf::from(&normalized);
    if crate::domain::virtual_path::unc_server_root(&pb).is_some() {
        return UncTarget::Server;
    }
    match crate::domain::virtual_path::unc_share_parts(&pb) {
        Some((server, share)) => UncTarget::Share { server, share },
        None => UncTarget::Invalid,
    }
}

/// The gate at the entry of the UNC auto-connect (#1376). If already connected, `Some(Connected)`
/// and no probe. If not connected and unreachable, `Some(Failed)` (finish without trying to
/// connect). `None` proceeds to the connection as before (reachable or unknown).
fn smb_gate(
    connected: bool,
    reach: impl FnOnce() -> crate::infrastructure::network_reachability::Reachability,
) -> Option<SmbStep> {
    use crate::infrastructure::network_reachability::Reachability;
    if connected {
        return Some(SmbStep::Connected);
    }
    (reach() == Reachability::Unreachable).then_some(SmbStep::Failed)
}

/// The result of [`KeyboardHandler::try_resolve_id_cloud_display`]. The 3 states of an attempt to
/// resolve a display-form path ("Google Drive/..." etc.) to an ID cloud VirtualPath.
enum IdCloudResolve {
    /// A display path of the target service, resolved to a VirtualPath (navigate with this).
    Resolved(VirtualPath),
    /// The sign-in confirmation / invalid path error has been shown, and the caller should return
    /// immediately.
    Handled,
    /// Not a display path of the target service (try the next candidate).
    NotApplicable,
}

/// Resolves a display-form path ("Google Drive/ABC") to a GD VirtualPath using only the
/// information of the current pane.
///
/// - Exact match: returns current_path as is
/// - Ancestor path: returns current_path with its segments truncated
/// - Direct child path: returns using the ID of the matching FileItem from the view's model (#625
///   single source)
/// - Unresolvable: None (the caller falls back to gd_root)
// Resolves the display path string of a cloud (Google Drive / Box / pCloud) (e.g. "Box/Folder1")
// to a VirtualPath that keeps the ID chain. With current_path as the basis, it resolves "exact
// match, ancestor, direct child (a child is looked up by name -> id in the list view)". None for
// anything other than GoogleDrive / Box / PCloud, or when it cannot be resolved. The three share
// the code because their ID chain structures are identical.
fn resolve_cloud_display_path(
    path_str: &str,
    current_path: &VirtualPath,
    lv: Option<&dyn crate::presentation::components::specs::ListViewOperation>,
) -> Option<VirtualPath> {
    let (current_segs, scheme) = match current_path {
        VirtualPath::GoogleDrive { segments } => (segments, "gdrive://"),
        VirtualPath::Box { segments } => (segments, "box://"),
        VirtualPath::PCloud { segments } => (segments, "pcloud://"),
        _ => return None,
    };
    let rebuild = |segs: Vec<(String, String)>| match current_path {
        VirtualPath::GoogleDrive { .. } => VirtualPath::GoogleDrive { segments: segs },
        VirtualPath::PCloud { .. } => VirtualPath::PCloud { segments: segs },
        _ => VirtualPath::Box { segments: segs },
    };

    // Exact match
    if current_path.address_bar_path() == path_str {
        return Some(current_path.clone());
    }

    // Ancestor path: target has fewer "/" separators than current
    let target_depth = path_str.split('/').count();
    if target_depth < current_segs.len() {
        let candidate = rebuild(current_segs[..target_depth].to_vec());
        if candidate.address_bar_path() == path_str {
            return Some(candidate);
        }
    }

    // Direct child path: starts with current_display + "/" and contains no further "/"
    let current_display = current_path.address_bar_path();
    let prefix = format!("{}/", current_display);
    if let Some(child_name) = path_str.strip_prefix(&prefix)
        && !child_name.contains('/')
        && let Some(lv) = lv
    {
        let mut child = None;
        lv.for_each_item(&mut |_i, _id, item| {
            if child.is_none() && item.name == child_name {
                child = Some(item.path.to_string_lossy().into_owned());
            }
        });
        if let Some(raw_path) = child {
            let child_id = raw_path
                .strip_prefix(scheme)
                .unwrap_or(&raw_path)
                .to_string();
            let mut new_segs = current_segs.clone();
            new_segs.push((child_id, child_name.to_string()));
            return Some(rebuild(new_segs));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    /// A server alone is not connected / a share (even verbatim) is decomposed and goes to the
    /// connection / anything else is invalid (#1489).
    #[test]
    fn classify_unc_routes_server_share_and_invalid() {
        use super::{UncTarget, classify_unc};
        let share = |s: &str, h: &str| UncTarget::Share {
            server: s.to_string(),
            share: h.to_string(),
        };
        assert_eq!(classify_unc(r"\\nas"), UncTarget::Server);
        assert_eq!(classify_unc("//nas/"), UncTarget::Server);
        assert_eq!(classify_unc(r"\\nas\share"), share("nas", "share"));
        assert_eq!(classify_unc(r"\\nas\share\sub"), share("nas", "share"));
        assert_eq!(classify_unc("//nas/share"), share("nas", "share"));
        // A spelling that the list / tree judgment (`unc_share_root`) accepts is accepted here as a
        // share too.
        assert_eq!(classify_unc(r"\\?\UNC\nas\share"), share("nas", "share"));
        assert_eq!(classify_unc(r"\\"), UncTarget::Invalid);
    }

    /// No probe if already connected / Failed if not connected and unreachable / otherwise on to
    /// the connection as before.
    #[test]
    fn smb_gate_gates_on_reachability() {
        use crate::infrastructure::network_reachability::Reachability as R;
        assert!(matches!(
            smb_gate(true, || panic!("probed although already connected")),
            Some(SmbStep::Connected)
        ));
        assert!(matches!(
            smb_gate(false, || R::Unreachable),
            Some(SmbStep::Failed)
        ));
        assert!(smb_gate(false, || R::Reachable).is_none());
        assert!(smb_gate(false, || R::Unknown).is_none());
    }

    use super::KeyboardHandler;
    use super::{SmbStep, TabCycle, TabStop, smb_gate};
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::windows::main_window::app_message::ModalDialogKind;

    /// An unconnected place of a connection type is guided to the per-scheme connection dialog,
    /// filled with the values of the input (#2720).
    ///
    /// The guidance does not look at the kind of the resolution error (it opens if `is_connected`
    /// is false). This pins down that when the variant that represents unregistered is swapped
    /// from `CredentialsNotConfigured`, the guidance from the address field and the go-to dialog
    /// does not break.
    #[test]
    fn connect_dialog_for_routes_each_unconnected_scheme_to_its_dialog() {
        let unconnected = |_: &VirtualPath| false;
        let dialog = |input: &str| KeyboardHandler::connect_dialog_for(input, unconnected);

        assert!(matches!(
            dialog("sftp://alice@nas.local:2222/home"),
            Some(ModalDialogKind::SftpConnect {
                host: Some(h), port: Some(2222), user: Some(u)
            }) if h == "nas.local" && u == "alice"
        ));
        assert!(matches!(
            dialog("ftps://bob@ftp.example.com/pub"),
            Some(ModalDialogKind::FtpConnect {
                host: Some(h), user: Some(u), secure: Some(true), ..
            }) if h == "ftp.example.com" && u == "bob"
        ));
        assert!(matches!(
            dialog("ftp://ftp.example.com/pub"),
            Some(ModalDialogKind::FtpConnect {
                user: None,
                secure: Some(false),
                ..
            })
        ));
        assert!(matches!(
            dialog("davs://carol@cloud.example.com/dav"),
            Some(ModalDialogKind::WebDavConnect {
                host: Some(h), user: Some(u), secure: Some(true), ..
            }) if h == "cloud.example.com" && u == "carol"
        ));
        assert!(matches!(
            dialog("webdav://cloud.example.com/dav"),
            Some(ModalDialogKind::WebDavConnect {
                secure: Some(false),
                ..
            })
        ));
        assert!(matches!(
            dialog("s3://AKIA1@s3.example.com/bucket"),
            Some(ModalDialogKind::S3Connect {
                host: Some(h), access_key_id: Some(k), secure: Some(true), ..
            }) if h == "s3.example.com" && k == "AKIA1"
        ));
        assert!(matches!(
            dialog("s3http://s3.example.com/bucket"),
            Some(ModalDialogKind::S3Connect {
                access_key_id: None,
                secure: Some(false),
                ..
            })
        ));
        assert!(matches!(
            dialog("seafile://a@seafile.example.com/repo"),
            Some(ModalDialogKind::SeafileConnect {
                host: Some(h), user: Some(u), secure: Some(true), ..
            }) if h == "seafile.example.com" && u == "a"
        ));
        assert!(matches!(
            dialog("seafilehttp://seafile.example.com/repo"),
            Some(ModalDialogKind::SeafileConnect {
                secure: Some(false),
                ..
            })
        ));
        // For MEGA the whole authority is the sign-in name (#2536).
        assert!(matches!(
            dialog("mega://Alice@Example.com/AbCd1234"),
            Some(ModalDialogKind::MegaConnect { user: Some(u) }) if u == "alice@example.com"
        ));
        assert!(matches!(
            dialog("mega://"),
            Some(ModalDialogKind::MegaConnect { user: None })
        ));
    }

    /// It does not open for a place that can be resolved or a place that is not a connection type.
    /// For an input that is not a connection type, the judgment is not even called.
    #[test]
    fn connect_dialog_for_stays_out_of_the_way_when_connected_or_not_a_connection() {
        assert!(
            KeyboardHandler::connect_dialog_for("sftp://nas.local/home", |_| true).is_none(),
            "no guidance if it can be resolved"
        );
        for input in [r"C:\Users", r"\\nas\share", "gdrive://root", "home://"] {
            assert!(
                KeyboardHandler::connect_dialog_for(input, |_| panic!(
                    "called the judgment for {input}"
                ))
                .is_none(),
                "{input}"
            );
        }
    }

    /// All transitions of `Tab` / `Shift+Tab` (#827 / #1532).
    ///
    /// The expected values are **written in only one place, the cycle order**. Which tab stops are
    /// present (the input to `TabCycle::new`) is derived from that sequence, so a mismatch of the
    /// table such as "it was put on by a flag but forgotten in the expected value" cannot occur in
    /// principle. The same single loop covers the transitions in both directions and the wrapping
    /// around.
    ///
    /// The address bar is at the **start** (on the screen, the tier above the command bar). A row
    /// without the address bar is **exactly the cycle before #1532**, and among those, a row
    /// without the command bar either corresponds to **before #827**, and both are a non-regression
    /// of existing behavior.
    #[test]
    fn tab_walks_every_stop_in_reading_order_and_wraps_both_ways() {
        use TabStop::{AddressBar, CommandBar, FolderBar, Pane, Preview, Tree};

        let cases: &[&[TabStop]] = &[
            // The folder bar (#1431) is next to the command bar and before the tree, as on the
            // screen.
            &[
                AddressBar,
                CommandBar,
                FolderBar,
                Tree,
                Pane(0),
                Pane(1),
                Preview,
            ],
            &[AddressBar, FolderBar, Tree, Pane(0)],
            &[FolderBar, Pane(0)],
            // The preview (#1362) is at the far right of the screen, so at the end of the sequence.
            &[AddressBar, CommandBar, Tree, Pane(0), Pane(1), Preview],
            &[AddressBar, CommandBar, Tree, Pane(0), Preview],
            &[AddressBar, Pane(0), Preview],
            &[Pane(0), Preview],
            &[AddressBar, CommandBar, Tree, Pane(0), Pane(1)],
            &[AddressBar, CommandBar, Tree, Pane(0)],
            &[AddressBar, CommandBar, Pane(0), Pane(1)],
            &[AddressBar, Tree, Pane(0), Pane(1)],
            &[AddressBar, Pane(0)],
            // From here down, there is no address bar = the cycle before #1532 (non-regression).
            &[CommandBar, Tree, Pane(0), Pane(1)],
            &[CommandBar, Tree, Pane(0)],
            &[CommandBar, Pane(0), Pane(1)],
            &[CommandBar, Pane(0)],
            &[Tree, Pane(0), Pane(1)],
            &[Tree, Pane(0)],
            &[Pane(0), Pane(1)],
            &[Pane(0)],
        ];

        for &order in cases {
            let cycle = TabCycle::new(
                order.contains(&AddressBar),
                order.contains(&CommandBar),
                order.contains(&FolderBar),
                order.contains(&Tree),
                order.iter().filter(|s| matches!(s, Pane(_))).count(),
                order.contains(&Preview),
            );
            let n = order.len();
            for (i, stop) in order.iter().enumerate() {
                let forward = order[(i + 1) % n];
                assert_eq!(
                    cycle.next(Some(*stop)),
                    Some(forward),
                    "{order:?}: after {stop:?} comes {forward:?}"
                );
                let backward = order[(i + n - 1) % n];
                assert_eq!(
                    cycle.prev(Some(*stop)),
                    Some(backward),
                    "{order:?}: before {stop:?} comes {backward:?}"
                );
            }
        }
    }

    /// `Tab` / `Shift+Tab` from somewhere that is not in the cycle goes to the first pane (the same
    /// as before #827).
    ///
    /// The address bar and the command bar were placed at the **start** of the sequence, so if this
    /// were made plainly "the start of the sequence (the end for the reverse direction)", a
    /// keystroke in a state without focus would suddenly enter a band. The entry is the pane after
    /// all, **regardless of the direction**.
    #[test]
    fn an_unresolved_focus_starts_at_the_first_pane() {
        for ab in [true, false] {
            for (bar, tree) in [(true, true), (true, false), (false, true), (false, false)] {
                for preview in [true, false] {
                    let cycle = TabCycle::new(ab, bar, bar, tree, 2, preview);
                    let why = format!("ab={ab} bar={bar} tree={tree} preview={preview}");
                    assert_eq!(cycle.next(None), Some(TabStop::Pane(0)), "{why}");
                    assert_eq!(cycle.prev(None), Some(TabStop::Pane(0)), "{why}");
                }
            }
        }
        // A tab stop not included in the sequence (a collapsed tree, a closed pane, a band that has
        // not been created) is treated the same.
        let cycle = TabCycle::new(false, false, false, false, 2, false);
        for absent in [
            TabStop::AddressBar,
            TabStop::CommandBar,
            TabStop::FolderBar,
            TabStop::Tree,
            TabStop::Pane(9),
            TabStop::Preview,
        ] {
            assert_eq!(
                cycle.next(Some(absent)),
                Some(TabStop::Pane(0)),
                "{absent:?}"
            );
            assert_eq!(
                cycle.prev(Some(absent)),
                Some(TabStop::Pane(0)),
                "{absent:?}"
            );
        }
    }

    /// If there is not a single tab stop, there is nowhere to go either. The remainder in `step`
    /// must not fail with a division by zero.
    #[test]
    fn an_empty_cycle_has_nowhere_to_go() {
        let cycle = TabCycle::new(false, false, false, false, 0, false);
        assert_eq!(cycle.next(None), None);
        assert_eq!(cycle.next(Some(TabStop::Tree)), None);
        assert_eq!(cycle.prev(None), None);
        assert_eq!(cycle.prev(Some(TabStop::Tree)), None);
    }

    /// Without panes, the cycle closes with just the bands and the tree.
    #[test]
    fn without_panes_the_bars_and_the_tree_still_form_a_ring() {
        let cycle = TabCycle::new(true, true, false, true, 0, false);
        assert_eq!(
            cycle.next(Some(TabStop::AddressBar)),
            Some(TabStop::CommandBar)
        );
        assert_eq!(cycle.next(Some(TabStop::Tree)), Some(TabStop::AddressBar));
        assert_eq!(cycle.prev(Some(TabStop::AddressBar)), Some(TabStop::Tree));
        // There is no destination pane, so an unknown focus falls to the start (the address bar).
        assert_eq!(cycle.next(None), Some(TabStop::AddressBar));
    }

    /// The sequence from `start` until it goes around once and comes back. If it does not close
    /// (`next` returns `None` / it does not come back), it fails on the spot.
    fn ring_from(cycle: &TabCycle, start: TabStop) -> Vec<TabStop> {
        let mut ring = vec![start];
        let mut current = start;
        loop {
            let next = cycle
                .next(Some(current))
                .expect("the cycle has no dead end");
            if next == start {
                return ring;
            }
            assert!(ring.len() < 8, "the cycle does not close: {ring:?}");
            ring.push(next);
            current = next;
        }
    }

    /// The wiring that builds the sequence from `WindowState` (#827 / #1532). However correct the
    /// table of `next` is, if "putting on a hidden tree" or "putting on a band that does not exist"
    /// is done here, the cycle breaks. What actually supports the acceptance criterion "the
    /// branches for tree hidden and 1/2 panes work as before" is this conversion.
    ///
    /// The address bar row has no show/hide switch (one of the breadcrumb and the COMBOBOX is
    /// always shown), so the condition is **only the presence of the control**. The command bar and
    /// the tree have 2 conditions, "whether it has been created" and "whether the display setting
    /// is ON" (#1505 / #827).
    #[test]
    fn the_cycle_is_built_from_what_is_actually_on_screen() {
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::{MockAddressBar, MockToolbar, MockTreeView};
        // Short names to keep the table at one case per row. The display on failure is `Debug`, so
        // the full names appear.
        use TabStop::{AddressBar as Ab, CommandBar as Cb, Pane as P, Tree as Tv};

        // (what is on the screen, the expected cycle)
        let cases: &[(OnScreen, &[TabStop])] = &[
            (
                screen(true, true, true, true, true, 2),
                &[P(0), P(1), Ab, Cb, Tv],
            ),
            // A tree whose display is off is not put on (the view is alive).
            (
                screen(true, true, true, true, false, 2),
                &[P(0), P(1), Ab, Cb],
            ),
            // If the view itself does not exist, it is not put on even if the display is on.
            (
                screen(true, true, true, false, true, 2),
                &[P(0), P(1), Ab, Cb],
            ),
            // A command bar whose display is off is not put on either (the band is alive, #1505).
            // If one could enter the hidden window with `Tab`, key input would be absorbed out of
            // sight and one could not escape.
            (
                screen(true, true, false, true, true, 2),
                &[P(0), P(1), Ab, Tv],
            ),
            // Even if hidden together with the tree, the rest of the sequence does not collapse.
            (screen(true, true, false, true, false, 2), &[P(0), P(1), Ab]),
            (screen(true, true, true, true, true, 1), &[P(0), Ab, Cb, Tv]),
            // With the address bar not created (the test default), the cycle stays as before #1532.
            (
                screen(false, true, true, true, true, 2),
                &[P(0), P(1), Cb, Tv],
            ),
            // With both bands not created, the cycle stays as before #827.
            (screen(false, false, true, true, true, 2), &[P(0), P(1), Tv]),
            (screen(false, false, true, false, false, 1), &[P(0)]),
        ];

        for &(on_screen, expected) in cases {
            let mut state = create_test_state();
            if on_screen.panes == 2 {
                push_second_pane(&mut state);
            }
            if on_screen.address_bar {
                state.ui.ui_components.address_bar = Some(Box::new(MockAddressBar::new()));
            }
            if on_screen.toolbar {
                state.ui.ui_components.toolbar = Some(Box::new(MockToolbar::new()));
            }
            if on_screen.tree_view {
                state.ui.tree_view_state.view = Some(Box::new(MockTreeView::new(Vec::new())));
            }
            state.ui.layout_state.show_tree_view = on_screen.show_tree;
            state.ui.layout_state.show_toolbar = on_screen.show_toolbar;

            assert_eq!(
                ring_from(&TabCycle::of(&state), P(0)),
                expected,
                "{on_screen:?}"
            );
        }
    }

    /// The folder bar (#1431) joins the cycle **only while it is shown**. If one could enter a
    /// hidden window with `Tab`, key input would be absorbed out of sight and one could not escape
    /// (the same as #1505 of the command bar).
    #[test]
    fn folder_bar_joins_tab_cycle_only_when_visible() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockTreeView;
        use crate::tests::mocks::ui_mock::MockFolderBar;
        use TabStop::{FolderBar, Pane as P, Tree as Tv};

        let mut state = create_test_state();
        state.ui.ui_components.folder_bar = Some(Box::new(MockFolderBar::default()));
        state.ui.tree_view_state.view = Some(Box::new(MockTreeView::new(Vec::new())));
        state.ui.layout_state.show_tree_view = true;

        state.ui.layout_state.show_folder_bar = false;
        assert_eq!(ring_from(&TabCycle::of(&state), P(0)), &[P(0), Tv]);

        state.ui.layout_state.show_folder_bar = true;
        assert_eq!(
            ring_from(&TabCycle::of(&state), P(0)),
            &[P(0), FolderBar, Tv]
        );
    }

    /// The screen configuration for one case of
    /// [`the_cycle_is_built_from_what_is_actually_on_screen`].
    ///
    /// It bundles the 5 conditions that `TabCycle::of` looks at. Lined up as a raw tuple, the
    /// reader would have to count bools, and it would also trip `clippy::type_complexity`.
    #[derive(Clone, Copy, Debug)]
    struct OnScreen {
        /// Whether the address bar (the Omnibar's COMBOBOX) has been created.
        address_bar: bool,
        /// Whether the command bar has been created (separate from display on/off).
        toolbar: bool,
        /// The display setting of the command bar (#1505). Even if the band is alive, it does not
        /// join the cycle if it is off.
        show_toolbar: bool,
        /// Whether the tree view has been created (separate from display on/off).
        tree_view: bool,
        /// The display setting of the tree. Even if the view is alive, it does not join the cycle
        /// if it is off.
        show_tree: bool,
        panes: usize,
    }

    #[allow(clippy::fn_params_excessive_bools)]
    const fn screen(
        address_bar: bool,
        toolbar: bool,
        show_toolbar: bool,
        tree_view: bool,
        show_tree: bool,
        panes: usize,
    ) -> OnScreen {
        OnScreen {
            address_bar,
            toolbar,
            show_toolbar,
            tree_view,
            show_tree,
            panes,
        }
    }

    /// Looks up the current location from the focused `HWND` (#827 / #1532). If this is mixed up,
    /// the destination shifts by one however correct the cycle table is.
    #[test]
    fn the_focused_window_resolves_to_its_stop() {
        use crate::presentation::keyboard::handlers::test_support::test_hwnd;
        use crate::presentation::windows::window_state::pane_test_support::{
            create_test_state, push_second_pane,
        };
        use crate::tests::mocks::{MockAddressBar, MockListView, MockToolbar, MockTreeView};

        let (address, bar, tree, list0, list1, stranger) = (
            test_hwnd(1),
            test_hwnd(2),
            test_hwnd(3),
            test_hwnd(4),
            test_hwnd(5),
            test_hwnd(9),
        );

        let mut state = create_test_state();
        push_second_pane(&mut state);

        let mut address_bar = MockAddressBar::new();
        address_bar.handle = address;
        state.ui.ui_components.address_bar = Some(Box::new(address_bar));

        let mut toolbar = MockToolbar::new();
        toolbar.handle = bar;
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));

        let mut tree_view = MockTreeView::new(Vec::new());
        tree_view.handle = tree;
        state.ui.tree_view_state.view = Some(Box::new(tree_view));

        for (index, handle) in [list0, list1].into_iter().enumerate() {
            let mut lv = MockListView::new();
            lv.handle = handle;
            state.ui.pane_manager.panes[index]
                .active_tab_mut()
                .list_view = Some(Box::new(lv));
        }

        let cases: &[(windows::Win32::Foundation::HWND, Option<TabStop>, &str)] = &[
            (address, Some(TabStop::AddressBar), "address bar"),
            (bar, Some(TabStop::CommandBar), "command bar"),
            (tree, Some(TabStop::Tree), "tree"),
            (list0, Some(TabStop::Pane(0)), "list of the left pane"),
            (list1, Some(TabStop::Pane(1)), "list of the right pane"),
            (stranger, None, "a control that is not in the cycle"),
            (
                windows::Win32::Foundation::HWND(std::ptr::null_mut()),
                None,
                "no focus",
            ),
        ];
        for &(focus, expected, why) in cases {
            assert_eq!(
                KeyboardHandler::current_tab_stop(&state, focus),
                expected,
                "{why}"
            );
        }
    }

    /// Moving to the command bar is `set_focus` on the band itself (#827). Which button it points
    /// at is decided by the band itself that received `WM_SETFOCUS`, so this being called is all
    /// there is to reaching it.
    #[test]
    fn moving_to_the_command_bar_focuses_the_bar_itself() {
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::MockToolbar;

        let mut state = create_test_state();
        let toolbar = MockToolbar::new();
        let focus_calls = toolbar.focus_calls.clone();
        state.ui.ui_components.toolbar = Some(Box::new(toolbar));

        KeyboardHandler::focus_tab_stop(
            &mut state,
            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            TabStop::CommandBar,
        );

        assert_eq!(*focus_calls.lock().unwrap(), 1);
    }

    #[test]
    fn empty_body_cloud_scheme_survives_trim() {
        // #773: a cloud scheme with an empty body keeps `://` as is, without crushing it.
        assert_eq!(KeyboardHandler::normalize_address_input("box://"), "box://");
        assert_eq!(
            KeyboardHandler::normalize_address_input("gdrive://"),
            "gdrive://"
        );
        // Even with multiple trailing slashes, `://` is not split.
        assert_eq!(
            KeyboardHandler::normalize_address_input("box:///"),
            "box://"
        );
        assert_eq!(
            KeyboardHandler::normalize_address_input("gdrive:////"),
            "gdrive://"
        );
    }

    #[test]
    fn scheme_body_trailing_slash_trimmed() {
        // Trailing slashes on the body side are normalized as before (`://` is preserved).
        assert_eq!(
            KeyboardHandler::normalize_address_input("box://0:Box/"),
            "box://0:Box"
        );
        assert_eq!(
            KeyboardHandler::normalize_address_input("gdrive://root:Google%20Drive//"),
            "gdrive://root:Google%20Drive"
        );
        // Without trailing slashes, it stays as is.
        assert_eq!(
            KeyboardHandler::normalize_address_input("box://0:Box"),
            "box://0:Box"
        );
    }

    #[test]
    fn archive_root_url_survives_trim() {
        use crate::domain::virtual_path::VirtualPath;
        use std::path::PathBuf;

        // #1203: the trailing `/` of an archive root is part of the hierarchy boundary `!/`, and
        // removing it leaves `!` isolated and falls to the physical path of the archive file
        // itself.
        assert_eq!(
            KeyboardHandler::normalize_address_input("archive:///C:/work/src.zip!/"),
            "archive:///C:/work/src.zip!/"
        );
        // The root of a nested archive is the same.
        assert_eq!(
            KeyboardHandler::normalize_address_input(
                "archive:///C:/work/outer.zip!/dir/inner.zip!/"
            ),
            "archive:///C:/work/outer.zip!/dir/inner.zip!/"
        );
        // The subdirectory form removes the trailing slash as before (non-regression of the side
        // that was normal from the start).
        assert_eq!(
            KeyboardHandler::normalize_address_input("archive:///C:/work/src.zip!/docs/"),
            "archive:///C:/work/src.zip!/docs"
        );
        // Keeping the boundary is limited to `archive://`. The `!` of other schemes is merely part
        // of a name, so all trailing slashes are removed as before (PR#1208 review finding P2).
        assert_eq!(
            KeyboardHandler::normalize_address_input("sftp://user@host/dir!/"),
            "sftp://user@host/dir!"
        );
        assert_eq!(
            KeyboardHandler::normalize_address_input("davs://user@host/dir!//"),
            "davs://user@host/dir!"
        );

        // When a canonical URL (the form `to_input_default()` writes out) is pasted and Enter is
        // pressed, it must be possible to return to that place. Both the root and subdirectories
        // round-trip by the same rule.
        // (The initial value of the edit mode itself is the human-readable path of
        //  `address_bar_path()`, not a canonical URL = measured with
        //  `StatusUiController::refresh_address_drive_bar`)
        for internal in ["", "docs", r"docs\api"] {
            let here = VirtualPath::Archive {
                archive_path: Box::new(VirtualPath::Physical(PathBuf::from(r"C:\work\src.zip"))),
                internal_path: PathBuf::from(internal),
            };
            let typed = KeyboardHandler::normalize_address_input(&here.to_input_default());
            assert_eq!(
                VirtualPath::from_string(&typed),
                here,
                "the location changed in the address bar round trip: internal={:?}",
                internal
            );
        }
    }

    #[test]
    fn local_and_unc_paths_unchanged() {
        // Local path: removing all trailing slashes is as before.
        assert_eq!(
            KeyboardHandler::normalize_address_input("C:/Users/"),
            "C:/Users"
        );
        // A lone drive letter is completed to `C:\`.
        assert_eq!(KeyboardHandler::normalize_address_input("C"), "C:\\");
        assert_eq!(KeyboardHandler::normalize_address_input("c:"), "C:\\");
        // UNC (forward slash) is not treated as a scheme; only trailing slashes are removed.
        assert_eq!(
            KeyboardHandler::normalize_address_input("//server/share/"),
            "//server/share"
        );
        // A trailing backslash is not a target of slash removal and stays as is.
        assert_eq!(
            KeyboardHandler::normalize_address_input("C:\\Users\\"),
            "C:\\Users\\"
        );
    }

    #[test]
    fn scheme_prefix_end_detects_only_valid_schemes() {
        assert_eq!(KeyboardHandler::scheme_prefix_end("box://"), Some(6));
        assert_eq!(KeyboardHandler::scheme_prefix_end("gdrive://x"), Some(9));
        assert_eq!(
            KeyboardHandler::scheme_prefix_end("https://host/a"),
            Some(8)
        );
        // No scheme separator, a non-letter at the start, or a separator that is a single slash do
        // not match.
        assert_eq!(KeyboardHandler::scheme_prefix_end("C:/Users"), None);
        assert_eq!(KeyboardHandler::scheme_prefix_end("//server/share"), None);
        assert_eq!(KeyboardHandler::scheme_prefix_end("://nohost"), None);
        // A drive letter + double slash is a physical path, not a 1-character scheme (#1302). If
        // this were treated as a URL, the resolution side that shares the same rule
        // (`UnsupportedSchemeProvider`) would reject `C://Windows` as "unsupported scheme `C://`".
        assert_eq!(KeyboardHandler::scheme_prefix_end("C://Windows"), None);
        assert_eq!(KeyboardHandler::scheme_prefix_end("c://"), None);
    }

    /// #1302: a drive letter does not enter the URL branch and is handled by the drive letter
    /// completion side.
    ///
    /// When the scheme judgment was deferred to the domain's `url_scheme`, excluding 1-character
    /// schemes made `C://` go to this side (it used to be returned as `C://` as is).
    #[test]
    fn drive_letter_with_double_slash_takes_the_drive_letter_branch() {
        assert_eq!(KeyboardHandler::normalize_address_input("C://"), "C:\\");
        assert_eq!(
            KeyboardHandler::normalize_address_input("C://Windows"),
            "C://Windows"
        );
    }

    /// #1538: the judgment of immediate execution on a keystroke comes **after the normalization**,
    /// so a 1-character alias loses to the drive letter completion (path first).
    ///
    /// If the judgment were moved before the normalization, `n` would be eaten as an alias before
    /// it becomes `N:\`, and the conventional operation of typing a drive letter would turn into an
    /// external process start. The order itself is pinned down here.
    #[test]
    fn a_single_letter_alias_loses_to_the_drive_letter() {
        use crate::domain::config::{AppConfig, UserCommandConfig};
        use crate::presentation::command_registry::user_entries;

        let config = || AppConfig {
            user_commands: Some(vec![
                UserCommandConfig {
                    name: Some("エディター".to_string()),
                    alias: Some("n".to_string()),
                    program: Some("notepad.exe".to_string()),
                    ..Default::default()
                },
                UserCommandConfig {
                    name: Some("メモ".to_string()),
                    alias: Some("np".to_string()),
                    program: Some("notepad.exe".to_string()),
                    ..Default::default()
                },
            ]),
            ..Default::default()
        };

        // The same as the actual call order (`handle_return_key`): normalization -> judgment.
        let typed = |raw: &str| {
            user_entries::address_input_command(
                &KeyboardHandler::normalize_address_input(raw),
                config,
            )
            .map(|e| e.alias)
        };

        assert_eq!(
            typed("n"),
            None,
            "`n` is being eaten before the drive letter"
        );
        assert_eq!(typed("N"), None);
        // Even with whitespace before or after, the drive letter completion takes effect first
        // (`normalize_drive_letter_input` `trim`s before measuring the length). This holds
        // regardless of whether the judgment side trims whitespace.
        assert_eq!(KeyboardHandler::normalize_address_input("n "), "N:\\");
        assert_eq!(typed("n "), None);
        assert_eq!(typed(" n"), None);
        // 2 or more characters are not a target of the completion, so they pass as an alias.
        assert_eq!(typed("np"), Some("np".to_string()));
    }

    /// The dividing line of **inputs that may be `join`ed as the name of a child of the current
    /// location** in the go-to dialog (#1892).
    ///
    /// If a URL with a scheme is read as a relative name, the absolute URL becomes an item name
    /// under the current location (`…/home/folder1/https%3A%2F%2F…`), and the current location's FS
    /// returns "not found". The address bar and argv stop the same input with "This URL cannot be
    /// opened", so it surfaced in the form that **the answer differs depending on the entry
    /// point**.
    #[test]
    fn a_scheme_url_is_not_a_relative_child_name() {
        // A relative name. Direct input of `..` and a child folder name is the original purpose of
        // this branch, and it is kept here.
        for input in ["docs", "..", r"sub\dir", "sub/dir", "my folder", "."] {
            assert!(
                KeyboardHandler::is_relative_name_input(input),
                "a relative name keeps being `join`ed from the current location: {input}"
            );
        }

        // A URL with a scheme. `from_string` drops all of them to `Physical` = spellings that reach
        // this branch, and where they land is the router's unsupported judgment (`UnsupportedUrl` /
        // `UnsupportedScheme`).
        for input in [
            "https://www.dropbox.com/login",
            // Even under `/scl/`, anything other than `fi` / `fo` is not a sharing link (Paper,
            // etc.).
            "https://www.dropbox.com/scl/pr/abc123/paper",
            "https://example.com/docs",
            "foo://bar",
            "ms-excel://ofe/open",
        ] {
            assert!(
                !KeyboardHandler::is_relative_name_input(input),
                "a URL with a scheme must not be `join`ed as a child name: {input}"
            );
            assert!(
                matches!(
                    crate::domain::virtual_path::VirtualPath::from_string(input),
                    crate::domain::virtual_path::VirtualPath::Physical(_)
                ),
                "must be a spelling that reaches the router's unsupported judgment still as `Physical`: {input}"
            );
        }

        // A pseudo root (`home://` / `cloud://` …) is also a URL with a scheme carried on
        // `Physical`, so it fell into the same hole — **although it is a supported place**, it was
        // `join`ed as an item name under the current location and could not be reached. When the
        // way of cutting is deferred to `url_scheme`, these reach the router's pseudo-root provider
        // and go to the side that actually opens.
        for input in [
            "home://",
            "cloud://",
            "drives://",
            "pinned://",
            "onedrive-root://",
        ] {
            assert!(
                !KeyboardHandler::is_relative_name_input(input),
                "a pseudo root must not be `join`ed as a child name: {input}"
            );
            assert!(
                crate::domain::virtual_path::is_pseudo_root_path(std::path::Path::new(input)),
                "must be a spelling that is treated as a pseudo root: {input}"
            );
        }

        // An absolute path. The side that is not `join`ed, as before. A drive letter with a double
        // slash (`C://Windows`) is not a URL because `url_scheme` excludes 1-character schemes, and
        // lines up here as an absolute path.
        for input in [r"C:\Users", r"\\srv\share", "C://Windows"] {
            assert!(
                !KeyboardHandler::is_relative_name_input(input),
                "an absolute path must not be `join`ed: {input}"
            );
        }

        // A server-only UNC (#1489). `is_relative()` returns true, but it is not the name of a
        // child of the current location but the server's share list itself. If `join`ed, it turns
        // into `C:\srv` or `srv` inside the current share.
        for input in [r"\\srv", r"\\srv\", "//srv"] {
            assert!(
                std::path::Path::new(input).is_relative(),
                "`\\\\HOST` is treated as relative by std (the reason the gate is needed): {input}"
            );
            assert!(
                !KeyboardHandler::is_relative_name_input(input),
                "a server-only UNC must not be `join`ed as a child name: {input}"
            );
            assert_eq!(
                crate::domain::virtual_path::VirtualPath::from_string(input).normalize(),
                crate::domain::virtual_path::VirtualPath::Physical(std::path::PathBuf::from(
                    r"\\srv"
                )),
                "the dialog's input resolution reaches the server's place: {input}"
            );
        }

        // A measurement of **what the URL rows above prevent**. `Path::is_relative()` says only "it
        // is neither a drive letter nor UNC" on Windows, so it returns **true** for a URL with a
        // scheme. If the gate of `url_scheme` is removed, this true value flows into `join` as is —
        // in other words, removing the gate makes the URL rows above fail.
        for input in ["https://www.dropbox.com/login", "foo://bar", "home://"] {
            assert!(
                std::path::Path::new(input).is_relative(),
                "`is_relative()` alone cannot tell a URL from a relative name (the reason the gate is needed): {input}"
            );
        }
    }

    /// In the go-to dialog, a **URL with whitespace before or after it** does not slip through the
    /// gate of #1892 (#1894).
    ///
    /// The order is measured as "normalization -> judgment", the same as production (`open_goto`).
    /// If `normalize_goto_input` did not trim whitespace, `url_scheme(" https://…")` would return
    /// `None`, and the absolute URL would be `join`ed as the name of a child of the current
    /// location — what it ends in is "Invalid file name", which does not mention the input having
    /// been a URL.
    #[test]
    fn a_url_padded_with_whitespace_is_not_a_relative_child_name() {
        let goto = |raw: &str| KeyboardHandler::normalize_goto_input(raw);

        // A URL is a URL however it is surrounded by spaces, tabs, or full-width spaces
        // (`str::trim` removes all of them).
        for raw in [
            " https://www.dropbox.com/login",
            "https://www.dropbox.com/login ",
            "  https://www.dropbox.com/login  ",
            "\thttps://www.dropbox.com/login\t",
            "　https://www.dropbox.com/login　",
        ] {
            let normalized = goto(raw);
            assert_eq!(
                normalized, "https://www.dropbox.com/login",
                "align the whole spelling so that no whitespace appears in the error text: {raw:?}"
            );
            assert!(
                !KeyboardHandler::is_relative_name_input(&normalized),
                "a URL with whitespace must not be `join`ed as a child name: {raw:?}"
            );
        }

        // A pseudo root also fell into the same hole — the side that could not be opened **although
        // it is a supported place**.
        for raw in [" home://", "home:// ", "　cloud://", "\tdrives://"] {
            let normalized = goto(raw);
            assert!(
                crate::domain::virtual_path::is_pseudo_root_path(std::path::Path::new(&normalized)),
                "must be aligned to a spelling treated as a pseudo root: {raw:?} -> {normalized:?}"
            );
            assert!(
                !KeyboardHandler::is_relative_name_input(&normalized),
                "a pseudo root must not be `join`ed as a child name: {raw:?}"
            );
        }

        // An absolute path was the same kind of hole. With whitespace at the start, `is_relative()`
        // returns true.
        for raw in [r"  C:\Users", r" \\srv\share"] {
            assert!(
                std::path::Path::new(raw).is_relative(),
                "an absolute path with whitespace makes `is_relative()` true (the reason for the hole): {raw:?}"
            );
            assert!(
                !KeyboardHandler::is_relative_name_input(&goto(raw)),
                "an absolute path with whitespace must not be `join`ed as a child name: {raw:?}"
            );
        }

        // Even after whitespace is trimmed, the `join` of a relative name remains (the original
        // purpose of this branch). Whitespace in the **middle** of a name is not trimmed.
        for raw in ["docs", "..", " my folder ", "sub/dir"] {
            assert!(
                KeyboardHandler::is_relative_name_input(&goto(raw)),
                "a relative name keeps being `join`ed from the current location: {raw:?}"
            );
        }
        assert_eq!(goto(" my folder "), "my folder");

        // The drive letter completion works regardless of the presence of whitespace (as before).
        assert_eq!(goto(" c "), "C:\\");
        assert_eq!(goto(" c: "), "C:\\");
    }

    /// The same input does not break in the address bar either (#1894).
    ///
    /// It **breaks differently** from the goto's "being `join`ed". With whitespace at the start,
    /// `scheme_prefix_end` cannot find the scheme and falls to `raw.trim_end_matches('/')` without
    /// going through the branch for schemes (which removes trailing `/` from the body only) —
    /// `" home://"` becomes `" home:"`, and the spelling itself is lost.
    #[test]
    fn address_bar_keeps_the_scheme_of_a_url_padded_with_whitespace() {
        // What production (`handle_return_key`) uses for resolving the place is the second of
        // `address_bar_inputs`.
        let located = |raw: &str| KeyboardHandler::address_bar_inputs(raw).1;

        assert_eq!(located(" home://"), "home://");
        assert_eq!(located("  cloud://  "), "cloud://");
        assert_eq!(located(" box://0:Box/"), "box://0:Box");
        assert_eq!(
            located(" https://www.dropbox.com/login "),
            "https://www.dropbox.com/login"
        );
        // Without trimming whitespace, it cannot enter the scheme branch, and even the trailing
        // `//` is removed (a measurement of the hole).
        assert_eq!(
            KeyboardHandler::normalize_address_input(" home://"),
            " home:",
            "how the untrimmed side breaks (if this line changes, review the expected values above too)"
        );

        // Whitespace is trimmed, but the hierarchy boundary `!/` of `archive://` is protected as
        // before.
        assert_eq!(
            located(" archive:///C:/work/src.zip!/ "),
            "archive:///C:/work/src.zip!/"
        );
    }

    /// Trimming whitespace is applied **after the immediate execution of an alias on a keystroke
    /// (#1538)**.
    ///
    /// What the judgment looks at is the first of `address_bar_inputs` = the **unformatted**
    /// normalization result. If trimming whitespace were added here, `np ` would enter the word
    /// form, and **the branch that starts an external process would widen depending on the presence
    /// of whitespace**.
    #[test]
    fn trimming_a_location_does_not_widen_the_alias_gate() {
        use crate::domain::config::{AppConfig, UserCommandConfig};
        use crate::presentation::command_registry::user_entries;

        let config = || AppConfig {
            user_commands: Some(vec![UserCommandConfig {
                name: Some("メモ".to_string()),
                alias: Some("np".to_string()),
                program: Some("notepad.exe".to_string()),
                ..Default::default()
            }]),
            ..Default::default()
        };
        // The value the gate looks at is the first of `address_bar_inputs`, the same as production
        // (`handle_return_key`).
        let typed = |raw: &str| {
            user_entries::address_input_command(&KeyboardHandler::address_bar_inputs(raw).0, config)
                .map(|e| e.alias)
        };

        assert_eq!(typed("np"), Some("np".to_string()));
        for raw in ["np ", " np", "  np  ", "\tnp", "　np"] {
            assert_eq!(
                typed(raw),
                None,
                "one with whitespace must be treated as a path, not a word (fails if the trimming is moved before the gate): {raw:?}"
            );
        }
        // The side resolved as a place (the second) trims whitespace and so enters the word form =
        // **only keeping the two separate** protects the gate. If they are merged into one, one of
        // these asserts fails.
        assert_eq!(
            user_entries::address_input_command(
                &KeyboardHandler::address_bar_inputs("  np  ").1,
                config,
            )
            .map(|e| e.alias),
            Some("np".to_string())
        );
    }

    /// In any Omnibar mode, `Esc` folds that mode, returns to the breadcrumb, and is consumed
    /// (`Some(LRESULT(0))`) — it does not proceed to the exit confirmation (#2225).
    ///
    /// The correspondence table is in one place, `OmnibarController::fold_current_mode`, and what
    /// this guards is **that `Esc` goes through that table**. If it is turned back into lining up
    /// an `if` per mode on the `Esc` side and one is dropped (the kind that dropped `Tabs` in
    /// #1392), the row for that origin turns red. What catches the **addition** of a mode is not
    /// this array but the exhaustive `match` of the loop below (it does not compile without writing
    /// the new arm). The Breadcrumb origin is the side that proceeds to posting the exit
    /// confirmation, so it is not put in the table.
    #[test]
    fn escape_folds_the_current_omnibar_mode_without_asking_to_exit() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::presentation::windows::window_state::OmnibarController;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::{MockAddressBar, MockListView};
        use windows::Win32::Foundation::{HWND, LRESULT};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

        let modes = [
            OmnibarMode::Edit,
            OmnibarMode::Filter,
            OmnibarMode::TreeFilter,
            OmnibarMode::Command,
            OmnibarMode::Search,
            OmnibarMode::Mark,
            OmnibarMode::Tabs,
            OmnibarMode::Go,
        ];
        let mut failures = Vec::new();
        for from in modes {
            let mut state = create_test_state();
            state.ui.ui_components.address_bar = Some(Box::new(MockAddressBar::new()));
            state.ui.pane_manager.panes[0].active_tab_mut().list_view =
                Some(Box::new(MockListView::new()));
            let window = HWND::default();
            match from {
                OmnibarMode::Edit => OmnibarController::activate_edit(&mut state, window),
                OmnibarMode::Filter => OmnibarController::activate(&mut state, window),
                OmnibarMode::TreeFilter => {
                    OmnibarController::activate_tree_filter(&mut state, window)
                }
                OmnibarMode::Command => OmnibarController::activate_command(&mut state, window),
                OmnibarMode::Search => OmnibarController::activate_search(&mut state, window),
                OmnibarMode::Mark => OmnibarController::activate_mark(&mut state, window),
                OmnibarMode::Tabs => OmnibarController::activate_tabs(&mut state, window),
                OmnibarMode::Go => OmnibarController::activate_go(&mut state, window),
                OmnibarMode::Breadcrumb => unreachable!("not put in the table"),
            }
            assert_eq!(
                state.ui.ui_components.omnibar_mode, from,
                "premise: entered {from:?}"
            );

            let consumed =
                KeyboardHandler::handle_navigation(&mut state, window, VK_ESCAPE.0, false);

            let mode = state.ui.ui_components.omnibar_mode;
            if consumed != Some(LRESULT(0)) || mode != OmnibarMode::Breadcrumb {
                failures.push(format!("{from:?}: consumed={consumed:?} mode={mode:?}"));
            }
        }
        assert!(failures.is_empty(), "Esc missed:\n{}", failures.join("\n"));
    }

    /// Held filter (#1347): an `Esc` that does not go through a mode (the list has the focus)
    /// releases the hold and is consumed. This checks that the hold is released by an Esc when
    /// `fold_current_mode` has nothing to fold (Breadcrumb) — if reverted to an implementation that
    /// does not call `release_held_filter`, `held_filter` remains and this fails. The posting of
    /// the exit confirmation also returns `Some(LRESULT(0))`, so the return value alone cannot tell
    /// that "it does not proceed to the exit confirmation" (the assert on the return value stops at
    /// confirming it was consumed).
    #[test]
    fn escape_releases_a_held_filter_without_asking_to_exit() {
        use crate::presentation::components::omnibar::OmnibarMode;
        use crate::presentation::components::specs::AddressBarOperation;
        use crate::presentation::windows::window_state::OmnibarController;
        use crate::presentation::windows::window_state::pane_test_support::create_test_state;
        use crate::tests::mocks::{MockAddressBar, MockListView};
        use windows::Win32::Foundation::{HWND, LRESULT};
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

        let mut state = create_test_state();
        let address_bar = MockAddressBar::new();
        state.ui.ui_components.address_bar = Some(Box::new(address_bar.clone()));
        state.ui.pane_manager.panes[0].active_tab_mut().list_view =
            Some(Box::new(MockListView::new()));
        let window = HWND::default();
        OmnibarController::activate(&mut state, window);
        // Type the matching word "a", then hold it and fold the mode to the breadcrumb (the
        // equivalent of Shift+Enter).
        address_bar.set_path("a");
        OmnibarController::on_query_changed(&mut state);
        OmnibarController::hold_current_query(&mut state, window);
        assert_eq!(state.ui.ui_components.omnibar_mode, OmnibarMode::Breadcrumb);
        assert_eq!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .as_deref(),
            Some("a"),
            "premise: it is held"
        );

        let consumed = KeyboardHandler::handle_navigation(&mut state, window, VK_ESCAPE.0, false);

        assert_eq!(
            consumed,
            Some(LRESULT(0)),
            "must be consumed in the hold-release branch and not proceed to posting the exit confirmation"
        );
        assert!(
            state.ui.pane_manager.panes[0]
                .active_tab()
                .held_filter
                .is_none(),
            "the hold is released"
        );
    }

    /// An Enter that does not change the characters returns to the noted location (#2420). If the
    /// display name `デスクトップ` were passed through `from_string`, it would become a relative
    /// physical path and end in "Path not found". Fails if the judgment of `address_input_target`
    /// goes back to a direct `from_string`. The wiring on the `handle_return_key` side (the call,
    /// and how `raw_path` and `path_str` are handed over) depends on `GetFocus` and so is not
    /// checked here; real-machine verification covers it.
    #[test]
    fn address_input_target_uses_origin_when_text_is_unchanged() {
        let shell = VirtualPath::from_string("shell:Desktop");
        let origin = ("デスクトップ".to_string(), shell.clone());

        let got =
            KeyboardHandler::address_input_target("デスクトップ", Some(&origin), "デスクトップ");

        assert_eq!(got, shell);
    }

    /// If even one character was edited, it is interpreted by `from_string` as a typed input (it is
    /// not dragged along by the note). The same when there is no origin. If the note were used
    /// unconditionally, one could not move to a retyped `C:\Windows`.
    #[test]
    fn address_input_target_parses_edited_text() {
        let origin = (
            "デスクトップ".to_string(),
            VirtualPath::from_string("shell:Desktop"),
        );

        for raw in ["デスクトップ2", r"C:\Windows"] {
            assert_eq!(
                KeyboardHandler::address_input_target(raw, Some(&origin), raw),
                VirtualPath::from_string(raw),
                "{raw}"
            );
        }
        assert_eq!(
            KeyboardHandler::address_input_target(r"C:\Windows", None, r"C:\Windows"),
            VirtualPath::from_string(r"C:\Windows")
        );
    }

    /// The unchanged judgment (also used for the exclusion from the alias judgment) is only an
    /// exact match with the note, and false if there is no note. Fails if the condition that
    /// excludes an unchanged Enter from alias start is loosened (prefix match, ignoring whitespace)
    /// or inverted.
    #[test]
    fn unchanged_address_text_is_an_exact_match_with_the_origin() {
        let origin = ("hr".to_string(), VirtualPath::from_string("shell:Desktop"));

        assert!(KeyboardHandler::is_unchanged_address_text(
            "hr",
            Some(&origin)
        ));
        for raw in ["hr2", "h", " hr", "HR"] {
            assert!(
                !KeyboardHandler::is_unchanged_address_text(raw, Some(&origin)),
                "{raw:?}"
            );
        }
        assert!(!KeyboardHandler::is_unchanged_address_text("hr", None));
    }

    /// The supplier of folder aliases (#1461). Just one registration (`proj` -> `C:\p`) and the
    /// home.
    struct AliasFake;

    impl crate::application::location_alias::AliasSources for AliasFake {
        fn registered(&self) -> Vec<crate::domain::config::RegisteredFolder> {
            let mut folder = crate::domain::config::RegisteredFolder::new(r"C:\p".to_string());
            folder.alias = Some("proj".to_string());
            vec![folder]
        }
        fn builtin(
            &self,
            folder: crate::application::location_alias::BuiltinFolder,
        ) -> Option<String> {
            (folder == crate::application::location_alias::BuiltinFolder::Home)
                .then(|| r"C:\Users\u".to_string())
        }
        fn volumes(&self) -> Vec<crate::application::location_alias::Volume> {
            Vec::new()
        }
    }

    /// The address field passes the **side resolved as a place** (the second of
    /// `address_bar_inputs`) to the expansion. This is after whitespace and the trailing `/` are
    /// removed, so `" /proj/ "` also reaches the registered destination.
    #[test]
    fn address_bar_expands_folder_alias_after_normalizing() {
        let expanded = |raw: &str| {
            KeyboardHandler::expand_location_alias(
                &KeyboardHandler::address_bar_inputs(raw).1,
                &AliasFake,
            )
            .unwrap()
        };
        assert_eq!(expanded("/proj"), r"C:\p");
        assert_eq!(expanded(" /proj/ "), r"C:\p");
        assert_eq!(expanded("/PROJ/sub"), r"C:\p\sub");
        assert_eq!(expanded(r"~\Documents"), r"C:\Users\u\Documents");
        // If it is not an alias, the input stays as it is (it falls to the conventional
        // interpretation). UNC does not become a candidate.
        assert_eq!(expanded("/nope"), "/nope");
        assert_eq!(expanded("//srv/share"), "//srv/share");
        assert_eq!(expanded(r"\\srv\share"), r"\\srv\share");
        assert_eq!(expanded("c"), "C:\\");
    }

    /// In the go-to dialog, the expanded result becomes an absolute place and does not fall to the
    /// `join` of a relative name. A non-matching `/foo` stays treated as relative as before (=
    /// relative to the root of the current drive).
    #[test]
    fn goto_expanded_alias_is_not_joined_as_a_child_name() {
        let goto = |raw: &str| {
            KeyboardHandler::expand_location_alias(
                &KeyboardHandler::normalize_goto_input(raw),
                &AliasFake,
            )
            .unwrap()
        };
        let target = goto(r" /proj\sub ");
        assert_eq!(target, r"C:\p\sub");
        assert!(!KeyboardHandler::is_relative_name_input(&target));
        let target = goto("~");
        assert!(!KeyboardHandler::is_relative_name_input(&target));

        let untouched = goto("/foo");
        assert_eq!(untouched, "/foo");
        assert!(KeyboardHandler::is_relative_name_input(&untouched));
    }
}
