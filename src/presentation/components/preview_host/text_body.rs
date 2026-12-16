//! A read-only EDIT child window that holds the preview body (#1362).
//!
//! The body display from #795 through #1361 was a one-shot `DrawTextW(DT_WORDBREAK)` draw, and
//! **the part that did not fit in the pane simply could not be seen** (there was not even a
//! scrollbar). To add in-text search, range selection and copying, we could build our own line
//! layout, but that would mean writing out line splitting, hit testing, the caret, the selection
//! range, the clipboard, keyboard movement and the IME. Here, instead, we **lay down one read-only
//! EDIT** — selection, `Ctrl+C`, scrolling, `PageUp`/`Home` and so on come in as they are from the
//! Win32 implementation, and `EM_SETSEL` + `EM_SCROLLCARET` is enough for jumping to a search
//! candidate.
//!
//! The colors are given by the parent ([`super::PreviewHost`]) through the brush and text color it
//! returns. **What an `ES_READONLY` EDIT sends to its parent is `WM_CTLCOLORSTATIC`, not
//! `WM_CTLCOLOREDIT`**, so the parent accepts both (`dialog_theme::on_ctl_color` branches by the
//! same rule). Applying `DarkMode_CFD` to the EDIT stops `WM_CTLCOLOR*` from being sent (measured
//! in #833), so the only theme applied here is `DarkMode_Explorer`, for the scrollbar.
//!
//! # The rectangular (block) selection is overlaid on the EDIT (#2003)
//!
//! The selection of an EDIT can express only a single span of "start to end", and `EM_SETSEL`
//! accepts only that shape, so a rectangular selection that has a column range per line cannot be
//! expressed in an EDIT. Moving to a RichEdit would not help either since it has no rectangular
//! selection, and stepping into our own line layout would pay exactly the cost that #1362 avoided.
//! Here we **keep the EDIT and add three things with a subclass** — (1) a selection model of line
//! index × x pixel ([`super::block_selection`]), (2) a double-buffered overlay drawing that has the
//! EDIT draw into a memory DC with `WM_PRINTCLIENT`, overlays the rectangle, and transfers only the
//! update rectangle, and (3) the mouse handling of `Alt`+drag and the per-line cut-out.
//!
//! **The invariant that makes the overlay drawing hold is "while a rectangle exists, the EDIT's own
//! selection is empty".** The EDIT draws selection changes directly without going through
//! `WM_PAINT` (measured: right after `EM_SETSEL`, before `UpdateWindow`, the highlight color is
//! laid down and the paint count does not increase). If the EDIT's selection moves, it is painted
//! over the overlay, so when starting a rectangle the EDIT's selection is collapsed to just the
//! caret, and operations that change the EDIT's selection (`EM_SETSEL`, keyboard movement, a click
//! without Alt) discard the rectangle instead. Scrolling moves pixels together with `ScrollWindow`,
//! so the rectangle moves while staying stuck to the lines, and only the exposed strip is redrawn
//! by `WM_PAINT`. The two-step approach of having the EDIT draw directly to the screen and then
//! overlaying the rectangle makes "text in the background color → inverted color" appear on screen
//! at every drag and flicker badly (confirmed on a real machine), so it is not adopted.
//!
//! Extension from the keyboard (#2050, `Alt+Shift+Arrow/Home/End`) rides on the same rectangle
//! model. If there is no rectangle, it starts with the EDIT's caret as the anchor
//! ([`caret_point`]) and from then on moves only the active corner one line / one column at a time
//! ([`step_block`]). The merge points for creating and extending are the two functions
//! [`begin_block_at_point`] / [`extend_block_to_point`], and both the mouse and the keyboard land
//! there. Keys combined with `Alt` arrive as `WM_SYSKEYDOWN`, so they are not caught by the
//! "discard on key" (`WM_KEYDOWN`) below.
//!
//! Lines are identified with `EM_LINEINDEX` / `EM_GETFIRSTVISIBLELINE` (32bit), and
//! `EM_CHARFROMPOS` is not used — its return value is rounded to 16bit (the same kind as the
//! `EM_GETSEL` of #1362; measured with 70,000 lines). The conversion x → column uses the
//! cumulative widths of `GetTextExtentExPointW`, and only tabs, which GDI does not expand, are
//! jumped by ourselves to the position `8 × tmAveCharWidth`.

use super::block_selection::{
    BlockPoint, BlockSelection, BlockStep, RowSpan, char_boundaries, join_rows, line_at, row_span,
    step_x,
};
use std::cell::RefCell;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_WINDOW, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject, ETO_CLIPPED, EndPaint,
    ExtTextOutW, FillRect, GetDC, GetSysColor, GetSysColorBrush, GetTextExtentExPointW,
    GetTextMetricsW, HBITMAP, HBRUSH, HDC, HFONT, HGDIOBJ, IntersectClipRect, InvalidateRect,
    PAINTSTRUCT, ReleaseDC, SRCCOPY, ScreenToClient, SelectObject, SetBkMode, SetTextColor,
    SetViewportOrgEx, TEXTMETRICW, TRANSPARENT,
};
use windows::Win32::UI::Controls::{
    EM_GETFIRSTVISIBLELINE, EM_GETLINE, EM_GETLINECOUNT, EM_GETRECT, EM_GETSEL, EM_LINEFROMCHAR,
    EM_LINEINDEX, EM_LINELENGTH, EM_LINESCROLL, EM_SCROLLCARET, EM_SETLIMITTEXT, EM_SETSEL,
    SetWindowTheme,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_LWIN,
    VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, ES_AUTOVSCROLL, ES_MULTILINE, ES_NOHIDESEL, ES_READONLY, GetCaretPos,
    GetCursorPos, GetParent, HMENU, KillTimer, MoveWindow, PRF_CLIENT, SW_HIDE, SW_SHOW,
    SendMessageW, SetTimer, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CAPTURECHANGED, WM_CONTEXTMENU, WM_COPY, WM_CTLCOLORSTATIC, WM_GETFONT, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_PRINTCLIENT,
    WM_SETFONT, WM_SETTEXT, WM_SIZE, WM_TIMER, WS_CHILD, WS_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// The subclass ID of the body EDIT.
const BODY_SUBCLASS_ID: usize = 1;

/// The timer ID for auto-scrolling when the pointer goes outside the pane during a rectangular
/// selection drag (#2003).
const BLOCK_SCROLL_TIMER_ID: usize = 0x2003;
/// The auto-scroll interval (ms). About as fast as the auto-scroll of the EDIT's own drag
/// selection.
const BLOCK_SCROLL_INTERVAL_MS: u32 = 50;
/// The EDIT's default tab width is 8 times the average character width (for a body to which
/// `EM_SETTABSTOPS` has not been sent).
const EDIT_DEFAULT_TAB_CHARS: i32 = 8;

/// The state of the rectangular selection (#2003). Passed to the subclass as a raw pointer in
/// `dwRefData`.
///
/// It is a `RefCell` because both the methods of `TextBody` (`&self`) and the subclass procedure
/// touch it. It runs only on the UI thread so there is no contention, but **do not call Win32 while
/// holding a borrow** (`SetFocus` / `EM_LINESCROLL` re-enter synchronously).
#[derive(Default)]
struct BlockState {
    /// The current rectangle. `None` means no selection.
    ///
    /// **Right after an `Alt`+click, until the mouse first moves, a rectangle of width 0 lives
    /// here** (anchor and active are the same point). If it were shown to the outside as "there is
    /// a selection", a `Ctrl+C` arriving at that instant would overwrite the clipboard with an
    /// empty string. The only entrance to the outside is [`Self::selected`], and a width of 0 is
    /// collapsed to `None` there. If the width is 0 when the drag ends, it is discarded
    /// (`end_drag`).
    selection: Option<BlockSelection>,
    /// Whether an `Alt`+drag is in progress (the mouse is captured).
    dragging: bool,
}

impl BlockState {
    /// A rectangle that has width. A width of 0 (just clicked) is not regarded as a selection.
    fn selected(&self) -> Option<BlockSelection> {
        self.selection.filter(|s| !s.is_empty())
    }
}

/// The EDIT dimensions needed to compute the rectangular selection. They are re-fetched from the
/// EDIT every time it is painted and every time it is cut out.
#[derive(Debug, Clone, Copy)]
struct EditMetrics {
    /// The formatting rectangle (`EM_GETRECT`). The body is drawn inside it, and the x origin of a
    /// line is `left`. **The left margin (`EM_GETMARGINS`) is already included in this rectangle**
    /// (measured: with a margin of 3, `left` = 3, and `EM_POSFROMCHAR(0).x` is also 3). Adding the
    /// margin again shifts every column to the right.
    fmt: RECT,
    first_visible: i32,
    line_count: i32,
    /// The height of one line. The EDIT steps lines by `tmHeight` (external leading is not added;
    /// measured).
    line_height: i32,
    /// The tab width (pixels).
    tab_width: i32,
    /// The average character width (`tmAveCharWidth`). The font is monospaced, so it matches the
    /// width of "one column". One step when extending the rectangle to the right of the line end
    /// from the keyboard (#2050).
    ave_char_width: i32,
    font: HFONT,
}

impl EditMetrics {
    /// The x origin of a line (x of column 0). There is no horizontal scrolling (`ES_AUTOHSCROLL`
    /// is not set), so it is the same for all lines.
    fn origin_x(&self) -> i32 {
        self.fmt.left
    }

    /// The top y of visual line `line`.
    fn line_top(&self, line: i32) -> i32 {
        self.fmt.top + (line - self.first_visible) * self.line_height
    }

    /// The last line that fits in the formatting rectangle (including a partially visible line).
    fn last_visible(&self) -> i32 {
        if self.line_height <= 0 {
            return self.first_visible;
        }
        let rows = (self.fmt.bottom - self.fmt.top + self.line_height - 1) / self.line_height;
        (self.first_visible + rows).min(self.line_count - 1)
    }

    /// The last line that fits **entirely** in the formatting rectangle. When the rectangle is
    /// extended downward from the keyboard, going to a line below this one follows with scrolling
    /// (#2050). If it stopped at a line that is only half visible, the text at the extended end
    /// could not be read.
    fn last_fully_visible(&self) -> i32 {
        if self.line_height <= 0 {
            return self.first_visible;
        }
        let rows = ((self.fmt.bottom - self.fmt.top) / self.line_height).max(1);
        self.first_visible + rows - 1
    }
}

/// The upper limit of the number of characters an EDIT can hold at once.
///
/// The body is capped by [`TEXT_PREVIEW_FULL_LIMIT_BYTES`] (whole-text loading, #2002), but that is
/// a byte count and does not match the number of UTF-16 characters. The worst case is a file made
/// only of single-byte characters, where an 8MiB byte sequence becomes 8Mi characters as is.
/// Further, [`to_edit_text`] normalizes line breaks to `\r\n`, so if everything is a line break it
/// becomes **double, 16Mi characters**, and a note of a few dozen characters for "the rest is
/// omitted" is added on top. So as not to choose a value that falls short right at the boundary, 4
/// times the plain limit is stated explicitly (it only sets a ceiling, so leaving room costs
/// nothing). Left at the default, it is truncated depending on the OS version (measured in #1362).
///
/// **If this is smaller than the body, a search returns matches in the range that was not loaded**
/// (it would point with `EM_SETSEL` at a place the EDIT does not have). If the whole-text limit is
/// raised, raise this together with it.
///
/// [`TEXT_PREVIEW_FULL_LIMIT_BYTES`]: crate::application::preview::TEXT_PREVIEW_FULL_LIMIT_BYTES
const TEXT_LIMIT_CHARS: usize = 32 * 1024 * 1024;

/// The read-only EDIT that holds the body.
pub struct TextBody {
    hwnd: HWND,
    /// The state of the rectangular selection (#2003). The subclass procedure sees the same Box via
    /// `dwRefData`.
    block: Box<RefCell<BlockState>>,
}

impl Drop for TextBody {
    fn drop(&mut self) {
        // The subclass holds a raw pointer to `block`, so remove it before dropping the Box. At
        // the point where the host (parent)'s `WM_DESTROY` drops the whole `HostState`, the EDIT
        // is still alive (children are destroyed after the parent's `WM_DESTROY`). If it could not
        // be removed (the window is already gone), the procedure will not be called any more, so
        // it is fine to just drop it.
        unsafe {
            let _ = RemoveWindowSubclass(self.hwnd, Some(body_subclass_proc), BODY_SUBCLASS_ID);
        }
    }
}

/// Matches the scroll bar of `hwnd` (its own, or a `SCROLLBAR` control) to the theme. See
/// [`TextBody::apply_theme`] for why the light side removes the theme.
pub(super) fn apply_scroll_bar_theme(hwnd: HWND, dark: bool) {
    crate::presentation::dark_mode::allow_dark_mode_for_window(hwnd, dark);
    unsafe {
        let _ = SetWindowTheme(
            hwnd,
            if dark {
                w!("DarkMode_Explorer")
            } else {
                PCWSTR::null()
            },
            PCWSTR::null(),
        );
    }
}

impl TextBody {
    /// Creates it hidden as a child of the parent.
    ///
    /// `None` on failure. In that case the text preview becomes an **empty pane** (this EDIT is the
    /// only route that draws the body, so there is no alternative drawing). `CreateWindowExW`
    /// failing here means a situation where the process cannot create windows, and the host itself
    /// (`PreviewHost::create`) and the find bar would fail in the same way.
    pub fn create(parent: HWND, id: i32) -> Option<Self> {
        // Wrapping is the EDIT's default (do not set `ES_AUTOHSCROLL`), which looks the same as the
        // former `DT_WORDBREAK`. `ES_NOHIDESEL` is needed to keep the selection even when focus
        // moves to the find bar — without it the "found place" would become invisible the moment
        // focus moves to the input field.
        let style = WS_CHILD.0
            | WS_VSCROLL.0
            | ES_MULTILINE as u32
            | ES_READONLY as u32
            | ES_NOHIDESEL as u32
            | ES_AUTOVSCROLL as u32;
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                w!(""),
                WINDOW_STYLE(style),
                0,
                0,
                0,
                0,
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )
        }
        .ok()?;
        let block: Box<RefCell<BlockState>> = Box::default();
        unsafe {
            SendMessageW(
                hwnd,
                EM_SETLIMITTEXT,
                Some(WPARAM(TEXT_LIMIT_CHARS)),
                Some(LPARAM(0)),
            );
            // Pass the right click through to the parent (the host) and mount the rectangular
            // selection (see `body_subclass_proc` below). `dwRefData` is a pointer to the contents
            // of the Box. The Box is owned by `TextBody`, and is dropped after `Drop` removes the
            // subclass.
            let _ = SetWindowSubclass(
                hwnd,
                Some(body_subclass_proc),
                BODY_SUBCLASS_ID,
                &*block as *const RefCell<BlockState> as usize,
            );
        }
        Some(Self { hwnd, block })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Matches the scrollbar's colors to the theme.
    ///
    /// The surface and the text are handled by the parent's `WM_CTLCOLOREDIT`, so what is touched
    /// here is only the non-client side. When going back to light, the theme is removed (leaving
    /// `DarkMode_Explorer` applied keeps a dark thumb).
    pub fn apply_theme(&self, dark: bool) {
        apply_scroll_bar_theme(self.hwnd, dark);
    }

    /// Replaces the body font (on a DPI change, #1126).
    pub fn set_font(&self, font: Option<HFONT>) {
        unsafe {
            SendMessageW(
                self.hwnd,
                WM_SETFONT,
                Some(WPARAM(font.map(|f| f.0 as usize).unwrap_or(0))),
                Some(LPARAM(1)),
            );
        }
    }

    /// Replaces the body. The string passed must already have gone through [`to_edit_text`].
    ///
    /// The alignment of search positions is done with the UTF-16 offsets of the string the EDIT
    /// holds, so **the string passed here and the string searched must be identical**. That is why
    /// the normalization is not done inside this function: the caller hands the single normalized
    /// string to both.
    ///
    /// What is passed is a NUL-terminated string, so if a body that has not gone through
    /// [`to_edit_text`] contains a `U+0000`, **nothing after it is loaded** (and only the search
    /// points into the area that was not loaded).
    pub fn set_text(&self, body: &str) {
        let wide: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
        }
    }

    pub fn set_bounds(&self, rc: &RECT) {
        unsafe {
            let _ = MoveWindow(
                self.hwnd,
                rc.left,
                rc.top,
                (rc.right - rc.left).max(0),
                (rc.bottom - rc.top).max(0),
                true,
            );
        }
    }

    pub fn set_visible(&self, visible: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    pub fn set_focus(&self) {
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// Selects a range and scrolls to that position (jumping to a search candidate). Positions are
    /// UTF-16 offsets.
    pub fn select(&self, start: u32, end: u32) {
        unsafe {
            SendMessageW(
                self.hwnd,
                EM_SETSEL,
                Some(WPARAM(start as usize)),
                Some(LPARAM(end as isize)),
            );
            SendMessageW(self.hwnd, EM_SCROLLCARET, Some(WPARAM(0)), Some(LPARAM(0)));
        }
    }

    /// Selects the whole body (`Ctrl+A`).
    ///
    /// **An `ES_READONLY` EDIT does not implement `Ctrl+A`** (measured; it works if the same window
    /// is returned to writable with `EM_SETREADONLY(0)`). Nothing happens even if it is passed to
    /// the default handling, so the key entry (`PreviewKeyHandler`) calls this explicitly.
    ///
    /// The end is `-1`. Counting the length and passing it would leave the interpretation as a
    /// 32bit position ambiguous, but `-1` unambiguously means "the end" (the same practice as the
    /// address bar's `select_all`).
    pub fn select_all(&self) {
        unsafe {
            SendMessageW(self.hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    /// The current selection range (`(start, end)` in UTF-16 offsets). With no selection, both are
    /// the caret position.
    pub fn selection(&self) -> (u32, u32) {
        let mut start = 0u32;
        let mut end = 0u32;
        unsafe {
            SendMessageW(
                self.hwnd,
                EM_GETSEL,
                Some(WPARAM(&mut start as *mut u32 as usize)),
                Some(LPARAM(&mut end as *mut u32 as isize)),
            );
        }
        (start, end)
    }

    /// Whether the EDIT's own (linear) selection is non-empty.
    pub fn has_linear_selection(&self) -> bool {
        let (start, end) = self.selection();
        start != end
    }

    /// Copies the EDIT's own selection to the clipboard (`WM_COPY`; it works even when read-only).
    pub fn copy_linear_selection(&self) {
        unsafe {
            SendMessageW(self.hwnd, WM_COPY, Some(WPARAM(0)), Some(LPARAM(0)));
        }
    }

    // --- Rectangular selection (#2003) ---

    /// Whether there is a rectangular selection that has width.
    pub fn has_block_selection(&self) -> bool {
        self.block.borrow().selected().is_some()
    }

    /// Discards the rectangular selection (the paint is erased too). Does nothing if there is none.
    pub fn clear_block_selection(&self) {
        unsafe { clear_block(self.hwnd, &self.block) };
    }

    /// Starts the rectangular selection from EDIT client coordinates `(x, y)`.
    ///
    /// This is the function the mouse's `Alt`+click goes through, and it is public so that tests
    /// can also make a rectangle through the same route. The EDIT's own selection is collapsed to
    /// just the caret (the invariant in the module doc).
    pub fn begin_block_at(&self, x: i32, y: i32) {
        unsafe { begin_block(self.hwnd, &self.block, x, y, false) };
    }

    /// Extends the diagonal corner of the rectangular selection to `(x, y)`. Does nothing if there
    /// is no rectangle.
    pub fn extend_block_to(&self, x: i32, y: i32) {
        unsafe { extend_block(self.hwnd, &self.block, x, y) };
    }

    /// Moves the diagonal corner of the rectangular selection one step from the keyboard (#2050,
    /// `Alt+Shift+Arrow/Home/End`).
    ///
    /// If there is no rectangle, it starts with the EDIT's caret position as the anchor and moves
    /// one step from there. If the line it moved to is not visible, it follows with
    /// `EM_LINESCROLL` (looks the same as the mouse's auto-scroll). Does nothing if there is no
    /// body (no font set).
    pub fn extend_block_by(&self, step: BlockStep) {
        unsafe { step_block(self.hwnd, &self.block, step) };
    }

    /// The contents of the rectangular selection: the corresponding column range of each line cut
    /// out and joined with `\r\n`. `None` if there is no rectangle.
    pub fn block_text(&self) -> Option<String> {
        let selection = self.block.borrow().selected()?;
        unsafe { Some(block_text(self.hwnd, selection)) }
    }
}

/// The subclass of the body EDIT. It passes the right click through to the parent and mounts the
/// rectangular selection.
///
/// **The EDIT class handles `WM_CONTEXTMENU` itself, shows the standard menu (Copy / Select All),
/// and does not forward it to the parent.** The body EDIT covers almost the whole content area, so
/// left as it is, the host's `WM_CONTEXTMENU`, which leads to "re-display with a specified
/// character encoding" (#1361), **would be hit only in a 12 logical px margin**. Here it is routed
/// to the parent to keep the entry point as before. As a result the EDIT's standard copy menu no
/// longer appears either, so the entry points for copying are the key (`Ctrl+C`) and the host's
/// right-click menu (`IDM_PREVIEW_COPY_TEXT`).
///
/// For the messages of the rectangular selection (#2003), this is the **only merge point**.
/// Operations that change the state of the EDIT (`WM_SETTEXT` / `WM_SETFONT` / `WM_SIZE` /
/// `EM_SETSEL` / keys / a click without Alt) all end up as messages to the EDIT wherever the
/// caller is, so "discard the rectangle" is not written per caller and is done here in one place.
unsafe extern "system" fn body_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_CONTEXTMENU
            && let Ok(parent) = GetParent(hwnd)
        {
            // `wparam` is originally the window that requested the menu. So that the parent can
            // reach its own branch (which varies by the content being shown), forward it with the
            // sender re-pointed to the parent.
            return SendMessageW(
                parent,
                WM_CONTEXTMENU,
                Some(WPARAM(parent.0 as usize)),
                Some(lparam),
            );
        }
        // SAFETY: `dwRefData` is the contents of the `Box<RefCell<BlockState>>` that
        // `TextBody::create` passed, and it stays alive until `TextBody::drop` removes the
        // subclass.
        let Some(block) = (data as *const RefCell<BlockState>).as_ref() else {
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => {
                // Release the borrow before drawing (messages sent to the EDIT during drawing
                // re-enter this procedure).
                let selection = block.borrow().selected();
                let Some(selection) = selection else {
                    return DefSubclassProc(hwnd, msg, wparam, lparam);
                };
                // **While a rectangle exists, draw with a double buffer.** If the EDIT is made to
                // draw directly to the screen and the rectangle is painted over it, the two steps
                // of "text painted in the background color → inverted color" appear on screen per
                // line, and during a drag that runs every time, so it flickers badly (confirmed on
                // a real machine). Instead, have the EDIT draw into a memory DC with
                // `WM_PRINTCLIENT`, overlay the rectangle, and transfer only the update rectangle
                // in one go. `DefSubclassProc` merely passes to the next procedure, so even if
                // `WM_PRINTCLIENT` is passed from here, this arm is not re-entered.
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_invalid() {
                    paint_buffered(hwnd, hdc, &ps.rcPaint, selection);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = client_point(lparam);
                if GetKeyState(VK_MENU.0 as i32) < 0 {
                    // An `Alt`+click starts a rectangle (if `Shift` is also held, it extends the
                    // existing rectangle). It is not passed to the EDIT's default handling — doing
                    // so would start the EDIT's own drag selection and break the invariant (the
                    // EDIT's selection is empty). The focus that the EDIT would have taken is
                    // taken here ourselves.
                    let _ = SetFocus(Some(hwnd));
                    let extend = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    begin_block(hwnd, block, x, y, extend);
                    block.borrow_mut().dragging = true;
                    SetCapture(hwnd);
                    return LRESULT(0);
                }
                // A click without Alt moves the EDIT's caret / selects. Discard the rectangle and
                // pass it through.
                clear_block(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_MOUSEMOVE if block.borrow().dragging => {
                let (x, y) = client_point(lparam);
                drag_block_to(hwnd, block, x, y);
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == BLOCK_SCROLL_TIMER_ID => {
                // Keep scrolling for the cursor resting outside the pane. If the capture has been
                // lost, stop (insurance in case `WM_CAPTURECHANGED` was missed).
                if block.borrow().dragging && GetCapture() == hwnd {
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() {
                        let _ = ScreenToClient(hwnd, &mut pt);
                        drag_block_to(hwnd, block, pt.x, pt.y);
                    }
                } else {
                    let _ = KillTimer(Some(hwnd), BLOCK_SCROLL_TIMER_ID);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP if block.borrow().dragging => {
                // `ReleaseCapture` raises `WM_CAPTURECHANGED` synchronously, and the drag ends
                // there (the same route as when the capture is taken away from outside).
                let _ = ReleaseCapture();
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                end_drag(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONDBLCLK => {
                clear_block(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            WM_KEYDOWN => {
                // A modifier key alone does not discard it (if it vanished the moment `Ctrl` was
                // pressed, `Ctrl+C` would be a no-op). Other keys move the EDIT's caret or
                // selection, so they discard it. `Ctrl+C` / `Esc` themselves are consumed first by
                // the key lane (`PreviewKeyHandler`), so while a rectangle exists they do not
                // reach here.
                let vk = wparam.0 as u16;
                let is_modifier =
                    [VK_SHIFT.0, VK_CONTROL.0, VK_MENU.0, VK_LWIN.0, VK_RWIN.0].contains(&vk);
                if !is_modifier {
                    clear_block(hwnd, block);
                }
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            // When the body, the font or the dimensions change, the line wrapping changes, and the
            // rectangle's line index and x point to a different place. When the EDIT's own
            // selection changes, it is painted over the overlay. All of them discard the
            // rectangle (`begin_block` itself also sends `EM_SETSEL`, so there it discards first
            // and then sends).
            WM_SETTEXT | WM_SETFONT | WM_SIZE => {
                clear_block(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            EM_SETSEL => {
                clear_block(hwnd, block);
                DefSubclassProc(hwnd, msg, wparam, lparam)
            }
            _ => DefSubclassProc(hwnd, msg, wparam, lparam),
        }
    }
}

/// Extracts client coordinates from the `lParam` of `WM_LBUTTONDOWN` and the like (signed 16bit
/// × 2).
fn client_point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as u16 as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    (x, y)
}

/// Takes the full set of dimensions from the EDIT. `None` if there is no font (before
/// `WM_SETFONT`).
unsafe fn edit_metrics(hwnd: HWND) -> Option<EditMetrics> {
    unsafe {
        let font =
            HFONT(SendMessageW(hwnd, WM_GETFONT, Some(WPARAM(0)), Some(LPARAM(0))).0 as *mut _);
        let mut fmt = RECT::default();
        SendMessageW(
            hwnd,
            EM_GETRECT,
            Some(WPARAM(0)),
            Some(LPARAM(&mut fmt as *mut RECT as isize)),
        );
        let first_visible = SendMessageW(
            hwnd,
            EM_GETFIRSTVISIBLELINE,
            Some(WPARAM(0)),
            Some(LPARAM(0)),
        )
        .0 as i32;
        let line_count =
            SendMessageW(hwnd, EM_GETLINECOUNT, Some(WPARAM(0)), Some(LPARAM(0))).0 as i32;

        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return None;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let ok = GetTextMetricsW(hdc, &mut tm).as_bool();
        SelectObject(hdc, old);
        ReleaseDC(Some(hwnd), hdc);
        if !ok || tm.tmHeight <= 0 {
            return None;
        }
        Some(EditMetrics {
            fmt,
            first_visible,
            line_count,
            line_height: tm.tmHeight,
            tab_width: tm.tmAveCharWidth * EDIT_DEFAULT_TAB_CHARS,
            ave_char_width: tm.tmAveCharWidth,
            font,
        })
    }
}

/// The string of visual line `line` (without the line break; `EM_GETLINE`).
unsafe fn line_text(hwnd: HWND, line: i32) -> Vec<u16> {
    unsafe {
        let index = SendMessageW(
            hwnd,
            EM_LINEINDEX,
            Some(WPARAM(line as usize)),
            Some(LPARAM(0)),
        )
        .0;
        if index < 0 {
            return Vec::new();
        }
        let len = SendMessageW(
            hwnd,
            EM_LINELENGTH,
            Some(WPARAM(index as usize)),
            Some(LPARAM(0)),
        )
        .0
        .max(0) as usize;
        if len == 0 {
            return Vec::new();
        }
        // `EM_GETLINE` takes the buffer length put in the first word. The copied length is
        // returned.
        let mut buf = vec![0u16; len + 1];
        buf[0] = (len + 1).min(u16::MAX as usize) as u16;
        let copied = SendMessageW(
            hwnd,
            EM_GETLINE,
            Some(WPARAM(line as usize)),
            Some(LPARAM(buf.as_mut_ptr() as isize)),
        )
        .0
        .clamp(0, len as isize) as usize;
        buf.truncate(copied);
        buf
    }
}

/// The x boundary of each character of a line (client coordinates). The font must already be
/// selected into `hdc`.
unsafe fn boundaries_on(hdc: HDC, metrics: &EditMetrics, chars: &[u16]) -> Vec<i32> {
    let origin = metrics.origin_x();
    let mut boundaries = char_boundaries(chars, metrics.tab_width, |run| unsafe {
        let mut dx = vec![0i32; run.len()];
        let mut size = SIZE::default();
        let ok = GetTextExtentExPointW(
            hdc,
            PCWSTR(run.as_ptr()),
            run.len() as i32,
            i32::MAX,
            None,
            Some(dx.as_mut_ptr()),
            &mut size,
        )
        .as_bool();
        if !ok {
            // If it cannot be measured, line them up with width 0 (the paint just shifts to the
            // line start and nothing crashes).
            dx.fill(0);
        }
        dx
    });
    for b in &mut boundaries {
        *b += origin;
    }
    boundaries
}

/// Maps a point in EDIT client coordinates to a rectangle point. x is clamped to the width of the
/// formatting rectangle, and the line to the range of the body.
fn block_point(metrics: &EditMetrics, x: i32, y: i32) -> BlockPoint {
    BlockPoint {
        line: line_at(
            y,
            metrics.fmt.top,
            metrics.first_visible,
            metrics.line_height,
            metrics.line_count,
        ),
        x: x.clamp(metrics.fmt.left, metrics.fmt.right.max(metrics.fmt.left)),
    }
}

/// Starts a rectangle from `(x, y)` (if `extend`, moves the diagonal corner of the existing
/// rectangle there).
///
/// The mouse's entry point. The EDIT's caret is collapsed to the start of the clicked line.
unsafe fn begin_block(hwnd: HWND, block: &RefCell<BlockState>, x: i32, y: i32, extend: bool) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let point = block_point(&metrics, x, y);
        let caret = SendMessageW(
            hwnd,
            EM_LINEINDEX,
            Some(WPARAM(point.line as usize)),
            Some(LPARAM(0)),
        )
        .0;
        begin_block_at_point(hwnd, block, point, caret.max(0) as usize, extend);
    }
}

/// Starts a rectangle from `point` (if `extend`, moves the diagonal corner of the existing
/// rectangle there). The merge point of the mouse ([`begin_block`]) and the keyboard
/// ([`step_block`]).
///
/// `caret` is where the EDIT's own selection is collapsed to (a UTF-16 offset). While a rectangle
/// exists the EDIT's selection must be empty (the invariant in the module doc), but **the position
/// of the caret itself differs per entry point** — the mouse puts it at the line start, and the
/// keyboard leaves the caret that was made the anchor as it is.
unsafe fn begin_block_at_point(
    hwnd: HWND,
    block: &RefCell<BlockState>,
    point: BlockPoint,
    caret: usize,
    extend: bool,
) {
    unsafe {
        let existing = block.borrow().selection;
        let selection = match existing {
            Some(mut sel) if extend => {
                sel.extend_to(point);
                sel
            }
            _ => BlockSelection::new(point),
        };
        // Collapse the EDIT's own selection to just the caret (the invariant). `EM_SETSEL` is wired
        // to "discard the rectangle" in the subclass, so place the rectangle **after collapsing**.
        block.borrow_mut().selection = None;
        SendMessageW(
            hwnd,
            EM_SETSEL,
            Some(WPARAM(caret)),
            Some(LPARAM(caret as isize)),
        );
        block.borrow_mut().selection = Some(selection);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Takes the string of visual line `line` and its column boundaries (client coordinates) together.
unsafe fn line_boundaries(
    hwnd: HWND,
    metrics: &EditMetrics,
    line: i32,
) -> Option<(Vec<u16>, Vec<i32>)> {
    unsafe {
        let chars = line_text(hwnd, line);
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return None;
        }
        let old_font = SelectObject(hdc, HGDIOBJ(metrics.font.0));
        let boundaries = boundaries_on(hdc, metrics, &chars);
        SelectObject(hdc, old_font);
        ReleaseDC(Some(hwnd), hdc);
        Some((chars, boundaries))
    }
}

/// Maps the EDIT's caret to a rectangle point. `None` if there is no font.
///
/// The second return value is the caret offset (the start of `EM_GETSEL`; passed to
/// `begin_block_at_point` as the place to collapse to).
///
/// **The line is decided from the caret as displayed (`GetCaretPos`).** The body wraps
/// automatically, so at a wrap boundary the end of the previous visual line and the start of the
/// next visual line share the same offset. Passing that offset to `EM_LINEFROMCHAR` always
/// resolves to "the side that contains the character" (the start of the next line), but the EDIT
/// draws the caret at the end of the previous line (measured: pressing `End` on a wrapped line
/// gives `EM_GETSEL` = the start of the next line, `EM_LINEFROMCHAR` = the next line, and
/// `GetCaretPos` = the right edge of the previous line; the same even when pointing at the same
/// offset with `EM_SETSEL`). If a line different from what is displayed is made the anchor, the
/// target line of `Alt+Shift+↓` is off by one. The line is looked up from the caret's y, and the
/// column is decided by the offset difference from the start of that line (exactly on the
/// boundary, it becomes the end of the previous line = `chars.len()`).
///
/// `GetCaretPos` returns only the caret of the window that has focus, so when this EDIT does not
/// have focus (for instance the host itself has it), and when the coordinates read are not
/// consistent with the offset, it falls back to `EM_LINEFROMCHAR`.
unsafe fn caret_point(hwnd: HWND, metrics: &EditMetrics) -> Option<(BlockPoint, usize)> {
    unsafe {
        let mut start = 0u32;
        let mut end = 0u32;
        SendMessageW(
            hwnd,
            EM_GETSEL,
            Some(WPARAM(&mut start as *mut u32 as usize)),
            Some(LPARAM(&mut end as *mut u32 as isize)),
        );
        let caret = start.min(end) as usize;
        let last_line = (metrics.line_count - 1).max(0);
        let line_start_of = |line: i32| -> usize {
            SendMessageW(
                hwnd,
                EM_LINEINDEX,
                Some(WPARAM(line as usize)),
                Some(LPARAM(0)),
            )
            .0
            .max(0) as usize
        };

        // The line of the caret as displayed. If the offset is not within that line's range
        // (including the boundary at the end), do not trust it (the caret has not been placed yet,
        // or the one read belongs to another window).
        let mut pt = POINT::default();
        let visual_line = if GetFocus() == hwnd && GetCaretPos(&mut pt).is_ok() {
            let line = line_at(
                pt.y,
                metrics.fmt.top,
                metrics.first_visible,
                metrics.line_height,
                metrics.line_count,
            );
            let line_start = line_start_of(line);
            let len = line_text(hwnd, line).len();
            (line_start..=line_start + len)
                .contains(&caret)
                .then_some(line)
        } else {
            None
        };
        let line = visual_line.unwrap_or_else(|| {
            SendMessageW(hwnd, EM_LINEFROMCHAR, Some(WPARAM(caret)), Some(LPARAM(0)))
                .0
                .max(0) as i32
        });
        let line = line.clamp(0, last_line);
        let line_start = line_start_of(line);
        let (chars, boundaries) = line_boundaries(hwnd, metrics, line)?;
        let col = caret.saturating_sub(line_start).min(chars.len());
        Some((
            BlockPoint {
                line,
                x: boundaries[col],
            },
            caret,
        ))
    }
}

/// Moves the diagonal corner of the rectangle one step from the keyboard (#2050). If there is no
/// rectangle, it starts with the caret as the anchor.
///
/// Vertically (`Up` / `Down`) the line ±1 is clamped to the range of the body, and horizontally
/// (`Left` / `Right` / `Home` / `End`) [`step_x`] decides on the column boundaries of the active
/// line. If the line it moved to is outside the formatting rectangle, it follows with
/// `EM_LINESCROLL` until that line is entirely visible. **Scroll first, then place the corner**
/// (the same order as `drag_block_to`; the redraw rectangle of `extend_block_to_point` must be
/// computed with the dimensions after scrolling, otherwise it invalidates a strip shifted by the
/// amount scrolled).
unsafe fn step_block(hwnd: HWND, block: &RefCell<BlockState>, step: BlockStep) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        if block.borrow().selection.is_none() {
            let Some((point, caret)) = caret_point(hwnd, &metrics) else {
                return;
            };
            begin_block_at_point(hwnd, block, point, caret, false);
        }
        let Some(active) = block.borrow().selection.map(|s| s.active) else {
            return;
        };
        let last_line = (metrics.line_count - 1).max(0);
        let line = match step {
            BlockStep::Up => (active.line - 1).max(0),
            BlockStep::Down => (active.line + 1).min(last_line),
            _ => active.line.clamp(0, last_line),
        };
        let x = match step {
            BlockStep::Up | BlockStep::Down => active.x,
            _ => {
                let Some((chars, boundaries)) = line_boundaries(hwnd, &metrics, line) else {
                    return;
                };
                step_x(&boundaries, &chars, active.x, step, metrics.ave_char_width)
                    .clamp(metrics.fmt.left, metrics.fmt.right.max(metrics.fmt.left))
            }
        };
        // If moving to a line that is not visible, follow with scrolling.
        let scroll = if line < metrics.first_visible {
            line - metrics.first_visible
        } else if line > metrics.last_fully_visible() {
            line - metrics.last_fully_visible()
        } else {
            0
        };
        if scroll != 0 {
            SendMessageW(
                hwnd,
                EM_LINESCROLL,
                Some(WPARAM(0)),
                Some(LPARAM(scroll as isize)),
            );
        }
        extend_block_to_point(hwnd, block, BlockPoint { line, x });
    }
}

/// Moves the diagonal corner of the rectangle to `(x, y)`. Does nothing if there is no rectangle.
unsafe fn extend_block(hwnd: HWND, block: &RefCell<BlockState>, x: i32, y: i32) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let point = block_point(&metrics, x, y);
        extend_block_to_point(hwnd, block, point);
    }
}

/// Moves the diagonal corner of the rectangle to `point`. Does nothing if there is no rectangle.
/// The merge point of the mouse ([`extend_block`]) and the keyboard ([`step_block`]). The
/// dimensions are re-fetched (so that the redraw rectangle is computed with the `first_visible`
/// after the caller scrolled).
unsafe fn extend_block_to_point(hwnd: HWND, block: &RefCell<BlockState>, point: BlockPoint) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let mut state = block.borrow_mut();
        let Some(sel) = state.selection.as_mut() else {
            return;
        };
        if sel.active == point {
            return;
        }
        let before = *sel;
        sel.extend_to(point);
        let after = *sel;
        drop(state);
        // Redraw only the lines that the old and new rectangles cover. If x changes, that line is
        // fully repainted, but there is no reason to redraw beyond them (lines unrelated to the
        // rectangle).
        let (top0, bottom0) = before.rows();
        let (top1, bottom1) = after.rows();
        let dirty = RECT {
            left: metrics.fmt.left,
            top: metrics.line_top(top0.min(top1)),
            right: metrics.fmt.right,
            bottom: metrics.line_top(bottom0.max(bottom1) + 1),
        };
        let _ = InvalidateRect(Some(hwnd), Some(&dirty), false);
    }
}

/// Extends the rectangle at the cursor position during a drag, and if it is outside the formatting
/// rectangle, scrolls one line and continues with a timer.
unsafe fn drag_block_to(hwnd: HWND, block: &RefCell<BlockState>, x: i32, y: i32) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let outside = if y < metrics.fmt.top {
            Some(-1isize)
        } else if y >= metrics.fmt.bottom {
            Some(1)
        } else {
            None
        };
        if let Some(step) = outside {
            // Scrolling changes `first_visible`, so the place to extend to is decided with the
            // dimensions **after scrolling** (`extend_block` re-fetches them).
            SendMessageW(hwnd, EM_LINESCROLL, Some(WPARAM(0)), Some(LPARAM(step)));
            SetTimer(
                Some(hwnd),
                BLOCK_SCROLL_TIMER_ID,
                BLOCK_SCROLL_INTERVAL_MS,
                None,
            );
        } else {
            let _ = KillTimer(Some(hwnd), BLOCK_SCROLL_TIMER_ID);
        }
        // A y outside the formatting rectangle is clamped to the edge line (`line_at` clamps based
        // on `first_visible`).
        let y = y.clamp(
            metrics.fmt.top,
            (metrics.fmt.bottom - 1).max(metrics.fmt.top),
        );
        extend_block(hwnd, block, x, y);
    }
}

/// Ends the drag. A rectangle of width 0 is discarded.
unsafe fn end_drag(hwnd: HWND, block: &RefCell<BlockState>) {
    unsafe {
        let mut state = block.borrow_mut();
        if !state.dragging {
            return;
        }
        state.dragging = false;
        let empty = state.selection.is_some_and(|s| s.is_empty());
        if empty {
            state.selection = None;
        }
        drop(state);
        let _ = KillTimer(Some(hwnd), BLOCK_SCROLL_TIMER_ID);
        if empty {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// Discards the rectangle. Repaints only if there was one.
unsafe fn clear_block(hwnd: HWND, block: &RefCell<BlockState>) {
    unsafe {
        let (had, was_dragging) = {
            let mut state = block.borrow_mut();
            (
                state.selection.take().is_some(),
                std::mem::replace(&mut state.dragging, false),
            )
        };
        // **There is a route by which the rectangle is discarded in the middle of a drag** (the
        // body is replaced while the button is held — re-specifying the character encoding, or a
        // reload caused by file watching). If only the rectangle were discarded and the capture
        // and the auto-scroll timer were left, the pane would keep scrolling on its own until the
        // button is released. They are wound up together here. The `WM_CAPTURECHANGED` from
        // `ReleaseCapture` does nothing because `dragging` is already false.
        if was_dragging {
            let _ = KillTimer(Some(hwnd), BLOCK_SCROLL_TIMER_ID);
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
        }
        if had {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// Composes the EDIT's drawing and the rectangle's paint for the update rectangle `rc_paint` in a
/// memory DC, then transfers it to `hdc` in one go (the body of `WM_PAINT`; a flicker
/// countermeasure).
///
/// The EDIT is made to draw with `WM_PRINTCLIENT`. **Paint the background ourselves before passing
/// it** — with `WM_PRINTCLIENT` the EDIT paints only where text goes (even with `PRF_ERASEBKGND`,
/// the EDIT's background is painted inside its own `WM_PAINT`, not in `WM_ERASEBKGND`; measured on
/// a real EDIT), and the initial content of the memory DC (black) remains to the right of the line
/// end. The brush is taken from the parent's `WM_CTLCOLORSTATIC`, the same as the EDIT itself does
/// (that is what a read-only EDIT sends; see the module doc).
unsafe fn paint_buffered(hwnd: HWND, hdc: HDC, rc_paint: &RECT, selection: BlockSelection) {
    unsafe {
        // **The buffer is only the size of the update rectangle.** Allocating the whole client
        // area every time becomes tens of MiB per paint during a drag on a large high-DPI screen,
        // and the allocation tends to fail. If the origin is shifted to the top left of the update
        // rectangle, both the EDIT and the rectangle's paint can be drawn in client coordinates as
        // they are. If the buffer cannot be created, fall to direct drawing (it flickers but
        // nothing is missing. `BeginPaint` has already been called, so returning without drawing
        // anything would validate only the update region and the body would vanish).
        let width = rc_paint.right - rc_paint.left;
        let height = rc_paint.bottom - rc_paint.top;
        if width <= 0 || height <= 0 {
            return;
        }
        let memdc = CreateCompatibleDC(Some(hdc));
        let bitmap = if memdc.is_invalid() {
            HBITMAP::default()
        } else {
            CreateCompatibleBitmap(hdc, width, height)
        };
        if memdc.is_invalid() || bitmap.is_invalid() {
            if !memdc.is_invalid() {
                let _ = DeleteDC(memdc);
            }
            paint_direct(hwnd, hdc, selection, rc_paint);
            return;
        }
        let old = SelectObject(memdc, HGDIOBJ(bitmap.0));
        let _ = SetViewportOrgEx(memdc, -rc_paint.left, -rc_paint.top, None);
        paint_direct(hwnd, memdc, selection, rc_paint);
        let _ = BitBlt(
            hdc,
            rc_paint.left,
            rc_paint.top,
            width,
            height,
            Some(memdc),
            rc_paint.left,
            rc_paint.top,
            SRCCOPY,
        );
        SelectObject(memdc, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(memdc);
    }
}

/// Draws the range `rc` into `hdc` (background → the EDIT's body → the rectangle's paint). Used for
/// both the buffer and the screen.
unsafe fn paint_direct(hwnd: HWND, hdc: HDC, selection: BlockSelection, rc: &RECT) {
    unsafe {
        // Restrict the drawn range to the update rectangle (the EDIT tries to draw all lines, so
        // cut it with a clip).
        let _ = IntersectClipRect(hdc, rc.left, rc.top, rc.right, rc.bottom);
        erase_background(hwnd, hdc, rc);
        let _ = DefSubclassProc(
            hwnd,
            WM_PRINTCLIENT,
            WPARAM(hdc.0 as usize),
            LPARAM(PRF_CLIENT as isize),
        );
        paint_block(hwnd, hdc, selection);
    }
}

/// Paints `rc` with the EDIT's background color. The brush is the one the parent's
/// `WM_CTLCOLORSTATIC` returns (the system window color if there is no parent).
unsafe fn erase_background(hwnd: HWND, hdc: HDC, rc: &RECT) {
    unsafe {
        let brush = GetParent(hwnd)
            .ok()
            .map(|parent| {
                SendMessageW(
                    parent,
                    WM_CTLCOLORSTATIC,
                    Some(WPARAM(hdc.0 as usize)),
                    Some(LPARAM(hwnd.0 as isize)),
                )
                .0
            })
            .filter(|b| *b != 0)
            .map(|b| HBRUSH(b as *mut _))
            .unwrap_or_else(|| GetSysColorBrush(COLOR_WINDOW));
        FillRect(hdc, rc, brush);
    }
}

/// Repaints the rectangle in the visible range. `hdc` is already clipped to the update region.
///
/// It is painted with the same family of colors as the EDIT's own selection (`COLOR_HIGHLIGHT` /
/// `COLOR_HIGHLIGHTTEXT`). The reason it is system colors rather than theme tokens is to match how
/// it looks when a linear selection is made in the same window (the EDIT's selection is drawn with
/// system colors, without going through the theme).
unsafe fn paint_block(hwnd: HWND, hdc: HDC, selection: BlockSelection) {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return;
        };
        let (top, bottom) = selection.rows();
        let (x0, x1) = selection.x_range();
        let first = top.max(metrics.first_visible);
        let last = bottom.min(metrics.last_visible());
        if first > last {
            return;
        }
        let brush = CreateSolidBrush(COLORREF(GetSysColor(COLOR_HIGHLIGHT)));
        let old_font = SelectObject(hdc, HGDIOBJ(metrics.font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(GetSysColor(COLOR_HIGHLIGHTTEXT)));
        for line in first..=last {
            let chars = line_text(hwnd, line);
            let boundaries = boundaries_on(hdc, &metrics, &chars);
            let span = row_span(&boundaries, &chars, x0, x1);
            let y = metrics.line_top(line);
            let rc = RECT {
                left: span.fill.0,
                top: y,
                right: span.fill.1,
                bottom: y + metrics.line_height,
            };
            if rc.right <= rc.left {
                continue;
            }
            FillRect(hdc, &rc, brush);
            draw_highlighted_runs(hdc, &chars, &boundaries, span, &rc);
        }
        SelectObject(hdc, old_font);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

/// Redraws the characters of that column range in the inverted color on top of the painted
/// rectangle. Tabs are not drawn (the EDIT does not draw them either; passing one as a character
/// would show the font's substitute glyph), so they are placed per run separated by tabs.
unsafe fn draw_highlighted_runs(
    hdc: HDC,
    chars: &[u16],
    boundaries: &[i32],
    span: RowSpan,
    clip: &RECT,
) {
    const TAB: u16 = 0x0009;
    let (a, b) = span.cols;
    let mut i = a;
    while i < b.min(chars.len()) {
        if chars[i] == TAB {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.min(chars.len()) && chars[i] != TAB {
            i += 1;
        }
        let run = &chars[start..i];
        unsafe {
            let _ = ExtTextOutW(
                hdc,
                boundaries[start],
                clip.top,
                ETO_CLIPPED,
                Some(clip),
                PCWSTR(run.as_ptr()),
                run.len() as u32,
                None,
            );
        }
    }
}

/// Cuts out the contents of the rectangle per line and joins them with `\r\n`.
unsafe fn block_text(hwnd: HWND, selection: BlockSelection) -> String {
    unsafe {
        let Some(metrics) = edit_metrics(hwnd) else {
            return String::new();
        };
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return String::new();
        }
        let old_font = SelectObject(hdc, HGDIOBJ(metrics.font.0));
        let (top, bottom) = selection.rows();
        let (x0, x1) = selection.x_range();
        let mut rows: Vec<Vec<u16>> = Vec::with_capacity((bottom - top + 1).max(0) as usize);
        for line in top..=bottom.min(metrics.line_count - 1) {
            let chars = line_text(hwnd, line);
            let boundaries = boundaries_on(hdc, &metrics, &chars);
            let (a, b) = row_span(&boundaries, &chars, x0, x1).cols;
            rows.push(chars[a.min(chars.len())..b.min(chars.len())].to_vec());
        }
        SelectObject(hdc, old_font);
        ReleaseDC(Some(hwnd), hdc);
        let refs: Vec<&[u16]> = rows.iter().map(|r| r.as_slice()).collect();
        join_rows(&refs)
    }
}

/// Converts the body into a form that can be put into the EDIT.
///
/// It fixes two points, and for both, **left as it is the EDIT's contents would differ from the
/// body**.
///
/// 1. **Normalize line breaks to `\r\n`.** The EDIT treats only `\r\n` as a line break. Feeding it
///    a plain `\n` (LF only) does not break the line and lines up control-character glyphs, and a
///    file with only `\r` (old Mac) ends up the same.
/// 2. **Replace `U+0000` with `U+FFFD`.** The body is passed to `SetWindowTextW` as a
///    NUL-terminated string, so **if there is a NUL inside, nothing after it is loaded into the
///    EDIT**. This actually happens with NUL-padded logs and leftovers of decoding. The
///    replacement is 1 character → 1 character (both are 1 unit in UTF-16), so the offset
///    correspondence does not break.
///
/// This normalization is also **the foundation of aligning search positions**. The returned string
/// becomes the EDIT's contents as is, so search must always be done on this return value —
/// counting on the original body is off by one unit per `\n`, or after a NUL returns a match at "a
/// place that does not exist in the EDIT".
pub fn to_edit_text(body: &str) -> String {
    // The growth is at most "the number of line breaks", so starting from the plain length
    // almost never causes reallocation.
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                // Treat CRLF as a single line break (on seeing `\r`, eat the `\n` that follows).
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\r\n");
            }
            '\n' => out.push_str("\r\n"),
            '\0' => out.push('\u{FFFD}'),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lone_line_feeds_become_crlf() {
        assert_eq!(to_edit_text("a\nb"), "a\r\nb");
    }

    /// A body that is already CRLF is not converted twice (it would add blank lines if it became
    /// `\r\n\n`).
    #[test]
    fn existing_crlf_is_left_as_one_break() {
        assert_eq!(to_edit_text("a\r\nb"), "a\r\nb");
    }

    /// A body with only `\r` (from old Mac) is also treated as line breaks.
    #[test]
    fn lone_carriage_returns_become_crlf() {
        assert_eq!(to_edit_text("a\rb"), "a\r\nb");
    }

    /// Consecutive line breaks stay consecutive line breaks (blank lines do not collapse).
    #[test]
    fn consecutive_breaks_are_preserved() {
        assert_eq!(to_edit_text("a\n\nb"), "a\r\n\r\nb");
        assert_eq!(to_edit_text("a\r\n\r\nb"), "a\r\n\r\nb");
    }

    /// The number of lines does not change even when they are mixed.
    #[test]
    fn mixed_endings_yield_the_same_number_of_lines() {
        let out = to_edit_text("a\rb\nc\r\nd");
        assert_eq!(out, "a\r\nb\r\nc\r\nd");
        assert_eq!(out.matches("\r\n").count(), 3);
    }

    #[test]
    fn text_without_breaks_is_unchanged() {
        assert_eq!(to_edit_text("abc"), "abc");
        assert_eq!(to_edit_text(""), "");
    }

    /// A trailing line break is not dropped either.
    #[test]
    fn a_trailing_break_survives() {
        assert_eq!(to_edit_text("a\n"), "a\r\n");
    }

    /// **A NUL is replaced.** If passed through, `SetWindowTextW` cuts at that point, and search
    /// returns matches in the area not loaded into the EDIT (the selection lands in a different
    /// place / lands nowhere).
    #[test]
    fn an_embedded_nul_is_replaced_so_the_rest_still_loads() {
        let out = to_edit_text("a\0b");
        assert_eq!(out, "a\u{FFFD}b");
        assert!(
            !out.contains('\0'),
            "if a NUL remains the body is cut off midway"
        );
    }

    /// The replacement is 1 character → 1 character, and the UTF-16 length does not change either
    /// (the search offsets do not break).
    #[test]
    fn the_nul_replacement_keeps_the_utf16_length() {
        let src = "ab\0cd";
        let out = to_edit_text(src);
        assert_eq!(
            out.encode_utf16().count(),
            src.encode_utf16().count(),
            "if the length changes the offset correspondence breaks"
        );
    }

    // --- Rectangular selection (#2003). A real EDIT is stood up under a message-only parent and
    // measured ---

    use windows::Win32::UI::Controls::EM_POSFROMCHAR;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, HWND_MESSAGE};

    /// An EDIT with a monospaced font applied and the body loaded at a width where no wrapping
    /// occurs.
    struct Fixture {
        parent: HWND,
        body: Option<TextBody>,
        font: HFONT,
    }

    impl Fixture {
        fn with(text: &str) -> Self {
            let parent = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    w!(""),
                    WINDOW_STYLE::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
            }
            .expect("message-only parent window");
            let body = TextBody::create(parent, 1).expect("body EDIT");
            let font = super::super::create_mono_font(96).expect("monospaced font");
            body.set_font(Some(font));
            body.set_bounds(&RECT {
                left: 0,
                top: 0,
                right: 600,
                bottom: 300,
            });
            body.set_text(&to_edit_text(text));
            Self {
                parent,
                body: Some(body),
                font,
            }
        }

        fn body(&self) -> &TextBody {
            self.body.as_ref().unwrap()
        }

        /// The x of `EM_POSFROMCHAR` (the position the EDIT itself placed).
        fn pos_x(&self, index: usize) -> i32 {
            let pos = unsafe {
                SendMessageW(
                    self.body().hwnd(),
                    EM_POSFROMCHAR,
                    Some(WPARAM(index)),
                    Some(LPARAM(0)),
                )
            }
            .0;
            (pos & 0xFFFF) as u16 as i16 as i32
        }

        fn line_index(&self, line: i32) -> usize {
            unsafe {
                SendMessageW(
                    self.body().hwnd(),
                    EM_LINEINDEX,
                    Some(WPARAM(line as usize)),
                    Some(LPARAM(0)),
                )
            }
            .0 as usize
        }

        /// A little right of the boundary of column `col` on line `line` (an x whose nearest
        /// boundary is `col`), and the y of the middle of the line.
        fn point(&self, line: i32, col: usize) -> (i32, i32) {
            let metrics = unsafe { edit_metrics(self.body().hwnd()) }.expect("dimensions");
            let x = self.pos_x(self.line_index(line) + col) + 1;
            let y = metrics.line_top(line) + metrics.line_height / 2;
            (x, y)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            // Drop `TextBody` before the EDIT (the child) to remove the subclass.
            self.body.take();
            unsafe {
                let _ = DestroyWindow(self.parent);
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
        }
    }

    /// **The column boundaries we measured ourselves agree with the EDIT's own character
    /// positions.** On a line that contains a tab (which GDI does not expand) and full-width
    /// characters (double width), every column is matched against `EM_POSFROMCHAR`. If this
    /// drifts, the edges of the overlay land in the middle of a glyph, and the copied columns
    /// also disagree with what is seen.
    #[test]
    fn boundaries_agree_with_the_edit_for_tabs_and_wide_chars() {
        let fx = Fixture::with("ab\tc日本語\tx");
        let hwnd = fx.body().hwnd();
        let metrics = unsafe { edit_metrics(hwnd) }.expect("dimensions");
        let chars = unsafe { line_text(hwnd, 0) };
        assert_eq!(String::from_utf16_lossy(&chars), "ab\tc日本語\tx");
        let hdc = unsafe { GetDC(Some(hwnd)) };
        let old = unsafe { SelectObject(hdc, HGDIOBJ(metrics.font.0)) };
        let boundaries = unsafe { boundaries_on(hdc, &metrics, &chars) };
        unsafe {
            SelectObject(hdc, old);
            ReleaseDC(Some(hwnd), hdc);
        }
        assert_eq!(boundaries.len(), chars.len() + 1);
        for (i, &b) in boundaries.iter().enumerate().take(chars.len()) {
            assert_eq!(
                b,
                fx.pos_x(i),
                "the x of column {i} disagrees with the EDIT: {boundaries:?}"
            );
        }
        assert!(
            boundaries[3] > boundaries[2] + metrics.tab_width / 2,
            "the tab is not expanded: {boundaries:?}"
        );
    }

    /// **The rectangle cuts out the same column range from every line and joins them with
    /// `\r\n`.** It is drawn from line 0 column 2 to line 2 column 5 through the same route as the
    /// mouse (`begin_block_at` / `extend_block_to`).
    #[test]
    fn block_text_takes_the_same_columns_from_every_visual_line() {
        let fx = Fixture::with("0123456789\nabcdefghij\nKLMNOPQRST");
        let body = fx.body();
        assert!(!body.has_block_selection());
        assert_eq!(body.block_text(), None);

        let (x0, y0) = fx.point(0, 2);
        let (x1, y1) = fx.point(2, 5);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x1, y1);

        assert!(body.has_block_selection());
        assert_eq!(body.block_text().as_deref(), Some("234\r\ncde\r\nMNO"));
        // The invariant: while a rectangle exists, the EDIT's own selection is empty (just the
        // caret).
        assert!(!body.has_linear_selection());

        // The same rectangle in the reverse direction (from the bottom right to the top left).
        body.begin_block_at(x1, y1);
        body.extend_block_to(x0, y0);
        assert_eq!(body.block_text().as_deref(), Some("234\r\ncde\r\nMNO"));
    }

    /// When the rectangle covers a line shorter than its columns, that row is empty (or as far as
    /// it reaches), and the number of rows is kept.
    #[test]
    fn short_lines_inside_the_block_yield_empty_or_partial_rows() {
        let fx = Fixture::with("0123456789\nab\n\nKLMNOPQRST");
        let body = fx.body();
        let (x0, y0) = fx.point(0, 4);
        let (x1, y1) = fx.point(3, 7);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x1, y1);
        assert_eq!(body.block_text().as_deref(), Some("456\r\n\r\n\r\nOPQ"));
    }

    /// **Every operation that changes the EDIT's state discards the rectangle.** This demonstrates
    /// that it is discarded in one place in the subclass (`WM_SETTEXT` / `WM_SETFONT` / `WM_SIZE` /
    /// `EM_SETSEL`), not per caller.
    #[test]
    fn the_block_is_dropped_when_the_text_or_layout_changes() {
        let fx = Fixture::with("0123456789\nabcdefghij\nKLMNOPQRST");
        let body = fx.body();
        let make = || {
            let (x0, y0) = fx.point(0, 2);
            let (x1, y1) = fx.point(2, 5);
            body.begin_block_at(x0, y0);
            body.extend_block_to(x1, y1);
            assert!(
                body.has_block_selection(),
                "precondition: a rectangle is up"
            );
        };

        make();
        body.set_text(&to_edit_text("0123456789\nabcdefghij\nKLMNOPQRST"));
        assert!(!body.has_block_selection(), "set_text (WM_SETTEXT)");

        make();
        body.set_font(Some(fx.font));
        assert!(!body.has_block_selection(), "set_font (WM_SETFONT)");

        make();
        body.set_bounds(&RECT {
            left: 0,
            top: 0,
            right: 500,
            bottom: 300,
        });
        assert!(!body.has_block_selection(), "set_bounds (WM_SIZE)");

        make();
        body.select(1, 3);
        assert!(
            !body.has_block_selection(),
            "select (EM_SETSEL, search jump)"
        );
        assert!(body.has_linear_selection());

        make();
        body.select_all();
        assert!(!body.has_block_selection(), "select_all (EM_SETSEL)");

        make();
        body.clear_block_selection();
        assert!(!body.has_block_selection(), "clear_block_selection");
        assert_eq!(body.block_text(), None);
    }

    // --- Extension from the keyboard (#2050) ---

    /// **A rectangle can be built from the keyboard alone, with the caret as the anchor.** Put the
    /// caret at line 1 column 2, and `Down`×2 and `Right`×3 give "columns 2 to 5 of each line". The
    /// EDIT's linear selection stays empty (the invariant), and the caret does not move from the
    /// anchor position (unlike the mouse's collapse to the line start).
    #[test]
    fn a_block_can_be_built_from_the_keyboard_alone() {
        let fx = Fixture::with("0123456789\nabcdefghij\nKLMNOPQRST\nuvwxyz");
        let body = fx.body();
        let caret = fx.line_index(1) + 2;
        body.select(caret as u32, caret as u32);
        assert!(!body.has_block_selection());

        body.extend_block_by(BlockStep::Down);
        // A rectangle of width 0 is not yet a "selection" (so that `Ctrl+C` does not put an empty
        // string on the clipboard).
        assert!(!body.has_block_selection(), "Down alone gives width 0");
        body.extend_block_by(BlockStep::Down);
        for _ in 0..3 {
            body.extend_block_by(BlockStep::Right);
        }
        assert!(body.has_block_selection());
        assert_eq!(body.block_text().as_deref(), Some("cde\r\nMNO\r\nwxy"));
        assert!(
            !body.has_linear_selection(),
            "invariant: the EDIT's selection is empty"
        );
        assert_eq!(
            body.selection(),
            (caret as u32, caret as u32),
            "the caret stays at the anchor position"
        );

        // The anchor is fixed and only active moves: Up goes back to 2 lines, and Left shrinks by
        // 1 column.
        body.extend_block_by(BlockStep::Up);
        body.extend_block_by(BlockStep::Left);
        assert_eq!(body.block_text().as_deref(), Some("cd\r\nMN"));

        // It stops at the top and bottom ends (it never goes above line 0 or below the last line).
        for _ in 0..10 {
            body.extend_block_by(BlockStep::Up);
        }
        assert_eq!(body.block_text().as_deref(), Some("23\r\ncd"));
        for _ in 0..10 {
            body.extend_block_by(BlockStep::Down);
        }
        assert_eq!(body.block_text().as_deref(), Some("cd\r\nMN\r\nwx"));
    }

    /// `Home` / `End` go to the start / end of the active line. The line end is that of the active
    /// line, and is not matched to the anchor's line even if that line is longer.
    #[test]
    fn home_and_end_stretch_the_active_edge_to_the_line_bounds() {
        let fx = Fixture::with("0123456789\nabcde");
        let body = fx.body();
        let caret = fx.line_index(0) + 3;
        body.select(caret as u32, caret as u32);
        body.extend_block_by(BlockStep::Down);
        body.extend_block_by(BlockStep::LineEnd);
        assert_eq!(body.block_text().as_deref(), Some("34\r\nde"));
        body.extend_block_by(BlockStep::LineStart);
        assert_eq!(body.block_text().as_deref(), Some("012\r\nabc"));
    }

    /// **Even after going down to a short line (an empty line), it can be extended to the right.**
    /// If it stopped at the line end, a rectangle spanning an empty line could not be widened. The
    /// font is monospaced, so one step of the average character width matches one column of the
    /// neighboring line.
    #[test]
    fn stepping_past_a_short_line_keeps_the_rectangle_width() {
        let fx = Fixture::with("0123456789\n\nKLMNOPQRST");
        let body = fx.body();
        let caret = fx.line_index(0) + 2;
        body.select(caret as u32, caret as u32);
        body.extend_block_by(BlockStep::Down);
        body.extend_block_by(BlockStep::Down);
        for _ in 0..3 {
            body.extend_block_by(BlockStep::Right);
        }
        assert_eq!(body.block_text().as_deref(), Some("234\r\n\r\nMNO"));

        // It also widens one step at a time when the empty line is active (it does not stop at the
        // line end).
        body.extend_block_by(BlockStep::Up);
        body.extend_block_by(BlockStep::Right);
        assert_eq!(body.block_text().as_deref(), Some("2345\r\n"));
        body.extend_block_by(BlockStep::Down);
        assert_eq!(body.block_text().as_deref(), Some("2345\r\n\r\nMNOP"));
    }

    /// **A caret on a wrap boundary makes the displayed line (the end of the previous visual line)
    /// the anchor.**
    ///
    /// Pressing `End` on a wrapped line makes `EM_GETSEL` the same offset as the start of the next
    /// visual line, and `EM_LINEFROMCHAR` returns "the side that contains the character" = the
    /// next line (pinned down as a precondition). The caret the EDIT draws is at the right edge of
    /// the previous line, so pressing `Alt+Shift+↓` from there must start the rectangle from the
    /// end of the previous line. A caret exists only in a visible window that has focus, so only
    /// this fixture uses an off-screen visible popup as the parent.
    #[test]
    fn a_caret_on_a_wrap_boundary_anchors_the_visible_line() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus, VK_END};
        use windows::Win32::UI::WindowsAndMessaging::{WM_KEYDOWN, WS_POPUP, WS_VISIBLE};

        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP | WS_VISIBLE,
                -32000,
                -32000,
                200,
                400,
                None,
                None,
                None,
                None,
            )
        }
        .expect("off-screen visible popup");
        let mut fx = Fixture {
            parent,
            body: Some(TextBody::create(parent, 1).expect("body EDIT")),
            font: super::super::create_mono_font(96).expect("monospaced font"),
        };
        let body = fx.body.as_ref().unwrap();
        body.set_font(Some(fx.font));
        // At a width of 90px (the formatting rectangle is about 58px), "0123456789abcdefghij" wraps
        // into 3 visual lines.
        body.set_bounds(&RECT {
            left: 0,
            top: 0,
            right: 90,
            bottom: 300,
        });
        body.set_visible(true);
        body.set_text(&to_edit_text("0123456789abcdefghij"));
        let hwnd = body.hwnd();
        let line0 = unsafe { line_text(hwnd, 0) };
        let line1 = unsafe { line_text(hwnd, 1) };
        let n0 = line0.len();
        assert!(
            fx.line_index(1) == n0 && !line1.is_empty() && n0 >= 2,
            "precondition: it wraps (line0={:?} line1={:?})",
            String::from_utf16_lossy(&line0),
            String::from_utf16_lossy(&line1)
        );

        unsafe {
            let _ = SetFocus(Some(hwnd));
            assert_eq!(GetFocus(), hwnd, "precondition: the EDIT has focus");
            // While handling `WM_KEYDOWN` the EDIT reads `GetKeyState(VK_CONTROL)`, and if it is
            // set, treats `End` as `Ctrl+End` (the end of the body). Release a Ctrl inherited
            // from the desktop's key state (#2688).
            crate::presentation::key_state_test_support::release_modifier_keys();
            body.select(0, 0);
            // Go to the wrap boundary with `End` (the EDIT handles it itself in `WM_KEYDOWN`).
            SendMessageW(
                hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_END.0 as usize)),
                Some(LPARAM(0)),
            );
            let line_from_char =
                SendMessageW(hwnd, EM_LINEFROMCHAR, Some(WPARAM(n0)), Some(LPARAM(0))).0;
            assert_eq!(
                body.selection(),
                (n0 as u32, n0 as u32),
                "precondition: the boundary offset"
            );
            assert_eq!(
                line_from_char, 1,
                "precondition: EM_LINEFROMCHAR resolves the boundary to the next line"
            );
        }

        body.extend_block_by(BlockStep::Down);
        body.extend_block_by(BlockStep::Left);
        body.extend_block_by(BlockStep::Left);
        let expect = format!(
            "{}\r\n{}",
            String::from_utf16_lossy(&line0[n0 - 2..]),
            String::from_utf16_lossy(&line1[n0 - 2..])
        );
        assert_eq!(
            body.block_text(),
            Some(expect),
            "the anchor is not the displayed line (the end of line 0)"
        );

        // When there is no focus (no caret), it falls to `EM_LINEFROMCHAR`, and the start of the
        // next line becomes the anchor (this disagrees with the display, but an EDIT without focus
        // has no displayed caret to begin with).
        body.clear_block_selection();
        unsafe {
            let _ = SetFocus(Some(parent));
        }
        body.select(n0 as u32, n0 as u32);
        body.extend_block_by(BlockStep::Down);
        body.extend_block_by(BlockStep::Right);
        body.extend_block_by(BlockStep::Right);
        let line2 = unsafe { line_text(hwnd, 2) };
        let expect = format!(
            "{}\r\n{}",
            String::from_utf16_lossy(&line1[..2]),
            String::from_utf16_lossy(&line2[..2.min(line2.len())])
        );
        assert_eq!(
            body.block_text(),
            Some(expect),
            "the fallback is the start of the next line"
        );

        fx.body.take();
    }

    /// **Extending to a line that is not visible follows with scrolling.** With a 60-line body that
    /// does not fit in a 300px window, repeating `Down` advances `EM_GETFIRSTVISIBLELINE`, and the
    /// active line becomes entirely visible. Coming back is the same (going back to the top with
    /// `Up` returns it to 0).
    #[test]
    fn stepping_outside_the_viewport_scrolls_the_edit() {
        let text: Vec<String> = (0..60).map(|i| format!("line{i:02}")).collect();
        let fx = Fixture::with(&text.join("\n"));
        let body = fx.body();
        let hwnd = body.hwnd();
        let first_visible = || unsafe {
            SendMessageW(
                hwnd,
                EM_GETFIRSTVISIBLELINE,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
            .0 as i32
        };
        assert_eq!(first_visible(), 0);
        let metrics = unsafe { edit_metrics(hwnd) }.expect("dimensions");
        let rows = (metrics.fmt.bottom - metrics.fmt.top) / metrics.line_height;
        assert!(rows < 60, "the body fits in the window (rows={rows})");

        body.select(0, 0);
        body.extend_block_by(BlockStep::Right);
        for _ in 0..40 {
            body.extend_block_by(BlockStep::Down);
        }
        let after = unsafe { edit_metrics(hwnd) }.expect("dimensions");
        assert!(first_visible() > 0, "it did not follow with scrolling");
        assert!(
            after.last_fully_visible() >= 40 && after.first_visible <= 40,
            "line 40 is not entirely visible: first={} last_full={}",
            after.first_visible,
            after.last_fully_visible()
        );
        assert_eq!(
            body.block_text().map(|t| t.lines().count()),
            Some(41),
            "the rectangle is 41 lines"
        );

        for _ in 0..40 {
            body.extend_block_by(BlockStep::Up);
        }
        assert_eq!(first_visible(), 0, "going back to the top returns it to 0");
        assert_eq!(body.block_text().as_deref(), Some("l"));
    }

    /// A rectangle of width 0 (just an Alt+click without moving) is discarded when the drag ends.
    #[test]
    fn a_click_without_a_drag_leaves_no_block() {
        let fx = Fixture::with("0123456789\nabcdefghij");
        let body = fx.body();
        let (x0, y0) = fx.point(0, 2);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x0, y0 + 1);
        // Go through the drag-end route (`WM_CAPTURECHANGED`).
        body.block.borrow_mut().dragging = true;
        unsafe { end_drag(body.hwnd(), &body.block) };
        assert!(!body.has_block_selection());
    }

    /// **With the one-pass double-buffered draw, the EDIT's body and the rectangle's paint land in
    /// the same picture.** Apply `paint_buffered` to a memory DC, and check with pixels that inside
    /// the rectangle the place with no text (the rest of a short line) is `COLOR_HIGHLIGHT` and
    /// outside the rectangle is the background color. If `WM_PRINTCLIENT` did not work on the
    /// EDIT, the background would stay undefined (mostly black), and the pixels outside the
    /// rectangle would not be the background color.
    #[test]
    fn buffered_paint_renders_the_edit_and_the_block_in_one_pass() {
        use windows::Win32::Graphics::Gdi::GetPixel;

        let fx = Fixture::with("0123456789\nab\nKLMNOPQRST");
        let body = fx.body();
        let hwnd = body.hwnd();
        let (x0, y0) = fx.point(0, 2);
        let (x1, y1) = fx.point(2, 5);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x1, y1);
        let selection = body.block.borrow().selection.expect("rectangle");
        let metrics = unsafe { edit_metrics(hwnd) }.expect("dimensions");

        let client = RECT {
            left: 0,
            top: 0,
            right: 600,
            bottom: 300,
        };
        let (highlight, inside, outside, corner) = unsafe {
            let screen = GetDC(Some(hwnd));
            let memdc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, 600, 300);
            let old = SelectObject(memdc, HGDIOBJ(bitmap.0));
            // Fill the destination with a sentinel color so that places that were not drawn can be
            // told apart.
            let sentinel = CreateSolidBrush(COLORREF(0x00FF00FF));
            let _ = FillRect(memdc, &client, sentinel);
            let _ = DeleteObject(HGDIOBJ(sentinel.0));
            paint_buffered(hwnd, memdc, &client, selection);
            // The position of columns 3 to 4 of line 1 ("ab") is inside the rectangle but has no
            // text.
            let y_row1 = metrics.line_top(1) + metrics.line_height / 2;
            let x_in = (fx.pos_x(fx.line_index(0) + 3) + fx.pos_x(fx.line_index(0) + 4)) / 2;
            let x_out = fx.pos_x(fx.line_index(0) + 8);
            let inside = GetPixel(memdc, x_in, y_row1).0;
            let outside = GetPixel(memdc, x_out, y_row1).0;
            // Another point outside the rectangle that does not touch the body either (right of the
            // end of line 0). The control for the background color.
            let corner = GetPixel(
                memdc,
                fx.pos_x(fx.line_index(0) + 10) + 40,
                metrics.line_top(0) + metrics.line_height / 2,
            )
            .0;
            SelectObject(memdc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(memdc);
            ReleaseDC(Some(hwnd), screen);
            (GetSysColor(COLOR_HIGHLIGHT), inside, outside, corner)
        };
        assert_eq!(
            inside, highlight,
            "inside the rectangle (where there is no text) is the selection color"
        );
        assert_ne!(
            outside, highlight,
            "outside the rectangle is not the selection color"
        );
        assert_ne!(
            outside, 0x00FF00FF,
            "outside the rectangle was not drawn (still the sentinel color)"
        );
        assert_eq!(
            outside, corner,
            "outside the rectangle is the EDIT's background color (the same color as the point \
             right of the line end); if it differs, the background was not painted"
        );
    }

    /// **A rectangle that was only Alt+clicked (width 0) is not shown to the outside as a
    /// "selection".** If it were, a `Ctrl+C` arriving in the instant before the mouse first moves
    /// would overwrite the clipboard with an empty string.
    #[test]
    fn a_zero_width_block_is_not_reported_as_a_selection() {
        let fx = Fixture::with("0123456789\nabcdefghij");
        let body = fx.body();
        let (x0, y0) = fx.point(0, 2);
        body.begin_block_at(x0, y0);
        assert!(
            body.block.borrow().selection.is_some(),
            "precondition: a rectangle is up internally"
        );
        assert!(!body.has_block_selection());
        assert_eq!(body.block_text(), None);
        // Once it gets width it becomes a selection.
        let (x1, y1) = fx.point(1, 5);
        body.extend_block_to(x1, y1);
        assert!(body.has_block_selection());
    }

    /// **If the rectangle is discarded in the middle of a drag, the drag ends too.** Replacing the
    /// body (`set_text`) discards the rectangle in the subclass's `WM_SETTEXT`, but if `dragging`
    /// were left there, the auto-scroll timer and the capture would survive, and the pane would
    /// keep scrolling on its own until the button is released.
    #[test]
    fn dropping_the_block_mid_drag_also_ends_the_drag() {
        let fx = Fixture::with("0123456789\nabcdefghij\nKLMNOPQRST");
        let body = fx.body();
        let (x0, y0) = fx.point(0, 2);
        let (x1, y1) = fx.point(2, 5);
        body.begin_block_at(x0, y0);
        body.extend_block_to(x1, y1);
        body.block.borrow_mut().dragging = true;

        body.set_text(&to_edit_text("0123456789\nabcdefghij\nKLMNOPQRST"));

        assert!(!body.has_block_selection());
        assert!(
            !body.block.borrow().dragging,
            "the drag state was not wound up together with the rectangle"
        );
    }

    /// **Even on a line with an emoji (a surrogate pair), the boundaries agree with the EDIT, and
    /// the rectangle does not cut across the pair.** The middle of the pair (boundary 2) is not a
    /// candidate, and even if the rectangle is drawn into the middle of the pair, `block_text`
    /// returns the emoji whole (with only one half it would be U+FFFD).
    #[test]
    fn a_surrogate_pair_is_copied_whole() {
        let fx = Fixture::with("a😀b");
        let body = fx.body();
        let hwnd = body.hwnd();
        let metrics = unsafe { edit_metrics(hwnd) }.expect("dimensions");
        let chars = unsafe { line_text(hwnd, 0) };
        assert_eq!(chars.len(), 4, "a + surrogate pair + b");
        let hdc = unsafe { GetDC(Some(hwnd)) };
        let old = unsafe { SelectObject(hdc, HGDIOBJ(metrics.font.0)) };
        let boundaries = unsafe { boundaries_on(hdc, &metrics, &chars) };
        unsafe {
            SelectObject(hdc, old);
            ReleaseDC(Some(hwnd), hdc);
        }
        // The valid boundaries (0, 1, 3) agree with the EDIT's character positions.
        for i in [0usize, 1, 3] {
            assert_eq!(boundaries[i], fx.pos_x(i), "column {i}: {boundaries:?}");
        }
        assert!(
            boundaries[3] > boundaries[1],
            "the emoji has no width: {boundaries:?}"
        );

        // Even when drawn into the middle of the emoji (1/4 and 3/4 from the left edge), the
        // cut-out does not cross the pair.
        let quarter = (boundaries[3] - boundaries[1]) / 4;
        let y = metrics.line_top(0) + metrics.line_height / 2;
        body.begin_block_at(boundaries[1] + quarter, y);
        body.extend_block_to(boundaries[3] - quarter, y);
        let text = body.block_text().expect("rectangle");
        assert!(!text.contains('\u{FFFD}'), "the pair was split: {text:?}");
        assert_eq!(text, "😀");
    }
}
