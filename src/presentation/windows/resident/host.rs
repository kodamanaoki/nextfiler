//! The Win32 side of resident operation (#1441): the hidden host window, the tray icon,
//! `RegisterHotKey` and the tray menu.
//!
//! The host window is **not made a message-only window (`HWND_MESSAGE`)**. The tray icon's
//! callback is posted by the shell to the "registered HWND"; it need not be visible, but being an
//! ordinary top-level window is the form that reliably works. With `WS_EX_TOOLWINDOW` it does not
//! appear on the taskbar, and it is never shown.
//!
//! This module holds only the Win32 entry points; the decisions (what to hide, where to deliver)
//! lie on the side of the parent modules [`resident`](super) and
//! [`tray_menu`](super::tray_menu).

use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NIN_SELECT, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CREATESTRUCTW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, HICON, HMENU, IDI_APPLICATION, LoadIconW,
    MF_POPUP, MF_SEPARATOR, MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW,
    SM_CXSMICON, SetForegroundWindow, SetWindowLongPtrW, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_APP, WM_COMMAND, WM_CONTEXTMENU, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_HOTKEY, WM_NCCREATE, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW,
    WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

use super::tray_menu::{TrayAction, TrayMenuEntry, TrayMenuModel};
use crate::presentation::keyboard::binding::Chord;
use crate::presentation::keyboard::global_hotkey::to_register_args;
use crate::presentation::windows::shared_services::SharedServices;

/// The host window's class name. Real-machine verification identifies the host by this class +
/// PID.
const CLASS_NAME: PCWSTR = w!("NextFilerResidentHost");
/// The tray icon's callback message. Only the host window receives it, so it does not collide with
/// other `WM_APP`-family messages.
pub const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
/// The tray icon's id (one per process). The `Shell_NotifyIconGetRect` of real-machine
/// verification also uses this value.
pub const TRAY_ICON_ID: u32 = 1;
/// The id of `RegisterHotKey`.
const HOTKEY_ID: i32 = 1;
/// The tray icon was selected with the keyboard (`NIN_SELECT` + 1). The windows crate has no
/// constant for it.
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

static CLASS_ONCE: std::sync::Once = std::sync::Once::new();
/// The host window's HWND (0 = not created / already destroyed).
static HOST_HWND: AtomicIsize = AtomicIsize::new(0);

/// The host window's state (`GWLP_USERDATA`). Touched only from the UI thread.
struct HostState {
    shared: Arc<SharedServices>,
    /// The registered message number of `TaskbarCreated` (Explorer restart).
    taskbar_created: u32,
    /// Whether the icon is showing in the shell. The shell side loses it on `TaskbarCreated`
    /// (Explorer restart), so it is kept separately from `tray_wanted`.
    tray_added: bool,
    /// Whether `apply` wants the icon. The basis for re-showing when it could not be shown or
    /// vanished.
    tray_wanted: bool,
    hotkey_registered: bool,
}

fn host() -> Option<HWND> {
    let raw = HOST_HWND.load(Ordering::Relaxed);
    (raw != 0).then_some(HWND(raw as *mut std::ffi::c_void))
}

/// # Safety
/// Call it from the UI thread, when `hwnd` is the host window.
unsafe fn state_of<'a>(hwnd: HWND) -> Option<&'a mut HostState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut HostState;
    unsafe { ptr.as_mut() }
}

/// Builds the host window. Does nothing if it already exists.
pub(super) fn create(shared: Arc<SharedServices>) {
    if host().is_some() {
        return;
    }
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        CLASS_ONCE.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance.into(),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });
        let state = Box::new(HostState {
            shared,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            tray_added: false,
            tray_wanted: false,
            hotkey_registered: false,
        });
        let state_ptr = Box::into_raw(state);
        match CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!("NextFiler"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            Some(state_ptr as *mut _),
        ) {
            Ok(hwnd) => HOST_HWND.store(hwnd.0 as isize, Ordering::Relaxed),
            Err(e) => {
                log::error!("resident host window could not be created: {e:?}");
                // A failed window does not go through `WM_DESTROY`, so the `Box` is dropped here
                // (even if it got as far as `WM_NCCREATE`, the copy in `GWLP_USERDATA` goes away
                // along with the broken window).
                drop(Box::from_raw(state_ptr));
            }
        }
    }
}

/// Cleans up the icon, the hotkey and the window.
pub(super) fn teardown() {
    remove_tray_icon();
    unregister_hotkey();
    if let Some(hwnd) = host() {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        HOST_HWND.store(0, Ordering::Relaxed);
    }
}

fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    data
}

/// Shows the tray icon. Returns `true` on success. If it is already showing, does nothing and
/// returns `true`.
pub(super) fn add_tray_icon() -> bool {
    let Some(hwnd) = host() else {
        return false;
    };
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return false;
    };
    state.tray_wanted = true;
    if state.tray_added {
        return true;
    }
    if add_icon_to_shell(hwnd) {
        state.tray_added = true;
        true
    } else {
        log::warn!("Shell_NotifyIconW(NIM_ADD) failed");
        false
    }
}

/// `NIM_ADD` + `NIM_SETVERSION`. Also called from the re-registration on `TaskbarCreated`.
fn add_icon_to_shell(hwnd: HWND) -> bool {
    let mut data = notify_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = WM_TRAY_CALLBACK;
    // The size of the notification area's small icon is looked up with the primary monitor's DPI
    // (#2193). `GetSystemMetrics` uses the system DPI, which goes off when the primary monitor's
    // scale is changed after sign-in. The swap after a change is `refresh_tray_icon` in
    // `wnd_proc`.
    data.hIcon = tray_icon();
    for (dst, src) in data
        .szTip
        .iter_mut()
        .zip(crate::infrastructure::i18n::APP_NAME.encode_utf16())
    {
        *dst = src;
    }
    unsafe {
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            return false;
        }
        // Version 4: the low word of the callback's `lParam` is the event, and `wParam` is the
        // cursor coordinates. If it fails, the callback takes the old form (`lParam` is the mouse
        // message) and the `NIN_SELECT` / `WM_CONTEXTMENU` branches never match, i.e. an icon that
        // cannot restore the windows when clicked. Treat it the same as not showing, and remove
        // it.
        if !Shell_NotifyIconW(NIM_SETVERSION, &data).as_bool() {
            log::warn!("Shell_NotifyIconW(NIM_SETVERSION) failed; removing the icon");
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            return false;
        }
    }
    true
}

/// The effective DPI of the primary monitor, where the notification area is.
///
/// The host window is never shown, so `GetDpiForWindow(host)` may return a stale value unless it
/// has received `WM_DPICHANGED`. Look it up directly from the monitor, independent of the window's
/// state. 96 if it cannot be obtained.
fn primary_monitor_dpi() -> u32 {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

    let (mut x, mut y) = (0u32, 0u32);
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() || x == 0 {
            return 96;
        }
    }
    x
}

/// The `HICON` shown in the tray. Looks up the app icon (#2193) at the size of the notification
/// area's small icon (`SM_CXSMICON`) at the primary monitor's DPI, and falls to the OS default
/// application icon, as before, if it cannot be obtained.
///
/// The shell duplicates it on `NIM_ADD` / `NIM_MODIFY`, so the lifetime of the shared handle
/// returned here need not be a concern (no `DestroyIcon` either).
fn tray_icon() -> HICON {
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, primary_monitor_dpi()) };
    crate::presentation::icon_helper::app_icon(size)
        .unwrap_or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default())
}

/// The primary monitor's (i.e. the notification area's) DPI may have changed. Re-shows the
/// icon that is showing at the current size (at the same size it just does `NIM_MODIFY` with the
/// same picture, which is harmless).
///
/// The shell scales the copy made at registration, so left alone it becomes a blurry picture with
/// 24px shrunk to 16px when going from 144 to 96 DPI. There are two triggers: `WM_DPICHANGED`, as
/// for a visible window, and `WM_DISPLAYCHANGE`, which is broadcast to all top-level windows
/// regardless of whether they are shown. The Win32 documentation gave no guarantee that
/// `WM_DPICHANGED` is delivered to a host window that is never shown, so the latter is wired in as
/// well, so that it suffices if either one arrives.
fn refresh_tray_icon(hwnd: HWND, trigger: &str) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    if !state.tray_added {
        return;
    }
    let mut data = notify_data(hwnd);
    data.uFlags = NIF_ICON;
    data.hIcon = tray_icon();
    if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool() {
        log::warn!("Shell_NotifyIconW(NIM_MODIFY) after {trigger} failed");
    }
}

/// Removes the tray icon. Does nothing if it is not showing.
pub(super) fn remove_tray_icon() {
    let Some(hwnd) = host() else {
        return;
    };
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    state.tray_wanted = false;
    if !state.tray_added {
        return;
    }
    let data = notify_data(hwnd);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
    state.tray_added = false;
}

/// `RegisterHotKey`. Returns `true` on success. If one is already registered, it is released
/// first.
pub(super) fn register_hotkey(chord: Chord) -> bool {
    let Some(hwnd) = host() else {
        return false;
    };
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return false;
    };
    // Release with the same `state` (going through `unregister_hotkey()` would stack a second
    // `&mut` to the same state).
    unregister_with(hwnd, state);
    let (modifiers, vk) = to_register_args(chord);
    match unsafe {
        windows::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey(
            Some(hwnd),
            HOTKEY_ID,
            modifiers,
            vk,
        )
    } {
        Ok(()) => {
            state.hotkey_registered = true;
            true
        }
        Err(e) => {
            log::warn!("RegisterHotKey({chord:?}) failed: {e:?}");
            false
        }
    }
}

pub(super) fn unregister_hotkey() {
    let Some(hwnd) = host() else {
        return;
    };
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    unregister_with(hwnd, state);
}

fn unregister_with(hwnd: HWND, state: &mut HostState) {
    if !state.hotkey_registered {
        return;
    }
    unsafe {
        let _ =
            windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(Some(hwnd), HOTKEY_ID);
    }
    state.hotkey_registered = false;
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DESTROY => {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState;
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                }
                LRESULT(0)
            }
            WM_HOTKEY => {
                // Store if in front, otherwise bring to the front (the round trip, #2192). The log
                // is written by `on_hotkey`.
                super::on_hotkey();
                LRESULT(0)
            }
            WM_DPICHANGED => {
                refresh_tray_icon(hwnd, "WM_DPICHANGED");
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DISPLAYCHANGE => {
                refresh_tray_icon(hwnd, "WM_DISPLAYCHANGE");
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_TRAY_CALLBACK => {
                // NOTIFYICON_VERSION_4: low word of lParam = event, wParam = cursor coordinates.
                let event = (lparam.0 & 0xFFFF) as u32;
                match event {
                    NIN_SELECT | NIN_KEYSELECT => super::activate(),
                    WM_CONTEXTMENU => {
                        let x = (wparam.0 & 0xFFFF) as u16 as i16 as i32;
                        let y = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
                        show_context_menu(hwnd, x, y);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_COMMAND => {
                // An entry point for real-machine verification and assistive technology. It passes
                // the same id as the menu to the same handling.
                let id = (wparam.0 & 0xFFFF) as u32;
                if let Some(state) = state_of(hwnd) {
                    let model = build_menu_model(state);
                    if let Some(action) = model.action_for(id) {
                        perform(action);
                    }
                }
                LRESULT(0)
            }
            _ => {
                if let Some(state) = state_of(hwnd)
                    && msg == state.taskbar_created
                    && state.tray_wanted
                {
                    // Explorer was (re)started. The shell-side icon is gone, so show it again. The
                    // criterion is "is it wanted", not "was it showing" — the state where
                    // `NIM_ADD` failed right after sign-in (the taskbar did not exist yet) is also
                    // recovered here. The deletion comes first to avoid the situation where the
                    // same id remains on the shell side (only this notification arrived, with no
                    // restart), `NIM_ADD` fails with "already exists", and storing falls to
                    // disabled although the icon is showing (if there is none, the deletion merely
                    // fails, which is harmless).
                    let _ = Shell_NotifyIconW(NIM_DELETE, &notify_data(hwnd));
                    state.tray_added = add_icon_to_shell(hwnd);
                    if !state.tray_added {
                        log::warn!("tray icon could not be restored after TaskbarCreated");
                    }
                    super::note_tray_icon_shown(state.tray_added);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
    }
}

/// Builds the menu model from the same material as the Jump List.
fn build_menu_model(state: &HostState) -> TrayMenuModel {
    let shared = &state.shared;
    let pinned = shared
        .cloud_fs
        .pinned_folder_manager()
        .map(|manager| manager.get())
        .unwrap_or_default();
    let recent = shared.history_manager.get_history().unwrap_or_default();
    let recent_enabled = shared.config_store.load().jump_list_recent_enabled();
    let categories =
        crate::application::jump_list::build_categories(&pinned, &recent, recent_enabled);
    TrayMenuModel::build(&categories)
}

/// Shows the right-click menu and executes the chosen operation.
///
/// The main window's popup goes through the junction of `menu_builder.rs` / `popup_host` (for the
/// borrow sections and the #853 self-drawing), but the host window has no `WindowState` and so
/// cannot ride on it, and uses a bare `TrackPopupMenuEx`. The theme (self-drawing) does not apply,
/// and it is the one place outside the "only entry point that goes through `TrackPopupMenu`" that
/// `tests/popup_state_borrow_test.rs` speaks of.
///
/// Calling `SetForegroundWindow(host)` first is the Win32 rule of thumb — without it the menu does
/// not close even when clicking outside it. The `WM_NULL` after closing is the latter half of
/// that rule of thumb (it avoids the phenomenon where the menu does not appear right away the
/// second time).
fn show_context_menu(hwnd: HWND, x: i32, y: i32) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    let model = build_menu_model(state);
    let Some(menu) = build_hmenu(&model.entries) else {
        return;
    };
    let id = unsafe {
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0,
            x,
            y,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        id.0 as u32
    };
    if let Some(action) = model.action_for(id) {
        perform(action);
    }
}

/// Maps the model onto a Win32 menu. A submenu is attached to its parent with `MF_POPUP` (the
/// parent's `DestroyMenu` destroys the children too).
fn build_hmenu(entries: &[TrayMenuEntry]) -> Option<HMENU> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for entry in entries {
            match entry {
                TrayMenuEntry::Item { id, label } => {
                    let text = menu_text(label);
                    let _ = AppendMenuW(menu, MF_STRING, *id as usize, PCWSTR(text.as_ptr()));
                }
                TrayMenuEntry::Separator => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                TrayMenuEntry::Submenu { label, items } => {
                    let Some(sub) = build_hmenu(items) else {
                        continue;
                    };
                    let text = menu_text(label);
                    let _ = AppendMenuW(
                        menu,
                        MF_POPUP | MF_STRING,
                        sub.0 as usize,
                        PCWSTR(text.as_ptr()),
                    );
                }
            }
        }
        Some(menu)
    }
}

/// The display string of a menu item. `&` is consumed as the accelerator prefix, so it is
/// escaped as `&&` (the location items are the user's folder names; the same treatment as
/// `numbered_label` in `menu_builder.rs`).
fn menu_text(label: &str) -> Vec<u16> {
    label
        .replace('&', "&&")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

/// Executes the chosen operation. The window-side work is handed over by posting an `AppMessage`
/// (this side has no main window `WindowState`).
fn perform(action: TrayAction) {
    use crate::infrastructure::single_instance::IpcCommand;
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    use crate::presentation::windows::window_registry::most_recent;
    use crate::presentation::windows::window_state::WindowOpen;
    match action {
        TrayAction::Open => super::activate(),
        TrayAction::Exit => super::quit_all(None),
        TrayAction::NewWindow => match most_recent() {
            Some(hwnd) => {
                post_app_message(hwnd, AppMessage::OpenWindow(WindowOpen::Startup));
            }
            None => log::warn!("tray: new window requested but no window is open"),
        },
        // The same mouth as a Jump List click (`ShowFolders`). The receiving side opens it in a
        // new tab, and `bring_to_front` undoes the storing.
        TrayAction::OpenLocation(argument) => match most_recent() {
            Some(hwnd) => {
                post_app_message(
                    hwnd,
                    AppMessage::IpcCommand(IpcCommand::ShowFolders(vec![
                        std::path::PathBuf::from(argument),
                    ])),
                );
            }
            None => log::warn!("tray: location requested but no window is open"),
        },
    }
}
