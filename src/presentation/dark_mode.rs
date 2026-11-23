//! Wrapper for the undocumented Windows dark mode API (uxtheme.dll ordinal functions)
//!
//! Works on Windows 10 1903+ / Windows 11. Does nothing if the API does not exist.
//!
//! Reference ordinals:
//!   104: RefreshImmersiveColorPolicyState
//!   133: AllowDarkModeForWindow(HWND, bool) -> bool
//!   135: SetPreferredAppMode(i32) -> i32
//!   136: FlushMenuThemes
//!
//! SetPreferredAppMode mode values:
//!   0 = Default (treated as light mode)
//!   1 = AllowDark (follows the system setting)
//!   2 = ForceDark (always dark)
//!   3 = ForceLight (always light)

#![warn(clippy::undocumented_unsafe_blocks)]

use std::sync::OnceLock;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{PCSTR, w};

// Ordinal constants of uxtheme.dll
const ORD_REFRESH_IMMERSIVE_COLOR_POLICY_STATE: usize = 104;
const ORD_ALLOW_DARK_MODE_FOR_WINDOW: usize = 133;
const ORD_SET_PREFERRED_APP_MODE: usize = 135;
const ORD_FLUSH_MENU_THEMES: usize = 136;

type FnAllowDarkModeForWindow = unsafe extern "system" fn(HWND, bool) -> bool;
type FnSetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;

/// SetPreferredAppMode mode values
pub mod app_mode {
    pub const DEFAULT: i32 = 0;
    pub const ALLOW_DARK: i32 = 1;
    pub const FORCE_DARK: i32 = 2;
    pub const FORCE_LIGHT: i32 = 3;
}

// Cache the module handle of uxtheme.dll as a usize (avoids a raw pointer for Send + Sync)
static UXTHEME_HANDLE: OnceLock<usize> = OnceLock::new();

fn uxtheme_module() -> Option<windows::Win32::Foundation::HMODULE> {
    let &h = UXTHEME_HANDLE.get_or_init(|| {
        // SAFETY: `w!("uxtheme.dll")` is a static null-terminated UTF-16 string constant.
        //         LoadLibraryExW uses this pointer immediately, so there is no lifetime problem.
        //         Only System32 is searched (#3216), so a uxtheme.dll planted next to the exe is
        //         not picked up.
        //         The returned handle is cast to usize and cached in the OnceLock.
        unsafe {
            match LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
                Ok(h) => h.0 as usize,
                Err(e) => {
                    log::warn!("[dark_mode] Failed to load uxtheme.dll: {e}");
                    0
                }
            }
        }
    });
    if h == 0 {
        None
    } else {
        Some(windows::Win32::Foundation::HMODULE(
            h as *mut std::ffi::c_void,
        ))
    }
}

/// Obtains the function pointer of the specified ordinal.
///
/// # Safety
/// The obtained function pointer must be transmuted and called only as a type that matches the
/// function signature of the corresponding ordinal. If the signature differs, the behavior is
/// undefined.
unsafe fn get_proc(ordinal: usize) -> Option<unsafe extern "system" fn()> {
    let h = uxtheme_module()?;
    // SAFETY: `PCSTR(ordinal as *const u8)` is an idiom equivalent to the MAKEINTRESOURCEA macro.
    //         It is specified in the Windows API documentation, and GetProcAddress guarantees
    //         to interpret a low address (< 0x10000) as an ordinal.
    //         The transmute is a conversion between function pointer types with the same calling
    //         convention and the same size, `unsafe extern "system" fn() -> isize` and
    //         `unsafe extern "system" fn()`, so it is safe.
    #[allow(clippy::fn_to_numeric_cast)]
    unsafe {
        match GetProcAddress(h, PCSTR(ordinal as *const u8)) {
            Some(f) => Some(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                unsafe extern "system" fn(),
            >(f)),
            None => {
                log::warn!("[dark_mode] get_proc(ordinal={ordinal}): NOT FOUND in uxtheme.dll");
                None
            }
        }
    }
}

/// Sets the policy by which the app follows the system's dark mode.
///
/// After being called once at startup (`main.rs`, before window creation), it is set again every
/// time `LayoutController::apply_theme_all` calls it. The mode changes with the theme setting,
/// the system's light/dark switch and entering/leaving high contrast, so the single call at
/// startup is not enough.
///
/// Pass an `app_mode::*` constant as `mode`.
/// - `ALLOW_DARK` : follows the system setting (recommended)
/// - `FORCE_DARK` : always dark
/// - `FORCE_LIGHT` / `DEFAULT` : always light
pub fn set_preferred_app_mode(mode: i32) {
    // SAFETY: The function pointer that get_proc(ORD_SET_PREFERRED_APP_MODE) returns corresponds
    //         to SetPreferredAppMode of ordinal 135, and its signature matches
    //         FnSetPreferredAppMode (unsafe extern "system" fn(i32) -> i32).
    //         The transmute is a cast to that type, so it is safe.
    //         get_proc(ORD_REFRESH_IMMERSIVE_COLOR_POLICY_STATE) is ordinal 104 and its
    //         signature has the same type as unsafe extern "system" fn().
    unsafe {
        if let Some(f) = get_proc(ORD_SET_PREFERRED_APP_MODE) {
            let f: FnSetPreferredAppMode = std::mem::transmute(f);
            let _prev = f(mode);
        } else {
            log::warn!("[dark_mode] SetPreferredAppMode: function not available");
        }
        if let Some(f) = get_proc(ORD_REFRESH_IMMERSIVE_COLOR_POLICY_STATE) {
            // FnRefreshImmersiveColorPolicyState has the same type as unsafe extern "system" fn()
            f();
        } else {
            log::warn!("[dark_mode] RefreshImmersiveColorPolicyState: function not available");
        }
    }
}

/// Allows or forbids applying dark mode to the specified window/control.
///
/// Call it before `SetWindowTheme`.
pub fn allow_dark_mode_for_window(hwnd: HWND, allow: bool) {
    // SAFETY: The function pointer that get_proc(ORD_ALLOW_DARK_MODE_FOR_WINDOW) returns
    //         corresponds to AllowDarkModeForWindow of ordinal 133, and its signature matches
    //         FnAllowDarkModeForWindow (unsafe extern "system" fn(HWND, bool) -> bool).
    //         hwnd is a valid window handle that the caller guarantees.
    unsafe {
        if let Some(f) = get_proc(ORD_ALLOW_DARK_MODE_FOR_WINDOW) {
            let f: FnAllowDarkModeForWindow = std::mem::transmute(f);
            let result = f(hwnd, allow);
            if allow && !result {
                log::trace!(
                    "[dark_mode] AllowDarkModeForWindow returned false for hwnd={:?} \
                     (expected before message loop start; PostMessage retry will succeed)",
                    hwnd.0
                );
            }
        } else {
            log::warn!("[dark_mode] AllowDarkModeForWindow: function not available");
        }
    }
}

/// Flushes the menu themes (call after a mode change)
pub fn flush_menu_themes() {
    // SAFETY: The function pointer that get_proc(ORD_FLUSH_MENU_THEMES) returns corresponds to
    //         FlushMenuThemes of ordinal 136, and its signature has the same type as
    //         unsafe extern "system" fn().
    unsafe {
        if let Some(f) = get_proc(ORD_FLUSH_MENU_THEMES) {
            // FnFlushMenuThemes has the same type as unsafe extern "system" fn()
            f();
        }
    }
}
