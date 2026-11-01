//! Recovering a window position that is off screen (#1419).
//!
//! The saved window rectangle (`x` / `y` / `width` / `height` of `[window]`) can face a changed
//! monitor configuration by the next launch. Everyday operations such as unplugging a laptop from
//! an external display or unplugging a meeting-room projector leave the previous position **on no
//! monitor at all**. If it is passed to `CreateWindowExW` as is, the window lives on in a place
//! that cannot be seen and cannot be operated.
//!
//! This is the layer that decides "where to put it back", and it is used from the following 3
//! entry points.
//!
//! - At launch ([`restore_saved_placement`] → [`ensure_window_reachable`]): right after the
//!   window is created.
//! - `WM_DISPLAYCHANGE` ([`ensure_window_reachable`]): monitors plugged or unplugged, or a
//!   resolution change, while running.
//! - The `center-window` command ([`center_window_on_primary`]): a manual way to recover.
//!
//! # Determining reachability
//!
//! "Does the rectangle intersect any work area?" is not enough. A window with only its bottom 1 px
//! showing, and a window whose title bar has gone out past the top edge, both intersect, but
//! **cannot be grabbed and moved** (Windows cannot drag a window out past the top edge, so
//! the only way to get there is an abnormal settings file or the result of a configuration
//! change). So the target of the determination is narrowed to **the band at the top of the
//! window** ([`TITLE_BAND_PX`]), and that band is required to overlap the work area horizontally
//! by at least [`MIN_VISIBLE_WIDTH_PX`] ([`is_reachable`]).
//!
//! # Coordinate systems — do not treat the saved values as screen coordinates
//!
//! **The determination is always made against `GetWindowRect` (screen coordinates), and the
//! `x` / `y` of the settings file are never looked at directly.** The saved values come from
//! `rcNormalPosition` of `GetWindowPlacement` in `LayoutController::save_config`, which is in
//! **workspace coordinates** — relative to the origin of the primary monitor's work area — so
//! it disagrees with screen coordinates in an environment with the taskbar on the top / left
//! edge. If it is brought into the determination, "a window that was placed at the top of the
//! work area and exited" is wrongly judged off screen every time and jumps to the center at
//! every launch. For the same reason, restoring is not done with the `SetWindowPos` family;
//! [`restore_saved_placement`] uses `SetWindowPlacement` (Microsoft also states that the
//! coordinates of `WINDOWPLACEMENT` should be used only between `GetWindowPlacement` and
//! `SetWindowPlacement`). **If these 2 are followed, no coordinate conversion is needed
//! anywhere** — there is no need to know where the origin is.
//!
//! All values appearing in the determination and the move are **real pixels** of the virtual
//! screen (the manifest is PerMonitorV2). The size is real pixels decided by the DPI of the
//! previous monitor, so pulling the window back to a monitor with a different DPI keeps its
//! physical size (its apparent relative size changes). If it is larger than the work area,
//! [`centered_in`] clamps it.

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowPlacement, GetWindowRect, MONITORINFOF_PRIMARY, SHOW_WINDOW_CMD, SW_HIDE, SW_RESTORE,
    SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPlacement,
    SetWindowPos, ShowWindow, WINDOWPLACEMENT,
};
use windows::core::BOOL;

/// Height of the band at the top of the window checked for reachability (real pixels). A rough
/// measure of one title bar.
pub const TITLE_BAND_PX: i32 = 32;

/// The minimum horizontal width (real pixels) by which the band must overlap the work area.
/// Below this there is no room to grab the title bar, and the window effectively cannot be
/// operated.
pub const MIN_VISIBLE_WIDTH_PX: i32 = 96;

/// A snapshot of the monitor configuration.
pub struct Monitors {
    /// The work area of each monitor (`MONITORINFO.rcWork`, screen coordinates).
    pub work_areas: Vec<RECT>,
    /// The work area of the primary monitor. The destination for pulling a window back is fixed
    /// here (with "the nearest monitor", the destination would change at every configuration
    /// change, and the user could not decide where to look).
    pub primary: RECT,
}

// All calculations of width, height, and overlap use saturating arithmetic. If a broken settings
// file (`x = 2147483647`, etc.) is passed to `CreateWindowExW`, `GetWindowRect` can return an
// extreme rectangle. With plain subtraction a debug build panics on overflow, and **the app
// cannot start until the settings file is fixed by hand**.
fn width_of(rect: &RECT) -> i32 {
    rect.right.saturating_sub(rect.left)
}

fn height_of(rect: &RECT) -> i32 {
    rect.bottom.saturating_sub(rect.top)
}

/// Whether the title bar band of `rect` is at a position that can be grabbed from some work area.
///
/// When `work_areas` is empty (enumeration failed) this is `true` (i.e. no correction). Moving
/// without knowing the monitor configuration would move even a window at a normal position.
pub fn is_reachable(rect: &RECT, work_areas: &[RECT]) -> bool {
    if work_areas.is_empty() {
        return true;
    }
    let rect_width = width_of(rect);
    let rect_height = height_of(rect);
    if rect_width <= 0 || rect_height <= 0 {
        return false;
    }
    // Even a window narrower than the threshold (a broken settings file) is considered
    // grabbable if its full width is visible.
    let needed = MIN_VISIBLE_WIDTH_PX.min(rect_width);
    let band_bottom = rect.top.saturating_add(TITLE_BAND_PX.min(rect_height));

    work_areas.iter().any(|work| {
        let overlap_w = rect
            .right
            .min(work.right)
            .saturating_sub(rect.left.max(work.left));
        let overlap_h = band_bottom
            .min(work.bottom)
            .saturating_sub(rect.top.max(work.top));
        overlap_w >= needed && overlap_h > 0
    })
}

/// The rectangle with `width` × `height` placed at the center of `work`. A size that does not fit
/// in `work` is clamped.
pub fn centered_in(width: i32, height: i32, work: &RECT) -> RECT {
    let work_w = width_of(work).max(1);
    let work_h = height_of(work).max(1);
    let w = width.clamp(1, work_w);
    let h = height.clamp(1, work_h);
    let left = work.left.saturating_add((work_w - w) / 2);
    let top = work.top.saturating_add((work_h - h) / 2);
    RECT {
        left,
        top,
        right: left.saturating_add(w),
        bottom: top.saturating_add(h),
    }
}

/// If `rect` is not at the center of `work`, returns the rectangle placed back at the center
/// **with its current size**.
///
/// When a window is moved to a monitor with a different DPI, Windows changes the window size via
/// `WM_DPICHANGED`. A center position calculated with the size before the move is off by that
/// change (measured: sending a 900x700 window that was on a 96 DPI secondary monitor to the
/// center (1470, 694) of a 144 DPI primary monitor changes its size to 1350x1050 with the
/// top-left unchanged, i.e. 225 px off the center). The move is synchronous, so taking the
/// position again once with the size that comes back converges (the 2nd time it is a move within
/// the same monitor, so the DPI does not change).
pub fn recentered(rect: &RECT, work: &RECT) -> Option<RECT> {
    let target = centered_in(width_of(rect), height_of(rect), work);
    (target.left != rect.left || target.top != rect.top).then_some(target)
}

/// If `rect` is reachable, leaves it as is (`None`); otherwise returns the rectangle moved to the
/// center of the primary monitor.
///
/// Whether a correction was made is expressed in the shape of the return value so that the
/// caller can write a log or call `SetWindowPos` only when it "moved" the window.
pub fn ensure_reachable(rect: &RECT, monitors: &Monitors) -> Option<RECT> {
    if is_reachable(rect, &monitors.work_areas) {
        return None;
    }
    Some(centered_in(
        width_of(rect),
        height_of(rect),
        &monitors.primary,
    ))
}

unsafe extern "system" fn enum_monitor_proc(
    monitor: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let monitors = unsafe { &mut *(lparam.0 as *mut Monitors) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
        monitors.work_areas.push(mi.rcWork);
        if mi.dwFlags & MONITORINFOF_PRIMARY != 0 {
            monitors.primary = mi.rcWork;
        }
    }
    // Do not cut off partway (unless every monitor is looked at, "on no monitor at all" cannot
    // be determined).
    BOOL(1)
}

/// Gets the current monitor configuration. If not even one monitor can be obtained, returns
/// `None` (the caller does nothing).
pub fn query_monitors() -> Option<Monitors> {
    let mut monitors = Monitors {
        work_areas: Vec::new(),
        primary: RECT::default(),
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_proc),
            LPARAM(&mut monitors as *mut Monitors as isize),
        );
    }
    if monitors.work_areas.is_empty() {
        return None;
    }
    // A safeguard for when `MONITORINFOF_PRIMARY` could not be obtained. Even if the primary is
    // unknown, pulling the window back to any one of the enumerated monitors is better than
    // leaving it off screen.
    if width_of(&monitors.primary) <= 0 || height_of(&monitors.primary) <= 0 {
        monitors.primary = monitors.work_areas[0];
    }
    Some(monitors)
}

/// Restores the saved `[window]` rectangle to the just-created window **in the same coordinate
/// system it was saved in**.
///
/// The saving side (`LayoutController::save_config`) writes `rcNormalPosition` of
/// `GetWindowPlacement`. If the same structure is returned to `SetWindowPlacement`, the round
/// trip closes **even if we do not know** whether those coordinates are screen coordinates or
/// workspace coordinates. Passing it to `CreateWindowExW` or `SetWindowPos` shifts it by the
/// origin in an environment with the taskbar on the top / left edge, producing what Microsoft
/// calls "the window creeps up the screen at every launch".
///
/// Restoring the maximized state is not done here (it stays on the existing route where the
/// caller does it with `ShowWindow`). Putting `SW_SHOWMAXIMIZED` in `showCmd` would also take
/// on the handling of `ptMaxPosition`, which is outside the role of this function, "put back the
/// restore position".
///
/// # Detecting that the saved position was off screen
///
/// `SetWindowPlacement` **does not accept an off-screen rectangle as is; it pulls it into the
/// screen** (measured: the saved value `(-30000, -30000)` landed at the top-left `(0, 0)` of the
/// primary monitor). That is, the restored window is already "on some monitor" and does not get
/// caught by the determination of [`ensure_window_reachable`].
///
/// So after restoring, `GetWindowPlacement` is read again, and **if the top-left differs from
/// the requested `rcNormalPosition`, the OS moved it, i.e. the saved position was on no monitor
/// at all**, and the window is put back at the center of the primary monitor once more. The
/// comparison is between workspace coordinates, so no coordinate conversion is needed here either.
/// The size (`right` / `bottom`) is not compared — it would read even a window that was merely
/// enlarged by the minimum size (`WM_GETMINMAXINFO`) as "was off screen".
///
/// `show_cmd` is the value that `SetWindowPlacement` passes to `ShowWindow` internally. A normal
/// launch uses `SW_SHOWNORMAL`, and a `--tray` launch (#2191), which builds the window in the
/// tray-stored state, uses `SW_HIDE` — there is no form that does not go through `showCmd`, so
/// only the rectangle is put back here while the window stays hidden. **For a window built
/// hidden, the "put back at the center of the primary monitor" above is not done** —
/// [`center_window_on_primary`] does `SW_RESTORE` (which would show the window) if it is
/// maximized, and for a hidden maximized window (built with the `WS_MAXIMIZE` style; `showCmd`
/// returns `SW_HIDE`) it moves it to a rectangle of normal size while keeping the style. The
/// position the OS moved it to is already on some monitor, so it is accepted as is and only a log
/// is left.
pub fn restore_saved_placement(
    hwnd: HWND,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    show_cmd: SHOW_WINDOW_CMD,
) {
    let requested = RECT {
        left: x,
        top: y,
        right: x.saturating_add(width),
        bottom: y.saturating_add(height),
    };
    let placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        showCmd: show_cmd.0 as u32,
        rcNormalPosition: requested,
        ..Default::default()
    };
    if let Err(e) = unsafe { SetWindowPlacement(hwnd, &placement) } {
        log::warn!("Failed to restore the saved window position: {e:?}");
        return;
    }
    let Some(restored) = window_placement(hwnd) else {
        return;
    };
    if restored.rcNormalPosition.left == requested.left
        && restored.rcNormalPosition.top == requested.top
    {
        return;
    }
    if show_cmd == SW_HIDE {
        log::warn!(
            "The saved window position is on no monitor. The window is built hidden, so the \
             position the OS moved it to is used as is: {requested:?} -> {:?}",
            restored.rcNormalPosition
        );
        return;
    }
    log::warn!(
        "The saved window position is on no monitor, so returning to the center of the primary \
         monitor: {requested:?} -> the OS moved it to {:?}",
        restored.rcNormalPosition
    );
    center_window_on_primary(hwnd);
}

/// If `hwnd` is off screen, pulls it back to the center of the primary monitor.
///
/// The entry points are right after launch (after [`restore_saved_placement`]) and
/// `WM_DISPLAYCHANGE`. The determination is made against the **screen coordinates** returned by
/// `GetWindowRect`, so it does not depend on the coordinate system of the settings file.
///
/// Nothing is done while maximized or minimized. A maximized window is always on some monitor,
/// and the restore position can be looked after at the next restore (i.e. the next time this
/// function is called).
pub fn ensure_window_reachable(hwnd: HWND) {
    let Some(monitors) = query_monitors() else {
        return;
    };
    let Some(placement) = window_placement(hwnd) else {
        return;
    };
    if placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
        || placement.showCmd == SW_SHOWMINIMIZED.0 as u32
    {
        return;
    }
    let Some(rect) = window_rect(hwnd) else {
        return;
    };
    let Some(target) = ensure_reachable(&rect, &monitors) else {
        return;
    };
    log::warn!(
        "The window is on no monitor, so moving it to the primary monitor center: {rect:?} -> {target:?}"
    );
    move_and_center(hwnd, &target, &monitors.primary);
}

/// The cascade offset. The unit is that of `rcNormalPosition` (the same as the saved values). On
/// par with new windows in Explorer / Files. In a measurement (#798, primary monitor at 150%) it
/// was shifted by 27px on screen = 40 DIP — the value passed to `SetWindowPlacement` is handled
/// by the same rule as the saved values, so do not expect physical px.
pub const CASCADE_OFFSET_PX: i32 = 40;

/// Returns the rectangle of the **normal-state rectangle** of `source` shifted down and to the
/// right by [`CASCADE_OFFSET_PX`] (#798).
///
/// A pure function. It does not include a decision to fit the result on screen —
/// [`ensure_window_reachable`] looks at that after the window is built (even if the original
/// window is at the edge of a monitor, that prevents the new window from disappearing).
pub fn cascaded(source: &RECT) -> RECT {
    RECT {
        left: source.left + CASCADE_OFFSET_PX,
        top: source.top + CASCADE_OFFSET_PX,
        right: source.right + CASCADE_OFFSET_PX,
        bottom: source.bottom + CASCADE_OFFSET_PX,
    }
}

/// The `(x, y, width, height)` for placing a new window cascaded from `source`.
///
/// Returned in **workspace coordinates** (`rcNormalPosition` of `GetWindowPlacement`). The user
/// of this should pass it to [`restore_saved_placement`] (`SetWindowPlacement`), as with the
/// saved values — passing it directly to `CreateWindowExW` / `SetWindowPos` shifts it by the
/// thickness of the taskbar in an environment with the taskbar on the top / left edge (the
/// "Coordinate systems" section at the top of the module). `rcNormalPosition` is taken so that
/// even if the original window is maximized, the new one is built at "the size when restored".
/// `None` if the rectangle cannot be obtained (a broken window).
pub fn cascade_from(source: HWND) -> Option<(i32, i32, i32, i32)> {
    let r = cascaded(&window_placement(source)?.rcNormalPosition);
    Some((r.left, r.top, width_of(&r), height_of(&r)))
}

/// Moves to the center of the primary monitor's work area (the `center-window` command).
///
/// While maximized or minimized, it is restored first. Because if told "to the center" and left
/// maximized, nothing would happen.
pub fn center_window_on_primary(hwnd: HWND) {
    let Some(monitors) = query_monitors() else {
        return;
    };
    if let Some(placement) = window_placement(hwnd)
        && (placement.showCmd == SW_SHOWMAXIMIZED.0 as u32
            || placement.showCmd == SW_SHOWMINIMIZED.0 as u32)
    {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    let Some(before) = window_rect(hwnd) else {
        return;
    };
    let target = centered_in(width_of(&before), height_of(&before), &monitors.primary);
    move_and_center(hwnd, &target, &monitors.primary);
}

/// Moves to `target`, and if the window size changed because of a DPI difference, takes the
/// center again once (see [`recentered`]).
fn move_and_center(hwnd: HWND, target: &RECT, work: &RECT) {
    move_window(hwnd, target);
    let Some(after) = window_rect(hwnd) else {
        return;
    };
    if let Some(fixed) = recentered(&after, work) {
        move_window(hwnd, &fixed);
    }
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok().map(|_| rect)
}

fn window_placement(hwnd: HWND) -> Option<WINDOWPLACEMENT> {
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(hwnd, &mut placement) }
        .ok()
        .map(|_| placement)
}

fn move_window(hwnd: HWND, rect: &RECT) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            width_of(rect),
            height_of(rect),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1920x1080 primary monitor (the work area excluding 40px at the bottom for the taskbar).
    fn primary() -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    }

    /// A secondary monitor (1600x900) placed to the right of the primary.
    fn secondary_right() -> RECT {
        RECT {
            left: 1920,
            top: 0,
            right: 3520,
            bottom: 900,
        }
    }

    /// A secondary monitor placed to the left of the primary (a layout with negative coordinates).
    fn secondary_left() -> RECT {
        RECT {
            left: -1600,
            top: 0,
            right: 0,
            bottom: 900,
        }
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }

    #[test]
    fn window_on_the_primary_monitor_is_left_alone() {
        assert!(is_reachable(&rect(100, 100, 1024, 768), &[primary()]));
    }

    #[test]
    fn windows_on_real_secondary_monitors_are_not_flagged() {
        let works = [primary(), secondary_right(), secondary_left()];
        // The right secondary monitor.
        assert!(is_reachable(&rect(2000, 50, 1024, 768), &works));
        // The left secondary monitor (negative coordinates).
        assert!(is_reachable(&rect(-1500, 50, 1024, 768), &works));
    }

    #[test]
    fn window_left_on_a_detached_monitor_is_flagged() {
        // Bring the coordinates of a window that used to be on the right secondary monitor into a
        // configuration with only the primary monitor.
        assert!(!is_reachable(&rect(2000, 50, 1024, 768), &[primary()]));
        // The case where it was on the left secondary monitor (negative coordinates).
        assert!(!is_reachable(&rect(-1500, 50, 1024, 768), &[primary()]));
    }

    #[test]
    fn window_whose_title_bar_is_above_the_work_area_is_flagged() {
        // A position where only the bottom 20px of a window of height 768 is in the work area.
        // As rectangles they intersect, but the title bar is outside the top edge, so it cannot
        // be dragged back.
        let r = rect(400, -748, 1024, 768);
        assert!(
            r.bottom > primary().top,
            "Premise: the rectangle itself intersects the work area"
        );
        assert!(!is_reachable(&r, &[primary()]));
    }

    #[test]
    fn window_with_only_a_sliver_on_screen_is_flagged() {
        // A position where only the left 40px enters the primary monitor (less than
        // MIN_VISIBLE_WIDTH_PX).
        assert!(!is_reachable(&rect(1880, 100, 1024, 768), &[primary()]));
        // Exactly at the threshold, it can be grabbed.
        assert!(is_reachable(&rect(1824, 100, 1024, 768), &[primary()]));
    }

    #[test]
    fn oversized_window_is_clamped_to_the_work_area() {
        let r = centered_in(3000, 2000, &primary());
        assert_eq!(width_of(&r), 1920);
        assert_eq!(height_of(&r), 1040);
        assert_eq!((r.left, r.top), (0, 0));
    }

    #[test]
    fn centering_is_relative_to_the_work_area_origin() {
        // A configuration with the taskbar on the top edge, not the bottom (the work area's
        // origin is at (0, 40)).
        let work = RECT {
            left: 0,
            top: 40,
            right: 1920,
            bottom: 1080,
        };
        let r = centered_in(1024, 768, &work);
        assert_eq!(r.left, (1920 - 1024) / 2);
        assert_eq!(r.top, 40 + (1040 - 768) / 2);
    }

    #[test]
    fn correction_centers_on_the_primary_monitor_and_keeps_the_size() {
        // Do not put the primary monitor at the head of the enumeration. An implementation that
        // uses `work_areas[0]` instead of `primary` would shift the destination to the secondary
        // monitor here.
        let monitors = Monitors {
            work_areas: vec![secondary_right(), primary()],
            primary: primary(),
        };
        let fixed = ensure_reachable(&rect(-5000, 50, 1024, 768), &monitors)
            .expect("it is off screen, so it should be corrected");
        assert_eq!(width_of(&fixed), 1024);
        assert_eq!(height_of(&fixed), 768);
        assert!(is_reachable(&fixed, &monitors.work_areas));
        // The destination for pulling back is the primary monitor, not "the nearest monitor".
        assert_eq!(fixed.left, (1920 - 1024) / 2);
        assert_eq!(fixed.top, (1040 - 768) / 2);
    }

    #[test]
    fn dpi_change_during_the_move_is_corrected_by_a_second_pass() {
        // Measured (primary 144 DPI / secondary 96 DPI): sending a 900x700 window on the secondary
        // monitor to the primary monitor's center (1470, 694) changes it to 1350x1050 via
        // `WM_DPICHANGED` while the top-left stays as is.
        let after = RECT {
            left: 1470,
            top: 694,
            right: 1470 + 1350,
            bottom: 694 + 1050,
        };
        let work = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2088,
        };
        let fixed = recentered(&after, &work).expect("off center, so it should be re-centered");
        assert_eq!(fixed.left, (3840 - 1350) / 2);
        assert_eq!(fixed.top, (2088 - 1050) / 2);
        // The size is not changed (only the position is taken again).
        assert_eq!(width_of(&fixed), 1350);
        assert_eq!(height_of(&fixed), 1050);
        // It no longer moves at the re-taken position, i.e. it converges on the 2nd pass.
        assert!(recentered(&fixed, &work).is_none());
    }

    #[test]
    fn reachable_window_needs_no_correction() {
        let monitors = Monitors {
            work_areas: vec![primary(), secondary_right()],
            primary: primary(),
        };
        assert!(ensure_reachable(&rect(2000, 50, 1024, 768), &monitors).is_none());
    }

    #[test]
    fn no_correction_when_monitors_cannot_be_enumerated() {
        // Moving with a failed enumeration would move even a window at a normal position.
        assert!(is_reachable(&rect(-30000, -30000, 1024, 768), &[]));
    }

    /// No panic even for an extreme rectangle (when a broken settings file reaches
    /// `CreateWindowExW`).
    ///
    /// If the overlap and width calculations were written with plain subtraction, a debug build
    /// would panic on overflow, and **the app could not start until the settings file is fixed
    /// by hand**.
    #[test]
    fn extreme_rects_do_not_overflow() {
        let extremes = [
            RECT {
                left: i32::MIN,
                top: i32::MIN,
                right: i32::MAX,
                bottom: i32::MAX,
            },
            RECT {
                left: i32::MAX,
                top: i32::MAX,
                right: i32::MIN,
                bottom: i32::MIN,
            },
            RECT {
                left: i32::MAX - 1,
                top: i32::MAX - 1,
                right: i32::MAX,
                bottom: i32::MAX,
            },
        ];
        let monitors = Monitors {
            work_areas: vec![primary(), secondary_right()],
            primary: primary(),
        };
        for r in extremes {
            // None of the determination, correction, or re-centering panics. If corrected, the
            // result is at a grabbable position.
            if let Some(fixed) = ensure_reachable(&r, &monitors) {
                assert!(is_reachable(&fixed, &monitors.work_areas), "{fixed:?}");
                assert!(recentered(&fixed, &monitors.primary).is_none(), "{fixed:?}");
            }
        }
    }

    #[test]
    fn degenerate_saved_rect_is_still_brought_back() {
        let monitors = Monitors {
            work_areas: vec![primary()],
            primary: primary(),
        };
        // Even an "impossible" value of zero width and completely off screen always ends up as a
        // grabbable rectangle.
        let fixed = ensure_reachable(&rect(-30000, -30000, 0, 0), &monitors)
            .expect("it is off screen, so it should be corrected");
        assert!(is_reachable(&fixed, &monitors.work_areas));
    }
}
