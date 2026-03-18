use crate::presentation::windows::main_window_initializer::MainWindowInitializer;
use crate::presentation::windows::window_state::{
    WindowState, layout_controller::LayoutController,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, GWLP_USERDATA, GetMenuState, MF_BYCOMMAND, MF_STRING, ModifyMenuW,
    PostQuitMessage, SetWindowLongPtrW, WA_ACTIVE, WA_CLICKACTIVE, WM_ACTIVATE, WM_CLOSE,
    WM_CREATE, WM_DESTROY, WM_ENDSESSION, WM_INITMENUPOPUP, WM_NCCREATE, WM_NCDESTROY,
    WM_QUERYENDSESSION,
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
        IDM_NET_ODB_LOGIN, IDM_NET_ODB_LOGOUT, IDM_NET_ODP_LOGIN, IDM_NET_ODP_LOGOUT,
        IDM_NET_SP_LOGIN, IDM_NET_SP_LOGOUT,
    };
    use windows::Win32::UI::WindowsAndMessaging::HMENU;

    match msg {
        WM_NCCREATE => {
            let createstruct = lparam.0 as *const CREATESTRUCTW;
            if !createstruct.is_null() {
                let state = unsafe { (*createstruct).lpCreateParams as *mut WindowState };
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
            }
            None // Continue processing
        }
        WM_ACTIVATE => {
            let active = (wparam.0 & 0xFFFF) as u32;
            if (active == WA_ACTIVE || active == WA_CLICKACTIVE) && !state_ptr.is_null() {
                unsafe { LayoutController::restore_active_pane_focus(&*state_ptr) };
            }
            Some(LRESULT(0))
        }
        WM_INITMENUPOPUP => {
            let hmenu = HMENU(wparam.0 as *mut _);
            if !state_ptr.is_null() {
                let state = unsafe { &*state_ptr };
                if let Some(auth) = &state.services.auth_service {
                    let is_auth = auth.is_authenticated();

                    // Check which item exists
                    let login_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_SP_LOGIN as u32, MF_BYCOMMAND) };
                    let logout_state =
                        unsafe { GetMenuState(hmenu, IDM_NET_SP_LOGOUT as u32, MF_BYCOMMAND) };

                    if is_auth {
                        // Already logged in: we want Logout (152)
                        // If Login (151) is present, swap it to Logout (152)
                        if login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-sharepoint-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_SP_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_SP_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else {
                        // Not logged in: we want Login (151)
                        // If Logout (152) is present, swap it to Login (151)
                        if logout_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-sharepoint-login");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_SP_LOGOUT as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_SP_LOGIN,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    }
                }

                // OneDrive for Business
                if let Some(odb_auth) = &state.services.onedrive_business_auth_service {
                    let is_odb_auth = odb_auth.is_authenticated();
                    let odb_login_state = unsafe {
                        GetMenuState(hmenu, IDM_NET_ODB_LOGIN as u32, MF_BYCOMMAND)
                    };
                    let odb_logout_state = unsafe {
                        GetMenuState(hmenu, IDM_NET_ODB_LOGOUT as u32, MF_BYCOMMAND)
                    };

                    if is_odb_auth {
                        if odb_login_state != 0xFFFFFFFF {
                            let text = crate::fl!("menu-onedrive-business-logout");
                            let wide_text: Vec<u16> =
                                text.encode_utf16().chain(std::iter::once(0)).collect();
                            unsafe {
                                let _ = ModifyMenuW(
                                    hmenu,
                                    IDM_NET_ODB_LOGIN as u32,
                                    MF_BYCOMMAND | MF_STRING,
                                    IDM_NET_ODB_LOGOUT,
                                    windows::core::PCWSTR(wide_text.as_ptr()),
                                );
                            }
                        }
                    } else if odb_logout_state != 0xFFFFFFFF {
                        let text = crate::fl!("menu-onedrive-business-login");
                        let wide_text: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        unsafe {
                            let _ = ModifyMenuW(
                                hmenu,
                                IDM_NET_ODB_LOGOUT as u32,
                                MF_BYCOMMAND | MF_STRING,
                                IDM_NET_ODB_LOGIN,
                                windows::core::PCWSTR(wide_text.as_ptr()),
                            );
                        }
                    }
                }

                // OneDrive Personal
                if let Some(odp_auth) = &state.services.onedrive_personal_auth_service {
                    let is_odp_auth = odp_auth.is_authenticated();
                    let odp_login_state = unsafe {
                        GetMenuState(hmenu, IDM_NET_ODP_LOGIN as u32, MF_BYCOMMAND)
                    };
                    let odp_logout_state = unsafe {
                        GetMenuState(hmenu, IDM_NET_ODP_LOGOUT as u32, MF_BYCOMMAND)
                    };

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
            }
            Some(LRESULT(0))
        }
        WM_CREATE => {
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                // Detect DPI as early as possible (at window creation)
                let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
                if dpi > 0 {
                    state.ui.theme_state.update_dpi(dpi);
                }

                if let Err(e) = unsafe { MainWindowInitializer::initialize(hwnd, state) } {
                    log::error!("Initialization failed: {:?}", e);
                    return Some(LRESULT(-1));
                }

                // セッション復元などで既に認証済みの場合、トークンリフレッシュタイマーを起動
                if state
                    .services
                    .auth_service
                    .as_ref()
                    .is_some_and(|a| a.is_authenticated())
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
            }
            Some(LRESULT(0))
        }
        WM_CLOSE => {
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd) };
            Some(LRESULT(0))
        }
        WM_DESTROY => {
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(hwnd),
                    crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID,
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
        WM_ENDSESSION => Some(LRESULT(0)),
        _ => None,
    }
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

        let _ = unsafe { Box::from_raw(state_ptr) };
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
    }
    unsafe { PostQuitMessage(0) };
}
