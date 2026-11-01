//! The persistent folder bar of bookmarks (#1431).
//!
//! The third row, placed below the command bar row of the header band (Mica, #822). It lines up
//! the bookmarks ([`RegisteredFolderManager`]) one button per entry: a click navigates, a
//! middle-click opens a new tab, a right-click offers [Open in New Tab / Open in Other Pane],
//! and dropping files copies / moves them to that folder (the drop catcher is one of the
//! surfaces of
//! [`ExternalDropTarget`](crate::presentation::itemviews::external_drop_target)).
//!
//! Drawing, hover and notification to the parent follow the style of the breadcrumb (#676) and
//! the command bar (#677). It registers its own window class, and the state is referenced
//! through a raw pointer to a `Box<FolderBarState>` placed in `GWLP_USERDATA`. It is created as
//! a **direct child of the main window** — because the drop catcher looks up the `WindowState`
//! from the `GWLP_USERDATA` of `GetParent`.
//!
//! Bookmarks that do not fit are opened from the trailing "»" as a list popup (the leading ones
//! are laid out first. The registration order is the priority the user arranged, so the overflow
//! spills from the back).
//!
//! [`RegisteredFolderManager`]: crate::application::registered_folder_manager::RegisteredFolderManager

use crate::presentation::components::specs::{FolderBarItem, FolderBarOperation};
use crate::presentation::components::tooltip::Tooltip;
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetDC, GetTextExtentPoint32W, HBRUSH, HFONT, InvalidateRect, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow,
    GWLP_USERDATA, GetWindowLongPtrW, HMENU, IDC_ARROW, LoadCursorW, RegisterClassExW, SW_HIDE,
    SW_SHOW, SWP_NOZORDER, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_CONTEXTMENU, WM_ERASEBKGND, WM_GETDLGCODE, WM_GETOBJECT, WM_KEYDOWN,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETFOCUS, WM_TIMER, WNDCLASSEXW, WS_CHILD,
    WS_CLIPSIBLINGS,
};
use windows::core::w;

mod accessible;
pub(crate) mod event_handler;
mod renderer;
mod state;

use state::{ButtonLayout, FolderBarColors, FolderBarState};

/// The window class name. The single definition for registration, creation and the class check
/// of [`accessible`].
pub(crate) const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerFolderBar");

/// The `SetTimer` ID that advances the hover fade (#682).
const HOVER_FADE_TIMER_ID: usize = 1;

/// A private message that queries the file drag position (#1431). `lparam` is the client
/// coordinates (`MAKELPARAM(x, y)`). The return value is "the index + 1 of the bookmark being
/// pointed at" (0 = pointing at nothing). The query also serves as the hover display (the same
/// form as `NFTB_DRAG_OVER` of the tab bar).
pub(crate) const NFFB_DRAG_OVER: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x31;
/// The drag left the bar / ended (clears the hover).
pub(crate) const NFFB_DRAG_LEAVE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x32;

// Dimensions (at the 96dpi baseline). The height of the band row itself is
// `constants::layout::FOLDER_BAR_HEIGHT`.
const SIDE_PADDING: i32 = 4;
const BUTTON_GAP: i32 = 2;
const BUTTON_PADDING: i32 = 6;
const ICON_SIZE: i32 = 16;
const ICON_TEXT_GAP: i32 = 4;
/// The maximum width of one button. A long label is cut with an ellipsis (the full path is in
/// the tooltip).
const BUTTON_MAX_WIDTH: i32 = 200;
const CHEVRON_WIDTH: i32 = 28;
const VERTICAL_INSET: i32 = 2;
const CORNER_RADIUS: i32 = 4;

/// The minimum number of tooltip tools to allocate. Recreated when the bookmarks exceed it.
const TOOLTIP_MIN_CAPACITY: usize = 16;

/// The destination when a file drag is at the bar's client coordinates `pt` (#1431). The query
/// also serves to highlight the button being pointed at ([`NFFB_DRAG_OVER`]). `None` if it is
/// not over a button or the list has not been received.
pub(crate) fn drop_destination_at(
    bar: HWND,
    pt: windows::Win32::Foundation::POINT,
) -> Option<crate::presentation::components::specs::DropDestination> {
    let packed = ((pt.y as u16 as u32) << 16) | (pt.x as u16 as u32);
    let hit = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            bar,
            NFFB_DRAG_OVER,
            Some(WPARAM(0)),
            Some(LPARAM(packed as i32 as isize)),
        )
    };
    let index = usize::try_from(hit.0).ok()?.checked_sub(1)?;
    // Read the generation from the same state as the index (on the UI thread, only a brief read
    // from outside `wnd_proc`).
    let generation = unsafe {
        (GetWindowLongPtrW(bar, GWLP_USERDATA) as *const FolderBarState)
            .as_ref()?
            .generation?
    };
    Some(
        crate::presentation::components::specs::DropDestination::RegisteredFolder {
            index,
            generation,
        },
    )
}

/// A file drag left the bar / ended ([`NFFB_DRAG_LEAVE`]).
pub(crate) fn send_drag_leave(bar: HWND) {
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(bar, NFFB_DRAG_LEAVE, None, None);
    }
}

fn scale(px: i32, dpi: u32) -> i32 {
    px * dpi as i32 / 96
}

/// How many buttons of widths `widths` fit when laid out from the front in `avail` (#1431). The
/// second value is whether to place the "»".
///
/// If everything fits, no "»" is placed. If not, the width of the "»" (`chevron_w` plus the gap
/// before it) is **reserved first**, and buttons are laid out as far as the rest allows (drop
/// rather than draw overflowing; the same rule as the command bar). Even if not a single one
/// fits, the "»" is placed — it becomes the entry point to everything that did not fit.
pub(crate) fn fit_count(widths: &[i32], avail: i32, gap: i32, chevron_w: i32) -> (usize, bool) {
    let total: i32 = widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1).max(0);
    if total <= avail {
        return (widths.len(), false);
    }
    let budget = avail - chevron_w - gap;
    let mut used = 0;
    let mut shown = 0;
    for (i, &w) in widths.iter().enumerate() {
        let add = if i == 0 { w } else { gap + w };
        if used + add > budget {
            break;
        }
        used += add;
        shown += 1;
    }
    (shown, true)
}

pub struct FolderBar {
    handle: HWND,
    state: Box<FolderBarState>,
    tooltip: Option<Tooltip>,
    tooltip_capacity: usize,
    parent: HWND,
}

impl FolderBar {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // Ignore the already-registered error

            // Hidden by default. `layout_header` looks at `show_folder_bar` and makes it visible.
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_CLIPSIBLINGS.0),
                0,
                0,
                100,
                28,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )?;

            let mut state = Box::new(FolderBarState::new());
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut FolderBarState as isize,
            );
            Self::apply_accessible_name_to(handle);

            // Accept file drops (copy / move) onto the buttons. Just handing one surface to the
            // same COM implementation as the list, the tree and the tab bar shares the
            // allowed/denied cursor, the modifier keys, the right-drag menu, the virtual drag and
            // the suppression of double deletion on move. It is released by `RevokeDragDrop` in
            // `Drop`.
            let target: windows::Win32::System::Ole::IDropTarget =
                crate::presentation::itemviews::external_drop_target::ExternalDropTarget::for_folder_bar(
                    handle,
                )
                .into();
            if let Err(e) = windows::Win32::System::Ole::RegisterDragDrop(handle, &target) {
                log::warn!("RegisterDragDrop failed for folder bar: {:?}", e);
            }

            let mut slf = Self {
                handle,
                state,
                tooltip: None,
                tooltip_capacity: 0,
                parent,
            };
            slf.ensure_tooltip_capacity();
            Ok(slf)
        }
    }

    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            handle,
            &crate::fl!("acc-name-folder-bar"),
        );
    }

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
            if message == WM_GETOBJECT
                && crate::presentation::accessibility::bar::is_client_object(lparam)
            {
                return accessible::on_get_object(window, wparam);
            }

            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut FolderBarState;
            if state_ptr.is_null() {
                return DefWindowProcW(window, message, wparam, lparam);
            }
            let state = &mut *state_ptr;

            match message {
                WM_ERASEBKGND => LRESULT(1),
                WM_PAINT => renderer::paint(window, state),
                WM_MOUSEMOVE => {
                    event_handler::handle_mouse_move(state, window, message, wparam, lparam)
                }
                WM_MOUSELEAVE => event_handler::handle_mouse_leave(state, window),
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    state.hover.tick(window);
                    LRESULT(0)
                }
                WM_LBUTTONDOWN => event_handler::handle_lbutton_down(state, window, lparam),
                WM_LBUTTONUP => event_handler::handle_lbutton_up(state, window, lparam),
                WM_MBUTTONDOWN => event_handler::handle_mbutton_down(state, window, lparam),
                WM_MBUTTONUP => event_handler::handle_mbutton_up(state, window, lparam),
                WM_RBUTTONDOWN => event_handler::handle_rbutton_down(state, window, lparam),
                WM_RBUTTONUP => event_handler::handle_rbutton_up(state, window, lparam),
                WM_GETDLGCODE => event_handler::handle_getdlgcode(),
                WM_KEYDOWN => {
                    event_handler::handle_key_down(state, window, message, wparam, lparam)
                }
                WM_CONTEXTMENU => event_handler::handle_context_menu(state, window, lparam),
                WM_SETFOCUS => event_handler::handle_set_focus(state, window),
                WM_KILLFOCUS => event_handler::handle_kill_focus(state, window),
                NFFB_DRAG_OVER => event_handler::handle_drag_over(state, window, lparam),
                NFFB_DRAG_LEAVE => event_handler::handle_drag_leave(state, window),
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    /// The pixel width of a label. When no font is set, an approximation of the number of
    /// characters × 8px (96dpi).
    fn measure_text_width(&self, text: &str) -> i32 {
        let approx = || text.chars().count() as i32 * scale(8, self.state.dpi);
        if self.handle.is_invalid() || self.state.font.is_invalid() || text.is_empty() {
            return approx();
        }
        unsafe {
            let dc = GetDC(Some(self.handle));
            if dc.is_invalid() {
                return approx();
            }
            let old = SelectObject(dc, self.state.font.into());
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            SelectObject(dc, old);
            let _ = ReleaseDC(Some(self.handle), dc);
            size.cx
        }
    }

    /// Rebuilds the button row (every time the width, the bookmarks, the font or the DPI change).
    fn recompute_layout(&mut self) {
        let dpi = self.state.dpi;
        self.state.layouts.clear();
        self.state.chevron_rect = None;
        self.state.hint_rect = None;

        let width = self.state.client_width;
        let height = self.state.client_height;
        if width <= 0 || height <= 0 {
            return;
        }
        let side = scale(SIDE_PADDING, dpi);
        let inset = scale(VERTICAL_INSET, dpi).max(1);
        let (top, bottom) = (inset, height - inset);
        let avail = width - side * 2;

        if self.state.items.is_empty() {
            self.state.hint_rect = Some(RECT {
                left: side + scale(BUTTON_PADDING, dpi),
                top,
                right: width - side,
                bottom,
            });
            return;
        }

        let pad = scale(BUTTON_PADDING, dpi);
        let icon = scale(ICON_SIZE, dpi);
        let icon_gap = scale(ICON_TEXT_GAP, dpi);
        let max_w = scale(BUTTON_MAX_WIDTH, dpi);
        let gap = scale(BUTTON_GAP, dpi);
        let chevron_w = scale(CHEVRON_WIDTH, dpi);

        let widths: Vec<i32> = self
            .state
            .items
            .iter()
            .map(|item| {
                let text = self.measure_text_width(&item.label);
                (pad + icon + icon_gap + text + pad).min(max_w)
            })
            .collect();
        let (shown, chevron) = fit_count(&widths, avail, gap, chevron_w);

        let icon_top = (height - icon) / 2;
        let mut x = side;
        for (index, &w) in widths.iter().enumerate().take(shown) {
            let rect = RECT {
                left: x,
                top,
                right: x + w,
                bottom,
            };
            let icon_rect = RECT {
                left: x + pad,
                top: icon_top,
                right: x + pad + icon,
                bottom: icon_top + icon,
            };
            let text_rect = RECT {
                left: icon_rect.right + icon_gap,
                top,
                right: rect.right - pad,
                bottom,
            };
            self.state.layouts.push(ButtonLayout {
                index,
                rect,
                icon_rect,
                text_rect,
            });
            x = rect.right + gap;
        }
        if chevron {
            let left = if shown == 0 { side } else { x };
            self.state.chevron_rect = Some(RECT {
                left,
                top,
                right: (left + chevron_w).min(width - side),
                bottom,
            });
        }

        // Drop the state left on an item that disappeared (prevents a different item from
        // lighting up and a press from lingering).
        let alive = |zone: Option<state::HitZone>, st: &FolderBarState| match zone {
            Some(state::HitZone::Button(i)) => st.layout_of(i).is_some(),
            Some(state::HitZone::Chevron) => st.chevron_rect.is_some(),
            None => true,
        };
        if !alive(self.state.focused, &self.state) {
            self.state.focused = None;
        }
        if !alive(self.state.hover.target(), &self.state) {
            self.state.hover.clear();
        }
    }

    /// Re-sets the tooltips for the laid-out buttons + the "»".
    fn refresh_tooltips(&mut self) {
        self.ensure_tooltip_capacity();
        let Some(tooltip) = &mut self.tooltip else {
            return;
        };
        let mut slot = 0usize;
        for layout in &self.state.layouts {
            if let Some(item) = self.state.items.get(layout.index) {
                tooltip.set_tool(slot, layout.rect, &item.path);
            }
            slot += 1;
        }
        if let Some(rect) = self.state.chevron_rect {
            tooltip.set_tool(slot, rect, &crate::fl!("folder-bar-overflow"));
            slot += 1;
        }
        for i in slot..self.tooltip_capacity {
            tooltip.set_tool(i, RECT::default(), "");
        }
    }

    /// Allocates tools for the number that can be laid out (the number of bookmarks + the "»").
    /// Recreates them if there are not enough.
    fn ensure_tooltip_capacity(&mut self) {
        let needed = (self.state.items.len() + 1).max(TOOLTIP_MIN_CAPACITY);
        if self.tooltip.is_some() && self.tooltip_capacity >= needed {
            return;
        }
        if self.handle.is_invalid() {
            return;
        }
        self.tooltip = None;
        self.tooltip = Tooltip::new(self.parent, self.handle, needed);
        self.tooltip_capacity = if self.tooltip.is_some() { needed } else { 0 };
    }

    fn update_layout(&mut self) {
        self.recompute_layout();
        self.refresh_tooltips();
        self.invalidate_self();
    }

    fn invalidate_self(&self) {
        if self.handle.is_invalid() {
            return;
        }
        unsafe {
            let _ = InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// Re-renders the folder glyph with the current color and DPI.
    fn rebuild_icon(&mut self) {
        if let Some(old) = self.state.folder_icon.take() {
            unsafe {
                let _ = DestroyIcon(old);
            }
        }
        self.state.folder_icon = crate::presentation::glyph_icon::render_hicon(
            crate::presentation::glyph_icon::glyph::FOLDER,
            scale(ICON_SIZE, self.state.dpi),
            self.state.colors.bar.icon,
        );
    }
}

impl FolderBarOperation for FolderBar {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn set_folders(&mut self, generation: u64, folders: Vec<FolderBarItem>) {
        if self.state.generation == Some(generation) && self.state.items == folders {
            return;
        }
        self.state.generation = Some(generation);
        if self.state.items != folders {
            self.state.items = folders;
            // The items were swapped. The press and hover positions may now point at a different
            // item.
            self.state.pressed = None;
            self.state.middle_pressed = None;
            self.state.right_pressed = None;
            self.state.hover.clear();
            self.state.drag_hover = None;
            self.update_layout();
        }
    }

    fn generation(&self) -> Option<u64> {
        self.state.generation
    }

    fn hidden_indices(&self) -> Vec<usize> {
        self.state.hidden_indices()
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
        if self.state.client_width != width || self.state.client_height != height {
            self.state.client_width = width;
            self.state.client_height = height;
            self.update_layout();
        }
    }

    fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.handle, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    fn apply_theme(&mut self, theme: &Theme, font: HFONT, dpi: u32) {
        let breadcrumb = theme.breadcrumb_colors();
        self.state.colors = FolderBarColors {
            bar: theme.command_bar_colors(),
            text: breadcrumb.text_color,
            hint: breadcrumb.chevron_color,
        };
        self.state.font = font;
        self.state.dpi = dpi;
        self.rebuild_icon();
        self.update_layout();
    }

    fn set_mica_active(&mut self, active: bool) {
        if self.state.mica_active != active {
            self.state.mica_active = active;
            self.invalidate_self();
        }
    }

    fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
    }

    fn invalidate(&self) {
        self.invalidate_self();
    }
}

impl Drop for FolderBar {
    fn drop(&mut self) {
        self.state.hover.stop(self.handle);
        unsafe {
            let _ = windows::Win32::System::Ole::RevokeDragDrop(self.handle);
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.handle);
            if let Some(icon) = self.state.folder_icon.take() {
                let _ = DestroyIcon(icon);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::state::HitZone;
    use super::*;

    fn item(label: &str) -> FolderBarItem {
        FolderBarItem {
            label: label.to_string(),
            path: format!(r"C:\{label}"),
        }
    }

    /// A dummy without an HWND (no font is set, so the text width is approximate).
    fn make_bar(width: i32, labels: &[&str]) -> FolderBar {
        let mut state = Box::new(FolderBarState::new());
        state.client_width = width;
        state.client_height = 28;
        state.items = labels.iter().map(|l| item(l)).collect();
        let mut bar = FolderBar {
            handle: HWND(std::ptr::null_mut()),
            state,
            tooltip: None,
            tooltip_capacity: 0,
            parent: HWND(std::ptr::null_mut()),
        };
        bar.recompute_layout();
        bar
    }

    #[test]
    fn all_fit_hides_chevron() {
        assert_eq!(fit_count(&[50, 50, 50], 154, 2, 28), (3, false));
        assert_eq!(fit_count(&[], 100, 2, 28), (0, false));
    }

    /// When they do not fit, the width of the "»" is reserved first, and the tail is moved into
    /// the "»" (the head = the user's priority is kept).
    #[test]
    fn overflow_moves_tail_into_chevron() {
        // 3 buttons need 154 > 153. In the 123 left after subtracting the "»" (28) and the gap
        // (2), 2 fit (50+2+50=102).
        assert_eq!(fit_count(&[50, 50, 50], 153, 2, 28), (2, true));
        // Even if not a single one fits, the "»" is placed (the entry point to everything that
        // did not fit).
        assert_eq!(fit_count(&[200], 100, 2, 28), (0, true));
    }

    #[test]
    fn label_width_is_capped() {
        let bar = make_bar(2000, &[&"あ".repeat(80), "short"]);
        let max_w = scale(BUTTON_MAX_WIDTH, 96);
        assert_eq!(bar.state.layouts.len(), 2);
        assert_eq!(
            bar.state.layouts[0].rect.right - bar.state.layouts[0].rect.left,
            max_w
        );
        assert!(bar.state.layouts[1].rect.right - bar.state.layouts[1].rect.left < max_w);
        // The label rectangle is inside the button (so the ellipsis takes effect).
        let l = &bar.state.layouts[0];
        assert!(l.text_rect.right <= l.rect.right);
    }

    /// The laid-out buttons hold the bookmark index in order from the front. If they drift, a
    /// click navigates, or a drop goes, to a different folder.
    #[test]
    fn layout_index_maps_to_folder_index() {
        let bar = make_bar(260, &["alpha", "beta", "gamma", "delta", "epsilon"]);
        assert!(
            bar.state.chevron_rect.is_some(),
            "the premise is that it overflows at this width"
        );
        for (slot, layout) in bar.state.layouts.iter().enumerate() {
            assert_eq!(layout.index, slot);
        }
        let shown = bar.state.layouts.len();
        assert_eq!(
            bar.state.hidden_indices(),
            (shown..5).collect::<Vec<_>>(),
            "what goes into the \"»\" is the tail that did not fit"
        );
        // The rectangles are inside the band.
        for l in &bar.state.layouts {
            assert!(l.rect.right <= 260 - scale(SIDE_PADDING, 96));
        }
        let chevron = bar.state.chevron_rect.unwrap();
        assert!(chevron.right <= 260 - scale(SIDE_PADDING, 96));
        assert_eq!(
            bar.state.focus_order().last(),
            Some(&HitZone::Chevron),
            "the end of the keyboard traversal is the \"»\""
        );
    }

    #[test]
    fn empty_bar_shows_only_the_hint() {
        let bar = make_bar(400, &[]);
        assert!(bar.state.layouts.is_empty());
        assert!(bar.state.chevron_rect.is_none());
        assert!(bar.state.hint_rect.is_some());
    }
}
