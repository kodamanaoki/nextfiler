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

#![warn(clippy::undocumented_unsafe_blocks)]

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
    let &h = UXTHEME_HANDLE.get_or_init(|| {
        // SAFETY: `w!("uxtheme.dll")` は static な null 終端 UTF-16 文字列定数。
        //         LoadLibraryW はこのポインタをすぐに使用するため有効期間の問題はない。
        //         返されたハンドルは usize にキャストして OnceLock にキャッシュする。
        unsafe {
            match LoadLibraryW(w!("uxtheme.dll")) {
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

/// 指定序数の関数ポインタを取得する。
///
/// # Safety
/// 取得した関数ポインタは、対応する序数の関数シグネチャと一致する型にのみ
/// transmute して呼び出すこと。シグネチャが異なる場合は未定義動作となる。
unsafe fn get_proc(ordinal: usize) -> Option<unsafe extern "system" fn()> {
    let h = uxtheme_module()?;
    // SAFETY: `PCSTR(ordinal as *const u8)` は MAKEINTRESOURCEA マクロと等価な慣用句。
    //         Windows API のドキュメントで規定されており、低位アドレス（< 0x10000）を
    //         序数として解釈するよう GetProcAddress が保証している。
    //         transmute は `unsafe extern "system" fn() -> isize` と
    //         `unsafe extern "system" fn()` という同一呼び出し規約・同一サイズの
    //         関数ポインタ型間の変換であり安全。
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

/// システムのダークモード追随ポリシーを設定する。
///
/// 起動時（`main.rs`、ウィンドウ生成前）に一度呼んだあと、以降は
/// `LayoutController::apply_theme_all` が呼ぶたびに設定し直す。テーマ設定・システムの
/// 明暗切替・ハイコントラストの出入りでモードが変わるため、起動時の 1 回では足りない。
///
/// `mode` には `app_mode::*` 定数を渡す。
/// - `ALLOW_DARK` : システム設定に追随（推奨）
/// - `FORCE_DARK` : 常にダーク
/// - `FORCE_LIGHT` / `DEFAULT` : 常にライト
pub fn set_preferred_app_mode(mode: i32) {
    // SAFETY: get_proc(ORD_SET_PREFERRED_APP_MODE) が返す関数ポインタは序数 135 の
    //         SetPreferredAppMode に対応し、シグネチャは FnSetPreferredAppMode
    //         （unsafe extern "system" fn(i32) -> i32）と一致する。
    //         transmute はその型へのキャストであり安全。
    //         get_proc(ORD_REFRESH_IMMERSIVE_COLOR_POLICY_STATE) は序数 104 で
    //         シグネチャは unsafe extern "system" fn() と同型。
    unsafe {
        if let Some(f) = get_proc(ORD_SET_PREFERRED_APP_MODE) {
            let f: FnSetPreferredAppMode = std::mem::transmute(f);
            let _prev = f(mode);
        } else {
            log::warn!("[dark_mode] SetPreferredAppMode: function not available");
        }
        if let Some(f) = get_proc(ORD_REFRESH_IMMERSIVE_COLOR_POLICY_STATE) {
            // FnRefreshImmersiveColorPolicyState は unsafe extern "system" fn() と同型
            f();
        } else {
            log::warn!("[dark_mode] RefreshImmersiveColorPolicyState: function not available");
        }
    }
}

/// 指定ウィンドウ/コントロールへのダークモード適用を許可または禁止する。
///
/// `SetWindowTheme` の前に呼ぶこと。
pub fn allow_dark_mode_for_window(hwnd: HWND, allow: bool) {
    // SAFETY: get_proc(ORD_ALLOW_DARK_MODE_FOR_WINDOW) が返す関数ポインタは序数 133 の
    //         AllowDarkModeForWindow に対応し、シグネチャは FnAllowDarkModeForWindow
    //         （unsafe extern "system" fn(HWND, bool) -> bool）と一致する。
    //         hwnd は呼び出し元が保証する有効なウィンドウハンドル。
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

/// メニューテーマをフラッシュする（モード変更後に呼ぶ）
pub fn flush_menu_themes() {
    // SAFETY: get_proc(ORD_FLUSH_MENU_THEMES) が返す関数ポインタは序数 136 の
    //         FlushMenuThemes に対応し、シグネチャは unsafe extern "system" fn() と同型。
    unsafe {
        if let Some(f) = get_proc(ORD_FLUSH_MENU_THEMES) {
            // FnFlushMenuThemes は unsafe extern "system" fn() と同型
            f();
        }
    }
}
