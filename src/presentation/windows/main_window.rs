pub mod app_message;
pub mod app_messages;
pub mod input;
pub mod layout;
pub mod lifecycle;
pub mod menu_bar;
pub mod placement;

use crate::application::auth_service::AuthService;
use crate::domain::auth::ServiceType;
use crate::presentation::windows::window_state::{
    DirWatcherController, NavigationController, RolesController, SlideshowController,
    StatusUiController,
};
use crate::presentation::windows::window_state::{
    LayoutController, SearchController, WindowOpen, WindowState,
};
use std::sync::Arc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Controls::DRAWITEMSTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, GWLP_USERDATA, GetWindowLongPtrW, SW_HIDE, SW_SHOWNORMAL, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CLIPBOARDUPDATE, WM_COMMAND, WM_DRAWITEM, WM_NOTIFY, WM_TIMER,
    WS_CLIPCHILDREN, WS_MAXIMIZE, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};

/// The authentication instances one tick of the token refresh timer refreshes (#3142): every
/// registered one, whether or not it holds a session — a signed-out one returns `Ok(false)`
/// from `try_background_refresh` — and each instance once (SharePoint and OneDrive for Business
/// share one, which is refreshed as SharePoint).
///
/// The tick covers every service rather than the ones signed in from this window, because a
/// sign-in or a session restored at startup lands in the shared authentication service, not in a
/// window, and only the primary window acts on the tick (#798).
fn token_refresh_targets(
    auth_services: &crate::application::auth_services::AuthServices,
) -> Vec<(ServiceType, Arc<AuthService>)> {
    app_messages::AUTH_INSTANCE_KEYS
        .iter()
        .filter_map(|&service| auth_services.get(service).map(|a| (service, a)))
        .collect()
}

/// Runs one service's background token refresh on a worker thread and posts its outcome
/// (`TokenRefreshed` / `TokenRefreshFailed`; nothing when no refresh was needed).
///
/// The destination is looked up again **at completion** (#798 review). If only `hwnd` is closed
/// during the refresh, a post to the fixed HWND fails and is discarded, and the remaining windows
/// keep running without `TokenRefreshFailed` ever being handled. If the original window is gone,
/// it is delivered to the **promoted primary**, the window that runs the next tick.
fn spawn_background_refresh(hwnd: HWND, service: ServiceType, auth_service: Arc<AuthService>) {
    let hwnd_val = hwnd.0 as isize;
    std::thread::spawn(move || {
        let result = auth_service.try_background_refresh();
        let Some(target) = crate::presentation::windows::window_registry::alive_or_primary(HWND(
            hwnd_val as *mut std::ffi::c_void,
        )) else {
            return;
        };
        match result {
            Ok(true) => {
                post_app_message(target, AppMessage::TokenRefreshed(service));
            }
            Ok(false) => {}
            Err(e) => {
                post_app_message(target, AppMessage::TokenRefreshFailed(service, e));
            }
        }
    });
}

/// The handle of one created window. OLE / GDI+ / the message loop belong to the thread, so they
/// live in [`ui_thread`](super::ui_thread) (#798).
pub struct MainWindow {
    pub handle: HWND,
}

/// Where to place a new window (#798).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Restores the rectangle and the maximized state of `[window]` in the config. The first
    /// window of the process.
    ///
    /// `start_hidden` is a `--tray` launch (#2191): on the premise that the tray icon is already
    /// shown, the window is created **without ever being shown** (neither `WS_VISIBLE` nor the
    /// `showCmd` of `SetWindowPlacement` is passed; calling `SW_HIDE` after creation flashes it
    /// for a moment). It is shown the same way as a return from storage, by
    /// `resident::bring_to_front` / `show_hidden_windows`. Maximizing is carried by the
    /// `WS_MAXIMIZE` style instead of `ShowWindow` (symmetric with `save_config` reading the
    /// maximized state of a hidden window with `IsZoomed`).
    FromConfig { start_hidden: bool },
    /// Places it shifted to the lower right of the original window (cascade). Used by "New
    /// Window" and by the IPC `--new-window`. The size is the same as the original window, and
    /// it is not maximized.
    CascadeFrom(HWND),
}

/// The display-related style added to `CreateWindowExW` (#2191).
///
/// When the window is created hidden (`start_hidden`), `WS_VISIBLE` is removed, and maximizing is
/// carried by the `WS_MAXIMIZE` style instead of the `ShowWindow(SW_SHOWMAXIMIZED)` at the end of
/// `MainWindow::new` (which would show it). A hidden window keeps `WS_MAXIMIZE` too, so the
/// `SW_SHOW` of the return shows it still maximized. A normal launch uses `WS_VISIBLE` as
/// before (the `ShowWindow` at the end does the maximizing).
fn initial_visibility_style(start_hidden: bool, maximize: bool) -> WINDOW_STYLE {
    match (start_hidden, maximize) {
        (false, _) => WS_VISIBLE,
        (true, true) => WS_MAXIMIZE,
        (true, false) => WINDOW_STYLE::default(),
    }
}

/// The window class is registered only once per process. A second `RegisterClassW` merely fails
/// with `ERROR_CLASS_ALREADY_EXISTS`, but a form that reads a failure as "already registered"
/// hides other failures, so a `Once` is used.
static CLASS_ONCE: std::sync::Once = std::sync::Once::new();

impl MainWindow {
    /// Creates one window (#798). The process-wide services are handed out from `shared`; where
    /// to open is decided by `open` and where to place by `placement` (the first window at
    /// startup is [`WindowOpen::Startup`] and [`Placement::FromConfig`]).
    ///
    /// **Do not call this while holding a `&mut WindowState`.** The `WM_CREATE` of the new window
    /// steals focus, and `WM_KILLFOCUS` → `WM_NOTIFY` reach the child controls of the original
    /// window synchronously — as with `popup_host`, the side that received it by a post closes its
    /// borrow before calling.
    ///
    /// # Safety
    /// Call it from the UI thread (after [`ui_thread::init`](super::ui_thread::init)).
    pub fn new(
        title: &str,
        shared: Arc<crate::presentation::windows::shared_services::SharedServices>,
        open: WindowOpen,
        placement: Placement,
    ) -> Result<Self, windows::core::Error> {
        unsafe {
            let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            let class_name = w!("NextFilerMainWindow");

            CLASS_ONCE.call_once(|| {
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetSystemMetrics, RegisterClassExW, SM_CXICON, SM_CXSMICON, WNDCLASSEXW,
                };
                let wnd_class = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(Self::wnd_proc),
                    hInstance: instance.into(),
                    lpszClassName: class_name,
                    hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
                        None,
                        windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
                    )
                    .unwrap_or_else(|e| {
                        log::warn!("LoadCursorW(IDC_ARROW) failed: {e:?}");
                        Default::default()
                    }),
                    // The app icon (#2193). `hIcon` is for the taskbar and Alt+Tab, `hIconSm` for
                    // the title bar. Here it is at the size of the system DPI; the reattachment
                    // that matches the monitor DPI of each window is the `apply_app_icon` right
                    // after creation and in `WM_DPICHANGED`. If it cannot be loaded it stays NULL,
                    // i.e. the OS default application icon. `WNDCLASSW` has no `hIconSm`, so the
                    // class is registered with `Ex`.
                    hIcon: crate::presentation::icon_helper::app_icon(GetSystemMetrics(SM_CXICON))
                        .unwrap_or_default(),
                    hIconSm: crate::presentation::icon_helper::app_icon(GetSystemMetrics(
                        SM_CXSMICON,
                    ))
                    .unwrap_or_default(),
                    ..Default::default()
                };
                if RegisterClassExW(&wnd_class) == 0 {
                    log::error!("RegisterClassExW(NextFilerMainWindow) failed");
                }
            });

            let config = shared.config_store.load();

            // Create JobManager using FileOperationWindowsNotifier with dummy handle
            let notifier = Arc::new(
                crate::presentation::windows::file_operation_notifier::FileOperationWindowsNotifier::new(
                    HWND(std::ptr::null_mut()),
                ),
            );

            let state = Box::new(WindowState::with_shared(
                &config,
                shared,
                crate::presentation::windows::window_state::WindowNotifiers::from_one(
                    notifier.clone(),
                ),
                open,
            ));

            // Where to place it. Both the value from the config and the cascade (from the
            // `rcNormalPosition` of the original window) are in **workspace coordinates** (the
            // "coordinate system" section of `placement`), so they are not passed to
            // `CreateWindowExW` as they are; `restore_saved_placement` below leaves them to
            // `SetWindowPlacement`. When the rectangle of the original window cannot be obtained
            // (a broken window), it falls to the position in the config.
            let (x, y, width, height, maximize) = match placement {
                Placement::FromConfig { .. } => (
                    config.window.x,
                    config.window.y,
                    config.window.width,
                    config.window.height,
                    config.window.is_maximized,
                ),
                Placement::CascadeFrom(source) => match placement::cascade_from(source) {
                    Some((x, y, w, h)) => (x, y, w, h, false),
                    None => (
                        config.window.x,
                        config.window.y,
                        config.window.width,
                        config.window.height,
                        false,
                    ),
                },
            };
            let start_hidden = matches!(placement, Placement::FromConfig { start_hidden: true });
            let visibility = initial_visibility_style(start_hidden, maximize);

            let title_wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            let title_pcwstr = PCWSTR(title_wide.as_ptr());

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class_name,
                title_pcwstr,
                WS_OVERLAPPEDWINDOW | visibility | WS_CLIPCHILDREN,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(instance.into()),
                Some(Box::into_raw(state) as *mut _),
            )?;

            // Restoring the position and returning from off screen (#1419). This is done **before**
            // the block below that decides the DPI and the fonts. The DPI changes when the window
            // crosses monitors here, so in the reverse order the fonts would be created with the
            // DPI of the monitor before the move.
            //
            // The restore is left to `SetWindowPlacement` here rather than to the arguments of
            // `CreateWindowExW` because the saved values are workspace coordinates that come from
            // `GetWindowPlacement` (the "coordinate system" section of `placement`). The
            // coordinates passed to `CreateWindowExW` above are merely initial values that are
            // overwritten right after this. When the window is created hidden, `showCmd` is also
            // `SW_HIDE` (#2191).
            placement::restore_saved_placement(
                handle,
                x,
                y,
                width,
                height,
                if start_hidden { SW_HIDE } else { SW_SHOWNORMAL },
            );
            // If the monitor of the previous exit has been detached (an external display was
            // unplugged, etc.), the restored window lives on in a place that cannot be seen and
            // cannot be operated. The decision is made on the screen coordinates of
            // `GetWindowRect`, so it does not depend on the coordinate system of the settings
            // file.
            placement::ensure_window_reachable(handle);

            // Detect DPI and initialize fonts *immediately* after window creation
            // Note: WM_CREATE has already been handled by this point,
            // but we need to ensure the detected DPI is applied before the first visible layout.
            let state_ptr = GetWindowLongPtrW(handle, GWLP_USERDATA) as *mut WindowState;
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(handle);
                if dpi > 0 {
                    // Give the title bar and taskbar icons the size of this window's monitor DPI
                    // (#2193). The class icon is at the system DPI, so a window restored onto a
                    // monitor with a different DPI looks blurry unless it is reattached here.
                    crate::presentation::icon_helper::apply_app_icon(handle, dpi);
                    state.ui.theme_state.update_dpi(dpi);
                    state.ui.theme_state.h_font =
                        Some(state.ui.theme_state.theme.create_font().unwrap_or_default());
                    state.ui.theme_state.ui_font = Some(
                        state
                            .ui
                            .theme_state
                            .theme
                            .create_system_menu_font()
                            .unwrap_or_default(),
                    );
                    // Update cloud status icons for detected DPI
                    if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
                        icons.on_dpi_change(dpi);
                    }
                }
                // The Toolbar icons are regenerated by apply_theme_all with the theme color and
                // DPI.
                LayoutController::apply_theme_all(state, handle);

                // Re-trigger layout with the correct DPI applied
                let mut client_rect = windows::Win32::Foundation::RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(
                    handle,
                    &mut client_rect,
                );
                crate::presentation::windows::main_window_layout::MainWindowLayout::layout(
                    handle,
                    state,
                    client_rect.right - client_rect.left,
                    client_rect.bottom - client_rect.top,
                );
                StatusUiController::update_status_bar(state);

                // Initialize the toast notification manager (after the HWND is settled). The colors
                // are derived from the current color tokens (#1108). Later updates go through
                // `apply_theme_all`.
                let toast_colors =
                    crate::presentation::components::toast_notification::ToastColors::from_tokens(
                        state.ui.theme_state.theme.colors(),
                    );
                // The bottom margin is taken from the display state of the status bar (#1505). So
                // that, when launched with it hidden by the config, the toasts do not start at a
                // position floating one bar's height too high.
                let toast_bottom = state.status_bar_band_height_dip();
                state.ui.toast_manager = Some(
                    crate::presentation::components::toast_notification::ToastManager::new(
                        handle,
                        toast_bottom,
                        toast_colors,
                    ),
                );
            }

            notifier.set_hwnd(handle);

            // Subscribe to clipboard change notifications (#872). If the clipboard is replaced by
            // another app or by our own copy while a cut is displayed, `WM_CLIPBOARDUPDATE`
            // clears the dimmed display. The OS removes the listener automatically when the
            // window is destroyed, so it is not removed explicitly.
            if let Err(e) = windows::Win32::System::DataExchange::AddClipboardFormatListener(handle)
            {
                log::warn!("AddClipboardFormatListener failed: {:?}", e);
            }

            // Re-seed the role resolution (icons) of the initial view after the HWND is settled.
            // The initial display is built synchronously inside WM_CREATE, but at that point the
            // ListView has no size yet and the viewport is empty, so no job is submitted. A job
            // submitted by the WM_SIZE that follows comes before `set_hwnd`, so its completion
            // notification is discarded with HWND=0, and it remains in `in_flight`, which blocks
            // every later resubmission (the cause of icons not being fixed until the folder is
            // changed). Here the re-seed through `set_items` is done, submitting again with a
            // valid HWND and viewport.
            if !state_ptr.is_null() {
                let state = &mut *state_ptr;
                for pane_index in 0..state.ui.pane_manager.panes.len() {
                    RolesController::seed_roles_updater_for_pane(state, pane_index);
                }
                // The status overlay (#479) is also started from here for the same reason. The
                // initial display is built synchronously inside WM_CREATE, so the scan of
                // `apply_items_to_pane` runs before the HWND is settled, and its result is
                // discarded because there is no destination for the notification
                // (`post_app_message`). This prevents the form in which only the folder shown
                // right after launch gets no badges.
                crate::presentation::windows::window_state::OverlayController::refresh_all_panes(
                    state,
                );
                // The full-metadata scan (#1385 / #2578) is submitted again for the same reason.
                // The initial enumeration for a saved metadata sort, and the theme application of
                // the tag rules with metadata conditions (`apply_theme_all` above), submit their
                // scans before the HWND is settled; in a small folder they finish before it is
                // settled and the notification is discarded, so `Tab.metadata_scan` stays filled
                // and later submissions stop too.
                crate::presentation::windows::window_state::MetadataSortController::resubmit_all_scans(
                    state,
                );
                // Attach the watchers for the folders shown initially (#536). The initial
                // enumeration in WM_CREATE does not go through `handle_list_dir_complete`, so they
                // are placed on every pane here, after the HWND is settled.
                DirWatcherController::reattach_all_watchers(state, handle);
                // Reopen through the normal route the panes whose initial enumeration failed
                // (#1956). This is the flip side of the same constraint that "the completion
                // notification may be discarded because the HWND is not settled": inside WM_CREATE
                // there is no way to show the failure. By this point `notifier.set_hwnd` has been
                // done, so the `Err` arm of `handle_list_dir_complete` (password prompt, error
                // notification, ancestor fallback) takes effect.
                NavigationController::retry_failed_initial_listings(state);
                // Reopen the tree expansion of the previous exit (#1456). Under the same
                // constraint that "the completion notification may be discarded because the HWND
                // is not settled", submitting during `WM_CREATE` always loses the first child
                // load, and the node stops with only the expansion mark set and 0 children.
                crate::presentation::windows::window_state::TreeController::start_pending_expansions(
                    state, handle,
                );
            }

            // A window created hidden is not shown (maximizing is carried by the style, above).
            if maximize && !start_hidden {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    handle,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWMAXIMIZED,
                );
            }

            // Make sure apply_theme_all runs after the message loop starts.
            // Inside WM_CREATE, AllowDarkModeForWindow is still false, so there are cases where
            // the dark theme is not applied. Queueing it with PostMessage guarantees that
            // apply_theme_all is called at the first dispatch after the message loop starts.
            post_app_message(handle, AppMessage::ApplyTheme);

            // Publish the taskbar jump list (#799) once with the restored history and the pinned
            // list. It is also updated when the first navigation completes, but when that is not
            // reached (the startup folder cannot be opened), or when it was launched with
            // "Recent" disabled, it is reflected here without fail.
            post_app_message(handle, AppMessage::PublishJumpList);

            Ok(Self { handle })
        }
    }

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;

            // 0. Message forwarding while a shell context menu is shown (#797). Passes to
            //    `IContextMenu2/3` the `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM` /
            //    `WM_MENUCHAR` that are needed for the lazy creation of submenus such as "Send
            //    to" and for owner-draw. It acts only while one is attached.
            if !state_ptr.is_null()
                && let Some(scm) = &(*state_ptr).ui.active_shell_menu
                && let Some(res) = scm.handle_menu_msg(msg, wparam, lparam)
            {
                return res;
            }

            // 0b. The menu bar in the dark theme (#3504). It does not touch the state.
            if let Some(res) = menu_bar::handle(hwnd, msg, wparam, lparam) {
                return res;
            }

            // 1. Lifecycle messages
            if let Some(res) = lifecycle::handle(hwnd, msg, wparam, lparam, state_ptr) {
                res
            } else if let Some(res) = input::handle(hwnd, msg, wparam, lparam, state_ptr) {
                // 2. Input/Action messages
                res
            } else if let Some(res) = layout::handle(hwnd, msg, wparam, lparam, state_ptr) {
                // 3. Layout/Paint messages
                res
            } else if let Some(res) = app_messages::handle(hwnd, msg, wparam, lparam, state_ptr) {
                // 4. App specified messages
                res
            } else {
                // 5. Special common messages
                match msg {
                    WM_DRAWITEM => {
                        if !state_ptr.is_null() {
                            let state = &*state_ptr;
                            let dis = lparam.0 as *const DRAWITEMSTRUCT;
                            // Identify the status bar by hwndItem, not by CtlType.
                            // The Common Control status bar sends CtlType=0, so it does not
                            // match ODT_STATUS(5).
                            let status_bar =
                                state.ui.ui_components.status_bar.as_ref().filter(|sb| {
                                    !dis.is_null() && sb.get_handle() == (*dis).hwndItem
                                });
                            if let Some(sb) = status_bar
                                && let Some(icons) = &state.ui.ui_components.cloud_status_icons
                            {
                                icons.draw(dis, sb.background());
                                return LRESULT(1);
                            }
                        }
                        windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                            hwnd, msg, wparam, lparam,
                        )
                    }
                    WM_NOTIFY => {
                        use crate::presentation::windows::main_window_actions::MainWindowActions;
                        if !state_ptr.is_null() {
                            MainWindowActions::handle_wm_notify(&mut *state_ptr, hwnd, lparam)
                        } else {
                            windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                                hwnd, msg, wparam, lparam,
                            )
                        }
                    }
                    WM_TIMER => {
                        if !state_ptr.is_null() {
                            let timer_id = wparam.0;
                            if timer_id == crate::presentation::constants::timer::SEARCH_TIMER_ID {
                                let state = &mut *state_ptr;
                                SearchController::end_search(state, hwnd);
                                StatusUiController::update_ui_state(state);
                            } else if timer_id
                                == crate::presentation::constants::timer::TOKEN_REFRESH_TIMER_ID
                            {
                                // One timer refreshes every service (#3142). Every window sets it
                                // at creation and nothing stops it before the window is
                                // destroyed, so a sign-in, a sign-out or a session restored at
                                // startup never has to reach a particular window's timer.
                                //
                                // Every window sets the timer, but only the first-created living
                                // window acts on it (#798). If each window acted, they would
                                // refresh at the same time with the same refresh token, and for a
                                // service whose refresh token is single-use (Box) one of them
                                // would get invalid_grant. When the primary closes, the next
                                // oldest window takes over automatically (the decision lives on
                                // the ledger side).
                                if !crate::presentation::windows::window_registry::is_primary(hwnd)
                                {
                                    return LRESULT(0);
                                }
                                for (service, auth_service) in
                                    token_refresh_targets(&(*state_ptr).services.auth_services)
                                {
                                    spawn_background_refresh(hwnd, service, auth_service);
                                }
                            } else if timer_id
                                == crate::presentation::constants::timer::FOLDER_EXISTENCE_TIMER_ID
                            {
                                // If the displayed local folder has vanished through an external
                                // deletion (including levels above its parent), fall back to the
                                // nearest ancestor (#552).
                                DirWatcherController::check_panes_self_deletion(
                                    &mut *state_ptr,
                                    hwnd,
                                );
                                // The same tick tells the user why a device request is still
                                // waiting (#3330).
                                crate::presentation::windows::window_state::WpdDeviceController::on_wait_tick(
                                    &mut *state_ptr,
                                );
                            } else if timer_id
                                == crate::presentation::constants::timer::SLIDESHOW_TIMER_ID
                            {
                                SlideshowController::on_tick(&mut *state_ptr);
                            } else if timer_id
                                == crate::presentation::constants::timer::WPD_UNPLUG_GRACE_TIMER_ID
                            {
                                crate::presentation::windows::window_state::WpdDeviceController::on_unplug_grace_timer(
                                    &mut *state_ptr,
                                    hwnd,
                                );
                            }
                        }
                        LRESULT(0)
                    }
                    WM_COMMAND => {
                        use crate::presentation::command_handler::CommandHandler;
                        if !state_ptr.is_null() {
                            CommandHandler::handle(hwnd, &mut *state_ptr, wparam, lparam);
                        }
                        LRESULT(0)
                    }
                    WM_CLIPBOARDUPDATE => {
                        // The clipboard contents changed (#872). If a cut is displayed and the data
                        // that was put on it is no longer on the clipboard (replaced by another
                        // app, by our own copy, etc.), clear the dimmed display. This
                        // notification is also sent right after our own OleSetClipboard, but then
                        // the data is still current, so nothing is cleared.
                        use crate::presentation::windows::window_state::StatusUiController;
                        use crate::presentation::windows::window_state::file_operation_controller::FileOperationController;
                        if !state_ptr.is_null() {
                            let state = &mut *state_ptr;
                            if state.ui.clipboard.is_cut_active()
                                && state.ui.clipboard.is_superseded()
                            {
                                state.ui.clipboard.clear_cut();
                                FileOperationController::invalidate_all_list_views(state);
                            }
                            // Whether paste (#873) is possible changes with the clipboard contents.
                            // Reflect it immediately on the command bar buttons (the menu is
                            // fetched again every time by WM_INITMENUPOPUP, so no update is
                            // needed for it here).
                            StatusUiController::update_command_states(state);
                        }
                        LRESULT(0)
                    }
                    _ => windows::Win32::UI::WindowsAndMessaging::DefWindowProcW(
                        hwnd, msg, wparam, lparam,
                    ),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a window created hidden drops `WS_VISIBLE`, and its maximizing is carried by the
    /// `WS_MAXIMIZE` style (#2191). If a normal launch lost `WS_VISIBLE` the window would not
    /// appear, and if a hidden launch got `WS_VISIBLE` back, `--tray` would flash the window for
    /// a moment.
    #[test]
    fn hidden_start_drops_ws_visible_and_keeps_maximize_as_a_style() {
        assert_eq!(initial_visibility_style(false, false), WS_VISIBLE);
        assert_eq!(initial_visibility_style(false, true), WS_VISIBLE);
        assert_eq!(
            initial_visibility_style(true, false),
            WINDOW_STYLE::default()
        );
        assert_eq!(initial_visibility_style(true, true), WS_MAXIMIZE);
        for maximize in [false, true] {
            assert!(!initial_visibility_style(true, maximize).contains(WS_VISIBLE));
        }
    }

    /// The registry as built at startup: one instance per service, SharePoint and OneDrive for
    /// Business sharing one. `signed_in` decides which instances hold a session.
    fn startup_auth_services(
        signed_in: &[ServiceType],
    ) -> crate::application::auth_services::AuthServices {
        use crate::tests::mocks::cloud_auth_mock::{
            auth_service_logged_out, auth_service_with_token,
        };
        let make = |service| {
            if signed_in.contains(&service) {
                auth_service_with_token("token", service)
            } else {
                auth_service_logged_out(service)
            }
        };
        let mut services = crate::application::auth_services::AuthServices::new();
        let business = make(ServiceType::SharePoint);
        services.insert(ServiceType::SharePoint, Arc::clone(&business));
        services.insert(ServiceType::OneDriveBusiness, business);
        for service in [
            ServiceType::OneDrivePersonal,
            ServiceType::GoogleDrive,
            ServiceType::Dropbox,
            ServiceType::Box,
            ServiceType::PCloud,
        ] {
            services.insert(service, make(service));
        }
        services
    }

    /// **One tick refreshes every authentication instance, signed in or not, once each**
    /// (#3142). Before, each service had a timer that only the window that signed in set, so a
    /// sign-in from a window other than the primary, or a session restored at startup (only
    /// SharePoint's timer was set at window creation), was never refreshed in the background.
    /// Covering the signed-out ones is what lets the timer be set once at creation and never
    /// follow a sign-in; refreshing the shared instance under both keys would spend a
    /// single-use refresh token twice.
    #[test]
    fn token_refresh_targets_cover_every_auth_instance_once() {
        for signed_in in [
            vec![],
            vec![ServiceType::GoogleDrive],
            vec![
                ServiceType::SharePoint,
                ServiceType::Box,
                ServiceType::PCloud,
            ],
        ] {
            let services = startup_auth_services(&signed_in);
            let targets = token_refresh_targets(&services);
            let keys: Vec<ServiceType> = targets.iter().map(|(s, _)| *s).collect();
            assert_eq!(
                keys,
                vec![
                    ServiceType::SharePoint,
                    ServiceType::OneDrivePersonal,
                    ServiceType::GoogleDrive,
                    ServiceType::Dropbox,
                    ServiceType::Box,
                    ServiceType::PCloud,
                ],
                "signed in: {signed_in:?}"
            );
            for (service, auth) in &targets {
                assert!(
                    Arc::ptr_eq(auth, &services.get(*service).unwrap()),
                    "{service:?} is refreshed through another instance"
                );
            }
        }
    }

    /// A service without a registered authentication instance is left out instead of failing the
    /// tick (#3142).
    #[test]
    fn token_refresh_targets_skip_unregistered_services() {
        use crate::tests::mocks::cloud_auth_mock::auth_service_with_token;
        let mut services = crate::application::auth_services::AuthServices::new();
        services.insert(
            ServiceType::Dropbox,
            auth_service_with_token("token", ServiceType::Dropbox),
        );
        let keys: Vec<ServiceType> = token_refresh_targets(&services)
            .iter()
            .map(|(s, _)| *s)
            .collect();
        assert_eq!(keys, vec![ServiceType::Dropbox]);
    }
}
