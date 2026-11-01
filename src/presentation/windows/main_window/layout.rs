use crate::presentation::constants::layout;
use crate::presentation::glass_buffer::GlassBuffer;
use crate::presentation::theme::ColorTokens;
use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
use crate::presentation::windows::main_window_layout::MainWindowLayout;
use crate::presentation::windows::window_state::{LayoutController, WindowState};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, MINMAXINFO, SIZE_MAXIMIZED, SIZE_RESTORED, SPI_SETCLIENTAREAANIMATION,
    SPI_SETHIGHCONTRAST, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_GETMINMAXINFO, WM_PAINT, WM_SETTINGCHANGE, WM_SIZE, WM_THEMECHANGED,
};

/// The allocation of the two fills that the parent window's `WM_PAINT` makes on the backdrop.
///
/// The header band (#822) is the glass of the extended frame, so it is **alpha 0**; below it the
/// fill is the **opaque** theme token. The way of painting thus changes within one update
/// rectangle. It does not touch Win32, so it can be unit tested.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BackdropPlan {
    /// The rectangle to return to alpha 0 (so that Mica shows through).
    glass: Option<RECT>,
    /// The rectangle to paint with `solid_background_base`.
    opaque: Option<RECT>,
}

impl BackdropPlan {
    /// The allocation when Mica is not effective (an unsupported OS, or the Omnibar being edited,
    /// #833). All of it goes to the opaque side.
    fn all_opaque(rc_paint: RECT) -> Self {
        Self {
            glass: None,
            opaque: non_empty(rc_paint),
        }
    }

    /// Allocates `rc_paint` (the update rectangle of `BeginPaint`) to the band and to the area
    /// below it. `header_height` is `WindowState::header_band_height()` (which includes the
    /// shrinkage when the toolbar is hidden).
    ///
    /// The point is that **glass is returned also when only the inside of the band is invalid (an
    /// update of just the 2-3px gap)**. If this were "paint nothing when it is the band", the gap
    /// left after a child shrinks would be repainted by no one and would stay as a stale paint
    /// (#2034).
    fn of(rc_paint: RECT, header_height: i32, mica_effective: bool) -> Self {
        if !mica_effective {
            return Self::all_opaque(rc_paint);
        }
        let glass = RECT {
            bottom: rc_paint.bottom.min(header_height),
            ..rc_paint
        };
        let opaque = RECT {
            top: rc_paint.top.max(header_height),
            ..rc_paint
        };
        Self {
            glass: non_empty(glass),
            opaque: non_empty(opaque),
        }
    }
}

/// Returns only a rectangle that has area. An empty one gives `None` (neither `FillRect` nor
/// `BitBlt` is called).
fn non_empty(rc: RECT) -> Option<RECT> {
    (rc.right > rc.left && rc.bottom > rc.top).then_some(rc)
}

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
            // The body is [`LayoutController::apply_size`]. A caller that wants to redo the layout
            // actively (a change of the number of panes or tabs) does not send `WM_SIZE` to its
            // own window but calls the same function directly (#1896: sending it would make the
            // caller's `&mut WindowState` overlap the borrow made here).
            if !state_ptr.is_null() {
                let state = unsafe { &mut *state_ptr };
                LayoutController::apply_size(
                    state,
                    hwnd,
                    (lparam.0 & 0xFFFF) as i32,
                    ((lparam.0 >> 16) & 0xFFFF) as i32,
                );
                // Restoring from minimized (#2206). When tray storage is disabled, `SC_MINIMIZE`
                // minimizes normally, and the toasts during that time are held pending by
                // `ToastManager`. A restore does not change `WS_VISIBLE`, so `WM_SHOWWINDOW` (the
                // signal of #2200) does not arrive; whether the window is brought back by the
                // taskbar (`SC_RESTORE`), by `ShowWindow(SW_RESTORE)`
                // (`resident::bring_to_front`) or by `SetWindowPlacement`, all of them merge
                // into `WM_SIZE(SIZE_RESTORED)` here (`SIZE_MAXIMIZED` if it was minimized from
                // maximized) (measured. `WM_SYSCOMMAND(SC_RESTORE)` reaches only the taskbar
                // route). At the time it arrives `IsIconic` is false and the rectangle is already
                // restored, so calling `flush_pending` right here would also work.
                // **Posting** is still used, as with `WM_SHOWWINDOW`, to keep the receiver to
                // the single arm of `ToastsFlushRequested` (the purpose is not to avoid a
                // borrow: this arm has already made `&mut *state_ptr` for `apply_size`, a form
                // accepted in #1896). It also arrives every frame during a drag resize, so
                // nothing is posted when nothing is pending.
                let size_kind = wparam.0 as u32;
                if (size_kind == SIZE_RESTORED || size_kind == SIZE_MAXIMIZED)
                    && state
                        .ui
                        .toast_manager
                        .as_ref()
                        .is_some_and(|toast| toast.has_pending())
                {
                    post_app_message(hwnd, AppMessage::ToastsFlushRequested);
                }
            }
            Some(LRESULT(0))
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            // The backdrop that shows in the gaps between child controls. It sits next to the
            // frame's Mica, so it is painted not with a system color but with the token that
            // follows the theme (`SolidBackgroundFillColorBase`).
            let bg = if state_ptr.is_null() {
                ColorTokens::default().solid_background_base
            } else {
                unsafe { (*state_ptr).ui.theme_state.theme.colors() }.solid_background_base
            };
            let brush = unsafe { CreateSolidBrush(bg) };
            let plan = if state_ptr.is_null() {
                BackdropPlan::all_opaque(ps.rcPaint)
            } else {
                let state = unsafe { &*state_ptr };
                // While the Omnibar is being edited (#833) the effective Mica is false, and the
                // band is painted to make it opaque. The shrinkage when the toolbar is hidden
                // (#1505) is taken from the same accessor. If only this place had the old
                // height, the row of the command bar that disappeared would stay as unpainted
                // glass.
                BackdropPlan::of(
                    ps.rcPaint,
                    state.header_band_height(),
                    state.header_mica_effective(),
                )
            };
            // The band (#822) is **returned** to alpha 0. "Skip it without painting" is not
            // enough — that form leans on the zero initialization right after creation, so when
            // the DPI changes and the children shrink, the alpha-255 pixels that the children
            // wrote at the previous DPI are left in the gaps (top and bottom margins, row gaps,
            // left and right margins) and never disappear (#2034. Even a full `InvalidateRect`
            // does not clear them, because no one paints here).
            // GDI's `FillRect` does not write alpha, so the only way back to transparent is a
            // `BitBlt` between two 32bpp surfaces, i.e. a transfer of a zero-initialized buffer
            // (the table in the module doc of `glass_buffer`).
            if let Some(glass) = plan.glass {
                let (w, h) = (glass.right - glass.left, glass.bottom - glass.top);
                if let Some(buf) = unsafe { GlassBuffer::begin(hdc, w, h) } {
                    unsafe { buf.commit_at(hdc, glass.left, glass.top) };
                }
            }
            if let Some(opaque) = plan.opaque {
                let _ = unsafe { FillRect(hdc, &opaque, brush) };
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

            // 1b. Reattach the title bar and taskbar icons at the size of the new DPI (#2193).
            // Without that, going from 144 to 96 DPI gives a picture that shrank 24px to 16px
            // (or, the other way, enlarged).
            unsafe { crate::presentation::icon_helper::apply_app_icon(hwnd, dpi) };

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

            // 4. Update child window fonts (the Toolbar icons are also regenerated by
            //    apply_theme_all)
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
        // Monitors plugged or unplugged, or a resolution change (#1419). Rescues a window that was
        // left stranded, on the spot. The same decision as at startup (`placement::startup_rect`)
        // is also run at this one point while the app is running. The decision acts only when the
        // window "is not on any monitor", so a normal placement is untouched (it falls through to
        // `DefWindowProc` so that the OS default handling continues too).
        WM_DISPLAYCHANGE => {
            super::placement::ensure_window_reachable(hwnd);
            None
        }
        // Switching high contrast replaces the theme and arrives as `WM_THEMECHANGED` (#905). It
        // can also arrive twice together with `WM_SETTINGCHANGE(SPI_SETHIGHCONTRAST)`, but
        // `apply_theme_all` is idempotent, so calling it again is harmless.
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
            // For a high-contrast switch, wparam is `SPI_SETHIGHCONTRAST` (#905). No string comes
            // with lparam, so the "ImmersiveColorSet" check below does not catch it.
            if wparam.0 as u32 == SPI_SETHIGHCONTRAST.0 {
                let state = unsafe { &mut *state_ptr };
                LayoutController::apply_theme_all(state, hwnd);
                return None;
            }
            // The "Show animations" switch (#679 / #682). `WM_SETTINGCHANGE` does not reach child
            // windows, so this is the only entry point. It has nothing to do with the theme, so
            // it does not go through `apply_theme_all`.
            if wparam.0 as u32 == SPI_SETCLIENTAREAANIMATION.0 {
                // The hover fade (#682) is read from this copy by every control, so update it
                // first. No wiring to hand a bool to each control is needed (the next hover runs
                // with the new value).
                crate::presentation::motion::refresh_from_system();
                // Only the spinners (#679), whose timers must be set again, are notified
                // individually.
                let state = unsafe { &mut *state_ptr };
                LayoutController::refresh_animation_setting(state);
                return None;
            }
            // Treat it as a dark mode change only when lparam points at "ImmersiveColorSet"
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A window with a client width of 800; the band height is the 96 DPI default (68px).
    const BAND: i32 = 68;

    fn rc(top: i32, bottom: i32) -> RECT {
        RECT {
            left: 0,
            top,
            right: 800,
            bottom,
        }
    }

    /// **Even when only a gap of the band becomes invalid, that gap is returned to glass
    /// (#2034).**
    ///
    /// The gap between the breadcrumb row and the command bar row (`HEADER_ROW_GAP`) is only 2px
    /// at 96 DPI, and lowering the DPI shrinks the children and exposes it. The old
    /// implementation did nothing on the grounds that "if the update rectangle is inside the
    /// band there is nothing to paint", and the alpha-255 pixels that the children wrote at the
    /// previous DPI stayed. This is why even a full `InvalidateRect` did not clear them, so this
    /// pins that **glass is returned even for an update of only the inside of the band**.
    #[test]
    fn the_band_is_cleared_to_glass_even_when_only_a_gap_is_invalid() {
        let gap = rc(28, 30); // HEADER_ROW_GAP (96 DPI)
        let plan = BackdropPlan::of(gap, BAND, true);

        assert_eq!(
            plan.glass,
            Some(gap),
            "the gap of the band was not returned to glass"
        );
        assert_eq!(
            plan.opaque, None,
            "the area below the band was not invalidated"
        );
    }

    /// An update rectangle that spans the band splits at the bottom edge of the band.
    #[test]
    fn the_backdrop_splits_at_the_band_bottom() {
        let plan = BackdropPlan::of(rc(0, 400), BAND, true);

        assert_eq!(plan.glass, Some(rc(0, BAND)));
        assert_eq!(plan.opaque, Some(rc(BAND, 400)));
    }

    /// An update of only the area below the band does not touch the band (avoiding a transfer of
    /// the whole band every time).
    #[test]
    fn the_backdrop_leaves_the_band_alone_below_it() {
        let below = rc(BAND, 400);
        let plan = BackdropPlan::of(below, BAND, true);

        assert_eq!(
            plan.glass, None,
            "cleared even though it is outside the band"
        );
        assert_eq!(plan.opaque, Some(below));
    }

    /// When Mica is not effective (an unsupported OS, or the Omnibar being edited, #833), all of
    /// it is opaque. If glass were returned here, a hole would open in the band that was supposed
    /// to be made opaque, and the area behind the COMBOBOX would show through.
    #[test]
    fn the_whole_backdrop_is_opaque_without_mica() {
        for r in [rc(0, 400), rc(28, 30), rc(BAND, 400)] {
            let plan = BackdropPlan::of(r, BAND, false);
            assert_eq!(
                plan.glass, None,
                "returned to glass although Mica is off: {r:?}"
            );
            assert_eq!(plan.opaque, Some(r), "{r:?}");
        }
    }

    /// An update rectangle with no area paints nothing (neither `FillRect` nor `BitBlt` is
    /// called).
    #[test]
    fn an_empty_update_rect_paints_nothing() {
        let empty = rc(30, 30);
        for mica in [true, false] {
            let plan = BackdropPlan::of(empty, BAND, mica);
            assert_eq!(plan.glass, None, "mica={mica}");
            assert_eq!(plan.opaque, None, "mica={mica}");
        }
    }
}
