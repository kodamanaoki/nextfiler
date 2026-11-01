use crate::presentation::components::specs::TabControlOperation;
use crate::presentation::constants::layout::{TAB_CONTROL_HEIGHT, TAB_MIN_WIDTH};
use crate::presentation::theme::Theme;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetWindowLongPtrW, HICON, HMENU, IDC_ARROW, KillTimer, LoadCursorW, MSG, RegisterClassExW,
    SetTimer, SetWindowLongPtrW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CAPTURECHANGED, WM_ERASEBKGND,
    WM_GETOBJECT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_SIZE, WM_TIMER, WM_USER, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_VISIBLE,
    WindowFromPoint,
};
use windows::core::w;

mod accessible;
pub(crate) mod drag;
mod event_handler;
mod layout;
mod new_tab_button;
mod renderer;
mod scroll;
mod spinner;
mod state;

pub use state::TabDropTarget;
use state::{TabItem, TabState};

/// The window class name. The single definition source for registration, creation and the class
/// check in [`accessible`].
const CLASS_NAME: windows::core::PCWSTR = w!("NextFilerTabBar");

/// ID of the `SetTimer` that spins the loading spinner (#679).
const SPINNER_TIMER_ID: usize = 1;

/// ID of the `SetTimer` that keeps scrolling at the edge of the tab bar during a drag (#1257).
const DRAG_SCROLL_TIMER_ID: usize = 2;

/// ID of the `SetTimer` that advances the hover fade (#682) of the tab body / + / chevron.
const HOVER_FADE_TIMER_ID: usize = 3;

/// ID of the `SetTimer` that advances the hover fade (#682) of the × button.
///
/// It is separate from the tab body because the × sits inside the tab and is **hovered at the same
/// time** ([`TabState::close_hover`](state::TabState::close_hover)).
const CLOSE_FADE_TIMER_ID: usize = 4;

/// ID of the `SetTimer` that auto-switches tabs on a file-drag dwell (#1498).
const DRAG_SWITCH_TIMER_ID: usize = 5;

// ---- Private messages that drive the tab bar during a file drag (#1498 / #1730) ----
//
// The registered [`IDropTarget`](crate::presentation::itemviews::external_drop_target) translates
// `DragOver` / `DragLeave` and sends them to this bar. The COM side only checks "is it a file
// drag" and passes the coordinates; the tab bar holds the hit test and the timer — the same
// structure as the list merging external D&D (#588) into `ILVM_DRAG_OVER`, and it is also an entry
// point that can be **verified on a real machine by Sending from outside** (the OLE drag itself
// cannot be synthesized).
//
// The prefix is not `TCM_` because that is the namespace of the standard messages of
// `SysTabControl32` (`TCM_FIRST = 0x1300`). This tab bar is precisely a self-made implementation
// that does not use it, so the same spelling would make readers mistake them for the standard
// messages. `NFTB` comes from `NextFilerTabBar` (the window class name).
/// A file drag is passing over the tab bar. `lparam` is the tab bar's client coordinates
/// (`MAKELPARAM(x, y)`).
///
/// The return value is the tab under `lparam` (the destination of the direct drop of #1730)
/// encoded by [`encode_drag_hit`]. It is a return value so that **the hit test does not leave the
/// tab bar**, and the COM side reads it only via [`drop_destination_at`].
pub(crate) const NFTB_DRAG_OVER: u32 = WM_USER + 0x100;
/// A file drag left the tab bar / ended. Dismisses the dwell and the hover.
pub(crate) const NFTB_DRAG_LEAVE: u32 = WM_USER + 0x101;

// ---- Private messages the bars exchange during a cross-pane tab drag (#1417) ----
//
// The grabbing tab bar, while holding the capture, Sends directly to the **opposite pane's tab
// bar** under the pointer. The other side's hit test (whether it is the + button, or which slot)
// is held by the other tab bar — the same split as the file drag's [`NFTB_DRAG_OVER`], so the
// grabbing side knows neither the other's rectangles nor its order. It does not go through the
// parent (main window) because the marker during the drag is a matter of how the tab bars look
// and there is no reason to touch `WindowState`. Only on commit (dropped) is
// `AppMessage::TabDroppedOnPane` sent to the parent.

/// A tab grabbed from the opposite pane is passing over the tab bar. `lparam` is **the
/// receiving side's** client coordinates.
///
/// The return value is the drop target encoded by [`encode_cross_drop`]. The receiving side shows
/// a marker (the vertical insertion line / the + button's hover).
pub(crate) const NFTB_TAB_DRAG_OVER: u32 = WM_USER + 0x102;
/// A tab grabbed from the opposite pane left the tab bar / the drag ended. Dismisses the marker.
pub(crate) const NFTB_TAB_DRAG_LEAVE: u32 = WM_USER + 0x103;

/// Encoding of the return value of [`NFTB_TAB_DRAG_OVER`]. `0` is "cannot drop", `1` is the +
/// button, and slot `i` is `i + 2`. As with [`encode_drag_hit`], `LRESULT(0)` (not handled) is not
/// used as a valid answer.
fn encode_cross_drop(target: Option<TabDropTarget>) -> isize {
    match target {
        None => 0,
        Some(TabDropTarget::NewTab) => 1,
        Some(TabDropTarget::Slot(i)) => i as isize + 2,
    }
}

/// The inverse of [`encode_cross_drop`].
fn decode_cross_drop(value: isize) -> Option<TabDropTarget> {
    match value {
        v if v <= 0 => None,
        1 => Some(TabDropTarget::NewTab),
        v => Some(TabDropTarget::Slot(v as usize - 2)),
    }
}

/// The **other** tab bar under the screen coordinates `screen_pt` that **has the same parent** as
/// `own` (#1417).
///
/// Judging by the class name alone would also pick up the tab bar of a NextFiler in another
/// process (`new-window`) — an `AppMessage` does not reach that one's panes. Matching the parent
/// narrows it down to the opposite pane of the same window.
pub(crate) fn other_tab_bar_at(own: HWND, screen_pt: POINT) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::GetParent;
    let under = unsafe { WindowFromPoint(screen_pt) };
    if under.0.is_null()
        || under == own
        || !crate::presentation::accessibility::bar::is_class(under, CLASS_NAME)
    {
        return None;
    }
    let parent_of = |hwnd| unsafe { GetParent(hwnd) }.ok();
    (parent_of(under).is_some() && parent_of(under) == parent_of(own)).then_some(under)
}

/// Asks the opposite pane's tab bar `bar` where a drop at the screen coordinates `screen_pt` would
/// go ([`NFTB_TAB_DRAG_OVER`]). As a side effect `bar` shows a marker.
pub(crate) fn query_cross_drop(bar: HWND, screen_pt: POINT) -> Option<TabDropTarget> {
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    let mut pt = screen_pt;
    unsafe {
        let _ = ScreenToClient(bar, &mut pt);
    }
    let packed = ((pt.y as u16 as u32) << 16) | (pt.x as u16 as u32);
    let answer = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            bar,
            NFTB_TAB_DRAG_OVER,
            Some(WPARAM(0)),
            Some(LPARAM(packed as i32 as isize)),
        )
    };
    decode_cross_drop(answer.0)
}

/// Makes the opposite pane's tab bar `bar` dismiss its marker ([`NFTB_TAB_DRAG_LEAVE`]).
pub(crate) fn send_cross_leave(bar: HWND) {
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(bar, NFTB_TAB_DRAG_LEAVE, None, None);
    }
}

/// Encoding of the return value of [`NFTB_DRAG_OVER`] (#1730). `None` = not a tab (the + button,
/// chevrons, outside the viewport) is `0`, and tab `i` is `i + 1`. `LRESULT(0)` can also be read
/// as "not handled", so the point is **not to return tab 0 as 0**.
fn encode_drag_hit(hit: Option<usize>) -> isize {
    hit.map_or(0, |i| i as isize + 1)
}

/// The inverse of [`encode_drag_hit`].
fn decode_drag_hit(value: isize) -> Option<usize> {
    (value > 0).then(|| value as usize - 1)
}

/// Asks the tab bar for the hit test of a file drag and obtains the drop destination (#1730).
///
/// It uses as is the split of #1498 that **the tab bar (`tab_at`) holds the hit test** — the COM
/// side passes a point and receives only the answer, without knowing the tab rectangles or the
/// order. As a side effect the dwell measurement and the hover also advance, but those should be
/// conveyed to the tab bar on every `DragOver` anyway, so one message suffices.
pub(crate) fn drop_destination_at(
    bar: HWND,
    pt: POINT,
) -> Option<crate::presentation::components::specs::DropDestination> {
    let packed = ((pt.y as u16 as u32) << 16) | (pt.x as u16 as u32);
    let hit = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            bar,
            NFTB_DRAG_OVER,
            Some(WPARAM(0)),
            Some(LPARAM(packed as i32 as isize)),
        )
    };
    let tab_index = decode_drag_hit(hit.0)?;
    Some(
        crate::presentation::components::specs::DropDestination::Tab {
            pane_index: event_handler::pane_index_of(bar),
            tab_index,
        },
    )
}

/// Tells the tab bar that the file drag left it / ended ([`NFTB_DRAG_LEAVE`]).
pub(crate) fn send_drag_leave(bar: HWND) {
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(bar, NFTB_DRAG_LEAVE, None, None);
    }
}

/// Redirects the destination of `WM_MOUSEWHEEL` so that it becomes "the tab bar under the cursor"
/// (#1257).
///
/// **Call this from the message loop (`MainWindow::run`) on every message.** The wheel by design
/// goes to the window that has focus, but the tab bar has no path on which `set_focus` is called
/// and **does not hold focus**, so handling `WM_MOUSEWHEEL` on the bar side would never receive it.
///
/// It redirects only when the tab bar is under the cursor. Making every control hover-first would
/// change the meaning of existing paths, including edit fields and combo boxes (that is a separate
/// decision).
pub(crate) fn retarget_wheel(message: &mut MSG) {
    if message.message != WM_MOUSEWHEEL {
        return;
    }
    // The wheel's coordinates are screen coordinates.
    let pt = POINT {
        x: (message.lParam.0 & 0xFFFF) as i16 as i32,
        y: ((message.lParam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    let under_cursor = unsafe { WindowFromPoint(pt) };
    if crate::presentation::accessibility::bar::is_class(under_cursor, CLASS_NAME) {
        message.hwnd = under_cursor;
    }
}

pub struct TabControl {
    handle: HWND,
    state: Box<TabState>,
}

impl TabControl {
    pub fn new(parent: HWND, id: i32) -> Result<Self, windows::core::Error> {
        unsafe {
            let h_instance = GetModuleHandleW(None)?;

            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(Self::wnd_proc),
                hInstance: h_instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                // Self-drawing on WM_ERASEBKGND, so the background brush is null
                hbrBackground: HBRUSH(std::ptr::null_mut()),
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            RegisterClassExW(&wc); // ignore the already-registered error

            let handle = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                CLASS_NAME,
                w!(""),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_CLIPCHILDREN.0),
                0,
                0,
                // pane_layout gives the DPI-scaled real size right after creation, so this is a
                // placeholder that never appears on screen. Use the layout constants rather than
                // literals so that changes to the constants propagate.
                TAB_MIN_WIDTH,
                TAB_CONTROL_HEIGHT,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                Some(h_instance.into()),
                None,
            )?;

            let mut state = Box::<TabState>::default();

            // Store the raw pointer to the state in GWLP_USERDATA
            SetWindowLongPtrW(
                handle,
                GWLP_USERDATA,
                state.as_mut() as *mut TabState as isize,
            );

            Self::apply_accessible_name_to(handle);

            // Register an `IDropTarget` to receive the dwell of a file drag (#1498) and the direct
            // drop onto a tab (#1730). Just handing **the tab bar as a surface** to exactly the
            // same COM implementation as the list and the tree shares the gatekeeper-adjacent
            // conventions — the right-drag menu, virtual drag (#597), suppression of the double
            // deletion on move — without writing them again. `RegisterDragDrop` holds the COM
            // object with AddRef, so the local `target` may be dropped, and the release is the
            // `RevokeDragDrop` in `Drop`. Assumes creation on a UI thread where OleInitialize has
            // been done (the same as #588).
            let target: windows::Win32::System::Ole::IDropTarget =
                crate::presentation::itemviews::external_drop_target::ExternalDropTarget::for_tab_bar(
                    handle,
                )
                .into();
            if let Err(e) = windows::Win32::System::Ole::RegisterDragDrop(handle, &target) {
                log::warn!("RegisterDragDrop failed for tab bar: {:?}", e);
            }

            Ok(Self { handle, state })
        }
    }

    /// Puts the name for assistive technology (#802) on the tab bar. Individual tabs are
    /// self-drawn and have no child window, so exposing them per tab is a follow-up Issue.
    ///
    /// **Both creation and the locale switch (#1667) pass through here.**
    fn apply_accessible_name_to(handle: HWND) {
        crate::presentation::accessibility::set_accessible_name(
            handle,
            &crate::fl!("acc-name-tab-bar"),
        );
    }

    /// The window procedure itself.
    ///
    /// The message handling itself is done by [`Self::dispatch`]; here WinEvents to assistive
    /// technology are emitted after processing (#1222). Tabs also change through operations on
    /// another pane, so the side that caused the change is not made to remember the notification;
    /// after every message the current value is derived and compared with the previous one.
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
            // A query from assistive technology (#1222). Only `OBJID_CLIENT` exposes the tabs; the
            // window frame is left to the default standard object.
            if message == WM_GETOBJECT
                && crate::presentation::accessibility::bar::is_client_object(lparam)
            {
                return accessible::on_get_object(window, wparam);
            }

            let state_ptr = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut TabState;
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
                // The dwell of a file drag (#1498). The coordinates are the tab bar's client
                // coordinates. The return value is the tab under `pt` (#1730).
                NFTB_DRAG_OVER => {
                    let pt = event_handler::lparam_to_point(lparam);
                    let hit = event_handler::on_drag_over(&mut *state_ptr, window, pt);
                    LRESULT(encode_drag_hit(hit))
                }
                NFTB_DRAG_LEAVE => {
                    event_handler::on_drag_leave(&mut *state_ptr, window);
                    LRESULT(0)
                }
                // A tab grabbed from the opposite pane passing over (#1417). The coordinates are
                // this tab bar's client coordinates.
                NFTB_TAB_DRAG_OVER => {
                    let pt = event_handler::lparam_to_point(lparam);
                    let target = event_handler::on_cross_drag_over(&mut *state_ptr, window, pt);
                    LRESULT(encode_cross_drop(target))
                }
                NFTB_TAB_DRAG_LEAVE => {
                    event_handler::on_cross_drag_leave(&mut *state_ptr, window);
                    LRESULT(0)
                }
                WM_LBUTTONDOWN => {
                    event_handler::handle_lbutton_down(&mut *state_ptr, window, lparam)
                }
                WM_LBUTTONUP => event_handler::handle_lbutton_up(&mut *state_ptr, window, lparam),
                // When the capture is taken away, cancel the drag reorder (#901).
                WM_CAPTURECHANGED => event_handler::handle_capture_changed(&mut *state_ptr, window),
                WM_MBUTTONUP => event_handler::handle_mbutton_up(&*state_ptr, window, lparam),
                // Horizontal scrolling of the tab bar (#1257). It arrives here only when
                // `retarget_wheel` redirected the destination (this bar does not hold focus).
                WM_MOUSEWHEEL => event_handler::handle_mouse_wheel(&mut *state_ptr, window, wparam),
                // The tab bar width affects the amount of tab compression (#1255) and the position
                // of the + button (#679), so besides noting the width the layout is rebuilt. The
                // class has `CS_HREDRAW`, so the OS triggers the redraw.
                WM_SIZE => {
                    let state = &mut *state_ptr;
                    state.client_width = (lparam.0 & 0xFFFF) as i16 as i32;
                    layout::recompute(state, window);
                    DefWindowProcW(window, message, wparam, lparam)
                }
                // Edge scrolling during a drag (#1257). It advances even while the pointer is
                // still.
                WM_TIMER if wparam.0 == DRAG_SCROLL_TIMER_ID => {
                    event_handler::on_drag_scroll_tick(&mut *state_ptr, window);
                    LRESULT(0)
                }
                // Switch tabs on the dwell of a file drag (#1498). **Release the borrow before
                // sending** — the parent rewrites this bar's selection inside this synchronous
                // notification.
                WM_TIMER if wparam.0 == DRAG_SWITCH_TIMER_ID => {
                    let message = event_handler::take_drag_switch_message(&mut *state_ptr, window);
                    if let Some(message) = message {
                        event_handler::send_to_parent(window, message);
                    }
                    LRESULT(0)
                }
                // Frame stepping of the hover fade (#682).
                WM_TIMER if wparam.0 == HOVER_FADE_TIMER_ID => {
                    event_handler::on_hover_fade_tick(&mut *state_ptr, window);
                    LRESULT(0)
                }
                WM_TIMER if wparam.0 == CLOSE_FADE_TIMER_ID => {
                    event_handler::on_close_fade_tick(&mut *state_ptr, window);
                    LRESULT(0)
                }
                // Frame stepping of the spinner (#679).
                WM_TIMER if wparam.0 == SPINNER_TIMER_ID => {
                    let state = &mut *state_ptr;
                    state.spinner_phase = state.spinner_phase.wrapping_add(1);
                    let _ =
                        windows::Win32::Graphics::Gdi::InvalidateRect(Some(window), None, false);
                    LRESULT(0)
                }
                _ => DefWindowProcW(window, message, wparam, lparam),
            }
        }
    }

    fn invalidate(&self) {
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(self.handle), None, false);
        }
    }

    /// Discards the pressed/dragged index (#901). **Always call this before and after an operation
    /// that changes the tab count or order.**
    ///
    /// These are indices in display order, so when tabs are added, removed or moved they would
    /// point at a different tab. Even while grabbing with the mouse, the order can change through
    /// the keyboard or job completion (such as `Ctrl+Insert` during a drag), so if the order
    /// changes while pressed, the user is made to grab again.
    ///
    /// The dwelling target of a file drag (#1498) is discarded for the same reason — it **switches
    /// to the tab at that index** after 700ms, so carrying it over would bring a different tab to
    /// the front where the order changed. The next `NFTB_DRAG_OVER` makes the dwell count again.
    fn forget_press(&mut self) {
        // If a tab is being carried to the opposite pane, make the other side dismiss its marker
        // too (#1417).
        event_handler::abandon_cross_drag(&mut self.state);
        self.state.drag = None;
        self.state.pressed_tab_index = None;
        self.state.press_origin = None;
        // When the grabbed state is discarded, stop edge scrolling (#1257) too. If left, only the
        // tab bar keeps moving.
        event_handler::sync_drag_scroll_timer(&mut self.state, self.handle);
        event_handler::forget_drag_hover(&mut self.state, self.handle);
    }

    fn update_layout(&mut self) {
        layout::recompute(&mut self.state, self.handle);
        self.invalidate();
    }

    /// Scrolls the tab bar until the tab at display order `index` is inside the viewport (#1257).
    ///
    /// **Call this from the paths where the selection changes.** It is not called from
    /// [`layout::recompute`](layout::recompute), which rebuilds the layout — every time a
    /// background listing rewrites a caption, the manually scrolled position would be rolled back.
    fn scroll_into_view(&mut self, index: usize) {
        let delta = scroll::into_view_delta(&self.state.layouts, &self.state.geometry, index);
        let target = self.state.scroll_x + delta;
        if scroll::set_scroll(&mut self.state, target) {
            self.invalidate();
        }
    }

    /// Matches the timer to whether any tab is loading (#679). **Always call this after an
    /// operation that can change `loading`.**
    ///
    /// In an environment where animation is turned off (`SPI_GETCLIENTAREAANIMATION` is false) the
    /// timer is not armed. The spinner is drawn still at frame 0, and "it is loading" is still
    /// conveyed.
    fn sync_spinner_timer(&mut self) {
        // A dummy without an HWND (unit tests) holds only the state and does not touch the OS
        // timer.
        if self.handle.0.is_null() {
            return;
        }
        let want =
            self.state.items.iter().any(|i| i.loading) && spinner::client_area_animation_enabled();
        if want == self.state.spinner_timer {
            return;
        }
        unsafe {
            if want {
                SetTimer(
                    Some(self.handle),
                    SPINNER_TIMER_ID,
                    crate::presentation::constants::layout::TAB_SPINNER_INTERVAL_MS,
                    None,
                );
            } else {
                let _ = KillTimer(Some(self.handle), SPINNER_TIMER_ID);
                // When loading next starts, it begins spinning from straight up.
                self.state.spinner_phase = 0;
            }
        }
        self.state.spinner_timer = want;
    }
}

impl TabControlOperation for TabControl {
    fn get_handle(&self) -> HWND {
        self.handle
    }

    fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.handle);
        // The color name that goes into a tab's name (#1437) also changes with the language.
        // Advance the version and notify the difference on the spot — a folder tab's caption is
        // not rewritten by a language switch and there is no guarantee that a message reaches the
        // tab bar, so do not wait for the notification after the next message.
        let epoch = &self.state.locale_epoch;
        epoch.set(epoch.get().wrapping_add(1));
        accessible::notify_changes(self.handle);
    }

    fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.handle));
        }
    }

    fn invalidate(&self) {
        self.invalidate();
    }

    fn insert_tab(&mut self, index: usize, text: &str, icon: Option<HICON>) {
        let insert_at = index.min(self.state.items.len());
        self.state.items.insert(
            insert_at,
            TabItem {
                caption: text.to_owned(),
                icon,
                // Listing is submitted after the tab is created. Setting it is the job of
                // `set_tab_loading`.
                loading: false,
                // A new tab is always unlocked. Paths that carry over an existing lock through
                // restore or duplication call `set_tab_locked` afterwards (see
                // `Pane::sync_tab_locks`).
                locked: false,
                // A new tab is always colorless. Paths that carry over a color call
                // `set_tab_color` afterwards (see `Pane::sync_tabs` / `Pane::add_tab_at`).
                color: None,
            },
        );
        if let Some(sel) = self.state.selected_index
            && insert_at <= sel
        {
            self.state.selected_index = Some(sel + 1);
        }
        // Shift the right-click menu's target by the same amount (#1734). Like the selection it is
        // held as a display index, so unless it follows, the marker would move to a different tab.
        if let Some(target) = self.state.menu_target
            && insert_at <= target
        {
            self.state.menu_target = Some(target + 1);
        }
        self.forget_press();
        self.update_layout();
    }

    fn delete_tab(&mut self, index: usize) {
        if index >= self.state.items.len() {
            return;
        }
        if let Some(icon) = self.state.items[index].icon.take() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
            }
        }
        self.state.items.remove(index);
        self.state.selected_index = match self.state.selected_index {
            Some(sel) if sel == index => {
                if self.state.items.is_empty() {
                    None
                } else {
                    Some(sel.saturating_sub(1))
                }
            }
            Some(sel) if sel > index => Some(sel - 1),
            other => other,
        };
        // Make the right-click menu's target follow too (#1734, PR #1998 review P2). **If the
        // target itself disappeared, drop the marker along with it** — it must not shift to a
        // neighbor the way the selection does. The command side looks the pressed tab up again by
        // `view_id` and "does nothing if it is gone", so shifting to a neighbor would make *an
        // unrelated tab light up as the target of an operation that does nothing*.
        //
        // Following is needed because the auto-close of #1991 reduces tabs **while the menu is
        // open** (it originates in the asynchronous results of file watching events and existence
        // checks, and the popup's modal loop dispatches them). If only the marker did not move, the
        // only target display for the destructive items would disagree with the actual target.
        self.state.menu_target = match self.state.menu_target {
            Some(target) if target == index => None,
            Some(target) if target > index => Some(target - 1),
            other => other,
        };
        self.forget_press();
        // If a loading tab is closed along with it, drop the timer when it was the last one
        // (#679).
        self.sync_spinner_timer();
        self.update_layout();
    }

    fn move_tab(&mut self, from: usize, to: usize) {
        let len = self.state.items.len();
        if from >= len || to >= len || from == to {
            return;
        }
        let item = self.state.items.remove(from);
        self.state.items.insert(to, item);
        self.state.selected_index = self
            .state
            .selected_index
            .map(|sel| drag::follow_index(sel, from, to));
        // Make the target follow by identity too (#1734). A reorder originates from user input, so
        // it does not happen while the menu is open, but keep the following rule aligned with the
        // selection — if only this were left in place, then when a "reorder without input" is
        // introduced in the future, only the marker would be left behind.
        self.state.menu_target = self
            .state
            .menu_target
            .map(|target| drag::follow_index(target, from, to));
        // A reorder changes the tab positions, so make both the press and the hover be redone. The
        // hover key is a display-order index, so if the fade (#682) were left too, **a different
        // tab** would light up as it fades away.
        self.forget_press();
        self.state.hover.clear();
        self.state.close_hover.clear();
        self.update_layout();
        // Bring the moved tab into view (#1257). If a tab carried to the edge and dropped vanished
        // outside the viewport the moment it was released, it would be unclear what happened.
        self.scroll_into_view(to);
    }

    fn set_item_text(&mut self, index: usize, text: &str) {
        if let Some(item) = self.state.items.get_mut(index) {
            item.caption = text.to_owned();
            self.update_layout();
        }
    }

    fn caption(&self, index: usize) -> Option<String> {
        self.state.items.get(index).map(|i| i.caption.clone())
    }

    fn set_tab_icon(&mut self, tab_index: usize, icon: HICON) {
        if let Some(item) = self.state.items.get_mut(tab_index) {
            if let Some(old) = item.icon.take() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(old);
                }
            }
            item.icon = Some(icon);
            self.update_layout();
        }
    }

    fn set_tab_loading(&mut self, tab_index: usize, loading: bool) {
        let Some(item) = self.state.items.get_mut(tab_index) else {
            return;
        };
        if item.loading == loading {
            return;
        }
        item.loading = loading;
        self.sync_spinner_timer();
        // The width does not change (the spinner uses the same rectangle as the icon), so no
        // relayout is needed.
        self.invalidate();
    }

    fn set_tab_locked(&mut self, tab_index: usize, locked: bool) {
        let Some(item) = self.state.items.get_mut(tab_index) else {
            return;
        };
        if item.locked == locked {
            return;
        }
        item.locked = locked;
        // The width does not change (the × picture merely becomes a padlock), so no relayout is
        // needed, but a redraw is (#1395 M2: draw the padlock at the × position, and the × hit
        // area is also not set while locked).
        self.invalidate();
    }

    fn set_tab_color(&mut self, tab_index: usize, color: Option<crate::domain::tag::TagColor>) {
        let Some(item) = self.state.items.get_mut(tab_index) else {
            return;
        };
        if item.color == color {
            return;
        }
        item.color = color;
        // The width does not change (a stripe is merely laid), so no relayout is needed, but a
        // redraw is (#1437).
        self.invalidate();
    }

    fn refresh_animation_setting(&mut self) {
        let spinning = self.state.items.iter().any(|i| i.loading);
        self.sync_spinner_timer();
        // The side that was stopped must be redrawn as a still image at frame 0 (because
        // `sync_spinner_timer` only resets the frame number and does not trigger the next redraw).
        // If it was not spinning, the look does not change.
        if spinning {
            self.invalidate();
        }
    }

    fn get_current_sel(&self) -> Option<usize> {
        self.state.selected_index
    }

    fn set_current_sel(&mut self, index: usize) {
        if index < self.state.items.len() {
            // Scroll (#1257) only when the selection **changed**. If it scrolled even when the same
            // index is set again, then since `update_active_tab_text` calls this on every caption
            // update, the manually scrolled position would be rolled back when a background
            // listing completes.
            let changed = self.state.selected_index != Some(index);
            self.state.selected_index = Some(index);
            if changed {
                // If a tab chosen with the keyboard (`Ctrl+Tab` etc.) is outside the viewport,
                // scroll to it.
                self.scroll_into_view(index);
            }
            self.invalidate();
        }
    }

    fn apply_theme(&mut self, theme: &Theme, font: HFONT) {
        self.state.font = font;
        self.state.colors = theme.tab_colors();
        self.update_layout();
    }

    fn set_dpi(&mut self, dpi: u32) {
        self.state.dpi = dpi;
        self.update_layout();
    }

    fn hit_test(&self, pt: POINT) -> Option<usize> {
        // The judgment goes through the same gate as the bar's internal pointer path (#1257). If
        // this were a plain rectangle scan, an invisible tab outside the viewport would become the
        // target of the context menu's "Close Tab".
        event_handler::tab_at(&self.state, pt)
    }

    fn set_menu_target(&mut self, index: Option<usize>) {
        if self.state.menu_target == index {
            return;
        }
        self.state.menu_target = index;
        // **Repaint synchronously.** The popup enters its modal loop right after, so with
        // `InvalidateRect` alone the marker could appear only after the menu opened (= after it
        // overlapped). The `WM_PAINT` that runs here touches only the tab bar's own `TabState`, so
        // it has nothing to do with the borrow of `WindowState`.
        self.invalidate();
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::UpdateWindow(self.handle);
        }
    }
}

impl Drop for TabControl {
    fn drop(&mut self) {
        // Clear GWLP_USERDATA so that a dangling pointer is not referenced after the window is
        // destroyed
        unsafe {
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
        }
        // Drop the spinner's timer (#679). `DestroyWindow` would release it too, but a `WM_TIMER`
        // after `GWLP_USERDATA` is cleared cannot fetch the state and passes through, so stop it
        // explicitly to keep things symmetric.
        if self.state.spinner_timer {
            unsafe {
                let _ = KillTimer(Some(self.handle), SPINNER_TIMER_ID);
            }
            self.state.spinner_timer = false;
        }
        // Drop the hover fade (#682) timers too.
        self.state.hover.stop(self.handle);
        self.state.close_hover.stop(self.handle);
        // Edge scrolling during a drag (#1257) is likewise wound down symmetrically.
        if self.state.drag_scroll_timer {
            unsafe {
                let _ = KillTimer(Some(self.handle), DRAG_SCROLL_TIMER_ID);
            }
            self.state.drag_scroll_timer = false;
        }
        // The file-drag auto-switch (#1498) timer and the `IDropTarget` registration are removed
        // symmetrically too.
        if self.state.drag_switch_timer {
            unsafe {
                let _ = KillTimer(Some(self.handle), DRAG_SWITCH_TIMER_ID);
            }
            self.state.drag_switch_timer = false;
        }
        unsafe {
            let _ = windows::Win32::System::Ole::RevokeDragDrop(self.handle);
        }
        // Release the icons
        for item in &mut self.state.items {
            if let Some(icon) = item.icon.take() {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
                }
            }
        }
        unsafe {
            if !self.handle.0.is_null() {
                let _ = DestroyWindow(self.handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::constants::layout::{
        TAB_CLOSE_BUTTON_SIZE, TAB_CLOSE_GAP, TAB_CONTROL_HEIGHT, TAB_ICON_GAP, TAB_ICON_SIZE,
        TAB_LEFT_PADDING, TAB_MIN_WIDTH, TAB_RIGHT_PADDING,
    };
    use state::TabHoverTarget;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::System::SystemServices::MK_LBUTTON;

    /// The width of the "roomy tab bar" that the tests here assume. A few tabs fit at their
    /// natural width.
    const ROOMY_BAR: i32 = 800;

    /// Helper that assembles a dummy TabControl that needs no HWND.
    ///
    /// The tab bar width is given a **roomy value**. With the real initial value
    /// (`TabState::default` = the placeholder width at creation), tab width compression (#1255)
    /// would always take effect down to the lower limit, and even tests unrelated to width would
    /// see minimum-width tabs. A test that looks at the narrowness of the tab bar itself replaces
    /// `state.client_width` and then lays the tabs out again.
    fn make_tab_control() -> TabControl {
        let mut state = Box::<TabState>::default();
        state.client_width = ROOMY_BAR;
        TabControl {
            handle: HWND(std::ptr::null_mut()),
            state,
        }
    }

    /// `caption` returns the heading the tab bar currently shows, is updated by `set_item_text`,
    /// and is `None` when out of range.
    ///
    /// **Fails when:** an implementation that keeps holding the string from insertion, or one that
    /// panics when out of range.
    #[test]
    fn caption_returns_the_current_heading() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "first", None);
        tc.insert_tab(1, "second", None);
        assert_eq!(tc.caption(1).as_deref(), Some("second"));

        tc.set_item_text(1, "renamed");

        assert_eq!(tc.caption(1).as_deref(), Some("renamed"));
        assert_eq!(tc.caption(0).as_deref(), Some("first"));
        assert_eq!(tc.caption(2), None);
    }

    #[test]
    fn test_insert_and_layout_single_tab() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Test", None);

        assert_eq!(tc.state.layouts.len(), 1);
        let layout = &tc.state.layouts[0];

        // The tab's left edge starts at 0
        assert_eq!(layout.tab_rect.left, 0);

        // Left edge of the icon rectangle = left_pad
        assert_eq!(layout.icon_rect.left, TAB_LEFT_PADDING);
        assert_eq!(layout.icon_rect.right, TAB_LEFT_PADDING + TAB_ICON_SIZE);

        // Left edge of the text rectangle = right edge of the icon + icon_gap
        assert_eq!(
            layout.text_rect.left,
            TAB_LEFT_PADDING + TAB_ICON_SIZE + TAB_ICON_GAP
        );

        // Right edge of the × button rectangle = right edge of the tab - right_pad
        assert_eq!(
            layout.close_btn_rect.right,
            layout.tab_rect.right - TAB_RIGHT_PADDING
        );

        // Right edge of the text rectangle = left edge of the × button - close_gap
        assert_eq!(
            layout.text_rect.right,
            layout.close_btn_rect.left - TAB_CLOSE_GAP
        );

        // Tab height
        assert_eq!(layout.tab_rect.bottom, TAB_CONTROL_HEIGHT);
    }

    #[test]
    fn test_tab_min_width_enforced() {
        let mut tc = make_tab_control();
        // Empty-string tab → text_width ≈ 0 → min_width should apply
        tc.insert_tab(0, "", None);

        let layout = &tc.state.layouts[0];
        let tab_w = layout.tab_rect.right - layout.tab_rect.left;
        assert!(
            tab_w >= TAB_MIN_WIDTH,
            "tab_w={tab_w} should be >= TAB_MIN_WIDTH={TAB_MIN_WIDTH}"
        );
    }

    #[test]
    fn test_multiple_tabs_adjacent() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab1", None);
        tc.insert_tab(1, "Tab2", None);

        assert_eq!(tc.state.layouts.len(), 2);
        // left of the 2nd = right of the 1st
        assert_eq!(
            tc.state.layouts[1].tab_rect.left,
            tc.state.layouts[0].tab_rect.right
        );
    }

    #[test]
    fn test_delete_tab_adjusts_selected_index() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.insert_tab(1, "B", None);
        tc.insert_tab(2, "C", None);
        tc.set_current_sel(2);

        // Delete index=1 → selected shifts from 2 to 1
        tc.delete_tab(1);
        assert_eq!(tc.state.selected_index, Some(1));
        assert_eq!(tc.state.layouts.len(), 2);
    }

    #[test]
    fn test_delete_selected_tab_falls_back() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.insert_tab(1, "B", None);
        tc.set_current_sel(1);

        // Delete the selected tab → falls back to the previous tab (0)
        tc.delete_tab(1);
        assert_eq!(tc.state.selected_index, Some(0));
    }

    /// The right-click menu's target tab is drawn with the hover look **even when the pointer is
    /// not on it** (#1734).
    ///
    /// When the popup takes the capture, `WM_MOUSELEAVE` reaches the tab bar and the hover
    /// disappears, so without this, at the moment of choosing "Close Other Tabs" / "Close Tabs to
    /// the Left" / "Close Tabs to the Right", there would be no marker of the base tab at all.
    /// The point is to **measure with hover at 0** — with scaffolding where the hover stays
    /// applied, removing the marker would return the same value and stay green.
    #[test]
    fn the_context_menu_target_is_drawn_as_hovered() {
        use super::renderer::tab_hover_alpha;

        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.insert_tab(1, "B", None);

        assert_eq!(
            tab_hover_alpha(&tc.state, 1),
            0.0,
            "premise: no hover is applied"
        );

        tc.set_menu_target(Some(1));
        assert_eq!(
            tab_hover_alpha(&tc.state, 1),
            1.0,
            "the target tab is drawn as if hovered"
        );
        assert_eq!(
            tab_hover_alpha(&tc.state, 0),
            0.0,
            "a tab that is not the target does not change"
        );

        // Clear it on close. If forgotten, the marker stays put (on the premise that `act` of
        // `show_tab_context_menu` is called even when nothing is chosen, this checks only the
        // state-side receiver).
        tc.set_menu_target(None);
        assert_eq!(tab_hover_alpha(&tc.state, 1), 0.0);
    }

    /// **The menu target's marker follows tabs being added or removed** (#1734, PR #1998 review
    /// P2).
    ///
    /// The marker is held as a display index, like the selection. The auto-close of #1991 reduces
    /// tabs **while the menu is open** (it originates in the asynchronous results of file watching
    /// events and existence checks, and the popup's modal loop dispatches them), so if left in
    /// place the marker would move to a different tab, and the only target display for the
    /// destructive items would disagree with the actual target.
    ///
    /// **Only when the target itself disappears is the marker dropped rather than shifted to a
    /// neighbor.** The command side looks the pressed tab up again by `view_id` and "does nothing
    /// if it is gone", so shifting would make *an unrelated tab light up as the target of an
    /// operation that does nothing*.
    #[test]
    fn the_context_menu_target_follows_tab_changes() {
        use super::renderer::tab_hover_alpha;

        let mut tc = make_tab_control();
        for name in ["A", "B", "C", "D"] {
            let at = tc.state.items.len();
            tc.insert_tab(at, name, None);
        }

        // With C (index 2) pressed, the preceding A was auto-closed.
        tc.set_menu_target(Some(2));
        tc.delete_tab(0);
        assert_eq!(
            tc.state.menu_target,
            Some(1),
            "moves up and points at the same tab"
        );
        assert_eq!(
            tab_hover_alpha(&tc.state, 1),
            1.0,
            "C is the one that lights up"
        );
        assert_eq!(
            tab_hover_alpha(&tc.state, 2),
            0.0,
            "if left in place, this (D) would light up and disagree with the actual target"
        );

        // Even when a later tab disappears, the target does not move.
        tc.delete_tab(2);
        assert_eq!(tc.state.menu_target, Some(1));

        // It also shifts by tabs added in front.
        tc.insert_tab(0, "Z", None);
        assert_eq!(tc.state.menu_target, Some(2));

        // A reorder is followed by the same rule as the selection.
        tc.move_tab(2, 0);
        assert_eq!(tc.state.menu_target, Some(0));

        // **If the target itself disappears, drop it** (do not shift to a neighbor).
        tc.delete_tab(0);
        assert_eq!(tc.state.menu_target, None);
        assert_eq!(tab_hover_alpha(&tc.state, 0), 0.0);
    }

    #[test]
    fn test_hit_test_correct_index() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab1", None);
        tc.insert_tab(1, "Tab2", None);

        let right_of_first = tc.state.layouts[0].tab_rect.right;
        // A point inside the 1st tab
        let pt1 = POINT {
            x: right_of_first - 1,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt1), Some(0));

        // A point inside the 2nd tab
        let pt2 = POINT {
            x: right_of_first + 1,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt2), Some(1));

        // Outside the tabs
        let pt_out = POINT {
            x: tc.state.layouts[1].tab_rect.right + 10,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt_out), None);
    }

    #[test]
    fn test_set_item_text_recomputes_layout() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        let old_w = tc.state.layouts[0].tab_rect.right - tc.state.layouts[0].tab_rect.left;

        tc.set_item_text(0, "Very Long Caption Text");
        let new_w = tc.state.layouts[0].tab_rect.right - tc.state.layouts[0].tab_rect.left;

        assert!(new_w > old_w, "longer caption should widen the tab");
    }

    #[test]
    fn test_icon_rect_vertically_centered() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab", None);
        let l = &tc.state.layouts[0];
        let icon_h = l.icon_rect.bottom - l.icon_rect.top;
        assert_eq!(icon_h, TAB_ICON_SIZE);
        // Vertically centered: top and bottom are symmetric within tab_rect
        let expected_top = (TAB_CONTROL_HEIGHT - TAB_ICON_SIZE) / 2;
        assert_eq!(l.icon_rect.top, expected_top);
    }

    #[test]
    fn test_close_btn_rect_vertically_centered() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab", None);
        let l = &tc.state.layouts[0];
        let btn_h = l.close_btn_rect.bottom - l.close_btn_rect.top;
        assert_eq!(btn_h, TAB_CLOSE_BUTTON_SIZE);
        let expected_top = (TAB_CONTROL_HEIGHT - TAB_CLOSE_BUTTON_SIZE) / 2;
        assert_eq!(l.close_btn_rect.top, expected_top);
    }

    #[test]
    fn test_insert_before_selected_shifts_index() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.set_current_sel(0);

        // Insert before the selected tab (0) → selected shifts to 1
        tc.insert_tab(0, "B", None);
        assert_eq!(tc.state.selected_index, Some(1));
    }

    #[test]
    fn test_ampersand_in_tab_name_is_stored_as_is() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A&B Project", None);
        assert_eq!(tc.state.items[0].caption, "A&B Project");

        tc.set_item_text(0, "C&D");
        assert_eq!(tc.state.items[0].caption, "C&D");
    }

    #[test]
    fn test_layout_scales_with_dpi() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab", None);
        let w_96 = tc.state.layouts[0].tab_rect.right;

        tc.set_dpi(192); // 200% DPI
        let w_192 = tc.state.layouts[0].tab_rect.right;

        assert_eq!(w_192, w_96 * 2, "200% DPI should double all pixel values");
    }

    #[test]
    fn test_delete_selected_first_tab_promotes_next() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "A", None);
        tc.insert_tab(1, "B", None);
        tc.insert_tab(2, "C", None);
        tc.set_current_sel(0); // select A

        // Delete the first, A → B moves up to index=0, and selected stays Some(0)
        tc.delete_tab(0);
        assert_eq!(tc.state.selected_index, Some(0));
        assert_eq!(tc.state.items[0].caption, "B");
    }

    #[test]
    fn test_delete_last_tab_clears_selected() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Only", None);
        tc.set_current_sel(0);
        tc.delete_tab(0);

        assert_eq!(tc.state.selected_index, None);
        assert_eq!(tc.state.layouts.len(), 0);
        assert_eq!(tc.state.items.len(), 0);
    }

    /// A bar with 3 tabs (captions A/B/C).
    fn tab_control_with_abc() -> TabControl {
        let mut tc = make_tab_control();
        for (i, caption) in ["A", "B", "C"].iter().enumerate() {
            tc.insert_tab(i, caption, None);
        }
        tc
    }

    fn captions(tc: &TabControl) -> Vec<&str> {
        tc.state.items.iter().map(|i| i.caption.as_str()).collect()
    }

    /// Assembles the hover directly (#682). With a dummy `HWND` the fade drops straight to its end,
    /// so this alone yields the "fully hovered state".
    fn set_hover(tc: &mut TabControl, target: Option<TabHoverTarget>, close: Option<usize>) {
        let hc = tc.state.colors.high_contrast;
        tc.state.hover.set_target(tc.handle, target, hc);
        tc.state.close_hover.set_target(tc.handle, close, hc);
    }

    /// A reorder rebuilds not only items but the layout too (#901).
    /// Widths vary with the caption, so the hit test after the move points at the new order.
    #[test]
    fn test_move_tab_reorders_items_and_layout() {
        let mut tc = tab_control_with_abc();
        tc.set_current_sel(1); // B

        tc.move_tab(0, 2); // A to the end → [B, C, A]

        assert_eq!(captions(&tc), vec!["B", "C", "A"]);
        assert_eq!(tc.state.layouts.len(), 3);
        // A point inside the first tab points at B.
        let pt = POINT {
            x: tc.state.layouts[0].tab_rect.right - 1,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt), Some(0));
        // The layout has been repacked left-aligned.
        assert_eq!(tc.state.layouts[0].tab_rect.left, 0);
        assert_eq!(
            tc.state.layouts[1].tab_rect.left,
            tc.state.layouts[0].tab_rect.right
        );
    }

    /// The selected tab follows by **identity**, not by index (#901).
    #[test]
    fn test_move_tab_selection_follows_the_same_tab() {
        // If the grabbed tab itself is selected, the selection goes along to the destination.
        let mut tc = tab_control_with_abc();
        tc.set_current_sel(0);
        tc.move_tab(0, 2);
        assert_eq!(tc.state.selected_index, Some(2));

        // If the tab that was passed is selected, the index shifts and it keeps pointing at the
        // same tab.
        let mut tc = tab_control_with_abc();
        tc.set_current_sel(1); // B
        tc.move_tab(2, 0); // C to the front → [C, A, B]
        assert_eq!(captions(&tc), vec!["C", "A", "B"]);
        assert_eq!(tc.state.selected_index, Some(2), "still points at B");
    }

    /// A specification that moves nothing touches neither the order nor the selection.
    #[test]
    fn test_move_tab_ignores_no_op_and_out_of_range() {
        let mut tc = tab_control_with_abc();
        tc.set_current_sel(1);

        tc.move_tab(1, 1);
        tc.move_tab(3, 0);
        tc.move_tab(0, 3);

        assert_eq!(captions(&tc), vec!["A", "B", "C"]);
        assert_eq!(tc.state.selected_index, Some(1));
    }

    /// When the capture is taken away, dismiss **the whole press**, not only the drag (#901,
    /// PR#1245 review comment).
    ///
    /// Clearing only `drag` and leaving the press is not a cancellation: if the taker releases and
    /// the pointer comes back, the drag can resume from the remaining start point, and if a
    /// `WM_LBUTTONUP` arrives as is it enters the normal click path and selects/closes the tab
    /// that was supposed to have been canceled.
    #[test]
    fn test_capture_loss_cancels_the_whole_press() {
        let mut tc = tab_control_with_abc();
        tc.state.pressed_tab_index = Some(1);
        tc.state.press_origin = Some(POINT { x: 5, y: 5 });
        tc.state.drag = Some(state::TabDrag {
            index: 1,
            origin_x: 5,
            dx: 60,
            pointer_x: 65,
            cross: None,
            split: false,
        });

        event_handler::handle_capture_changed(&mut tc.state, HWND(std::ptr::null_mut()));

        assert!(tc.state.drag.is_none(), "the drag remained");
        assert_eq!(
            tc.state.pressed_tab_index, None,
            "if the press remains, a click is established on WM_LBUTTONUP"
        );
        assert!(
            tc.state.press_origin.is_none(),
            "if the start point remains, the drag can resume"
        );
    }

    /// Even without grabbing (even a mere press before the drag), losing the capture clears the
    /// press.
    #[test]
    fn test_capture_loss_cancels_a_press_that_never_became_a_drag() {
        let mut tc = tab_control_with_abc();
        tc.state.pressed_tab_index = Some(0);
        tc.state.press_origin = Some(POINT { x: 5, y: 5 });

        event_handler::handle_capture_changed(&mut tc.state, HWND(std::ptr::null_mut()));

        assert_eq!(tc.state.pressed_tab_index, None);
        assert!(tc.state.press_origin.is_none());
    }

    /// When tabs are added or removed, the grabbed index is discarded too (#901).
    ///
    /// Even while grabbing, the order can change through the keyboard or job completion (such as
    /// `Ctrl+Insert` during a drag). Carrying the index over would move **a different tab** at the
    /// moment of release.
    #[test]
    fn test_insert_and_delete_forget_an_in_flight_press() {
        for change in ["insert", "delete"] {
            let mut tc = tab_control_with_abc();
            tc.state.pressed_tab_index = Some(2);
            tc.state.press_origin = Some(POINT { x: 5, y: 5 });
            tc.state.drag = Some(state::TabDrag {
                index: 2,
                origin_x: 5,
                dx: 60,
                pointer_x: 65,
                cross: None,
                split: false,
            });

            match change {
                "insert" => tc.insert_tab(0, "D", None),
                _ => tc.delete_tab(0),
            }

            assert!(tc.state.drag.is_none(), "the drag remained after {change}");
            assert_eq!(tc.state.pressed_tab_index, None, "{change}");
            assert!(tc.state.press_origin.is_none(), "{change}");
        }
    }

    /// A reorder changes tab positions, so hover and drag are not carried over (#901).
    /// Carrying them over would leave a tab that is not under the cursor drawn in the hover color.
    #[test]
    fn test_move_tab_drops_transient_pointer_state() {
        let mut tc = tab_control_with_abc();
        set_hover(&mut tc, Some(TabHoverTarget::Tab(0)), Some(0));
        tc.state.pressed_tab_index = Some(0);
        tc.state.press_origin = Some(POINT { x: 5, y: 5 });
        tc.state.drag = Some(state::TabDrag {
            index: 0,
            origin_x: 5,
            dx: 200,
            pointer_x: 205,
            cross: None,
            split: false,
        });

        tc.move_tab(0, 2);

        assert_eq!(tc.state.hover.target(), None);
        assert_eq!(tc.state.close_hover.target(), None);
        assert_eq!(tc.state.pressed_tab_index, None);
        assert!(tc.state.press_origin.is_none());
        assert!(tc.state.drag.is_none());
    }

    /// The dwelling target of a file drag (#1498) is also a display-order index, so it is discarded
    /// when tabs are added, removed or reordered.
    ///
    /// Carried over, it would switch to **the tab at that index** after 700ms — if the order has
    /// changed, a different tab that is not under the cursor would come to the front. Unlike a
    /// press (#901) there is no need to wait for a release, and it can happen even when a
    /// background job merely closes one tab.
    #[test]
    fn tab_list_changes_forget_the_pending_drag_switch() {
        for change in ["insert", "delete", "move"] {
            let mut tc = tab_control_with_abc();
            tc.state.drag_hover_tab = Some(2);
            tc.state.drag_switch_timer = true;

            match change {
                "insert" => tc.insert_tab(0, "D", None),
                "delete" => tc.delete_tab(0),
                _ => tc.move_tab(0, 2),
            }

            assert_eq!(
                tc.state.drag_hover_tab, None,
                "the dwelling target remained after {change}"
            );
            assert!(
                !tc.state.drag_switch_timer,
                "the timer remained after {change}"
            );
        }
    }

    /// Packs client coordinates into the `LPARAM` of `WM_LBUTTONDOWN` and the like.
    fn lparam_of(pt: POINT) -> LPARAM {
        LPARAM(((pt.y as isize) << 16) | (pt.x as isize & 0xFFFF))
    }

    fn center(rect: RECT) -> POINT {
        POINT {
            x: (rect.left + rect.right) / 2,
            y: (rect.top + rect.bottom) / 2,
        }
    }

    /// A bar with 3 tabs laid out in a roomy tab bar (compression does not take effect).
    fn wide_bar_with_abc() -> TabControl {
        tab_control_with_abc()
    }

    /// A bar with a tab count that does not fit even at the minimum width, laid out in a narrow
    /// tab bar (the state where the compression of #1255 stops at its lower limit).
    ///
    /// At this count it switches to horizontal scrolling (#1257), and the chevrons appear.
    fn overflowing_bar() -> TabControl {
        let mut tc = make_tab_control();
        tc.state.client_width = 200;
        for i in 0..8 {
            tc.insert_tab(i, "T", None);
        }
        assert!(
            tc.state.geometry.overflow && tc.state.geometry.max_scroll > 0,
            "a helper that assumes the tab strip exceeds the viewport at this width and count"
        );
        tc
    }

    fn scroll_button_center(tc: &TabControl, dir: scroll::ScrollDir) -> POINT {
        center(scroll::button_rect(
            dir,
            tc.state.client_width,
            tc.state.dpi,
        ))
    }

    /// The `WPARAM` of `WM_MOUSEWHEEL` (the high word is the rotation amount).
    fn wheel_wparam(delta: i32) -> WPARAM {
        WPARAM((delta as i16 as u16 as usize) << 16)
    }

    /// Whether the whole tab fits inside the viewport.
    fn fully_visible(tc: &TabControl, index: usize) -> bool {
        let r = tc.state.layouts[index].tab_rect;
        r.left >= tc.state.geometry.viewport_left && r.right <= tc.state.geometry.viewport_right
    }

    /// Presses the ▶ once.
    fn click_chevron(tc: &mut TabControl, dir: scroll::ScrollDir) {
        let pt = lparam_of(scroll_button_center(tc, dir));
        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, pt);
            event_handler::handle_lbutton_up(&mut tc.state, tc.handle, pt);
        }
    }

    fn new_tab_rect(tc: &TabControl) -> RECT {
        new_tab_button::rect_for(
            &tc.state.layouts,
            &tc.state.geometry,
            tc.state.client_width,
            tc.state.dpi,
        )
    }

    /// The "+" button (#679) appears to the right of the last tab and does not overlap the tabs.
    #[test]
    fn the_new_tab_button_sits_after_the_last_tab() {
        let tc = wide_bar_with_abc();
        let plus = new_tab_rect(&tc);
        assert!(
            plus.left >= tc.state.layouts[2].tab_rect.right,
            "to the right of the last tab"
        );
        assert!(plus.right <= tc.state.client_width, "inside the tab bar");
        // Over the button is no tab.
        assert_eq!(tc.hit_test(center(plus)), None);
    }

    /// Pressing the "+" does not grab a tab (#679). If it grabbed one, a drag reorder (#901) would
    /// start as is.
    #[test]
    fn pressing_the_new_tab_button_never_grabs_a_tab() {
        let mut tc = wide_bar_with_abc();
        let plus = center(new_tab_rect(&tc));

        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(plus));
        }

        assert!(tc.state.pressed_new_tab, "recorded as a press of the +");
        assert_eq!(tc.state.pressed_tab_index, None);
        assert!(
            tc.state.press_origin.is_none(),
            "if the start point remains, a drag starts once the threshold is exceeded"
        );
        assert!(tc.state.drag.is_none());
    }

    /// Even when overflowing, no tab comes under the + and the chevrons (#1257).
    ///
    /// In the days of #679 the tab strip stretched to fill the tab bar and overlapped the +, which
    /// was handled with the rule "prefer the + on overlap". With horizontal scrolling the room for
    /// the attachments is secured by excluding it from the viewport, so they do not overlap in the
    /// first place.
    #[test]
    fn the_bar_furniture_never_has_a_tab_underneath() {
        let mut tc = overflowing_bar();
        let plus = center(new_tab_rect(&tc));
        let back = center(scroll::button_rect(
            scroll::ScrollDir::Left,
            tc.state.client_width,
            tc.state.dpi,
        ));
        let forward = center(scroll::button_rect(
            scroll::ScrollDir::Right,
            tc.state.client_width,
            tc.state.dpi,
        ));

        for (name, pt) in [("+", plus), ("◀", back), ("▶", forward)] {
            assert_eq!(tc.hit_test(pt), None, "a tab was hit under the {name}");
            assert_eq!(
                event_handler::close_target(&tc.state, pt),
                None,
                "a middle click on the {name} closes a tab"
            );
        }

        // A press does not grab a tab either (grabbing would start a drag reorder as is, #901).
        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(plus));
        }
        assert!(tc.state.pressed_new_tab);
        assert_eq!(tc.state.pressed_tab_index, None);

        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(forward));
        }
        assert_eq!(tc.state.pressed_scroll, Some(scroll::ScrollDir::Right));
        assert_eq!(tc.state.pressed_tab_index, None);
        assert!(!tc.state.pressed_new_tab);
    }

    /// A tab that went outside the viewport can be neither grabbed nor closed (#1257).
    ///
    /// The layout continues beyond the viewport, so judging only by rectangles would let an
    /// **invisible tab** be closed by a middle click. The judgment is gathered in one place,
    /// `tab_at`.
    #[test]
    fn tabs_outside_the_viewport_cannot_be_clicked() {
        let mut tc = overflowing_bar();
        // Scroll to the end = the first tab goes out to the left of the viewport.
        let max = tc.state.geometry.max_scroll;
        assert!(
            max > 0,
            "a test that assumes scrolling is possible at this width and count"
        );
        assert!(scroll::set_scroll(&mut tc.state, max));

        let first = tc.state.layouts[0].tab_rect;
        assert!(
            first.right <= tc.state.geometry.viewport_left,
            "went outside the viewport"
        );
        assert_eq!(tc.hit_test(center(first)), None);
        assert_eq!(event_handler::close_target(&tc.state, center(first)), None);

        // A tab inside the viewport is hit as before.
        let last = tc.state.layouts.last().unwrap().tab_rect;
        assert_eq!(tc.hit_test(center(last)), Some(tc.state.items.len() - 1));
    }

    /// Even with a tab count that does not fit at the minimum width, **every tab can be selected
    /// and closed with the mouse alone** (acceptance condition, #1257).
    ///
    /// It checks even that the hit test and the × follow to where it was scrolled. If only the
    /// rectangles moved and the judgment did not follow, "tabs that are visible but cannot be
    /// pressed" would remain.
    #[test]
    fn every_tab_becomes_reachable_by_scrolling() {
        let mut tc = overflowing_bar();
        let count = tc.state.items.len();
        assert!(
            (0..count).any(|i| !fully_visible(&tc, i)),
            "if everything is visible from the start, the means of reaching cannot be verified"
        );

        let mut selectable = vec![false; count];
        let mut closable = vec![false; count];
        loop {
            for i in 0..count {
                if !fully_visible(&tc, i) {
                    continue;
                }
                let tab = center(tc.state.layouts[i].tab_rect);
                let close = center(tc.state.layouts[i].close_btn_rect);
                selectable[i] |= tc.hit_test(tab) == Some(i);
                closable[i] |= event_handler::close_target(&tc.state, close) == Some(i);
            }
            let before = tc.state.scroll_x;
            click_chevron(&mut tc, scroll::ScrollDir::Right);
            if tc.state.scroll_x == before {
                break; // scrolled all the way to the end
            }
        }

        assert!(
            selectable.iter().all(|&ok| ok),
            "tabs that cannot be selected remain: {selectable:?}"
        );
        assert!(
            closable.iter().all(|&ok| ok),
            "tabs that cannot be closed remain: {closable:?}"
        );
    }

    /// One chevron click makes a previously cut-off tab fully visible (#1257).
    #[test]
    fn one_chevron_click_reveals_the_next_tab() {
        let mut tc = overflowing_bar();
        let cut = (0..tc.state.items.len())
            .find(|&i| !fully_visible(&tc, i))
            .expect("assumes there is a cut-off tab");

        click_chevron(&mut tc, scroll::ScrollDir::Right);
        assert!(fully_visible(&tc, cut), "the cut-off tab did not come out");

        // Going back returns to the original position (the scroll offset is accumulated as
        // state, but going and returning is symmetric).
        click_chevron(&mut tc, scroll::ScrollDir::Left);
        assert_eq!(tc.state.scroll_x, 0);
    }

    /// A chevron at the end is disabled = pressing does not move it, and hover does not light it
    /// up (#1257).
    #[test]
    fn a_chevron_at_the_end_neither_scrolls_nor_lights_up() {
        let mut tc = overflowing_bar();
        let back = lparam_of(scroll_button_center(&tc, scroll::ScrollDir::Left));

        // At the start the ◀ is disabled.
        unsafe {
            event_handler::handle_mouse_move(
                &mut tc.state,
                tc.handle,
                WM_MOUSEMOVE,
                WPARAM(0),
                back,
            );
        }
        assert_eq!(tc.state.hover.target(), None, "lit up although disabled");
        click_chevron(&mut tc, scroll::ScrollDir::Left);
        assert_eq!(tc.state.scroll_x, 0);

        // After scrolling it becomes enabled.
        let max = tc.state.geometry.max_scroll;
        assert!(scroll::set_scroll(&mut tc.state, max));
        unsafe {
            event_handler::handle_mouse_move(
                &mut tc.state,
                tc.handle,
                WM_MOUSEMOVE,
                WPARAM(0),
                back,
            );
        }
        assert_eq!(
            tc.state.hover.target(),
            Some(TabHoverTarget::Scroll(scroll::ScrollDir::Left))
        );

        // At the end the ▶ is disabled.
        click_chevron(&mut tc, scroll::ScrollDir::Right);
        assert_eq!(tc.state.scroll_x, max);
    }

    /// The wheel can scroll, and stops at both ends (#1257).
    #[test]
    fn the_wheel_scrolls_the_strip_and_stops_at_both_ends() {
        let mut tc = overflowing_bar();
        unsafe {
            event_handler::handle_mouse_wheel(&mut tc.state, tc.handle, wheel_wparam(-120));
        }
        assert!(
            tc.state.scroll_x > 0,
            "does not scroll even when turned toward the user"
        );

        for _ in 0..20 {
            unsafe {
                event_handler::handle_mouse_wheel(&mut tc.state, tc.handle, wheel_wparam(-120));
            }
        }
        assert_eq!(
            tc.state.scroll_x, tc.state.geometry.max_scroll,
            "stops at the end"
        );

        for _ in 0..20 {
            unsafe {
                event_handler::handle_mouse_wheel(&mut tc.state, tc.handle, wheel_wparam(120));
            }
        }
        assert_eq!(tc.state.scroll_x, 0, "stops at the start");
    }

    /// When switching to a tab outside the viewport, scroll until that tab is visible (#1257).
    ///
    /// The path taken when it is chosen from the keyboard, as with `Ctrl+Tab`. If only the
    /// selection moved and the tab bar did not, it would become unclear which tab one is on.
    #[test]
    fn switching_to_a_tab_outside_the_viewport_scrolls_it_into_view() {
        let mut tc = overflowing_bar();
        let last = tc.state.items.len() - 1;
        assert!(
            !fully_visible(&tc, last),
            "it would not be a verification if it were visible from the start"
        );

        tc.set_current_sel(last);
        assert!(
            fully_visible(&tc, last),
            "the last tab stays outside the viewport"
        );

        tc.set_current_sel(0);
        assert!(fully_visible(&tc, 0));
        assert_eq!(
            tc.state.scroll_x, 0,
            "for the first tab the scroll returns to the start too"
        );
    }

    /// Setting a selection that has **not changed** again does not scroll (#1257).
    ///
    /// `update_active_tab_text` calls `set_current_sel` with the same index every time it swaps a
    /// caption. Scrolling here would roll back the manually scrolled position every time a
    /// background listing completes.
    #[test]
    fn re_asserting_the_same_selection_does_not_rewind_the_scroll() {
        let mut tc = overflowing_bar();
        tc.set_current_sel(0);
        assert_eq!(tc.state.scroll_x, 0);

        // Scroll to the end by hand.
        let max = tc.state.geometry.max_scroll;
        assert!(scroll::set_scroll(&mut tc.state, max));

        // The caption-update path (`set_item_text` → setting `set_current_sel` again).
        tc.set_item_text(0, "Renamed");
        tc.set_current_sel(0);
        assert_eq!(
            tc.state.scroll_x, max,
            "the scrolled position was rolled back"
        );

        // When the selection moves, it scrolls as before.
        tc.set_current_sel(1);
        assert!(fully_visible(&tc, 1));
    }

    /// When the tab bar widens and the overflow is resolved, the scroll returns to 0 (#1257).
    ///
    /// If the scroll offset were kept, the tabs would be shifted left and leave a blank even
    /// though they fit.
    #[test]
    fn widening_the_bar_rewinds_the_scroll() {
        let mut tc = overflowing_bar();
        let max = tc.state.geometry.max_scroll;
        assert!(scroll::set_scroll(&mut tc.state, max));

        tc.state.client_width = ROOMY_BAR;
        layout::recompute(&mut tc.state, tc.handle);

        assert!(
            !tc.state.geometry.overflow,
            "still overflowing although widened"
        );
        assert_eq!(tc.state.scroll_x, 0);
        assert_eq!(
            tc.state.layouts[0].tab_rect.left, 0,
            "lines up again from the left edge"
        );
    }

    /// Carrying a tab to the edge scrolls the tab bar, and the grabbed tab stays under the pointer
    /// (#1257 × #901).
    ///
    /// If the movement were held as a difference in client coordinates, only the grabbed tab would
    /// flow along with the tab bar by the amount the layout shifted left. The start point is held
    /// in tab strip coordinates to cancel this out.
    #[test]
    fn dragging_past_the_edge_scrolls_the_strip_under_the_grabbed_tab() {
        let mut tc = overflowing_bar();
        let grabbed = 0;
        let start = center(tc.state.layouts[grabbed].tab_rect);
        unsafe {
            event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(start));
        }

        // Carry it past the right edge of the viewport.
        let beyond = POINT {
            x: tc.state.geometry.viewport_right + 20,
            y: start.y,
        };
        unsafe {
            event_handler::handle_mouse_move(
                &mut tc.state,
                tc.handle,
                WM_MOUSEMOVE,
                WPARAM(MK_LBUTTON.0 as usize),
                lparam_of(beyond),
            );
        }
        assert!(
            tc.state.drag.is_some(),
            "not grabbed although the threshold was exceeded"
        );
        assert!(
            tc.state.drag_scroll_timer,
            "scrolling did not start although the edge was touched"
        );

        // The position at which the grabbed tab is drawn (before clamping) does not move with the
        // scroll.
        let painted = |tc: &TabControl| {
            let d = tc.state.drag.as_ref().unwrap();
            tc.state.layouts[d.index].tab_rect.left + d.dx
        };
        let before = (tc.state.scroll_x, painted(&tc));
        event_handler::on_drag_scroll_tick(&mut tc.state, tc.handle);
        assert!(tc.state.scroll_x > before.0, "did not scroll");
        assert_eq!(
            painted(&tc),
            before.1,
            "the grabbed tab flowed along with the tab bar"
        );

        // Once scrolled to the end, dismiss the timer (so that only the tab bar does not keep
        // moving).
        for _ in 0..500 {
            event_handler::on_drag_scroll_tick(&mut tc.state, tc.handle);
        }
        assert_eq!(tc.state.scroll_x, tc.state.geometry.max_scroll);
        assert!(
            !tc.state.drag_scroll_timer,
            "the timer remained at the edge"
        );

        // Scrolled to the end, so it can be dropped into the slot at the end.
        let d = tc.state.drag.as_ref().unwrap();
        assert_eq!(
            drag::drop_index(&tc.state.layouts, d.index, d.dx, &tc.state.geometry),
            tc.state.items.len() - 1
        );
    }

    /// When the grabbed state is discarded, edge scrolling stops too (#1257). If left, only the tab
    /// bar keeps moving.
    #[test]
    fn losing_the_press_stops_the_edge_scrolling() {
        for cancel in ["capture", "delete"] {
            let mut tc = overflowing_bar();
            let start = center(tc.state.layouts[0].tab_rect);
            let beyond = lparam_of(POINT {
                x: tc.state.geometry.viewport_right + 20,
                y: start.y,
            });
            unsafe {
                event_handler::handle_lbutton_down(&mut tc.state, tc.handle, lparam_of(start));
                event_handler::handle_mouse_move(
                    &mut tc.state,
                    tc.handle,
                    WM_MOUSEMOVE,
                    WPARAM(MK_LBUTTON.0 as usize),
                    beyond,
                );
            }
            assert!(tc.state.drag_scroll_timer, "{cancel}: the premise broke");

            match cancel {
                "capture" => {
                    event_handler::handle_capture_changed(&mut tc.state, tc.handle);
                }
                _ => tc.delete_tab(0),
            }
            assert!(
                !tc.state.drag_scroll_timer,
                "scrolling remained after {cancel}"
            );
        }
    }

    /// Releasing at a position away from the "+" does not fire (#679). The press is always
    /// dismissed.
    #[test]
    fn releasing_away_from_the_new_tab_button_cancels_it() {
        let mut tc = wide_bar_with_abc();
        tc.state.pressed_new_tab = true;
        let on_first_tab = lparam_of(center(tc.state.layouts[0].tab_rect));

        unsafe {
            event_handler::handle_lbutton_up(&mut tc.state, tc.handle, on_first_tab);
        }

        assert!(
            !tc.state.pressed_new_tab,
            "if the press remains, it fires on the next release"
        );
        assert_eq!(
            tc.state.selected_index, None,
            "no tab is selected where the release landed after leaving the press on the +"
        );
    }

    /// When the capture is taken away, the press of the + is dismissed too (the same reason as
    /// #901, #679).
    #[test]
    fn capture_loss_cancels_a_new_tab_press() {
        let mut tc = wide_bar_with_abc();
        tc.state.pressed_new_tab = true;

        event_handler::handle_capture_changed(&mut tc.state, tc.handle);

        assert!(!tc.state.pressed_new_tab);
    }

    /// The hover of the "+" is exclusive with the hover of a tab (#679). If both lit up, they would
    /// light twice at an overlapping position.
    #[test]
    fn hovering_the_new_tab_button_clears_the_tab_hover() {
        let mut tc = wide_bar_with_abc();
        set_hover(&mut tc, Some(TabHoverTarget::Tab(1)), Some(1));
        let on_plus = lparam_of(center(new_tab_rect(&tc)));

        unsafe {
            event_handler::handle_mouse_move(
                &mut tc.state,
                tc.handle,
                WM_MOUSEMOVE,
                WPARAM(0),
                on_plus,
            );
        }

        assert_eq!(tc.state.hover.target(), Some(TabHoverTarget::NewTab));
        assert_eq!(tc.state.close_hover.target(), None);
    }

    /// Leaving the tab bar clears the hover of the + too (#679).
    #[test]
    fn leaving_the_bar_clears_the_new_tab_hover() {
        let mut tc = wide_bar_with_abc();
        set_hover(&mut tc, Some(TabHoverTarget::NewTab), None);

        unsafe {
            event_handler::handle_mouse_leave(&mut tc.state, tc.handle);
        }

        assert_eq!(tc.state.hover.target(), None);
    }

    /// The loading mark attaches to the item, not to the index (#679). It follows reorders,
    /// insertions and deletions.
    #[test]
    fn the_loading_mark_belongs_to_the_tab_not_to_its_position() {
        let mut tc = tab_control_with_abc();
        tc.set_tab_loading(2, true); // C is listing

        tc.move_tab(2, 0); // [C, A, B]
        assert_eq!(loading_flags(&tc), vec![true, false, false]);

        tc.insert_tab(0, "D", None); // [D, C, A, B]
        assert_eq!(
            loading_flags(&tc),
            vec![false, true, false, false],
            "the new tab is not loading, and C's mark shifts one to the right"
        );

        tc.delete_tab(0); // [C, A, B]
        assert_eq!(loading_flags(&tc), vec![true, false, false]);
    }

    /// An out-of-range index is silently discarded (there is a path where the completion
    /// notification arrives after the tab is gone).
    #[test]
    fn setting_loading_out_of_range_is_ignored() {
        let mut tc = tab_control_with_abc();
        tc.set_tab_loading(9, true);
        assert_eq!(loading_flags(&tc), vec![false, false, false]);
    }

    fn loading_flags(tc: &TabControl) -> Vec<bool> {
        tc.state.items.iter().map(|i| i.loading).collect()
    }

    /// The right end of the tab strip (= the total width of all tabs lined up).
    fn strip_width(tc: &TabControl) -> i32 {
        tc.state.layouts.last().map_or(0, |l| l.tab_rect.right)
    }

    /// The width tabs can use (the tab bar minus the room for the + button).
    fn usable_width(tc: &TabControl) -> i32 {
        tc.state.client_width - new_tab_button::reserved_width(tc.state.dpi)
    }

    /// A bar with `count` tabs with long captions. In the default tab bar, compression takes effect
    /// from around the 4th tab.
    fn bar_with_long_captions(count: usize) -> TabControl {
        let mut tc = make_tab_control();
        for i in 0..count {
            tc.insert_tab(i, "Long Folder Caption", None);
        }
        tc
    }

    /// As tabs increase, squeeze the widths so that all tabs fit in the tab bar (#1255).
    ///
    /// If they fit, every tab can be selected by a click and the × can be pressed. The `OFFSCREEN`
    /// report to assistive technology (#1222), which is decided by overlap with the tab bar, is
    /// thereby also aligned to "visible".
    #[test]
    fn every_tab_stays_reachable_once_they_shrink_to_fit() {
        let tc = bar_with_long_captions(10);
        assert!(
            strip_width(&tc) > usable_width(&tc) / 2,
            "the premise breaks with captions so short that compression does not take effect"
        );
        assert!(
            strip_width(&tc) <= usable_width(&tc),
            "the tab strip stuck out of the tab bar: {} > {}",
            strip_width(&tc),
            usable_width(&tc)
        );

        for i in 0..tc.state.items.len() {
            let l = &tc.state.layouts[i];
            assert_eq!(
                tc.hit_test(center(l.tab_rect)),
                Some(i),
                "tab {i} cannot be selected"
            );
            // The × is inside its own tab, and the same tab is hit over it too (the close path).
            assert!(
                l.close_btn_rect.left >= l.tab_rect.left,
                "the × of tab {i} is outside the tab"
            );
            assert_eq!(
                event_handler::close_target(&tc.state, center(l.close_btn_rect)),
                Some(i),
                "tab {i} cannot be closed"
            );
            // Room to draw the caption remains (it is abbreviated with `DT_END_ELLIPSIS`).
            assert!(
                l.text_rect.left < l.text_rect.right,
                "the text area of tab {i} collapsed"
            );
        }
    }

    /// If the tab bar width changes, the tabs are repacked (the same entry as the one `WM_SIZE`
    /// calls, #1255).
    ///
    /// The amount of compression is not accumulated as state, so widening returns to the natural
    /// width.
    #[test]
    fn resizing_the_bar_recomputes_the_widths() {
        let mut tc = bar_with_long_captions(3);
        let roomy = strip_width(&tc);
        assert!(
            roomy <= usable_width(&tc),
            "assumes 3 tabs fit even without compression"
        );

        tc.state.client_width = 400;
        layout::recompute(&mut tc.state, tc.handle);
        let narrow = strip_width(&tc);
        assert!(narrow < roomy, "did not squeeze although narrowed");
        assert!(
            narrow <= usable_width(&tc),
            "stuck out of the narrowed tab bar"
        );

        tc.state.client_width = ROOMY_BAR;
        layout::recompute(&mut tc.state, tc.handle);
        assert_eq!(strip_width(&tc), roomy, "still shrunk although widened");
    }

    /// The drop target of a drag reorder (#901) is decided by the widths after compression
    /// (#1255).
    #[test]
    fn dropping_a_tab_uses_the_shrunken_widths() {
        let tc = bar_with_long_captions(8);
        // Same captions, so after compression all tabs have the same width.
        let w = strip_width(&tc) / 8;
        assert_eq!(
            tc.state.layouts[0].tab_rect.right - tc.state.layouts[0].tab_rect.left,
            w
        );
        assert!(
            w < strip_width(&bar_with_long_captions(1)),
            "compression not in effect = it only measures the drop target at natural width"
        );

        // Moving beyond half of the compressed width moves it to the neighboring slot.
        assert_eq!(
            drag::drop_index(&tc.state.layouts, 0, w / 2 - 1, &tc.state.geometry),
            0
        );
        assert_eq!(
            drag::drop_index(&tc.state.layouts, 0, w / 2 + 1, &tc.state.geometry),
            1
        );
        // It reaches the ends.
        assert_eq!(
            drag::drop_index(&tc.state.layouts, 0, 10_000, &tc.state.geometry),
            7
        );
        assert_eq!(
            drag::drop_index(&tc.state.layouts, 7, -10_000, &tc.state.geometry),
            0
        );
    }

    /// If compression is in effect, the + button (#679) is not clamped to the right end and does
    /// not overlap the last tab (#1255).
    #[test]
    fn the_new_tab_button_stops_overlapping_once_tabs_shrink() {
        let tc = bar_with_long_captions(10);
        let plus = new_tab_rect(&tc);
        assert!(
            plus.left >= strip_width(&tc),
            "the + overlapped the last tab"
        );
        assert!(
            plus.right <= tc.state.client_width,
            "the + went outside the tab bar"
        );
        assert_eq!(
            tc.hit_test(center(plus)),
            None,
            "there is a tab under the +"
        );
    }

    #[test]
    fn test_hit_test_uses_updated_layout_after_dpi_change() {
        let mut tc = make_tab_control();
        tc.insert_tab(0, "Tab", None);

        let old_right = tc.state.layouts[0].tab_rect.right;
        tc.set_dpi(192); // 200% DPI
        let new_right = tc.state.layouts[0].tab_rect.right;

        // DPI 2x → the tab width should be 2x too
        assert!(new_right > old_right);

        // A point outside the old layout falls inside the tab in the new layout
        let pt = POINT {
            x: old_right + 1,
            y: 1,
        };
        assert_eq!(tc.hit_test(pt), Some(0));
    }

    /// The return value of `NFTB_DRAG_OVER` (#1730) round-trips.
    ///
    /// The point is **not to return tab 0 as `0`** — `LRESULT(0)` can also be read as "not
    /// handled", so returning the index as is would turn a drop onto the first tab into "not a
    /// tab".
    #[test]
    fn the_drag_hit_survives_the_round_trip_through_lresult() {
        for hit in [None, Some(0), Some(1), Some(42)] {
            assert_eq!(decode_drag_hit(encode_drag_hit(hit)), hit);
        }
        assert_eq!(
            encode_drag_hit(None),
            0,
            "not a tab = `LRESULT(0)` (the same side as the default return value)"
        );
        assert_ne!(
            encode_drag_hit(Some(0)),
            0,
            "the first tab must be distinguishable from \"not a tab\""
        );
    }

    // ===== Cross-pane tab drag (#1417) =====

    /// The insertion position is "in front of the tab whose center is to the right of x". Even
    /// with varying widths it reaches the slots at both ends (a lesson from #901's reorder, where
    /// a test with only equal widths missed a defect at the ends).
    #[test]
    fn cross_drop_slot_splits_each_tab_at_its_center_even_with_uneven_widths() {
        let mut tc = wide_bar_with_abc();
        tc.set_item_text(1, "a much longer caption here");
        let layouts = &tc.state.layouts;
        let widths: Vec<i32> = layouts
            .iter()
            .map(|l| l.tab_rect.right - l.tab_rect.left)
            .collect();
        assert!(
            widths[1] > widths[0],
            "with equal widths the boundary is not verified"
        );

        let first = layouts[0].tab_rect;
        let wide = layouts[1].tab_rect;
        let last = layouts[2].tab_rect;
        assert_eq!(
            drag::cross_drop_slot(layouts, first.left),
            0,
            "left half of the first"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, first.right - 1),
            1,
            "right half of the first"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, wide.left + 1),
            1,
            "left end of the wide tab"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, wide.right - 1),
            2,
            "right end of the wide tab"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, last.right - 1),
            3,
            "right half of the last"
        );
        assert_eq!(
            drag::cross_drop_slot(layouts, last.right + 50),
            3,
            "margin to the right of the tab strip"
        );
        assert_eq!(drag::cross_drop_slot(&[], 10), 0, "a tab bar with no tabs");
    }

    /// Over the + button is a duplicate, elsewhere on the tab bar is a move slot, and outside the
    /// viewport cannot be dropped.
    #[test]
    fn cross_drop_target_distinguishes_the_new_tab_button() {
        let tc = wide_bar_with_abc();
        let plus = center(new_tab_button::rect_for(
            &tc.state.layouts,
            &tc.state.geometry,
            tc.state.client_width,
            tc.state.dpi,
        ));
        assert_eq!(
            event_handler::cross_drop_target(&tc.state, plus),
            Some(TabDropTarget::NewTab)
        );
        let on_b = center(tc.state.layouts[1].tab_rect);
        assert!(matches!(
            event_handler::cross_drop_target(&tc.state, on_b),
            Some(TabDropTarget::Slot(1 | 2))
        ));
        let outside = POINT {
            x: tc.state.client_width + 5,
            y: on_b.y,
        };
        assert_eq!(event_handler::cross_drop_target(&tc.state, outside), None);
    }

    /// Over a chevron (the left/right buttons of horizontal scrolling, #1257) cannot be dropped —
    /// it would insert at the position of an invisible tab.
    #[test]
    fn cross_drop_target_rejects_the_scroll_chevrons() {
        let tc = overflowing_bar();
        let chevron = scroll_button_center(&tc, scroll::ScrollDir::Left);
        assert_eq!(event_handler::cross_drop_target(&tc.state, chevron), None);
    }

    /// The encoding does not use `LRESULT(0)` (not handled) as a valid answer.
    #[test]
    fn cross_drop_encoding_round_trips() {
        for target in [
            None,
            Some(TabDropTarget::NewTab),
            Some(TabDropTarget::Slot(0)),
            Some(TabDropTarget::Slot(7)),
        ] {
            assert_eq!(decode_cross_drop(encode_cross_drop(target)), target);
        }
        assert_ne!(encode_cross_drop(Some(TabDropTarget::Slot(0))), 0);
    }

    /// The receiving side's marker is set by OVER and cleared by LEAVE.
    #[test]
    fn cross_drag_over_sets_and_leave_clears_the_hint() {
        let mut tc = wide_bar_with_abc();
        let on_a = center(tc.state.layouts[0].tab_rect);
        let target = event_handler::on_cross_drag_over(&mut tc.state, tc.handle, on_a);
        assert!(target.is_some());
        assert_eq!(tc.state.cross_drop_hint, target);
        event_handler::on_cross_drag_leave(&mut tc.state, tc.handle);
        assert_eq!(tc.state.cross_drop_hint, None);
    }

    /// While being carried over the opposite pane's tab bar, there is no edge scrolling even when
    /// outside the viewport.
    #[test]
    fn edge_scrolling_stops_while_over_the_other_pane() {
        let mut tc = overflowing_bar();
        tc.state.drag = Some(state::TabDrag {
            index: 0,
            origin_x: 5,
            dx: 400,
            pointer_x: tc.state.geometry.viewport_right + 20,
            cross: None,
            split: false,
        });
        event_handler::sync_drag_scroll_timer(&mut tc.state, tc.handle);
        assert!(
            tc.state.drag_scroll_timer,
            "premise: it scrolls when outside the viewport"
        );

        tc.state.drag.as_mut().unwrap().cross = Some(state::CrossDrag {
            bar: HWND(std::ptr::null_mut()),
            target: TabDropTarget::Slot(0),
        });
        event_handler::sync_drag_scroll_timer(&mut tc.state, tc.handle);
        assert!(
            !tc.state.drag_scroll_timer,
            "scrolling remained over the opposite pane"
        );
        let before = tc.state.scroll_x;
        event_handler::on_drag_scroll_tick(&mut tc.state, tc.handle);
        assert_eq!(
            tc.state.scroll_x, before,
            "the tab bar scrolled over the opposite pane"
        );
    }

    /// There is no edge scrolling either while over the right edge of the list (the drop target
    /// for splitting into 2 panes, #1497).
    #[test]
    fn edge_scrolling_stops_while_over_the_split_zone() {
        let mut tc = overflowing_bar();
        tc.state.drag = Some(state::TabDrag {
            index: 0,
            origin_x: 5,
            dx: 400,
            pointer_x: tc.state.geometry.viewport_right + 20,
            cross: None,
            split: false,
        });
        event_handler::sync_drag_scroll_timer(&mut tc.state, tc.handle);
        assert!(
            tc.state.drag_scroll_timer,
            "premise: it scrolls when outside the viewport"
        );

        tc.state.drag.as_mut().unwrap().split = true;
        event_handler::sync_drag_scroll_timer(&mut tc.state, tc.handle);
        assert!(
            !tc.state.drag_scroll_timer,
            "scrolling remained over the right edge"
        );
        let before = tc.state.scroll_x;
        event_handler::on_drag_scroll_tick(&mut tc.state, tc.handle);
        assert_eq!(
            tc.state.scroll_x, before,
            "the tab bar scrolled over the right edge"
        );
    }

    /// On the paths where the drag ends (capture loss, tabs added or removed), the carrying to the
    /// other side is dismissed too.
    #[test]
    fn ending_the_drag_abandons_the_cross_pane_target() {
        for cancel in ["capture", "delete"] {
            let mut tc = tab_control_with_abc();
            tc.state.pressed_tab_index = Some(1);
            tc.state.drag = Some(state::TabDrag {
                index: 1,
                origin_x: 5,
                dx: 60,
                pointer_x: 65,
                cross: Some(state::CrossDrag {
                    bar: HWND(std::ptr::null_mut()),
                    target: TabDropTarget::NewTab,
                }),
                split: false,
            });
            match cancel {
                "capture" => {
                    event_handler::handle_capture_changed(&mut tc.state, tc.handle);
                }
                _ => tc.delete_tab(0),
            }
            assert!(tc.state.drag.is_none(), "the drag remained after {cancel}");
        }
        // The unit for the path that discards only a drag in the middle of being carried.
        let mut state = TabState::default();
        state.drag = Some(state::TabDrag {
            index: 0,
            origin_x: 0,
            dx: 0,
            pointer_x: 0,
            cross: Some(state::CrossDrag {
                bar: HWND(std::ptr::null_mut()),
                target: TabDropTarget::Slot(2),
            }),
            // The marker at the right edge of the list (#1497) is dismissed on the same path.
            split: true,
        });
        event_handler::abandon_cross_drag(&mut state);
        assert!(
            !state.drag.as_ref().unwrap().split,
            "the drop target for splitting into 2 panes remained"
        );
        assert!(
            state.drag.as_ref().unwrap().cross.is_none(),
            "the carry destination remained"
        );
    }

    /// The vertical line for the last slot is drawn at the right edge of the last tab.
    #[test]
    fn the_last_slot_line_sits_on_the_right_edge_of_the_last_tab() {
        let tc = wide_bar_with_abc();
        assert_eq!(
            renderer::cross_drop_line_x(&tc.state, 3),
            Some(tc.state.layouts[2].tab_rect.right)
        );
        assert_eq!(
            renderer::cross_drop_line_x(&tc.state, 1),
            Some(tc.state.layouts[1].tab_rect.left)
        );
    }
}
