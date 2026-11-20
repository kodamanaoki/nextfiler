use crate::domain::auth::ServiceType;
use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
use crate::presentation::windows::window_state::StatusUiController;
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, EnableMenuItem, GWLP_USERDATA,
    GetMenuState, GetWindowLongPtrW, MENU_ITEM_FLAGS, MF_BYCOMMAND, MF_DISABLED, MF_ENABLED,
    MF_GRAYED, MF_STRING, ModifyMenuW, PostQuitMessage, SetWindowLongPtrW, WA_ACTIVE,
    WA_CLICKACTIVE, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_CREATE, WM_DESTROY, WM_DEVICECHANGE,
    WM_ENABLE, WM_ENDSESSION, WM_INITMENUPOPUP, WM_NCCREATE, WM_NCDESTROY, WM_QUERYENDSESSION,
    WM_SHOWWINDOW, WM_SYSCOMMAND,
};

/// # Safety
///
/// This function is unsafe because it handles Win32 messages and performs raw pointer operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    use crate::presentation::components::menu::{
        IDM_NET_BOX_LOGIN, IDM_NET_BOX_LOGOUT, IDM_NET_DROPBOX_LOGIN, IDM_NET_DROPBOX_LOGOUT,
        IDM_NET_GD_LOGIN, IDM_NET_GD_LOGOUT, IDM_NET_M365_LOGIN, IDM_NET_M365_LOGOUT,
        IDM_NET_ODP_LOGIN, IDM_NET_ODP_LOGOUT, IDM_NET_PCLOUD_LOGIN, IDM_NET_PCLOUD_LOGOUT,
        IDM_TOGGLE_REGISTERED_FOLDER,
    };
    use windows::Win32::UI::WindowsAndMessaging::HMENU;

    match msg {
        WM_NCCREATE => {
            let createstruct = lparam.0 as *const CREATESTRUCTW;
            if !createstruct.is_null() {
                let state = unsafe { (*createstruct).lpCreateParams as *mut WindowState };
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
                // Add it to the ledger (#798). `WM_ACTIVATE` can arrive first, inside
                // `CreateWindowExW`, so register on the first message so that `touch` does not
                // find nothing.
                crate::presentation::windows::window_registry::register(hwnd);
            }
            None // Continue processing
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) as u32;
            // Release the wait for the 2nd key of a two-stroke sequence (#1351) when the window is
            // left. Keys typed in another window do not reach this one, so there is no real harm,
            // but if "waiting" is still showing when the user comes back, it is unclear what the
            // next keystroke will do.
            if active == WA_INACTIVE && !state_ptr.is_null() {
                crate::presentation::windows::window_state::KeyPrefixController::cancel(unsafe {
                    &*state_ptr
                });
            }
            if active == WA_ACTIVE || active == WA_CLICKACTIVE {
                // The IPC target is "the window that was active last" (#798).
                crate::presentation::windows::window_registry::touch(hwnd);
                if !state_ptr.is_null() {
                    unsafe { LayoutController::restore_active_pane_focus(&*state_ptr) };
                    // Pick up what the folder bar (#1431) missed. Even if the settings dialog is
                    // canceled, the change to the bookmarks stays in memory and no
                    // notification is sent. This is posted rather than synced here because the
                    // `WM_ACTIVATE` right after a modal closes arrives while the handler that
                    // opened that modal still holds `&mut WindowState`. The check is only a
                    // generation comparison.
                    crate::presentation::windows::main_window::app_message::post_app_message(
                        hwnd,
                        crate::presentation::windows::main_window::app_message::AppMessage::RegisteredFoldersChanged,
                    );
                }
            }
            Some(LRESULT(0))
        }
        WM_INITMENUPOPUP => {
            let hmenu = HMENU(wparam.0 as *mut _);
            if !state_ptr.is_null() {
                let state = unsafe { &*state_ptr };
                // Microsoft 365 (SharePoint + OneDrive for Business integration)
                if let Some(auth) = state.services.auth_services.get(ServiceType::SharePoint) {
                    let is_auth = auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });

                    let login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_M365_LOGIN as u32, MF_BYCOMMAND) };
                    let logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_M365_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_auth {
                        if login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-microsoft365-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_M365_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_M365_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-microsoft365-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_M365_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_M365_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // OneDrive Personal
                if let Some(odp_auth) = state
                    .services
                    .auth_services
                    .get(ServiceType::OneDrivePersonal)
                {
                    let is_odp_auth = odp_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let odp_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_ODP_LOGIN as u32, MF_BYCOMMAND) };
                    let odp_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_ODP_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_odp_auth {
                        if odp_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-onedrive-personal-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_ODP_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_ODP_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if odp_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-onedrive-personal-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_ODP_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_ODP_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // Google Drive
                if let Some(gd_auth) = state.services.auth_services.get(ServiceType::GoogleDrive) {
                    let is_gd_auth = gd_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let gd_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_GD_LOGIN as u32, MF_BYCOMMAND) };
                    let gd_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_GD_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_gd_auth {
                        if gd_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-google-drive-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_GD_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_GD_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if gd_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-google-drive-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_GD_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_GD_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // Dropbox
                if let Some(dropbox_auth) = state.services.auth_services.get(ServiceType::Dropbox) {
                    let is_dropbox_auth = dropbox_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let dropbox_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_DROPBOX_LOGIN as u32, MF_BYCOMMAND) };
                    let dropbox_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_DROPBOX_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_dropbox_auth {
                        if dropbox_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-dropbox-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_DROPBOX_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_DROPBOX_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if dropbox_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-dropbox-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_DROPBOX_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_DROPBOX_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // Box
                if let Some(box_auth) = state.services.auth_services.get(ServiceType::Box) {
                    let is_box_auth = box_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let box_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_BOX_LOGIN as u32, MF_BYCOMMAND) };
                    let box_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_BOX_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_box_auth {
                        if box_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-box-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_BOX_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_BOX_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if box_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-box-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_BOX_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_BOX_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // pCloud
                if let Some(pcloud_auth) = state.services.auth_services.get(ServiceType::PCloud) {
                    let is_pcloud_auth = pcloud_auth.is_authenticated().unwrap_or_else(|e| {
                        log::error!("is_authenticated failed: {e}");
                        false
                    });
                    let pcloud_login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_PCLOUD_LOGIN as u32, MF_BYCOMMAND) };
                    let pcloud_logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_PCLOUD_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_pcloud_auth {
                        if pcloud_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-pcloud-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_PCLOUD_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_PCLOUD_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if pcloud_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-pcloud-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_PCLOUD_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_PCLOUD_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // Update the text and enabled state of the bookmark toggle items
                let toggle_state = unsafe {
                    GetMenuState(hmenu, IDM_TOGGLE_REGISTERED_FOLDER as u32, MF_BYCOMMAND)
                };
                if toggle_state != 0xFFFFFFFF {
                    let active_idx = state.ui.pane_manager.active_pane_index();
                    let current_path = state.ui.pane_manager.panes[active_idx].get_current_path();
                    if current_path.is_shell() {
                        unsafe {
                            let _ = EnableMenuItem(
                                hmenu,
                                IDM_TOGGLE_REGISTERED_FOLDER as u32,
                                MENU_ITEM_FLAGS(MF_BYCOMMAND.0 | MF_GRAYED.0 | MF_DISABLED.0),
                            );
                        }
                    } else {
                        unsafe {
                            let _ = EnableMenuItem(
                                hmenu,
                                IDM_TOGGLE_REGISTERED_FOLDER as u32,
                                MENU_ITEM_FLAGS(MF_BYCOMMAND.0 | MF_ENABLED.0),
                            );
                        }
                        let path_str = current_path.to_canonical_url();
                        let already_registered = state
                            .services
                            .registered_folder_manager
                            .get()
                            .iter()
                            .any(|f| f.path == path_str);
                        let text = if already_registered {
                            crate::fl!("menu-unregister-folder")
                        } else {
                            crate::fl!("menu-register-folder")
                        };
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_TOGGLE_REGISTERED_FOLDER as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_TOGGLE_REGISTERED_FOLDER,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // Reflect the context-dependent enabled/disabled state of commands in the menu bar
                // as well (#876). It is decided with the same `CommandContext` and the same
                // registry as the toolbar, and only the context-dependent commands contained in
                // the opened submenu (Copy / Move / Delete / Rename / Select All / New Folder) are
                // grayed out (`EnableMenuItem` on an id that is not in that submenu is a no-op).
                let ctx = StatusUiController::menu_command_context(state);
                crate::presentation::command_registry::apply_menu_enable(hmenu, &ctx);
                // Reflect the current state of the toggle items (Folder Tree / Grid View / Show
                // Hidden Files / Preview Pane) in their check marks (#1266). The state changes per
                // pane, tab, and folder, so the marks are reapplied from the same `CommandContext`
                // at this moment when the menu opens, not at execution time (`CheckMenuItem` on an
                // id that is not in that submenu is a no-op).
                crate::presentation::command_registry::apply_menu_check(hmenu, &ctx);
            }
            Some(LRESULT(0))
        }
        WM_CREATE => {
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                // Fix the target to which background threads post an `AppMessage` (#1192). It is
                // placed before initialization because the enumeration for the initial display and
                // the status bar update already pass through here.
                state.ui.main_window = Some(hwnd);
                // The target that receives the completion of the migemo dictionary load (#864). The
                // load has already started running at `WindowState::new`, where there is no target
                // yet.
                state.ui.migemo.set_notify_target(hwnd);

                // Detect DPI as early as possible (at window creation)
                let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
                if dpi > 0 {
                    state.ui.theme_state.update_dpi(dpi);
                }

                if let Err(e) = unsafe { MainWindowInitializer::initialize(hwnd, state) } {
                    log::error!("Initialization failed: {:?}", e);
                    return Some(LRESULT(-1));
                }
                // Unlike volumes, plugging and unplugging of WPD (MTP/PTP) devices is not delivered
                // automatically, so register per window (#2758). The children of the tree's
                // "Devices" (the origin of the diff) have already been built by the initialization
                // above.
                crate::presentation::windows::window_state::WpdDeviceController::register(
                    state, hwnd,
                );

                // Restore the preview / details pane (#796): if it was ON in the config, create the
                // host, lay out again, and feed the first content from the current selection.
                crate::presentation::windows::window_state::PreviewController::restore_after_init(
                    state, hwnd,
                );

                // The background token refresh timer, for every service and whether or not it is
                // signed in (#3142). A sign-in, a sign-out and a session restored at startup
                // change the shared authentication services, not a window, so the timer is not
                // tied to any of them: each tick refreshes whatever session is held. Every window
                // sets it, and only the primary acts on it (#798), so closing the primary hands
                // the refresh to the next window without setting anything.
                {
                    let interval = crate::presentation::constants::time::TOKEN_REFRESH_INTERVAL
                        .as_millis() as u32;
                    let _ = unsafe {
                        windows::Win32::UI::WindowsAndMessaging::SetTimer(
                            Some(hwnd),
                            crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                            interval,
                            None,
                        )
                    };
                    log::info!("Token refresh timer started at window creation");
                }

                // Initial determination of removable drives (#1495). It is checked in the
                // background (multiple requests are folded into one).
                crate::presentation::windows::window_state::EjectController::refresh_ejectable_async();

                // Always start the existence check timer (#552) for the displayed local folders.
                // An external deletion of a level above the parent cannot be detected by the
                // watcher (#536/#552 parent_watcher), so every second the existence of the folder
                // in every pane is checked, and if it is gone the pane falls back to the nearest
                // ancestor.
                let _ = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::SetTimer(
                        Some(hwnd),
                        crate::presentation::constants::timer::FOLDER_EXISTENCE_TIMER_ID,
                        1000,
                        None,
                    )
                };
            }
            Some(LRESULT(0))
        }
        // The merge point of the close entry points (#1441). The × button, Alt+F4, the post of
        // `IDM_FILE_EXIT`, and the exit confirmation on Esc all come here. If tray storage is
        // enabled and exit has not been requested, the window is hidden instead of destroyed (it
        // stays in the ledger, and it is brought back by `resident::activate` /
        // `bring_to_front`).
        WM_CLOSE => {
            use crate::presentation::windows::resident::CloseDisposition;
            use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
            match CloseDisposition::current() {
                CloseDisposition::Hide => unsafe { hide_to_tray(hwnd, state_ptr) },
                CloseDisposition::Destroy => {
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
            }
            Some(LRESULT(0))
        }
        // Minimizing is also an entry point to tray storage (#1441). If storage is enabled, hide
        // instead of minimizing. Otherwise leave it to `DefWindowProc` (the same goes for system
        // commands other than `SC_MINIMIZE`).
        WM_SYSCOMMAND => {
            use crate::presentation::windows::resident::CloseDisposition;
            use windows::Win32::UI::WindowsAndMessaging::SC_MINIMIZE;
            // The low 4 bits are used internally by the system (e.g. the route from Alt+Space), so
            // drop them before comparing.
            if (wparam.0 & 0xFFF0) as u32 == SC_MINIMIZE
                && CloseDisposition::current() == CloseDisposition::Hide
            {
                unsafe { hide_to_tray(hwnd, state_ptr) };
                Some(LRESULT(0))
            } else {
                None
            }
        }
        // The main window came back to being shown (#2200). Toasts raised between tray storage
        // (`hide_to_tray`) and the hidden `--tray` launch (#2191) are held back by
        // `ToastManager`, so flush them here. The restoring side is the two places
        // `resident::bring_to_front` and `show_hidden_windows`, but whichever of `ShowWindow` /
        // `SetWindowPlacement` / `SWP_SHOWWINDOW` restores it, it merges into this message.
        // `wParam == 0` is the hiding side (`SW_HIDE`), so nothing is done. The reason this
        // **posts** without touching `state_ptr` is that (1) outside this synchronous send, the
        // IPC arm holds `&mut WindowState` (see the doc of `AppMessage::ToastsFlushRequested`),
        // and (2) this message arrives **just before** the window is shown, so checking
        // `IsWindowVisible` here would still return false.
        // It is passed on to `DefWindowProc` (`None`). Restoring from minimized does not change
        // `WS_VISIBLE` and does not come here, so `WM_SIZE` in `layout.rs` makes the same post
        // (#2206).
        //
        // The floating preview (#1443) is also aligned with the main window's visibility here. An
        // owned window does not follow the owner's `SW_HIDE` (tray storage), so the hiding side
        // hides synchronously, and the showing side posts for the same reason as the toast (on a
        // `--tray` launch or a restore at startup, the separate window is opened here, where the
        // main window is shown for the first time. At `WM_CREATE` the main window's placement is
        // not yet restored, so the centering would be off).
        WM_SHOWWINDOW => {
            use crate::presentation::windows::main_window::app_message::{
                AppMessage, PreviewWindowEvent, post_app_message,
            };
            if wparam.0 != 0 {
                post_app_message(hwnd, AppMessage::ToastsFlushRequested);
                post_app_message(
                    hwnd,
                    AppMessage::PreviewWindow(PreviewWindowEvent::OwnerShown),
                );
            } else if lparam.0 == 0 {
                // `lparam` being 0 means it comes from a `ShowWindow` call (not the
                // `SW_PARENTCLOSING` family, such as the parent being minimized).
                crate::presentation::components::preview_window::hide_for_owner(hwnd);
            }
            None
        }
        // While a modal is up (`EnableWindow(main window, FALSE)`), keep the floating preview
        // (#1443) from receiving input too. An owned window does not follow the owner being
        // disabled. `WindowState` is not touched (the modal is in the middle of opening or
        // closing, and the borrow is held outside).
        WM_ENABLE => {
            crate::presentation::components::preview_window::follow_owner_enabled(
                hwnd,
                wparam.0 != 0,
            );
            None
        }
        WM_DESTROY => {
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(hwnd),
                    crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
                )
            };
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(hwnd),
                    crate::presentation::constants::timer::FOLDER_EXISTENCE_TIMER_ID,
                )
            };
            unsafe { handle_wm_destroy(hwnd, state_ptr) };
            Some(LRESULT(0))
        }
        WM_NCDESTROY => {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            Some(LRESULT(0))
        }
        WM_QUERYENDSESSION => Some(LRESULT(1)),
        // Session end (sign-out / shutdown / restart, and CLOSEAPP from Restart Manager). After
        // this the system ends the process, so `WM_DESTROY` does not come, and unless the state
        // is saved here the last window state is lost (#2194). `wParam == 0` is a cancel, so
        // nothing is done. `lParam` (`ENDSESSION_CLOSEAPP` / `CRITICAL` / `LOGOFF`) is not
        // distinguished — whatever the reason, the destroy route is not taken. The save batch
        // runs only when the ledger's primary (the oldest surviving window) receives it (see
        // the doc of `save_all_for_end_session`).
        WM_ENDSESSION => {
            if wparam.0 != 0 && crate::presentation::windows::window_registry::is_primary(hwnd) {
                unsafe { save_all_for_end_session() };
            }
            Some(LRESULT(0))
        }
        WM_DEVICECHANGE => {
            let event = wparam.0 as u32;
            if (event == DBT_DEVICEARRIVAL || event == DBT_DEVICEREMOVECOMPLETE)
                && !state_ptr.is_null()
            {
                let state = unsafe { &mut *state_ptr };
                // A WPD interface notification (#2758, delivered only to the registered window) is
                // applied to the set of devices. The drive resync runs regardless of the kind, as
                // before (idempotent; see the doc of `refresh_drive_views`).
                // SAFETY: for arrival and removal-complete, lparam is a structure that begins with
                // `DEV_BROADCAST_HDR`.
                if unsafe {
                    crate::presentation::windows::window_state::wpd_device_controller::is_wpd_interface_event(lparam)
                } {
                    crate::presentation::windows::window_state::WpdDeviceController::refresh(
                        state, hwnd,
                    );
                }
                refresh_drive_views(state, hwnd);
                Some(LRESULT(1))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Resyncs the tree's "Drives" section, the drive bar, and Home with drives being added or
/// removed.
///
/// Connecting / removing a drive (volume) is broadcast automatically to top-level windows
/// (`RegisterDeviceNotification` is not needed), so this is called on the arrival / removal
/// complete of `WM_DEVICECHANGE` (#661). The same notification also comes from the OS when
/// `subst` (#1414) is set up or removed, but it can be coalesced and not delivered during
/// consecutive operations, so after the app's own operation this is called directly via
/// `AppMessage::DrivesChanged`. The drive letter in lparam is not interpreted, and the diff is
/// taken against `list_drives()` as the truth, so it is idempotent and robust (calling it any
/// number of times, or having the notification and the own resync overlap, does no harm).
pub(crate) fn refresh_drive_views(state: &mut WindowState, hwnd: HWND) {
    use crate::presentation::windows::window_state::TreeController;
    // Removal (#1495): take drives that disappeared out of "being removed" and re-check the
    // removability cache in the background. `list_drives` only reads the logical-drive bitmask
    // (it does not block). The I/O for the determination runs only on a background thread.
    if let Ok(drives) = crate::infrastructure::local_filesystem::query::list_drives() {
        crate::application::removable_drives::retain_ejecting_present(
            drives.iter().filter_map(|d| d.chars().next()),
        );
    }
    crate::presentation::windows::window_state::EjectController::refresh_ejectable_async();
    TreeController::refresh_drives_section(state, hwnd);
    StatusUiController::refresh_drive_bar_items(state);
    // The drive cards of Home (#681) are also rebuilt from the same truth (`list_drives()`).
    // Without this call, plugging and unplugging a USB drive while `home://` stays open leaves
    // the cards stale until the user leaves and comes back.
    crate::presentation::windows::window_state::HomeController::request_reload(state, hwnd);
}

/// Saves the config for every window in the ledger at session end (#2194).
///
/// `WM_ENDSESSION` reaches each window in the ledger, but if only the window that received it
/// writes, the default (`[window]`) is decided by the order in which the OS delivers it. So all
/// windows are written in the order of [`end_session_save_order`] (the window that was active
/// last comes at the end). However, running it per window would make N² `load` + `save` calls
/// for N windows (each batch rewrites `[window]`, so the skip-when-unchanged does not help, and
/// it eats into the response time to the end notification — PR review P2), so the batch runs
/// **only once, when the ledger's primary receives it**. The representative is the primary
/// (the oldest surviving window) because with `most_recent`, a `WM_ACTIVATE` between deliveries
/// can move the representative, and it could end with no window seeing itself as the
/// representative (the primary changes only on `unregister`). It is not a per-process "saved"
/// flag because the process survives when Restart Manager (without force) sends
/// `WM_ENDSESSION`, and raising a flag would leave nothing saved at the next real shutdown.
///
/// [`end_session_save_order`]: crate::presentation::windows::window_registry::end_session_save_order
///
/// # Safety
///
/// Call from the UI thread. The `GWLP_USERDATA` of each window in the ledger must be a
/// `WindowState` or 0.
unsafe fn save_all_for_end_session() {
    for hwnd in crate::presentation::windows::window_registry::end_session_save_order() {
        let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;
        if state_ptr.is_null() {
            continue;
        }
        let state = unsafe { &*state_ptr };
        if state.services.config_repository.is_some() {
            LayoutController::save_config(state, Some(hwnd));
        }
    }
}

/// Stores the main window in the tray (#1441). The three routes `WM_CLOSE`, `SC_MINIMIZE`, and
/// the hotkey round trip (`AppMessage::HideToTrayRequested`, #2192) pass through here. This is
/// the only place that applies `SW_HIDE` to the main window.
///
/// For the user this is the moment of "closing", so as on the destroy route (`WM_DESTROY`), the
/// config is saved **before hiding**. `WM_DESTROY` does not come even if the system shuts down
/// while the window is stored (`WM_ENDSESSION` now saves as well (#2194), but that is the state
/// at exit; keeping the placement and tab strip at the moment × / minimize was pressed as the
/// "closed" state is done here).
///
/// # Safety
///
/// `state_ptr` must be the `GWLP_USERDATA` of `hwnd` or null. Call from the UI thread.
pub(super) unsafe fn hide_to_tray(hwnd: HWND, state_ptr: *mut WindowState) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindow};
    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };
        if state.services.config_repository.is_some() {
            LayoutController::save_config(state, Some(hwnd));
        }
    }
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
}

/// # Safety
///
/// This function is unsafe because it dereferences the window state pointer and cleans up raw pointers.
unsafe fn handle_wm_destroy(window: HWND, state_ptr: *mut WindowState) {
    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };

        if let Some(_config_repo) = &state.services.config_repository {
            LayoutController::save_config(state, Some(window));
        }
        crate::presentation::windows::window_state::WpdDeviceController::unregister(state);

        // Materialize the clipboard data that this app put there, and then discard the state
        // (#872). `OleSetClipboard` leaves only a reference, so without a flush, pasting becomes
        // impossible once NextFiler is closed after a copy / cut. The ownership check is on the
        // `flush_if_owned` side (so data from other apps is not caught up). This is done here
        // because it is the last point where `WindowState` (needed for the ownership check) is
        // alive, and it is before `OleUninitialize` (after the message loop ends).
        crate::presentation::itemviews::clipboard::flush_if_owned(&state.ui.clipboard);

        let _ = unsafe { Box::from_raw(state_ptr) };
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
    }
    // The process ends only when the last window is destroyed (#798). If other windows remain,
    // the message loop keeps running as is. Even for a window not in the ledger (one that
    // failed without passing `WM_NCCREATE`), it ends when the remaining count is 0 — so that a
    // launch where the first window was never built does not keep running.
    if crate::presentation::windows::window_registry::unregister(window) == 0 {
        unsafe { PostQuitMessage(0) };
    }
    // Remove it from the completion-action ledger (#1460). If the remaining windows have
    // settled, post a re-check (it is after removal from the ledger, so this window is not
    // chosen as the target).
    crate::presentation::windows::finish_action::forget_window(window);
}
