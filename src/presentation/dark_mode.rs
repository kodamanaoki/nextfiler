//! Windows 非公開ダークモード API（uxtheme.dll 序数関数）のラッパー
//!
//! Windows 10 1903+ / Windows 11 で動作する。API が存在しない場合は何もしない。
//!
//! 参考序数:
//!   104: RefreshImmersiveColorPolicyState
//!   133: AllowDarkModeForWindow(HWND, bool) -> bool
//!   135: SetPreferredAppMode(i32) -> i32
//!   136: FlushMenuThemes
//!
//! SetPreferredAppMode のモード値:
//!   0 = Default (ライトモード扱い)
//!   1 = AllowDark (システム設定に追随)
//!   2 = ForceDark (常にダーク)
//!   3 = ForceLight (常にライト)

use std::sync::OnceLock;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCSTR, w};

// uxtheme.dll の序数定数
const ORD_REFRESH_IMMERSIVE_COLOR_POLICY_STATE: usize = 104;
const ORD_ALLOW_DARK_MODE_FOR_WINDOW: usize = 133;
const ORD_SET_PREFERRED_APP_MODE: usize = 135;
const ORD_FLUSH_MENU_THEMES: usize = 136;

type FnAllowDarkModeForWindow = unsafe extern "system" fn(HWND, bool) -> bool;
type FnSetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;

/// SetPreferredAppMode のモード値
pub mod app_mode {
    pub const DEFAULT: i32 = 0;
    pub const ALLOW_DARK: i32 = 1;
    pub const FORCE_DARK: i32 = 2;
    pub const FORCE_LIGHT: i32 = 3;
}

// uxtheme.dll のモジュールハンドルを usize でキャッシュ（Send + Sync のため生ポインタ回避）
static UXTHEME_HANDLE: OnceLock<usize> = OnceLock::new();

fn uxtheme_module() -> Option<windows::Win32::Foundation::HMODULE> {
    let &h = UXTHEME_HANDLE.get_or_init(|| unsafe {
        match LoadLibraryW(w!("uxtheme.dll")) {
            Ok(h) => {
                log::debug!("[dark_mode] uxtheme.dll loaded: {:?}", h.0);
                h.0 as usize
            }
            Err(e) => {
                log::warn!("[dark_mode] Failed to load uxtheme.dll: {e}");
                0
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

/// 指定序数の関数ポインタを取得する
unsafe fn get_proc(ordinal: usize) -> Option<unsafe extern "system" fn()> {
    let h = uxtheme_module()?;
    // GetProcAddress に序数を渡す: MAKEINTRESOURCEA と同等
    #[allow(clippy::fn_to_numeric_cast)]
    unsafe {
        match GetProcAddress(h, PCSTR(ordinal as *const u8)) {
            Some(f) => {
                log::debug!("[dark_mode] get_proc(ordinal={ordinal}): found");
                Some(std::mem::transmute::<
                    unsafe extern "system" fn() -> isize,
                    unsafe extern "system" fn(),
                >(f))
            }
            None => {
                log::warn!("[dark_mode] get_proc(ordinal={ordinal}): NOT FOUND in uxtheme.dll");
                None
            }
        }
    }
}

/// アプリ起動時に一度呼ぶ。システムのダークモード追随ポリシーを設定する。
///
/// `mode` には `app_mode::*` 定数を渡す。
/// - `ALLOW_DARK` : システム設定に追随（推奨）
/// - `FORCE_DARK` : 常にダーク
/// - `FORCE_LIGHT` / `DEFAULT` : 常にライト
pub fn set_preferred_app_mode(mode: i32) {
    log::debug!("[dark_mode] set_preferred_app_mode(mode={mode})");
    unsafe {
        if let Some(f) = get_proc(ORD_SET_PREFERRED_APP_MODE) {
            let f: FnSetPreferredAppMode = std::mem::transmute(f);
            let prev = f(mode);
            log::debug!("[dark_mode] SetPreferredAppMode({mode}) -> previous_mode={prev}");
        } else {
            log::warn!("[dark_mode] SetPreferredAppMode: function not available");
        }
        if let Some(f) = get_proc(ORD_REFRESH_IMMERSIVE_COLOR_POLICY_STATE) {
            // FnRefreshImmersiveColorPolicyState は unsafe extern "system" fn() と同型
            f();
            log::debug!("[dark_mode] RefreshImmersiveColorPolicyState: called");
        } else {
            log::warn!("[dark_mode] RefreshImmersiveColorPolicyState: function not available");
        }
    }
}

/// 指定ウィンドウ/コントロールへのダークモード適用を許可または禁止する。
///
/// `SetWindowTheme` の前に呼ぶこと。
pub fn allow_dark_mode_for_window(hwnd: HWND, allow: bool) {
    unsafe {
        if let Some(f) = get_proc(ORD_ALLOW_DARK_MODE_FOR_WINDOW) {
            let f: FnAllowDarkModeForWindow = std::mem::transmute(f);
            let result = f(hwnd, allow);
            log::debug!(
                "[dark_mode] AllowDarkModeForWindow(hwnd={:?}, allow={allow}) -> {result}",
                hwnd.0
            );
            if allow && !result {
                log::warn!(
                    "[dark_mode] AllowDarkModeForWindow returned false for hwnd={:?} \
                     (g_darkModeSupported may be false — OS dark mode support unavailable)",
                    hwnd.0
                );
            }
        } else {
            log::warn!("[dark_mode] AllowDarkModeForWindow: function not available");
        }
    }
}

/// メニューテーマをフラッシュする（モード変更後に呼ぶ）
pub fn flush_menu_themes() {
    unsafe {
        if let Some(f) = get_proc(ORD_FLUSH_MENU_THEMES) {
            // FnFlushMenuThemes は unsafe extern "system" fn() と同型
            f();
        }
    }
}
