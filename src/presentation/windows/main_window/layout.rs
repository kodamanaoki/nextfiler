use crate::presentation::constants::layout;
use crate::presentation::theme::ColorTokens;
use crate::presentation::windows::main_window_layout::MainWindowLayout;
use crate::presentation::windows::window_state::{LayoutController, WindowState};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, MINMAXINFO, SPI_SETCLIENTAREAANIMATION, SPI_SETHIGHCONTRAST, SWP_NOACTIVATE,
    SWP_NOZORDER, SetWindowPos, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_GETMINMAXINFO, WM_PAINT,
    WM_SETTINGCHANGE, WM_SIZE, WM_THEMECHANGED,
};

/// # Safety
///
/// This function is unsafe because it handles Win32 layout messages and performs window coordinate operations.
pub unsafe fn handle(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    state_ptr: *mut WindowState,
) -> Option<LRESULT> {
    match msg {
        WM_SIZE => {
            unsafe {
                MainWindowLayout::layout(
                    hwnd,
                    &mut *state_ptr,
                    (lparam.0 & 0xFFFF) as i32,
                    ((lparam.0 >> 16) & 0xFFFF) as i32,
                );
            }
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
                    icons.update_state(&state.services);
                }
            }
            Some(LRESULT(0))
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            // 子コントロールの隙間に覗く下地。フレームの Mica と隣り合うため、システム色ではなく
            // テーマ追従のトークン（`SolidBackgroundFillColorBase`）で塗る。
            let bg = if state_ptr.is_null() {
                ColorTokens::default().solid_background_base
            } else {
                unsafe { (*state_ptr).ui.theme_state.theme.colors() }.solid_background_base
            };
            let brush = unsafe { CreateSolidBrush(bg) };
            // Mica 帯（#822）が有効なときは、上部ヘッダー帯（`header_band_height`）を塗らずに
            // 延長フレームのグラス（Mica）を残す。子（パンくず／コマンドバー）はこの上へ
            // アルファ付きで描く。非対応 OS では従来どおり全面を不透明で塗る。
            let mut fill = ps.rcPaint;
            if !state_ptr.is_null() {
                let state = unsafe { &*state_ptr };
                // Omnibar 編集中（#833）は実効 Mica が false になり、帯を塗って不透明化する。
                if state.header_mica_effective() {
                    let header = crate::presentation::constants::layout::header_band_height(
                        state.ui.theme_state.theme.dpi,
                    );
                    if fill.top < header {
                        fill.top = header;
                    }
                }
            }
            if fill.bottom > fill.top {
                let _ = unsafe { FillRect(hdc, &fill, brush) };
            }
            let _ = unsafe { DeleteObject(brush.into()) };
            let _ = unsafe { EndPaint(hwnd, &ps) };
            Some(LRESULT(0))
        }
        WM_DPICHANGED => {
            if state_ptr.is_null() {
                return None;
            }
            let dpi = (wparam.0 & 0xFFFF) as u32;
            let rect_ptr = lparam.0 as *const RECT;
            let state = unsafe { &mut *state_ptr };

            // 1. Update state
            state.ui.theme_state.update_dpi(dpi);

            // 2. Re-create fonts
            if let Some(h_font) = state.ui.theme_state.h_font {
                unsafe {
                    let _ = DeleteObject(h_font.into());
                }
            }
            if let Some(ui_font) = state.ui.theme_state.ui_font {
                unsafe {
                    let _ = DeleteObject(ui_font.into());
                }
            }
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

            // 3. Update window position/size (suggested by Windows)
            if !rect_ptr.is_null() {
                let rect = unsafe { *rect_ptr };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }

            // 4. Update child window fonts（Toolbar アイコンも apply_theme_all で再生成される）
            LayoutController::apply_theme_all(state, hwnd);

            // 5c. Update cloud status icons
            if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
                icons.on_dpi_change(dpi);
            }

            // 5b. Update toast manager DPI
            if let Some(toast) = &mut state.ui.toast_manager {
                toast.update_dpi(dpi);
            }

            // 6. Re-layout
            let mut client_rect = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut client_rect);
                MainWindowLayout::layout(
                    hwnd,
                    state,
                    client_rect.right - client_rect.left,
                    client_rect.bottom - client_rect.top,
                );
            }

            // 6b. Recompute cloud icon positions and trigger redraw at new DPI
            if let Some(icons) = &mut state.ui.ui_components.cloud_status_icons {
                icons.update_state(&state.services);
            }

            Some(LRESULT(0))
        }
        // モニターの着脱・解像度変更（#1419）。取り残されたウィンドウをその場で救う。
        // 起動時（`placement::corrected_startup_rect`）と同じ判定を、動作中のこの 1 点でも通す。
        // 判定は「載っていない」ときだけ動かすので、正常な配置には触れない（`DefWindowProc` へ
        // 落として OS 既定の処理も続けさせる）。
        WM_DISPLAYCHANGE => {
            super::placement::ensure_window_reachable(hwnd);
            None
        }
        // ハイコントラストの切り替えはテーマの入れ替えを伴い、`WM_THEMECHANGED` として届く
        // （#905）。`WM_SETTINGCHANGE(SPI_SETHIGHCONTRAST)` と二重に来ることもあるが、
        // `apply_theme_all` は冪等なので重ねて呼んで構わない。
        WM_THEMECHANGED => {
            if state_ptr.is_null() {
                return None;
            }
            let state = unsafe { &mut *state_ptr };
            LayoutController::apply_theme_all(state, hwnd);
            None
        }
        WM_SETTINGCHANGE => {
            if state_ptr.is_null() {
                return None;
            }
            // ハイコントラストの切り替えは wparam が `SPI_SETHIGHCONTRAST`（#905）。
            // lparam の文字列は付かないため、下の "ImmersiveColorSet" 判定では拾えない。
            if wparam.0 as u32 == SPI_SETHIGHCONTRAST.0 {
                let state = unsafe { &mut *state_ptr };
                LayoutController::apply_theme_all(state, hwnd);
                return None;
            }
            // 「アニメーションを表示する」の切り替え（#679 / #682）。子ウィンドウには
            // `WM_SETTINGCHANGE` が届かないので、ここが唯一の入口になる。
            // テーマとは無関係なので `apply_theme_all` は通さない。
            if wparam.0 as u32 == SPI_SETCLIENTAREAANIMATION.0 {
                // hover のフェード（#682）は全コントロールがこの写しを見るので、まず更新する。
                // 各コントロールへ bool を配る配線は要らない（次の hover から新しい値で動く）。
                crate::presentation::motion::refresh_from_system();
                // タイマーを張り直す必要があるスピナー（#679）だけは個別に配る。
                let state = unsafe { &mut *state_ptr };
                LayoutController::refresh_animation_setting(state);
                return None;
            }
            // lparam が "ImmersiveColorSet" を指す場合のみダークモード変更として処理する
            let is_immersive_color_set = if lparam.0 != 0 {
                let ptr = lparam.0 as *const u16;
                let mut len = 0usize;
                while unsafe { *ptr.add(len) } != 0 {
                    len += 1;
                }
                let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                String::from_utf16_lossy(slice) == "ImmersiveColorSet"
            } else {
                false
            };
            if is_immersive_color_set {
                let state = unsafe { &mut *state_ptr };
                LayoutController::apply_theme_all(state, hwnd);
            }
            None
        }
        WM_GETMINMAXINFO => {
            let minmax = lparam.0 as *mut MINMAXINFO;
            if !minmax.is_null() && !state_ptr.is_null() {
                unsafe {
                    let state = &*state_ptr;
                    (*minmax).ptMinTrackSize.x =
                        state.ui.theme_state.theme.scale(layout::MIN_WINDOW_WIDTH);
                    (*minmax).ptMinTrackSize.y =
                        state.ui.theme_state.theme.scale(layout::MIN_WINDOW_HEIGHT);
                }
            }
            Some(LRESULT(0))
        }
        _ => None,
    }
}
