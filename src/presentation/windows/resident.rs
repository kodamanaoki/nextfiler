//! Resident operation (#1441): tray storage, the global hotkey and the tray menu.
//!
//! All three are **one per process**, not per window (they survive whichever window of the
//! multi-window setup, #798, is closed). So, like [`window_registry`](super::window_registry),
//! they are held in a static ledger, and the Win32 entry point is gathered into one **hidden
//! top-level window** separate from the main window ([`host`], class `NextFilerResidentHost`) —
//! the tray icon callback, `WM_HOTKEY` and `TaskbarCreated` are all delivered to the "registered
//! HWND", so if the main window owned them, both the icon and the hotkey would disappear the
//! moment that window was closed.
//!
//! ## Consistency with multiple windows
//!
//! - **Storing** means "`SW_HIDE` the window". It stays in the ledger, so it can still be the IPC
//!   destination (`most_recent`), but the front-activation junction [`bring_to_front`] undoes the
//!   hiding, so a `ShowFolders` that reaches a hidden window is shown on screen as it is.
//! - **Restoring** (hotkey / tray click / "Open") is "show every hidden window, then bring the
//!   most recently active window to the front" ([`activate`]).
//! - **Only the hotkey toggles** (#2192): pressed while the main window is in front, it stores
//!   all windows instead, provided storing is in effect ([`on_hotkey`]). The tray click and
//!   "Open" do not toggle back and forth — the click arrives after the foreground has moved to
//!   the taskbar, and "Open" is chosen while the windows are hidden, so switching would make no
//!   sense.
//! - **Quitting** ("Exit" in the menu bar / "Exit" in the tray) goes through one place,
//!   [`quit_all`] — it first raises the quit mark and then posts `WM_CLOSE` to every window.
//!   Without the mark, while storing is in effect all windows would merely hide and the process
//!   would not end.
//!
//! ## Junction of the closing entry points
//!
//! The × button / `Alt+F4` (`DefWindowProc` → `WM_CLOSE`), `IDM_FILE_EXIT` (posting `WM_CLOSE`),
//! the `Esc` quit confirmation (sending `WM_CLOSE`) and minimizing (`WM_SYSCOMMAND` /
//! `SC_MINIMIZE`) all consult [`CloseDisposition::decide`] in `lifecycle.rs`. Only the hotkey
//! round trip (#2192) re-consults the same decision in the `HideToTrayRequested` arm of
//! `app_messages.rs` and then enters `hide_to_tray` (there is no destroying side). A route that
//! calls `DestroyWindow` directly on the main window anywhere else would slip past storing.
//!
//! ## Applying settings
//!
//! [`apply`] is called both at startup (`main`) and when settings change
//! (`on_settings_changed`, which is distributed to all windows and so is called once per
//! window), and is **idempotent** — it compares with the previously applied state and reflects
//! only the difference to the OS.

pub mod host;
pub mod tray_menu;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Foundation::HWND;

use crate::domain::config::AppConfig;
use crate::presentation::keyboard::binding::Chord;
use crate::presentation::keyboard::global_hotkey::{HotkeyRejection, parse_global_hotkey};
use crate::presentation::windows::shared_services::SharedServices;

/// "The tray icon is **actually showing**". `lifecycle.rs` reads it on every `WM_CLOSE` /
/// `SC_MINIMIZE`. It is tied to the icon's real existence, not to the config's `tray = true` —
/// hiding while `Shell_NotifyIconW(NIM_ADD)` has failed (for example right after sign-in) would
/// create a window with no way to bring it back.
static TRAY_ENABLED: AtomicBool = AtomicBool::new(false);
/// Raised by [`quit_all`]. A `WM_CLOSE` after it is raised destroys instead of storing.
static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);
/// The state last reflected to the OS by [`apply`]. The basis of the difference check.
static APPLIED: Mutex<Applied> = Mutex::new(Applied {
    tray: false,
    hotkey: None,
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Applied {
    tray: bool,
    hotkey: Option<Chord>,
}

fn applied() -> std::sync::MutexGuard<'static, Applied> {
    // The contents are two `Copy` fields, and nothing that could panic runs in between. Sound even
    // if poisoned.
    APPLIED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What to do with the main window that received `WM_CLOSE` / a minimize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDisposition {
    /// Hide it (store it in the tray). The window stays in the ledger and the process continues.
    Hide,
    /// Destroy it (as before).
    Destroy,
}

impl CloseDisposition {
    /// Hide only when storing is enabled and no quit has been requested.
    pub fn decide(tray_enabled: bool, quit_pending: bool) -> Self {
        if tray_enabled && !quit_pending {
            Self::Hide
        } else {
            Self::Destroy
        }
    }

    /// Decides from the current settings and quit request (the entry point for `lifecycle.rs`).
    pub fn current() -> Self {
        Self::decide(
            TRAY_ENABLED.load(Ordering::Relaxed),
            QUIT_REQUESTED.load(Ordering::Relaxed),
        )
    }
}

/// An item that [`apply`] could not reflect to the OS. The caller turns it into a log / toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyFailure {
    /// The config's `hotkey` does not pass validation (it is not registered).
    HotkeyInvalid {
        value: String,
        reason: HotkeyRejection,
    },
    /// `RegisterHotKey` failed (another app holds the same chord, etc.).
    HotkeyRegisterFailed { chord: String },
    /// The tray icon could not be shown (`Shell_NotifyIconW` failed).
    TrayIconFailed,
}

/// Ownership of the host window. `Drop` cleans up the icon, the hotkey and the window. `main`
/// declares it **after** the `ui_thread::init` guard (so it is dropped first).
pub struct ResidentGuard {
    _private: (),
}

impl Drop for ResidentGuard {
    fn drop(&mut self) {
        host::teardown();
        *applied() = Applied {
            tray: false,
            hotkey: None,
        };
    }
}

/// Builds the host window. Call it **once on the UI thread, before building any window**. The
/// material for the tray menu (history, pins, settings) is drawn from `shared`.
pub fn init(shared: Arc<SharedServices>) -> ResidentGuard {
    host::create(shared);
    ResidentGuard { _private: () }
}

/// Reflects the config's `[resident]` to the OS (idempotent). The return value is the items that
/// could not be reflected.
///
/// When the tray is switched **off**, all the stored windows are shown — if they stayed hidden,
/// the means of restoring them (the icon) would be gone and they could never be brought out
/// again.
pub fn apply(config: &AppConfig) -> Vec<ApplyFailure> {
    let mut failures = Vec::new();
    let want_tray = config.tray_enabled();
    let want_hotkey = match config.global_hotkey() {
        None => None,
        Some(value) => match parse_global_hotkey(value) {
            Ok(chord) => Some(chord),
            Err(reason) => {
                failures.push(ApplyFailure::HotkeyInvalid {
                    value: value.to_string(),
                    reason,
                });
                None
            }
        },
    };

    let before = *applied();
    let mut after = before;
    // It acts on the difference between "wanted" and "showing". If it could not be shown last time
    // (`after.tray` stayed false), it is shown again on the next `apply`. The re-showing after an
    // Explorer restart is done by the host (`TaskbarCreated`), which reports the result through
    // [`note_tray_icon_shown`].
    if want_tray {
        if !before.tray {
            if host::add_tray_icon() {
                after.tray = true;
            } else {
                failures.push(ApplyFailure::TrayIconFailed);
            }
        }
    } else {
        // Lower the "wanted" flag even if the icon is not showing (so that, when it is switched
        // off after failing to show, `TaskbarCreated` does not look only at the wanted flag and
        // show it again).
        host::remove_tray_icon();
        after.tray = false;
        if before.tray {
            show_hidden_windows();
        }
    }
    if before.hotkey != want_hotkey {
        if before.hotkey.is_some() {
            host::unregister_hotkey();
            after.hotkey = None;
        }
        if let Some(chord) = want_hotkey {
            if host::register_hotkey(chord) {
                after.hotkey = Some(chord);
            } else {
                // `after.hotkey` stays `None` — if the other app lets go, it goes through on the
                // next `apply` (on every settings change). An intended retry.
                failures.push(ApplyFailure::HotkeyRegisterFailed {
                    chord: crate::presentation::keyboard::binding::parse::format_chord(chord),
                });
            }
        }
    }
    // Hiding is allowed only while the icon is showing.
    TRAY_ENABLED.store(after.tray, Ordering::Relaxed);
    *applied() = after;
    failures
}

/// Reflects that the host managed to re-show the icon on `TaskbarCreated` (or that it can no
/// longer be shown). "May we hide" is tied to the icon's real existence, so without passing
/// through here the × after a restart would stay stuck on the destroying side (or the side that
/// cannot be restored).
///
/// When it could not be re-shown, **the windows that were stored from before the restart are
/// shown** (the same route as switching the tray off). If they stayed hidden without an icon,
/// they could not be restored from the UI when no hotkey is set (PR #2185 review).
pub(crate) fn note_tray_icon_shown(shown: bool) {
    TRAY_ENABLED.store(shown, Ordering::Relaxed);
    applied().tray = shown;
    if !shown {
        show_hidden_windows();
    }
}

/// Whether the tray icon is showing (i.e. whether storing is in effect).
pub fn tray_enabled() -> bool {
    TRAY_ENABLED.load(Ordering::Relaxed)
}

/// Raises the quit mark. A `WM_CLOSE` from then on destroys instead of storing.
pub fn request_quit() {
    QUIT_REQUESTED.store(true, Ordering::Relaxed);
}

/// Ends the process, i.e. closes **all windows**. The junction of "Exit" in the menu bar and
/// "Exit" in the tray.
///
/// **Posts** `WM_CLOSE` to the windows listed in the ledger (calling `DestroyWindow` synchronously
/// while holding `&mut WindowState` makes `WM_DESTROY` drop that state with `Box::from_raw`).
/// `extra` is a window that should be closed even if it is not in the ledger (the caller itself).
pub fn quit_all(extra: Option<HWND>) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    request_quit();
    let mut targets = super::window_registry::all();
    if let Some(window) = extra
        && !window.0.is_null()
        && !targets.contains(&window)
    {
        targets.push(window);
    }
    for hwnd in targets {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Shows every hidden window and brings the most recently active one to the front. The junction
/// of the hotkey, the tray click and "Open".
pub fn activate() {
    show_hidden_windows();
    if let Some(hwnd) = super::window_registry::most_recent() {
        unsafe { bring_to_front(hwnd) };
    }
}

/// What to do when the global hotkey is pressed (#2192).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    /// Show the hidden windows and bring them to the front ([`activate`]).
    Activate,
    /// Store all windows in the tray ([`hide_all`]).
    Hide,
}

impl HotkeyAction {
    /// Hide only when the main window is in front and storing is in effect (the icon is showing).
    ///
    /// Hiding while storing is not in effect would create a window whose only way back is the
    /// hotkey (the same reason `apply` shows all windows when the tray is switched off). Hiding
    /// while the window is not in front would make it vanish when the user meant to call it up
    /// from another app.
    pub fn decide(main_window_in_front: bool, tray_enabled: bool) -> Self {
        if main_window_in_front && tray_enabled {
            Self::Hide
        } else {
            Self::Activate
        }
    }
}

/// The entry point of `WM_HOTKEY`. Stores if the main window is in front, otherwise brings it to
/// the front (the round trip, #2192).
///
/// "In front" means `GetForegroundWindow()` is **a main window in the ledger itself**. If a modal
/// dialog or the job list is in front, it falls to the bring-to-front side — so as not to create
/// the form where only the main window hides and the dialog is left on screen (`SW_HIDE` does not
/// cascade to owned popups, #2200). When a window that is not in front is showing a modal
/// (multiple windows), the receiving side (the `HideToTrayRequested` arm) excludes just that
/// window with `IsWindowEnabled`.
pub fn on_hotkey() {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let foreground = unsafe { GetForegroundWindow() };
    let in_front = super::window_registry::contains(foreground);
    match HotkeyAction::decide(in_front, tray_enabled()) {
        HotkeyAction::Activate => {
            log::info!("[resident] hotkey pressed; activating");
            activate();
        }
        HotkeyAction::Hide => {
            log::info!("[resident] hotkey pressed while in front; hiding to tray");
            hide_all();
        }
    }
}

/// Stores every visible main window in the tray.
///
/// What hides is the main window itself (`hide_to_tray` in `lifecycle.rs`, with a config save),
/// and from here an `AppMessage::HideToTrayRequested` is **posted** — the host window's wnd_proc
/// has no `WindowState` and may be reached during the modal loop of a popup menu, so it cannot
/// touch the main window's state synchronously (the same as [`quit_all`]). The receiving side
/// re-consults `CloseDisposition`, so it does not hide even if the icon vanished between the
/// post and the delivery (e.g. it could not be re-shown on `TaskbarCreated`). The receiving side
/// also excludes windows held down by a modal (`IsWindowEnabled` is false) — unlike × / minimize,
/// a post also reaches a disabled window, so hiding it as is would leave only the dialog floating
/// on screen.
///
/// The order is
/// [`window_registry::end_session_save_order`](super::window_registry::end_session_save_order) (the
/// most recently active window last) — in `save_config` the window written later decides
/// `[window]`, so this matches "the window closed last is the default for the next launch" (#798).
fn hide_all() {
    use super::main_window::app_message::{AppMessage, post_app_message};
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    for hwnd in super::window_registry::end_session_save_order() {
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            post_app_message(hwnd, AppMessage::HideToTrayRequested);
        }
    }
}

/// Shows the windows that were stored (does not bring them to the front).
fn show_hidden_windows() {
    use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, SW_SHOW, ShowWindow};
    for hwnd in super::window_registry::all() {
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
        }
    }
}

/// Brings the main window to the front. If it is stored (hidden) it is shown, and if it is
/// minimized it is restored and then moved to the top.
///
/// The junction of the 4 IPC arms (`ShowFolders` / `ShowItems` / `ShowItemProperties` /
/// `Activate`) and [`activate`]. **This is the only place that undoes hiding** —
/// `SetForegroundWindow` has no effect on a hidden window, so a front-activation that does not go
/// through here silently misses while stored in the tray.
///
/// # Safety
/// Unsafe because it performs Win32 window operations. Call it from the UI thread.
pub unsafe fn bring_to_front(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// It hides only when "storing is enabled" and "no quit has been requested". Hiding after a
    /// quit request would merely hide all windows without ending the process, and when storing is
    /// disabled it destroys as before.
    #[test]
    fn close_hides_only_while_tray_is_on_and_no_quit_is_pending() {
        assert_eq!(
            CloseDisposition::decide(true, false),
            CloseDisposition::Hide
        );
        assert_eq!(
            CloseDisposition::decide(true, true),
            CloseDisposition::Destroy
        );
        assert_eq!(
            CloseDisposition::decide(false, false),
            CloseDisposition::Destroy
        );
        assert_eq!(
            CloseDisposition::decide(false, true),
            CloseDisposition::Destroy
        );
    }

    /// The hotkey hides only when "a main window is in front" and "storing is in effect"
    /// (#2192). Hiding while storing is not in effect creates a window whose only way back is the
    /// hotkey, and hiding while it is not in front makes it vanish when the user meant to call it
    /// up from another app.
    #[test]
    fn hotkey_hides_only_when_a_main_window_is_in_front_and_tray_is_on() {
        assert_eq!(HotkeyAction::decide(true, true), HotkeyAction::Hide);
        assert_eq!(HotkeyAction::decide(true, false), HotkeyAction::Activate);
        assert_eq!(HotkeyAction::decide(false, true), HotkeyAction::Activate);
        assert_eq!(HotkeyAction::decide(false, false), HotkeyAction::Activate);
    }

    /// **The `WM_HOTKEY` arm calls the round-trip entry point (`on_hotkey`), and the arm that
    /// receives the store request re-consults `CloseDisposition` before hiding** (the wiring of
    /// #2192).
    ///
    /// If the former goes back to `activate()`, only the round trip disappears and every unit test
    /// still passes. If the latter drops the re-consulting, a request whose icon vanished between
    /// the post and the delivery (it could not be re-shown on `TaskbarCreated`) creates a window
    /// with no way back — that gap is invisible without creating it on a real machine, so it is
    /// pinned here.
    #[test]
    fn the_hotkey_arm_toggles_and_the_hide_request_rechecks_the_disposition() {
        let host = crate::source_of!("resident/host.rs");
        let arm = host
            .find("            WM_HOTKEY => {")
            .expect("the host window has no `WM_HOTKEY` arm");
        let arm_body = &host[arm..];
        let end = arm_body.find("\n            }\n").expect("end of the arm");
        let arm_body = &arm_body[..end];
        assert!(
            arm_body.contains("super::on_hotkey()"),
            "the `WM_HOTKEY` arm does not call `on_hotkey` (no round trip)"
        );
        assert!(
            !arm_body.contains("activate()"),
            "the `WM_HOTKEY` arm calls `activate` directly (it does not hide while in front)"
        );

        let handler = crate::source_of!("main_window/app_messages.rs");
        let arm = handler
            .find("AppMessage::HideToTrayRequested =>")
            .expect("no `HideToTrayRequested` arm");
        let arm_body = &handler[arm..];
        let end = arm_body.find("\n            }\n").expect("end of the arm");
        let arm_body = &arm_body[..end];
        let recheck = arm_body.find("CloseDisposition::current()").expect(
            "the `HideToTrayRequested` arm does not re-consult `CloseDisposition::current()`",
        );
        let hide = arm_body
            .find("hide_to_tray(")
            .expect("the `HideToTrayRequested` arm does not call `hide_to_tray`");
        assert!(
            recheck < hide,
            "the re-consulting comes after `hide_to_tray` (checking after hiding is too late)"
        );
        // A disabled window (held down by a modal) is not hidden. × / minimize are user input and
        // do not reach a disabled window, but a post does — dropping this makes only the dialog
        // float on screen with multiple windows.
        let enabled = arm_body
            .find("IsWindowEnabled(hwnd)")
            .expect("the `HideToTrayRequested` arm does not look at `IsWindowEnabled`");
        assert!(
            enabled < hide,
            "the `IsWindowEnabled` check comes after `hide_to_tray`"
        );
    }

    /// Even with no host window (headless), the config copy and validation are performed, and an
    /// invalid hotkey is returned with its reason. Nothing is reflected to the OS.
    #[test]
    fn apply_reports_an_invalid_hotkey_without_a_host() {
        use crate::domain::config::ResidentConfig;
        let config = AppConfig {
            resident: Some(ResidentConfig {
                tray: None,
                hotkey: Some("Ctrl+Shift+E".to_string()),
            }),
            ..Default::default()
        };
        let failures = apply(&config);
        assert_eq!(
            failures,
            vec![ApplyFailure::HotkeyInvalid {
                value: "Ctrl+Shift+E".to_string(),
                reason: HotkeyRejection::Reserved,
            }]
        );
        assert_eq!(applied().hotkey, None, "an invalid chord is not registered");
    }
}
