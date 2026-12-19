//! The modal loop of the custom popup menu (#853).
//!
//! The part that takes back by itself the loop that `TrackPopupMenu` ran inside the OS. It holds
//! the open popups as [`Session::levels`], stacked from parent to child, and translates input
//! into "which item of which level".
//!
//! # Why messages are handled here instead of being dispatched
//!
//! The popup does not take the focus (`WS_EX_NOACTIVATE`; the same as the standard menu). That
//! is, the destination of keyboard messages stays the caller's view, and a plain
//! `DispatchMessage` would let ↑↓ be consumed as cursor movement in the list, and also be
//! intercepted by the app's key filter (#838) and the accelerators. **Keys and mouse are
//! interpreted directly inside the loop and are not dispatched.**
//!
//! The mouse is gathered by `SetCapture` to the root popup. If the capture is taken by someone
//! else (a `SetCapture` of another window, the equivalent of `WM_CANCELMODE`), it falls to the
//! side of closing the menu.

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PtInRect,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, GetWindowRect, HMENU, KillTimer, MSG, PostQuitMessage, SetTimer,
    TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN,
    TRACK_POPUP_MENU_FLAGS, TrackPopupMenu, TranslateMessage, WM_CHAR, WM_DEADCHAR, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
};

use std::collections::HashMap;

use super::layout::{self, Hit};
use super::window::{self, RenderItem};
use super::{LazySubmenuSource, MenuPopupStyle, PopupItem, PopupItemKind};
use crate::presentation::wheel::{FIXED_NOTCH_LINES, notch_distance, wheel_lines, wheel_pixels};

/// The grace period (milliseconds) before a submenu opens on hover. As with the standard menu,
/// the delay keeps it from opening merely because the pointer passed over the item.
const SUBMENU_DELAY_MS: u32 = 300;
/// The scroll interval (milliseconds) while hovering a scroll arrow.
const SCROLL_INTERVAL_MS: u32 = 60;

const TIMER_SUBMENU: usize = 1;
const TIMER_SCROLL: usize = 2;

/// One open popup.
///
/// The position and size are read with `GetWindowRect` each time (the window is the only source
/// of truth; a copy kept here would drift apart on scrolling or repositioning).
struct Level {
    hwnd: HWND,
    /// The sequence of item indexes leading from the root to this level. Empty for the root.
    path: Vec<usize>,
}

/// The state while the menu is displayed.
struct Session<'a> {
    root: &'a [PopupItem],
    /// The supplier of lazy submenus (#1359). `None` for a menu without lazy items.
    lazy: Option<&'a dyn LazySubmenuSource>,
    /// The **content fetched when opened** of lazy submenus (key → items).
    ///
    /// The route of a level ([`Level::path`]) is a sequence of display-order indexes, so walking
    /// below a lazy item needs the actual content somewhere. The supplier's content changes when
    /// a fetch completes, so it is re-fetched here on every open and on every completion
    /// notification — so that **the window of the open level and the copy here are always the same
    /// version**.
    materialized: HashMap<usize, Vec<PopupItem>>,
    style: MenuPopupStyle,
    owner: HWND,
    /// The popups stacked in order from parent to child. The head is the root, and there is at
    /// least one.
    levels: Vec<Level>,
    /// The chosen command id. 0 means "nothing was chosen".
    result: usize,
    /// Whether to leave the loop.
    finished: bool,
    /// (level, scroll amount per step) while hovering a scroll arrow.
    scrolling: Option<(usize, i32)>,
}

/// Shows the popup and returns the chosen command id.
///
/// `exclude` is a screen rectangle that must not be covered (see [`layout::place_root`], #2558).
///
/// # Safety
///
/// Call it from the UI thread with a valid `owner`.
pub(crate) unsafe fn run(
    items: &[PopupItem],
    style: MenuPopupStyle,
    owner: HWND,
    anchor: (i32, i32),
    exclude: Option<RECT>,
    lazy: Option<&dyn LazySubmenuSource>,
) -> Option<usize> {
    if items.is_empty() {
        return Some(0);
    }
    let work = work_area(POINT {
        x: anchor.0,
        y: anchor.1,
    });
    let max_height = layout::root_max_height(work, exclude);
    let (hwnd, width, height) =
        unsafe { window::create(owner, render_items(items), style, max_height) }?;
    let (x, y) = layout::place_root(anchor, (width, height), work, exclude);
    unsafe { window::show_at(hwnd, x, y, width, height) };

    let mut session = Session {
        root: items,
        lazy,
        materialized: HashMap::new(),
        style,
        owner,
        levels: vec![Level {
            hwnd,
            path: Vec::new(),
        }],
        result: 0,
        finished: false,
        scrolling: None,
    };
    unsafe { session.pump() };
    Some(session.result)
}

impl Session<'_> {
    /// The root popup (the destination of the capture and the timers).
    fn root_hwnd(&self) -> HWND {
        self.levels[0].hwnd
    }

    /// The level number of the frontmost popup.
    fn top(&self) -> usize {
        self.levels.len() - 1
    }

    /// The modal loop.
    ///
    /// # Safety
    /// Call it exactly once from the UI thread.
    unsafe fn pump(&mut self) {
        let root = self.root_hwnd();
        unsafe {
            SetCapture(root);
            let mut msg = MSG::default();
            while !self.finished {
                let got = GetMessageW(&mut msg, None, 0, 0);
                if got.0 <= 0 {
                    // WM_QUIT (0) or failure (-1). A quit request is not swallowed but re-posted.
                    if got.0 == 0 {
                        PostQuitMessage(msg.wParam.0 as i32);
                    }
                    break;
                }
                if !self.handle(&msg) {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                // Close if the capture was taken (a SetCapture of another window, the start of a
                // drag, and so on). `WM_CAPTURECHANGED` is sent to the WndProc with SendMessage,
                // so it does not appear in this loop. Checking with one API call each time misses
                // nothing.
                if !self.finished && GetCapture() != root {
                    self.cancel();
                }
            }
            let _ = KillTimer(Some(root), TIMER_SUBMENU);
            let _ = KillTimer(Some(root), TIMER_SCROLL);
            // Release **only when we hold it**. `ReleaseCapture` releases the thread's current
            // capture, so calling it unconditionally in the "close if taken" route above would
            // also release the capture of **the side that took it** (a drag that has just begun
            // would be left hanging without a capture). The side that lost the capture only needs
            // to tear down its own state.
            if GetCapture() == root {
                let _ = ReleaseCapture();
            }
            while let Some(level) = self.levels.pop() {
                window::destroy(level.hwnd);
            }
        }
    }

    /// Interprets a message as a menu operation. Returns `true` if it was consumed.
    ///
    /// # Safety
    /// Call it only from inside [`pump`](Self::pump).
    unsafe fn handle(&mut self, msg: &MSG) -> bool {
        unsafe {
            match msg.message {
                WM_MOUSEMOVE => {
                    self.on_mouse_move(msg.pt);
                    true
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                    // Close on a press outside. Inside, execute on release (the same as the
                    // standard menu). A **release** outside does not close (`release_target`,
                    // #2556). Unlike the standard menu, the press that closed it is not passed to
                    // the window below (it is consumed).
                    if self.level_at(msg.pt).is_none() {
                        self.cancel();
                    }
                    true
                }
                WM_LBUTTONUP | WM_RBUTTONUP => {
                    self.on_button_up(msg.pt);
                    true
                }
                WM_MOUSEWHEEL => {
                    let delta = ((msg.wParam.0 >> 16) & 0xFFFF) as u16 as i16;
                    let ctrl = msg.wParam.0 & 0x0008 != 0;
                    self.on_wheel(msg.pt, delta, ctrl);
                    true
                }
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    // **Translate to `WM_CHAR` if it is not a stepping key** (#1410). Only
                    // `TranslateMessage` produces `WM_CHAR`, so without passing through here, the
                    // `WM_CHAR` arm below = the accelerator (`layout::find_by_mnemonic`) is
                    // **never reached**. In fact, until the real-machine verification of #1410,
                    // the character keys of the custom popup, though written in the spec, had
                    // never worked even once (↑↓ + Enter complete in `on_key`, so this did not
                    // surface).
                    //
                    // Translating only "the keys `on_key` did not use" is to avoid **leaving a
                    // `WM_CHAR` behind in the queue** after Enter / Space close the levels by
                    // executing (what is left behind is delivered to the view below after the loop
                    // exits).
                    if !self.on_key(msg.wParam.0 as u16) {
                        let _ = TranslateMessage(msg);
                    }
                    true
                }
                WM_CHAR => {
                    self.on_char(msg.wParam.0 as u32);
                    true
                }
                // The paired messages are not dispatched either (dispatching them would leak
                // half-baked input to the view below).
                WM_KEYUP | WM_SYSKEYUP | WM_SYSCHAR | WM_DEADCHAR => true,
                WM_TIMER if msg.hwnd == self.root_hwnd() => {
                    self.on_timer(msg.wParam.0);
                    true
                }
                // The content of a lazy submenu (#1359) is ready. The destination is limited to the
                // root (the `notify` passed to the supplier). Accepting by number alone would
                // misbehave when the same number arrives from elsewhere.
                window::WM_POPUP_LAZY_READY if msg.hwnd == self.root_hwnd() => {
                    self.on_lazy_ready(msg.wParam.0);
                    true
                }
                // The default action from assistive technology (`accessible::do_default_action`).
                // It is accepted only when the destination HWND is a level of this menu.
                window::WM_POPUP_INVOKE => {
                    if let Some(level) = self.levels.iter().position(|level| level.hwnd == msg.hwnd)
                    {
                        self.activate(level, msg.wParam.0);
                    }
                    true
                }
                _ => false,
            }
        }
    }

    // ------------------------------------------------------------
    // Mouse
    // ------------------------------------------------------------

    /// Which level `pt` (screen coordinates) is over. The front level takes precedence.
    fn level_at(&self, pt: POINT) -> Option<usize> {
        for (index, level) in self.levels.iter().enumerate().rev() {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(level.hwnd, &mut rect) }.is_ok()
                && unsafe { PtInRect(&rect, pt) }.as_bool()
            {
                return Some(index);
            }
        }
        None
    }

    /// Hit-tests after converting to the client coordinates of `level`.
    fn hit(&self, level: usize, pt: POINT) -> Hit {
        let Some(state) = (unsafe { window::state_of(self.levels[level].hwnd) }) else {
            return Hit::None;
        };
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(self.levels[level].hwnd, &mut rect) }.is_err() {
            return Hit::None;
        }
        layout::hit_test(
            &state.layout,
            state.metrics,
            pt.y - rect.top,
            state.scroll.get(),
        )
    }

    unsafe fn on_mouse_move(&mut self, pt: POINT) {
        let Some(level) = self.level_at(pt) else {
            // Outside the popup. The selection is kept (the standard menu does not clear it merely
            // because the pointer left).
            self.stop_scrolling();
            return;
        };
        match self.hit(level, pt) {
            Hit::Item(index) => {
                self.stop_scrolling();
                let selectable = self
                    .items_at(level)
                    .and_then(|items| items.get(index))
                    .is_some_and(|item| item.selectable());
                self.select(level, selectable.then_some(index));

                // Close the child open below this item (when moving to another item).
                let child_is_mine = self
                    .levels
                    .get(level + 1)
                    .is_some_and(|child| child.path.last() == Some(&index));
                if !child_is_mine {
                    self.close_below(level);
                }
                unsafe {
                    let _ = KillTimer(Some(self.root_hwnd()), TIMER_SUBMENU);
                    if selectable
                        && !child_is_mine
                        && self
                            .items_at(level)
                            .and_then(|items| items.get(index))
                            .is_some_and(|item| item.has_submenu())
                    {
                        SetTimer(
                            Some(self.root_hwnd()),
                            TIMER_SUBMENU,
                            SUBMENU_DELAY_MS,
                            None,
                        );
                    }
                }
            }
            Hit::ScrollUp | Hit::ScrollDown => {
                let step = if matches!(self.hit(level, pt), Hit::ScrollUp) {
                    -1
                } else {
                    1
                };
                let amount = unsafe { window::state_of(self.levels[level].hwnd) }
                    .map_or(0, |s| s.metrics.item_height)
                    * step;
                if self.scrolling != Some((level, amount)) {
                    self.scrolling = Some((level, amount));
                    unsafe {
                        SetTimer(
                            Some(self.root_hwnd()),
                            TIMER_SCROLL,
                            SCROLL_INTERVAL_MS,
                            None,
                        );
                    }
                }
                self.select(level, None);
            }
            Hit::None => {
                self.stop_scrolling();
                self.select(level, None);
            }
        }
    }

    /// A button was released. If over an item, execute it; otherwise (including outside the
    /// popup) do nothing ([`release_target`]).
    unsafe fn on_button_up(&mut self, pt: POINT) {
        let over = self.level_at(pt).map(|level| (level, self.hit(level, pt)));
        if let Some((level, index)) = release_target(over) {
            unsafe { self.activate(level, index) };
        }
    }

    unsafe fn on_wheel(&mut self, pt: POINT, delta: i16, ctrl: bool) {
        let Some(level) = self.level_at(pt).or_else(|| Some(self.top())) else {
            return;
        };
        let Some(state) = (unsafe { window::state_of(self.levels[level].hwnd) }) else {
            return;
        };
        if !state.layout.scrollable {
            return;
        }
        // A notch scrolls the lines set in Windows (an item is a line), up to a page.
        let page = state.layout.viewport_height(state.metrics);
        // Ctrl+wheel is outside the setting (#3417): it keeps the fixed distance.
        let notch = if ctrl {
            FIXED_NOTCH_LINES * state.metrics.item_height
        } else {
            notch_distance(wheel_lines(), state.metrics.item_height, page)
        };
        // The wheel is turned off in Windows: nothing scrolls, not even the rest.
        if notch == 0 {
            return;
        }
        let (pixels, rest) = wheel_pixels(delta as i32, notch, state.wheel_rest.get());
        state.wheel_rest.set(rest);
        self.scroll_by(level, -pixels);
    }

    // ------------------------------------------------------------
    // Keyboard
    // ------------------------------------------------------------

    /// Handles a stepping key. **Returns `true` if it was used as a menu operation.**
    ///
    /// The return value is used to decide "may it be passed on to the accelerator"
    /// ([`handle`](Self::handle)). Only keys that were not used pass through `TranslateMessage`
    /// and become `WM_CHAR`. **It returns by whether this is a key of this band, not by whether
    /// anything actually moved** — `→` on an item without a submenu does nothing, but it is not a
    /// key that may be re-read as a character.
    unsafe fn on_key(&mut self, vk: u16) -> bool {
        let level = self.top();
        match windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk) {
            VK_ESCAPE => {
                if level == 0 {
                    self.cancel();
                } else {
                    self.close_below(level - 1);
                }
                true
            }
            VK_UP | VK_DOWN => {
                let forward = vk == VK_DOWN.0;
                let flags = self.selectable_flags(level);
                let current = self.selected(level);
                if let Some(next) = layout::step_selection(&flags, current, forward) {
                    self.select_by_keyboard(level, next);
                }
                true
            }
            VK_HOME | VK_END => {
                let flags = self.selectable_flags(level);
                if let Some(next) = layout::edge_selection(&flags, vk == VK_HOME.0) {
                    self.select_by_keyboard(level, next);
                }
                true
            }
            VK_LEFT => {
                if level > 0 {
                    self.close_below(level - 1);
                }
                true
            }
            VK_RIGHT => {
                if let Some(index) = self.selected(level)
                    && self
                        .items_at(level)
                        .and_then(|items| items.get(index))
                        .is_some_and(|item| item.has_submenu())
                {
                    unsafe { self.activate(level, index) };
                }
                true
            }
            VK_RETURN | VK_SPACE => {
                if let Some(index) = self.selected(level) {
                    unsafe { self.activate(level, index) };
                }
                true
            }
            _ => false,
        }
    }

    unsafe fn on_char(&mut self, code: u32) {
        let Some(ch) = char::from_u32(code) else {
            return;
        };
        if ch.is_control() {
            return;
        }
        let level = self.top();
        let Some(items) = self.items_at(level) else {
            return;
        };
        let labels: Vec<String> = items.iter().map(|item| item.label.clone()).collect();
        let flags = self.selectable_flags(level);
        let Some(index) = layout::find_by_mnemonic(&labels, &flags, ch, self.selected(level))
        else {
            return;
        };
        // If there is only one candidate, execute it on the spot, the same as the standard menu.
        // When there are several, only move the selection, and pressing the same character again
        // moves on to the next candidate.
        let unique = layout::find_by_mnemonic(&labels, &flags, ch, Some(index)) == Some(index);
        if unique {
            unsafe { self.activate(level, index) };
        } else {
            self.select_by_keyboard(level, index);
        }
    }

    // ------------------------------------------------------------
    // Timers
    // ------------------------------------------------------------

    unsafe fn on_timer(&mut self, id: usize) {
        match id {
            TIMER_SUBMENU => {
                unsafe {
                    let _ = KillTimer(Some(self.root_hwnd()), TIMER_SUBMENU);
                }
                let level = self.top();
                if let Some(index) = self.selected(level)
                    && self
                        .items_at(level)
                        .and_then(|items| items.get(index))
                        .is_some_and(|item| {
                            matches!(
                                item.kind,
                                PopupItemKind::Submenu(_) | PopupItemKind::LazySubmenu { .. }
                            )
                        })
                {
                    unsafe { self.open_submenu(level, index, false) };
                }
            }
            TIMER_SCROLL => {
                if let Some((level, amount)) = self.scrolling {
                    self.scroll_by(level, amount);
                } else {
                    unsafe {
                        let _ = KillTimer(Some(self.root_hwnd()), TIMER_SCROLL);
                    }
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------
    // State transitions
    // ------------------------------------------------------------

    /// The item list of `level`. `None` if the route of the level is broken.
    fn items_at(&self, level: usize) -> Option<&[PopupItem]> {
        items_of(self.root, &self.materialized, &self.levels[level].path)
    }

    /// The sequence of whether each item of `level` is selectable.
    fn selectable_flags(&self, level: usize) -> Vec<bool> {
        self.items_at(level)
            .map(|items| items.iter().map(|item| item.selectable()).collect())
            .unwrap_or_default()
    }

    /// The current selection of `level`.
    fn selected(&self, level: usize) -> Option<usize> {
        unsafe { window::state_of(self.levels[level].hwnd) }.and_then(|s| s.selected.get())
    }

    /// Replaces the selection of `level` and redraws.
    fn select(&self, level: usize, index: Option<usize>) {
        let Some(state) = (unsafe { window::state_of(self.levels[level].hwnd) }) else {
            return;
        };
        if state.selected.get() == index {
            return;
        }
        state.selected.set(index);
        unsafe {
            window::refresh(self.levels[level].hwnd);
        }
        super::accessible::notify_changes(self.levels[level].hwnd);
    }

    /// Moves the selection with the keyboard. The open child is closed, and if necessary it scrolls
    /// to a visible position.
    fn select_by_keyboard(&mut self, level: usize, index: usize) {
        self.close_below(level);
        if let Some(state) = unsafe { window::state_of(self.levels[level].hwnd) } {
            let next =
                layout::scroll_to_reveal(&state.layout, state.metrics, index, state.scroll.get());
            state.scroll.set(next);
        }
        self.select(level, Some(index));
    }

    /// Scrolls `level` by `amount`.
    fn scroll_by(&self, level: usize, amount: i32) {
        let Some(state) = (unsafe { window::state_of(self.levels[level].hwnd) }) else {
            return;
        };
        let next = (state.scroll.get() + amount).clamp(0, state.layout.max_scroll);
        if next == state.scroll.get() {
            return;
        }
        state.scroll.set(next);
        unsafe { window::refresh(self.levels[level].hwnd) };
    }

    fn stop_scrolling(&mut self) {
        if self.scrolling.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.root_hwnd()), TIMER_SCROLL);
            }
        }
    }

    /// Closes the levels deeper than `level`.
    fn close_below(&mut self, level: usize) {
        while self.levels.len() > level + 1 {
            let child = self
                .levels
                .pop()
                .expect("the condition guarantees at least level+1 exist");
            unsafe { window::destroy(child.hwnd) };
        }
    }

    /// Executes an item. For a command, it fixes the result; for a submenu, it opens it.
    ///
    /// # Safety
    /// Call it from inside the modal loop.
    unsafe fn activate(&mut self, level: usize, index: usize) {
        let Some(item) = self.items_at(level).and_then(|items| items.get(index)) else {
            return;
        };
        if !item.selectable() {
            return;
        }
        match &item.kind {
            PopupItemKind::Command { id } => {
                self.result = *id;
                self.finished = true;
            }
            PopupItemKind::Submenu(_) | PopupItemKind::LazySubmenu { .. } => unsafe {
                self.open_submenu(level, index, true)
            },
            PopupItemKind::OsSubmenu(hmenu) => unsafe {
                self.open_os_submenu(level, index, *hmenu)
            },
            PopupItemKind::Separator => {}
        }
    }

    /// Opens the submenu at `index` of `level`. With `focus_first`, it opens with the first item
    /// selected, as a keyboard operation.
    ///
    /// # Safety
    /// Call it from inside the modal loop.
    unsafe fn open_submenu(&mut self, level: usize, index: usize, focus_first: bool) {
        // If it is already open, only adjust the selection.
        if self
            .levels
            .get(level + 1)
            .is_some_and(|child| child.path.last() == Some(&index))
        {
            if focus_first {
                self.focus_first(level + 1);
            }
            return;
        }
        self.close_below(level);

        // For a lazy submenu (#1359), re-fetch the supplier's current content on every open (if the
        // fetch is in progress, it opens in its provisional form, and `on_lazy_ready` redraws it
        // when ready). The levels below were closed above, so replacing the copy does not drift
        // from an open window.
        let lazy_key = self
            .items_at(level)
            .and_then(|items| items.get(index))
            .and_then(|item| match item.kind {
                PopupItemKind::LazySubmenu { key } => Some(key),
                _ => None,
            });
        if let Some(key) = lazy_key {
            let Some(source) = self.lazy else {
                return;
            };
            source.request(key, self.root_hwnd());
            self.materialized.insert(key, source.snapshot(key));
        }

        let mut path = self.levels[level].path.clone();
        path.push(index);
        let Some(items) = items_of(self.root, &self.materialized, &path) else {
            return;
        };
        if items.is_empty() {
            return;
        }
        let Some(anchor) = self.item_screen_top(level, index) else {
            return;
        };
        let work = work_area(POINT {
            x: anchor.0,
            y: anchor.1,
        });
        let Some((hwnd, width, height)) = (unsafe {
            window::create(
                self.owner,
                render_items(items),
                self.style,
                work.bottom - work.top,
            )
        }) else {
            return;
        };
        let mut parent_rect = RECT::default();
        let _ = unsafe { GetWindowRect(self.levels[level].hwnd, &mut parent_rect) };
        let pad_y = unsafe { window::state_of(hwnd) }.map_or(0, |s| s.metrics.pad_y);
        let (x, y) = layout::place_submenu(parent_rect, anchor.1, (width, height), pad_y, work);
        unsafe { window::show_at(hwnd, x, y, width, height) };

        self.levels.push(Level { hwnd, path });
        if focus_first {
            self.focus_first(self.levels.len() - 1);
        }
    }

    /// Opens a submenu that the shell filled into an `HMENU` (#797) as a standard menu.
    ///
    /// Owner-draw items and lazily created submenus depend on `WM_INITMENUPOPUP` /
    /// `WM_DRAWITEM` / `WM_MEASUREITEM`, which the menu modal loop dispatches, and a custom
    /// window cannot supply them. It falls back the same way as "Show more options" of Windows 11.
    ///
    /// # Opening this ends the whole menu
    ///
    /// A return of 0 from `TrackPopupMenu` is returned not only for "wants to go back to the
    /// parent with Esc" but also for **a click outside, deactivation of the owner and destruction
    /// of the owner**. The caller cannot tell them apart, so if 0 were hard-wired to "go back to
    /// the parent", the custom parent menu would remain after a click outside closed it and
    /// re-acquire the capture (and if the owner was destroyed, `SetCapture` would go to a dead
    /// HWND). **Closing the whole session on every route** is always correct, and it also matches
    /// how Windows 11 dismisses the modern menu at "More options". The capture is held by the
    /// standard menu and not returned, so it is not re-acquired here (the cleanup of
    /// [`pump`](Self::pump) releases only when we hold it).
    ///
    /// # Safety
    /// Call it from inside the modal loop with a live `HMENU`.
    unsafe fn open_os_submenu(&mut self, level: usize, index: usize, hmenu: HMENU) {
        let Some((x, y)) = self.item_screen_right(level, index) else {
            return;
        };
        unsafe {
            // The standard menu takes the capture itself. Release it first.
            if GetCapture() == self.root_hwnd() {
                let _ = ReleaseCapture();
            }
            let cmd = TrackPopupMenu(
                hmenu,
                TRACK_POPUP_MENU_FLAGS(
                    (TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON)
                        .0,
                ),
                x,
                y,
                Some(0),
                self.owner,
                None,
            );
            self.result = cmd.0.max(0) as usize;
            self.finished = true;
        }
    }

    /// Selects the first selectable item of `level`.
    fn focus_first(&mut self, level: usize) {
        let flags = self.selectable_flags(level);
        if let Some(index) = layout::edge_selection(&flags, true) {
            self.select(level, Some(index));
        }
    }

    /// The top-left (screen coordinates) of the item at `index` of `level`. `None` if it is outside
    /// the band.
    fn item_screen_top(&self, level: usize, index: usize) -> Option<(i32, i32)> {
        let state = unsafe { window::state_of(self.levels[level].hwnd) }?;
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.levels[level].hwnd, &mut rect) }.ok()?;
        let top = *state.layout.tops.get(index)?;
        Some((
            rect.left,
            rect.top + state.layout.viewport_top(state.metrics) - state.scroll.get() + top,
        ))
    }

    /// The top-right (screen coordinates) of the item at `index` of `level`. Used as the position
    /// to open a standard menu.
    fn item_screen_right(&self, level: usize, index: usize) -> Option<(i32, i32)> {
        let (_, y) = self.item_screen_top(level, index)?;
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.levels[level].hwnd, &mut rect) }.ok()?;
        Some((rect.right, y))
    }

    /// The content of the lazy submenu `key` is ready (#1359). If that level is open, reopen it in
    /// the same place to show the new content. If it is not open, do nothing (it is fetched the
    /// next time it opens).
    ///
    /// It reopens because the size of the window (item count, width) changes. The selected
    /// position is kept — the selection of someone who chose "This Folder" with the keyboard
    /// during "Loading…" is not discarded.
    ///
    /// # Safety
    /// Call it from inside the modal loop.
    unsafe fn on_lazy_ready(&mut self, key: usize) {
        let Some(level) = (1..self.levels.len()).find(|&level| {
            let Some(&index) = self.levels[level].path.last() else {
                return false;
            };
            self.items_at(level - 1)
                .and_then(|items| items.get(index))
                .is_some_and(
                    |item| matches!(item.kind, PopupItemKind::LazySubmenu { key: k } if k == key),
                )
        }) else {
            return;
        };
        let index = *self.levels[level]
            .path
            .last()
            .expect("a found level has a route of at least one step");
        let selected = self.selected(level);
        self.close_below(level - 1);
        unsafe { self.open_submenu(level - 1, index, false) };
        if let Some(selected) = selected
            && self.levels.len() > level
            && self.selectable_flags(level).get(selected) == Some(&true)
        {
            self.select(level, Some(selected));
        }
    }

    /// Closes without choosing anything.
    fn cancel(&mut self) {
        self.result = 0;
        self.finished = true;
    }
}

/// From the point `over` where the button was released (which level it is over and the hit in
/// that level), decides the `(level, item)` to execute. **If it is not over an item, `None` =
/// do nothing, and do not close either.**
///
/// Not closing on a release outside the popup is the same as `TrackPopupMenu` (#2556. Wine's
/// `track_menu` keeps tracking a release outside the menu if `TPM_POPUPMENU` is set, and we
/// confirmed on a real machine that it stays open). Only a **press** outside closes. For a caller
/// that opens on a press (the dropdown of the drive bar), the release of the opening press
/// happens outside the popup (over the bar) — closing here would make it vanish right after
/// opening.
fn release_target(over: Option<(usize, Hit)>) -> Option<(usize, usize)> {
    match over {
        Some((level, Hit::Item(index))) => Some((level, index)),
        _ => None,
    }
}

/// Walks the levels of the model along `path`. A lazy submenu (#1359) is walked through the
/// content already fetched into `materialized` (`None` if it has not been fetched yet).
fn items_of<'a>(
    root: &'a [PopupItem],
    materialized: &'a HashMap<usize, Vec<PopupItem>>,
    path: &[usize],
) -> Option<&'a [PopupItem]> {
    let mut current = root;
    for &index in path {
        match current.get(index).map(|item| &item.kind) {
            Some(PopupItemKind::Submenu(sub)) => current = sub,
            Some(PopupItemKind::LazySubmenu { key }) => current = materialized.get(key)?,
            _ => return None,
        }
    }
    Some(current)
}

/// Copies the items for drawing from the model.
fn render_items(items: &[PopupItem]) -> Vec<RenderItem> {
    items
        .iter()
        .map(|item| RenderItem {
            label: item.label.clone(),
            glyph: item.glyph,
            enabled: item.enabled,
            checked: item.checked,
            separator: item.is_separator(),
            has_submenu: item.has_submenu(),
        })
        .collect()
}

/// The work area (screen coordinates) of the monitor containing `anchor`. If it cannot be
/// obtained, the whole virtual screen is assumed.
fn work_area(anchor: POINT) -> RECT {
    unsafe {
        let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: i32::MIN / 2,
                top: i32::MIN / 2,
                right: i32::MAX / 2,
                bottom: i32::MAX / 2,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(label: &str, kind: PopupItemKind) -> PopupItem {
        PopupItem {
            label: label.to_string(),
            glyph: None,
            enabled: true,
            checked: false,
            kind,
        }
    }

    fn labels(items: Option<&[PopupItem]>) -> Option<Vec<&str>> {
        items.map(|items| items.iter().map(|item| item.label.as_str()).collect())
    }

    /// The levels below a lazy submenu (#1359) can be walked from the content already fetched.
    ///
    /// If this cannot be walked, the level below a lazy item fails route resolution **right after
    /// opening**, and selecting, executing and opening deeper levels all silently do nothing. A
    /// key that has not been fetched yet cannot be walked (`None`) — it is a premise that
    /// `open_submenu` fetches it before opening.
    #[test]
    fn items_of_follows_materialized_lazy_children() {
        let root = vec![
            item("plain", PopupItemKind::Command { id: 1 }),
            item("lazy", PopupItemKind::LazySubmenu { key: 7 }),
            item(
                "eager",
                PopupItemKind::Submenu(vec![item("inner", PopupItemKind::Command { id: 2 })]),
            ),
        ];
        let mut materialized = HashMap::new();

        assert_eq!(
            labels(items_of(&root, &materialized, &[1])),
            None,
            "a lazy item cannot be walked before it is fetched"
        );

        materialized.insert(
            7,
            vec![
                item("here", PopupItemKind::Command { id: 3 }),
                item("child", PopupItemKind::LazySubmenu { key: 8 }),
            ],
        );
        materialized.insert(
            8,
            vec![item("grandchild", PopupItemKind::Command { id: 4 })],
        );

        assert_eq!(
            labels(items_of(&root, &materialized, &[1])),
            Some(vec!["here", "child"])
        );
        assert_eq!(
            labels(items_of(&root, &materialized, &[1, 1])),
            Some(vec!["grandchild"]),
            "a lazy item below a lazy item can be walked too"
        );
        assert_eq!(
            labels(items_of(&root, &materialized, &[2])),
            Some(vec!["inner"]),
            "an ordinary submenu can still be walked as before"
        );
        assert_eq!(
            labels(items_of(&root, &materialized, &[0])),
            None,
            "there is nothing below a command item"
        );
    }

    /// The exclusion rectangle is passed to both the upper limit of the root height and the
    /// position (#2558).
    ///
    /// If either goes back to `None`, the overlap returns while both the layout tests and the
    /// drive bar tests stay green — on the `place_root` side the flipped popup overlaps the
    /// island, and on the `root_max_height` side a tall menu covers the island through the clamp.
    /// The wiring cannot be exercised without an HWND, so it is checked on the side of how it is
    /// written.
    #[test]
    fn run_passes_the_exclude_rect_to_both_height_and_position() {
        let src = crate::source_of!("session.rs");
        let body = src
            .split("pub(crate) unsafe fn run(")
            .nth(1)
            .expect("`run` not found. The scan is broken");
        let end = body
            .find("\n}\n")
            .expect("the end of `run` not found. The scan is broken");
        let code: String = body[..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        assert!(
            code.contains("layout::root_max_height(work, exclude)")
                && code.contains("layout::place_root(anchor, (width, height), work, exclude)"),
            "`run` does not pass the exclusion rectangle to both the height limit and the position (#2558):\n{code}"
        );
    }

    /// A release outside the popup does not close it (#2556).
    ///
    /// The drive bar opens its dropdown on a press, so the release of the opening press happens
    /// outside the popup (over the bar). If this fell to `cancel`, it would vanish right after
    /// opening — we measured on the real machine's main that it vanished 12ms after the release.
    ///
    /// The assertion on `release_target(None)` is almost self-evident from the type, and what
    /// stops a regression is the scan in the second half. It pins not only the decision
    /// (`release_target`) but that the release handling **has no route that closes**. The modal
    /// loop cannot be run without an HWND, so, as in #1410, it is checked on the side of how it is
    /// written (comments are dropped).
    #[test]
    fn release_outside_the_popup_does_nothing() {
        assert_eq!(release_target(None), None);

        let src = crate::source_of!("session.rs");
        let body = src
            .split("unsafe fn on_button_up(")
            .nth(1)
            .expect("`on_button_up` not found. The scan is broken");
        let end = body
            .find("\n    }\n")
            .expect("the end of `on_button_up` not found. The scan is broken");
        let code: String = body[..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();
        assert!(
            code.contains("release_target("),
            "`on_button_up` does not go through `release_target` (#2556):\n{code}"
        );
        assert!(
            !code.contains("cancel(") && !code.contains("finished"),
            "`on_button_up` has a route that closes. A dropdown opened by a press closes right after the release (#2556):\n{code}"
        );
        // Forbidding only the spelling lets it slip through if the closing is wrapped in a helper
        // under another name. The only calls allowed are the position decision and the execution
        // of an item (`activate`; it is called only over an item).
        const ALLOWED: [&str; 3] = ["level_at", "hit", "activate"];
        for call in code.split("self.").skip(1) {
            let name: String = call
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            assert!(
                ALLOWED.contains(&name.as_str()),
                "`on_button_up` calls `self.{name}`. It could become a route that closes on release \
                 (#2556). Only {ALLOWED:?} may be called:\n{code}"
            );
        }
    }

    /// A notch sent in small parts scrolls as far as a whole one (#3385).
    #[test]
    fn small_wheel_rotations_add_up_to_a_notch() {
        let root: Vec<_> = (0..40)
            .map(|id| item("item", PopupItemKind::Command { id }))
            .collect();
        let theme = crate::presentation::theme::Theme::new(&None);
        let style = MenuPopupStyle::from_theme(&theme);
        // SAFETY: the window stays on this thread, hidden, and is destroyed below.
        let (hwnd, ..) =
            unsafe { window::create(HWND::default(), render_items(&root), style, 300) }
                .expect("the popup window");
        let mut session = Session {
            root: &root,
            lazy: None,
            materialized: HashMap::new(),
            style,
            owner: HWND::default(),
            levels: vec![Level {
                hwnd,
                path: Vec::new(),
            }],
            result: 0,
            finished: false,
            scrolling: None,
        };
        let state = unsafe { window::state_of(hwnd) }.expect("popup state");
        let notch = state.metrics.item_height * 3;
        assert!(state.layout.max_scroll > 2 * notch);
        crate::presentation::wheel::test_support::assert_parts_add_up(
            notch,
            || state.scroll.get(),
            |delta| unsafe { session.on_wheel(POINT { x: -1, y: -1 }, delta as i16, false) },
        );
        unsafe { window::destroy(hwnd) };
    }

    /// A notch follows the Windows setting (a line is an item) up to the height of the menu
    /// (#3417).
    #[test]
    fn the_wheel_follows_the_setting() {
        use crate::presentation::wheel::{WHEEL_PAGESCROLL, test_support};

        let root: Vec<_> = (0..40)
            .map(|id| item("item", PopupItemKind::Command { id }))
            .collect();
        let theme = crate::presentation::theme::Theme::new(&None);
        let style = MenuPopupStyle::from_theme(&theme);
        // SAFETY: the window stays on this thread, hidden, and is destroyed below.
        let (hwnd, ..) =
            unsafe { window::create(HWND::default(), render_items(&root), style, 200) }
                .expect("the popup window");
        let mut session = Session {
            root: &root,
            lazy: None,
            materialized: HashMap::new(),
            style,
            owner: HWND::default(),
            levels: vec![Level {
                hwnd,
                path: Vec::new(),
            }],
            result: 0,
            finished: false,
            scrolling: None,
        };
        let state = unsafe { window::state_of(hwnd) }.expect("popup state");
        let line = state.metrics.item_height;
        let page = state.layout.viewport_height(state.metrics);
        // Three lines and ten lines are on both sides of the page, and the menu has room to move.
        assert!(
            3 * line < page && page < 10 * line,
            "page {page}, line {line}"
        );
        assert!(state.layout.max_scroll > 2 * page);
        let at = POINT { x: -1, y: -1 };
        for lines in [0, 1, 3, 10, WHEEL_PAGESCROLL] {
            test_support::set_wheel_lines(lines);
            let expected = match lines {
                WHEEL_PAGESCROLL => page,
                _ => (lines as i32 * line).min(page),
            };
            for sign in [-1, 1] {
                state.scroll.set(page);
                state.wheel_rest.set(0);
                unsafe { session.on_wheel(at, (sign * 120) as i16, false) };
                assert_eq!(
                    state.scroll.get(),
                    page - sign * expected,
                    "{lines} lines, direction {sign}"
                );
            }
        }
        // Ctrl+wheel keeps 3 items whatever the setting (#3417).
        for lines in [0, 1, 10, WHEEL_PAGESCROLL] {
            test_support::set_wheel_lines(lines);
            for sign in [-1, 1] {
                state.scroll.set(page);
                state.wheel_rest.set(0);
                unsafe { session.on_wheel(at, (sign * 120) as i16, true) };
                assert_eq!(
                    state.scroll.get(),
                    page - sign * 3 * line,
                    "Ctrl, {lines} lines, direction {sign}"
                );
            }
        }
        unsafe { window::destroy(hwnd) };
    }

    /// A release over an item executes that item (a drag selection that moves while pressed and
    /// then releases is this too), and a release over a place that is not an item (padding, scroll
    /// arrows) does nothing.
    #[test]
    fn release_activates_only_over_an_item() {
        assert_eq!(release_target(Some((1, Hit::Item(3)))), Some((1, 3)));
        assert_eq!(release_target(Some((0, Hit::None))), None);
        assert_eq!(release_target(Some((0, Hit::ScrollUp))), None);
        assert_eq!(release_target(Some((0, Hit::ScrollDown))), None);
    }

    /// Keys that `on_key` did not use pass through `TranslateMessage` (#1410).
    ///
    /// **Only `TranslateMessage` produces `WM_CHAR`**, so if this is missing, the `WM_CHAR` arm
    /// below — the accelerator ([`on_char`] → [`layout::find_by_mnemonic`]) — is never called at
    /// run time. Until it was found in the real-machine verification of #1410, the character keys
    /// had never worked even once, though they are listed in the input table of [popup_menu.md]
    /// (↑↓ + Enter complete inside `on_key`, so this did not surface, and `find_by_mnemonic` had
    /// three unit tests).
    ///
    /// The modal loop cannot be run without an HWND, so it is **pinned on the side of how it is
    /// written** (the same form as `tests/popup_state_borrow_test.rs` /
    /// `tests/dialog_tabstop_test.rs`). Comments are dropped when looking — if it passed on the
    /// wording alone, it would stay green even with the implementation removed.
    ///
    /// [`on_char`]: Session::on_char
    /// [popup_menu.md]: ../../../../docs/dev/specs/ui/popup_menu.md
    #[test]
    fn keys_that_navigation_did_not_consume_are_translated_to_wm_char() {
        let src = crate::source_of!("session.rs");

        let arm = src
            .split("WM_KEYDOWN | WM_SYSKEYDOWN =>")
            .nth(1)
            .expect("the `WM_KEYDOWN` arm not found. The scan is broken");
        let end = arm
            .find("WM_CHAR =>")
            .expect("no `WM_CHAR` arm after it. The scan is broken");
        let code: String = arm[..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect();

        assert!(
            code.contains("if !self.on_key("),
            "the `WM_KEYDOWN` arm does not look at the return value of `on_key` (#1410):
{code}"
        );
        assert!(
            code.contains("TranslateMessage("),
            "the `WM_KEYDOWN` arm does not call `TranslateMessage`. `WM_CHAR` is not produced,             and the popup's accelerators (character keys) stop working entirely (#1410):
{code}"
        );
    }
}
