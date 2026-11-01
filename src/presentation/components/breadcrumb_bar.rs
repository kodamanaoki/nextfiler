//! The breadcrumb bar (#676).
//!
//! It is **laid over the same rectangle** as the address bar (a COMBOBOX), and this control is made
//! visible in breadcrumb mode and the COMBOBOX in edit mode. It follows the structure in which
//! Explorer / Files themselves hold the "breadcrumb" and the "edit box" as two states of the same
//! bar, and does not touch at all the COMBOBOX's `CBN_*` notification contract, cue banner and
//! dropdown, which the existing Omnibar (Filter / Command / Search) depends on.
//!
//! Drawing, hover tracking and notifying the parent follow the style of `tab_control` (#75). It
//! registers its own window class, and the state is referenced through a raw pointer to a
//! `Box<BreadcrumbState>` placed in `GWLP_USERDATA`.

use crate::presentation::breadcrumb::BreadcrumbSegment;
use crate::presentation::components::specs::BreadcrumbBarOperation;
use crate::presentation::constants::layout::{
    BREADCRUMB_CHEVRON_SIZE, BREADCRUMB_FIELD_INSET, BREADCRUMB_FIELD_RADIUS,
    BREADCRUMB_SEGMENT_PADDING, BREADCRUMB_SIDE_PADDING,
};
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, GetTextExtentPoint32W, HBRUSH, HFONT, InvalidateRect, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::WM_SETFONT;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HMENU, IDC_ARROW, LoadCursorW, RegisterClassExW, SW_HIDE, SW_SHOW,
    SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_ERASEBKGND, WM_GETOBJECT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_TIMER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
};
use windows::core::w;

mod accessible;
mod event_handler;
mod renderer;
mod state;

use state::{BreadcrumbState, SegmentLayout};

/// The window class name. The single definition source for registration, creation and the class
/// check of [`accessible`].
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerBreadcrumbBar");

/// The ID of the `SetTimer` that advances the hover fade (#682) (per segment).
const HOVER_FADE_TIMER_ID: usize = 1;

/// The ID of the `SetTimer` that advances the fade of hover over the whole bar (the island's
/// surface, #2609).
const FIELD_HOVER_FADE_TIMER_ID: usize = 2;

/// The bar's left and right margin converted for DPI.
fn side_padding(dpi: u32) -> i32 {
    BREADCRUMB_SIDE_PADDING * dpi as i32 / 96
}

/// The chevron's cell width converted for DPI.
fn chevron_cell_width(dpi: u32) -> i32 {
    BREADCRUMB_CHEVRON_SIZE * dpi as i32 / 96
}

/// The drawing size of the chevron glyph. Rounded to a recommended size that does not blur
/// (16/20/24/32).
fn chevron_glyph_size(dpi: u32) -> i32 {
    crate::presentation::glyph_icon::round_size(chevron_cell_width(dpi))
}

/// The width reserved for the ellipsis (…).
fn overflow_mark_width(dpi: u32) -> i32 {
    BREADCRUMB_CHEVRON_SIZE * dpi as i32 / 96
}

/// The rectangle of the input field's island (#2609) and its corner radius (px).
///
/// The island is the whole client area (the same rectangle as the COMBOBOX in edit mode). In high
/// contrast (#905) the rounded corners are dropped.
fn field_layout(client: RECT, dpi: u32, high_contrast: bool) -> (RECT, i32) {
    let radius = if high_contrast {
        0
    } else {
        BREADCRUMB_FIELD_RADIUS * dpi as i32 / 96
    };
    (client, radius)
}

/// The vertical inward shift (px) for the island's 1px frame + 1px margin. At least 2px.
fn field_inset(dpi: u32) -> i32 {
    (BREADCRUMB_FIELD_INSET * dpi as i32 / 96).max(2)
}

pub struct BreadcrumbBar {
    handle: HWND,
    state: Box<BreadcrumbState>,
}

impl BreadcrumbBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;

            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // The background brush is null because WM_ERASEBKGND draws it ourselves
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // an already-registered error is ignored

            // Hidden by default. OmnibarController makes it visible when entering breadcrumb mode.
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_CLIPCHILDREN.0),
                0,
                0,
                100,
                30,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )?;

            let mut state = Box::new(BreadcrumbState::new());
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut BreadcrumbState as isize,
            );

            Self::apply_accessible_name_to(handle);

            Ok(Self { handle, state })
        }
    }

    /// Sets the name for assistive technology (#802) on the bar. The segments are owner-drawn and
    /// have no child windows, so exposing individual segments is for a follow-up Issue.
    ///
    /// **Both creation and the locale switch (#1667) go through here.** The bar's name is set
    /// again by [`LocaleController::reapply`], but **the segments' strings themselves are #1675**
    /// (that is about the displayed text, a stale-state problem separate from this bar's name).
    ///
    /// [`LocaleController::reapply`]:
    ///     crate::presentation::windows::window_state::LocaleController::reapply
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            handle,
            &crate::fl!("acc-name-breadcrumb"),
        );
    }

    /// Sets the name for assistive technology (#802) again in the current locale (#1667).
    pub fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
    }

    /// The window procedure itself.
    ///
    /// The message handling itself is done by [`Self::dispatch`], and here, after it, the WinEvent
    /// to assistive technology is emitted (#1222). The segment list is replaced wholesale on every
    /// navigation, so rather than making the side that changes things remember to notify, the
    /// current value is derived after every message and compared with the previous one.
    unsafe extern "system" fn wnd_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let result = unsafe { Self::dispatch(window, message, wparam, lparam) };
        accessible::notify_changes(window);
        result
    }

    unsafe fn dispatch(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            // A query from assistive technology (#1222). Only `OBJID_CLIENT` exposes the segments;
            // the window frame is left to the default standard object.
            if message == WM_GETOBJECT
                && crate::presentation::accessibility::bar::is_client_object(lparam)
            {
                return accessible::on_get_object(window, wparam);
            }

            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut BreadcrumbState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }

            match message {
                WM_ERASEBKGND => {
                    // Suppress the system's background erase to prevent flicker
                    LRESULT(1)
                }
                WM_PAINT => renderer::paint(window, &*state_ptr),
                WM_MOUSEMOVE => event_handler::handle_mouse_move(
                    &mut *state_ptr,
                    window,
                    message,
                    wparam,
                    lparam,
                ),
                WM_MOUSELEAVE => event_handler::handle_mouse_leave(&mut *state_ptr, window),
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    event_handler::on_hover_fade_tick(&mut *state_ptr, window)
                }
                WM_TIMER if wparam.0 == FIELD_HOVER_FADE_TIMER_ID => {
                    event_handler::on_field_hover_fade_tick(&mut *state_ptr, window)
                }
                WM_LBUTTONDOWN => {
                    event_handler::handle_lbutton_down(&mut *state_ptr, window, lparam)
                }
                WM_LBUTTONUP => event_handler::handle_lbutton_up(&mut *state_ptr, window, lparam),
                WM_RBUTTONDOWN => {
                    event_handler::handle_rbutton_down(&mut *state_ptr, window, lparam)
                }
                WM_RBUTTONUP => event_handler::handle_rbutton_up(&mut *state_ptr, window, lparam),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    /// Measures a label's pixel width.
    /// When no font is set, returns an approximation: the character count × 8px (at 96 dpi) scaled
    /// for DPI.
    fn measure_text_width(&self, text: &str) -> i32 {
        let approx = || text.chars().count() as i32 * 8 * self.state.dpi as i32 / 96;
        if self.state.font.is_invalid() || text.is_empty() {
            return approx();
        }
        unsafe {
            let dc = GetDC(Some(self.handle));
            if dc.is_invalid() {
                return approx();
            }
            let old_obj = SelectObject(dc, self.state.font.into());
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            SelectObject(dc, old_obj);
            let _ = ReleaseDC(Some(self.handle), dc);
            size.cx
        }
    }

    /// Recomputes the layout of the segment list.
    ///
    /// When the width is short, it **prioritizes the end (the current location)**, dropping from
    /// the leading side and showing the ellipsis. The most important thing in a breadcrumb is
    /// where you are now, and the worst outcome is the ancestors overflowing and pushing the
    /// current location off screen.
    fn recompute_layout(&mut self) {
        self.state.layouts.clear();
        self.state.overflow_rect = None;

        if self.state.segments.is_empty() || self.state.client_width <= 0 {
            return;
        }

        let dpi = self.state.dpi;
        let side = side_padding(dpi);
        let pad = BREADCRUMB_SEGMENT_PADDING * dpi as i32 / 96;
        let chevron_w = chevron_cell_width(dpi);
        let height = self.client_height();
        self.state.client_height = height;
        // The vertical range kept inside the island's frame. The vertical extent of the click test
        // is judged not by the rectangle but by the whole bar (`client_height`) (event_handler), so
        // a click at the frame's position works as before.
        let inset = field_inset(dpi);
        let (top, bottom) = (inset, height - inset);

        // Measure the segment widths (backplate included) first
        let seg_widths: Vec<i32> = self
            .state
            .segments
            .iter()
            .map(|s| self.measure_text_width(&s.label) + pad * 2)
            .collect();

        let n = seg_widths.len();
        let avail = self.state.client_width - side * 2;

        // From the end, extend the start as far as it fits. A chevron is placed **right after each
        // segment**, one each (the last one too, to list the children under the current location,
        // #825).
        let mut first_visible = 0usize;
        let total: i32 = seg_widths.iter().sum::<i32>() + chevron_w * n as i32;
        if total > avail {
            let mark_w = overflow_mark_width(dpi);
            let mut used = 0i32;
            first_visible = n; // the initial value for when not even one fits
            for i in (0..n).rev() {
                let add = seg_widths[i] + chevron_w;
                if used + add + mark_w > avail && i != n - 1 {
                    break;
                }
                used += add;
                first_visible = i;
            }
        }
        let overflowed = first_visible > 0;

        let mut cursor_x = side;
        if overflowed {
            self.state.overflow_rect = Some(RECT {
                left: side,
                top,
                right: side + overflow_mark_width(dpi),
                bottom,
            });
            cursor_x += overflow_mark_width(dpi);
        }

        // The right edge of the bar. No rectangle is placed beyond it.
        let right_limit = self.state.client_width - side;

        for (i, &seg_w) in seg_widths.iter().enumerate().skip(first_visible) {
            // The last (current) segment is always kept even when the width is short, so it can
            // exceed avail by itself (a long folder name, an extremely narrow window). Unless the
            // rectangle is kept within the client area, the label would stick out of the bar and
            // text_rect would also stay at the measured width, so DT_END_ELLIPSIS would not work
            // and it would just display cut off.
            let segment_rect = RECT {
                left: cursor_x,
                top,
                right: (cursor_x + seg_w).min(right_limit),
                bottom,
            };
            let text_rect = RECT {
                left: segment_rect.left + pad,
                top,
                right: segment_rect.right - pad,
                bottom,
            };
            cursor_x = segment_rect.right;

            // A chevron is placed right after every segment. The last one lists the children under
            // the current location (the same as Explorer, #825). If no width is left at the right
            // edge and it collapses, it becomes `None` and is neither drawn, hit-tested nor exposed
            // to assistive technology (a zero-width hit area cannot be pressed).
            let chevron_rect = {
                let r = RECT {
                    left: cursor_x,
                    top,
                    right: (cursor_x + chevron_w).min(right_limit),
                    bottom,
                };
                cursor_x = r.right;
                (r.right > r.left).then_some(r)
            };

            self.state.layouts.push(SegmentLayout {
                index: i,
                segment_rect,
                text_rect,
                chevron_rect,
            });
        }
    }

    /// The most recent client height. It can be 0 before `resize`, so it is rescued with a default.
    fn client_height(&self) -> i32 {
        let mut rect = RECT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(self.handle, &mut rect);
        }
        if rect.bottom > 0 {
            rect.bottom
        } else {
            crate::presentation::constants::layout::ADDRESS_BAR_HEIGHT * self.state.dpi as i32 / 96
        }
    }

    fn invalidate_self(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// Reflects whether Mica is extended into the header band (#822). When true, the background is
    /// glass and the text is drawn with alpha. `apply_theme_all` sets it from the extension result.
    pub fn set_mica_active(&mut self, active: bool) {
        if self.state.mica_active != active {
            self.state.mica_active = active;
            self.invalidate_self();
        }
    }

    fn update_layout(&mut self) {
        self.recompute_layout();
        self.invalidate_self();
    }
}

impl BreadcrumbBarOperation for BreadcrumbBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_segments(&mut self, segments: Vec<BreadcrumbSegment>) {
        if self.state.segments == segments {
            // A repaint request for the same path (an automatic refresh and the like) does not
            // crush hover
            return;
        }
        self.state.segments = segments;
        // The hover key is the segment's position, so if the fade (#682) were kept too, **a
        // different segment** would glow as it fades out.
        self.state.hover.clear();
        self.state.pressed = None;
        self.state.right_pressed = None;
        // Once we move to another location, the child list being waited for is not that
        // location's. The caller discards the fetch result by its staleness check, so here only
        // the "waiting" display is cleared (#825).
        self.state.pending_chevron = None;
        self.update_layout();
    }

    fn segment_target(&self, index: usize) -> Option<crate::domain::virtual_path::VirtualPath> {
        self.state.segments.get(index).map(|s| s.target.clone())
    }

    fn hidden_ancestors(&self) -> Vec<BreadcrumbSegment> {
        // When omitting, the first layout is "the first segment that is visible". Everything before
        // it is what was collapsed. When the width is short `layouts` lacks the leading side, so it
        // does not match the index into `segments` (#676).
        let Some(first_visible) = self.state.layouts.first().map(|l| l.index) else {
            return Vec::new();
        };
        self.state.segments[..first_visible].to_vec()
    }

    fn set_pending_chevron(&mut self, segment_index: Option<usize>) {
        if self.state.pending_chevron != segment_index {
            self.state.pending_chevron = segment_index;
            self.invalidate_self();
        }
    }

    fn resize(&mut self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(
                self.handle,
                Some(HWND(std::ptr::null_mut())),
                x,
                y,
                width,
                height,
                SWP_NOZORDER,
            );
        }
        self.state.client_width = width;
        self.update_layout();
    }

    fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.handle, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    fn apply_theme(&mut self, theme: &Theme, font: HFONT) {
        self.state.font = font;
        self.state.colors = theme.breadcrumb_colors();
        unsafe {
            // There are no children, so WM_SETFONT is not needed, but it is sent for consistency
            // with font measurement
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                self.handle,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
        self.update_layout();
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.state.dpi = dpi;
        self.update_layout();
    }

    fn invalidate(&self) {
        self.invalidate_self();
    }
}

impl Drop for BreadcrumbBar {
    fn drop(&mut self) {
        // Stop the timer of the in-progress hover fade (#682).
        self.state.hover.stop(self.handle);
        self.state.field_hover.stop(self.handle);
        unsafe {
            // Detach first so that wnd_proc does not touch a dangling state after destruction
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::virtual_path::VirtualPath;
    use windows::Win32::Foundation::POINT;

    /// A helper that builds a dummy BreadcrumbBar that needs no HWND.
    ///
    /// No font is set, so `measure_text_width` falls to the approximation (character count ×
    /// 8px). The layout branches go through the same route even with this approximation.
    fn make_bar(client_width: i32) -> BreadcrumbBar {
        let mut state = Box::new(BreadcrumbState::new());
        state.client_width = client_width;
        BreadcrumbBar {
            handle: HWND(std::ptr::null_mut()),
            state,
        }
    }

    fn seg(label: &str) -> BreadcrumbSegment {
        BreadcrumbSegment {
            label: label.to_string(),
            target: VirtualPath::from_string(r"C:\dummy"),
        }
    }

    /// The right edge of the bar (client width - left and right margins).
    fn right_limit(bar: &BreadcrumbBar) -> i32 {
        bar.state.client_width - side_padding(bar.state.dpi)
    }

    #[test]
    fn single_long_segment_is_clamped_into_client_area() {
        // The policy is to always keep the last one, so even when a label that exceeds the width
        // by itself arrives, the rectangle must stay inside the bar
        let mut bar = make_bar(200);
        bar.state.segments = vec![seg(&"あ".repeat(100))];
        bar.recompute_layout();

        let layout = &bar.state.layouts[0];
        assert!(
            layout.segment_rect.right <= right_limit(&bar),
            "segment_rect.right={} > right_limit={}",
            layout.segment_rect.right,
            right_limit(&bar)
        );
        // The label rectangle is inside too. If this stayed at the measured width,
        // DT_END_ELLIPSIS would not work and it would just be cut off
        assert!(layout.text_rect.right <= right_limit(&bar));
    }

    #[test]
    fn field_layout_scales_radius_and_drops_it_in_high_contrast() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 300,
            bottom: 30,
        };
        for (dpi, radius) in [(96, 4), (144, 6), (192, 8)] {
            let (rect, r) = field_layout(client, dpi, false);
            assert_eq!(r, radius, "dpi={dpi}");
            assert_eq!(
                (rect.left, rect.top, rect.right, rect.bottom),
                (0, 0, 300, 30),
                "the island is the whole client area"
            );
            // HC has no rounded corners (distinguished by shape, #905).
            assert_eq!(field_layout(client, dpi, true).1, 0, "dpi={dpi} HC");
        }
    }

    #[test]
    fn segment_rects_stay_inside_the_field_border() {
        // They must stay inside the 1px frame + 1px margin. Going outside would paint over the
        // island's frame. A narrow width produces omission (overflow).
        for dpi in [96u32, 144, 192] {
            for width in [1000, 240] {
                let mut bar = make_bar(width);
                bar.state.dpi = dpi;
                bar.state.segments = vec![
                    seg("ドライブ"),
                    seg("C:\\"),
                    seg("とても長いフォルダー名です"),
                    seg("さらに長い現在のフォルダー名"),
                ];
                bar.recompute_layout();
                if width == 240 {
                    assert!(
                        bar.state.overflow_rect.is_some(),
                        "this is not an omission case"
                    );
                }
                let height = bar.client_height();
                let inset = field_inset(dpi);
                assert!(inset >= 2);
                let mut rects: Vec<RECT> = bar.state.overflow_rect.into_iter().collect();
                for l in &bar.state.layouts {
                    rects.push(l.segment_rect);
                    rects.push(l.text_rect);
                    rects.extend(l.chevron_rect);
                }
                assert!(!rects.is_empty());
                for r in rects {
                    assert!(
                        r.top >= inset,
                        "dpi={dpi} w={width} top={} < {inset}",
                        r.top
                    );
                    assert!(
                        r.bottom <= height - inset,
                        "dpi={dpi} w={width} bottom={} > {}",
                        r.bottom,
                        height - inset
                    );
                }
            }
        }
    }

    #[test]
    fn hit_test_ignores_the_vertical_inset() {
        // Even though the rectangles are shifted inward vertically, a click at the frame's
        // position (the vertical edge) does not become Blank. If it became Blank, edit mode would
        // be entered.
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();
        let r = bar.state.layouts[0].segment_rect;
        for y in [0, r.top - 1, r.bottom, bar.client_height() - 1] {
            let pt = POINT {
                x: (r.left + r.right) / 2,
                y,
            };
            assert_eq!(
                event_handler::hit_zone_for_test(&bar.state, pt),
                state::HitZone::Segment(0),
                "y={y}"
            );
        }
        // Outside the bar (a position released outside during capture) stays Blank. Even in the
        // same column as a segment, that it disagrees with the press = is treated as a mis-click
        // is the premise for not navigating on release.
        for y in [-1, -40, bar.client_height(), bar.client_height() + 200] {
            let pt = POINT {
                x: (r.left + r.right) / 2,
                y,
            };
            assert_eq!(
                event_handler::hit_zone_for_test(&bar.state, pt),
                state::HitZone::Blank,
                "y={y}"
            );
        }
    }

    #[test]
    fn no_layout_rect_escapes_client_area_when_overflowing() {
        // Even with an ancestor list long enough to overflow, every segment and every chevron must
        // stay inside the bar
        let mut bar = make_bar(240);
        bar.state.segments = vec![
            seg("ドライブ"),
            seg("C:\\"),
            seg("とても長いフォルダー名です"),
            seg("さらに長い現在のフォルダー名"),
        ];
        bar.recompute_layout();

        let limit = right_limit(&bar);
        for layout in &bar.state.layouts {
            assert!(
                layout.segment_rect.right <= limit,
                "segment {} sticks out: right={} limit={}",
                layout.index,
                layout.segment_rect.right,
                limit
            );
            if let Some(chevron) = layout.chevron_rect {
                assert!(
                    chevron.right <= limit,
                    "chevron {} sticks out: right={} limit={}",
                    layout.index,
                    chevron.right,
                    limit
                );
            }
        }
    }

    #[test]
    fn overflow_keeps_the_current_folder_and_drops_ancestors() {
        // When the width is short, what gets dropped is the leading side. The current (last) one is
        // always kept
        let mut bar = make_bar(160);
        bar.state.segments = vec![seg("ドライブ"), seg("Users"), seg("test"), seg("Documents")];
        bar.recompute_layout();

        assert!(bar.state.overflow_rect.is_some(), "the ellipsis is not set");
        let last = bar
            .state
            .layouts
            .last()
            .expect("the last one is always kept");
        assert_eq!(
            last.index,
            bar.state.segments.len() - 1,
            "the current location was pushed off screen"
        );
    }

    /// The center of a rectangle.
    fn mid(r: RECT) -> POINT {
        POINT {
            x: (r.left + r.right) / 2,
            y: (r.top + r.bottom) / 2,
        }
    }

    #[test]
    fn hit_test_distinguishes_chevron_from_blank() {
        // If a click on a chevron were treated the same as blank space, edit mode would be entered
        // rather than the flyout
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();

        let chevron = bar.state.layouts[0]
            .chevron_rect
            .expect("there is a chevron between segments");

        assert_eq!(
            event_handler::hit_zone_for_test(&bar.state, mid(chevron)),
            state::HitZone::Chevron(0)
        );
        assert_eq!(
            event_handler::hit_zone_for_test(&bar.state, mid(bar.state.layouts[0].segment_rect)),
            state::HitZone::Segment(0)
        );
        // To the right of the last chevron is true blank space (right after the last segment is a
        // chevron, #825)
        let blank = POINT {
            x: bar.state.layouts[1]
                .chevron_rect
                .expect("the last one has a chevron too")
                .right
                + 50,
            y: 5,
        };
        assert_eq!(
            event_handler::hit_zone_for_test(&bar.state, blank),
            state::HitZone::Blank
        );
    }

    #[test]
    fn every_chevron_reports_the_segment_it_expands() {
        // A chevron's hit area carries "whose children it lists". If off by one, it would list the
        // uncle's when meaning the sibling's (diverging from Explorer)
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\"), seg("Users")];
        bar.recompute_layout();

        for index in 0..bar.state.segments.len() {
            let chevron = bar.state.layouts[index]
                .chevron_rect
                .expect("every segment has a chevron");
            assert_eq!(
                event_handler::hit_zone_for_test(&bar.state, mid(chevron)),
                state::HitZone::Chevron(index),
                "the chevron of segment {index}"
            );
        }
    }

    #[test]
    fn the_current_segment_also_gets_a_chevron() {
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();

        assert!(bar.state.overflow_rect.is_none());
        assert_eq!(bar.state.layouts.len(), 2);
        // A chevron is placed after the last (current) one too. Without it, the entry point that
        // lists the current folder's children would disappear (Explorer has it, #825)
        assert!(bar.state.layouts[0].chevron_rect.is_some());
        assert!(
            bar.state.layouts[1].chevron_rect.is_some(),
            "there is no chevron for the current location"
        );
    }

    #[test]
    fn the_overflow_mark_is_its_own_hit_zone() {
        // The "…" is the entry point that shows the flyout of the collapsed ancestors (#825). If it
        // were mixed with segments or blank space, there would be no way back to an ancestor in a
        // narrow window
        let mut bar = make_bar(160);
        bar.state.segments = vec![seg("ドライブ"), seg("Users"), seg("test"), seg("Documents")];
        bar.recompute_layout();

        let mark = bar.state.overflow_rect.expect("the ellipsis is shown");
        assert_eq!(
            event_handler::hit_zone_for_test(&bar.state, mid(mark)),
            state::HitZone::Overflow
        );
    }

    #[test]
    fn hidden_ancestors_are_exactly_the_collapsed_head() {
        // What is listed in the "…" flyout is only the collapsed leading segments
        let mut bar = make_bar(160);
        bar.state.segments = vec![seg("ドライブ"), seg("Users"), seg("test"), seg("Documents")];
        bar.recompute_layout();

        let first_visible = bar.state.layouts[0].index;
        assert!(
            first_visible > 0,
            "premise: the leading side is collapsed at this width"
        );
        let hidden: Vec<String> = BreadcrumbBarOperation::hidden_ancestors(&bar)
            .into_iter()
            .map(|s| s.label)
            .collect();
        let expected: Vec<String> = bar.state.segments[..first_visible]
            .iter()
            .map(|s| s.label.clone())
            .collect();
        assert_eq!(hidden, expected);
    }

    /// Packs client coordinates into the form of a `WM_*BUTTON*` `lparam`.
    fn point_to_lparam(pt: POINT) -> LPARAM {
        LPARAM(((pt.y as isize) << 16) | (pt.x as isize & 0xFFFF))
    }

    /// A right-button press is recorded in a **container separate from the left's** (#1714).
    ///
    /// If the two were merged, pressing with the left and releasing with the right (or the
    /// reverse) would make the press and release zones match, and the action of a button that was
    /// not pressed would run.
    #[test]
    fn the_right_button_press_does_not_touch_the_left_button_state() {
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();
        let on_segment_1 = mid(bar.state.layouts[1].segment_rect);

        unsafe {
            event_handler::handle_rbutton_down(
                &mut bar.state,
                HWND(std::ptr::null_mut()),
                point_to_lparam(on_segment_1),
            );
        }

        assert_eq!(
            bar.state.right_pressed,
            Some(state::HitZone::Segment(1)),
            "a right press should be recorded in right_pressed"
        );
        assert_eq!(
            bar.state.pressed, None,
            "a right press must not set the left press state (the left click's action would run)"
        );
    }

    /// Even if the right button is pressed while the left is down, the left press state is not
    /// taken by the right (#1714). The reverse direction of the test above.
    #[test]
    fn the_left_button_press_survives_a_right_button_press() {
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();
        let on_segment_0 = mid(bar.state.layouts[0].segment_rect);
        let on_segment_1 = mid(bar.state.layouts[1].segment_rect);

        unsafe {
            event_handler::handle_lbutton_down(
                &mut bar.state,
                HWND(std::ptr::null_mut()),
                point_to_lparam(on_segment_0),
            );
            event_handler::handle_rbutton_down(
                &mut bar.state,
                HWND(std::ptr::null_mut()),
                point_to_lparam(on_segment_1),
            );
        }

        assert_eq!(
            bar.state.pressed,
            Some(state::HitZone::Segment(0)),
            "the left press position was overwritten by the right press"
        );
    }

    #[test]
    fn nothing_is_hidden_when_everything_fits() {
        let mut bar = make_bar(1000);
        bar.state.segments = vec![seg("ドライブ"), seg("C:\\")];
        bar.recompute_layout();

        assert!(BreadcrumbBarOperation::hidden_ancestors(&bar).is_empty());
    }
}
