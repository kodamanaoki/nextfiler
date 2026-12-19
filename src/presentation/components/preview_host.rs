//! Preview drawing host (#795 Phase B).
//!
//! A self-contained component whose only job is to "draw the resolved preview content
//! (image / text / meta) into a host child window". The content itself (WIC decoding and so on)
//! is produced asynchronously by [`crate::application::preview`] /
//! [`crate::infrastructure::preview_resolver`]; the UI thread hands the resolved
//! [`PreviewContent`] to this host through [`PreviewHost::set_content`].
//!
//! It is the foundation that the side pane (#796) embeds. It receives the placement rectangle
//! ([`PreviewHost::set_bounds`]) and show / hide ([`PreviewHost::set_visible`]) from the caller and
//! draws in its own child window (`WM_PAINT`) — the same owned-window approach as
//! `toast_notification`.
//!
//! # Aspects as a container that receives input (#1362)
//!
//! Up to #1361 this host was a display-only window that had nothing but `WM_PAINT`. To carry
//! in-text search, copying a text selection and image zoom in #1362, the following three were
//! added.
//!
//! - **The body sits in a read-only EDIT child** ([`text_body`]). Selection, `Ctrl+C` and
//!   scrolling use the Win32 implementation as it is, and there is no line layout of our own.
//!   The rectangular (block) selection (#2003) is added by `text_body` through a subclass; this
//!   host only wires it up with the private messages ([`NFPV_CLEAR_BLOCK`] /
//!   [`NFPV_BLOCK_STEP`]) and [`PreviewHost::copy_text_selection`]. Copying a rectangle, whether by
//!   `Ctrl+C` or by right-click, merges into the single command `IDM_PREVIEW_COPY_TEXT` (so that
//!   the failure toast is shown in one place; the host has no `WindowState`, so it cannot show
//!   it from here).
//! - **The find bar** ([`find_bar`]) appears at the bottom edge of the pane. The matching itself
//!   is a pure function in [`search`].
//! - **The image zoom and pan** ([`image_view`]) are held as host state, and `WM_PAINT` derives the
//!   destination rectangle from it every time.
//!
//! Key dispatch is done on the `KeyEventFilter` side (`ActiveControl::Preview` /
//! `PreviewFind`) and reaches this host as private messages such as [`NFPV_OPEN_FIND`]. The host
//! has no `WindowState`, so the search is completed entirely within the body and this window.

use crate::application::preview::PreviewBitmap;
use crate::domain::config::SidePaneTab;
use crate::presentation::theme::ColorTokens;
use crate::presentation::theme::typography::TextStyle;
use crate::presentation::wheel::{
    notch_distance, scaled_notch_distance, wheel_lines, wheel_pixels,
};
use std::sync::Once;

mod accessible;
pub mod block_selection;
pub mod find_bar;
pub mod handler_session;
pub mod image_view;
pub mod info_view;
pub mod orientation;
pub mod search;
pub mod text_body;

use find_bar::{FindBar, FindStatus};
use image_view::ImageView;
pub use info_view::{InfoRow, InfoTag, InfoTagSection, InfoView};
use orientation::Orientation;
use text_body::TextBody;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DIB_RGB_COLORS, DIBSECTION, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_PATH_ELLIPSIS,
    DT_RIGHT, DT_SINGLELINE, DT_TOP, DT_VCENTER, DeleteDC, DeleteObject, EndPaint, FF_MODERN,
    FIXED_PITCH, FW_NORMAL, FillRect, FrameRect, GetObjectW, HALFTONE, HBITMAP, HBRUSH, HDC, HFONT,
    HGDIOBJ, IntersectClipRect, InvalidateRect, OUT_TT_PRECIS, PAINTSTRUCT, RGBQUAD, RestoreDC,
    SRCCOPY, SaveDC, SelectObject, SetBkColor, SetBkMode, SetStretchBltMode, SetTextColor,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemServices::MK_CONTROL;
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, ReleaseCapture, SetCapture, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, EVENT_OBJECT_NAMECHANGE, OBJID_CLIENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, EN_CHANGE, GA_ROOT,
    GA_ROOTOWNER, GWLP_USERDATA, GetAncestor, GetClientRect, GetParent, GetWindowLongPtrW,
    IDC_ARROW, KillTimer, LoadCursorW, MSG, MoveWindow, PostMessageW, RegisterClassW, SW_HIDE,
    SW_SHOW, SendMessageW, SetTimer, SetWindowLongPtrW, ShowWindow, WHEEL_DELTA, WM_CAPTURECHANGED,
    WM_COMMAND, WM_CONTEXTMENU, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY, WM_GETOBJECT,
    WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_NCHITTEST, WM_PAINT, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE, WM_TIMER, WNDCLASSW,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WindowFromPoint,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SB_BOTTOM, SB_CTL, SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION,
    SB_THUMBTRACK, SB_TOP, SBS_VERT, SCROLLINFO, SIF_PAGE, SIF_POS, SIF_RANGE, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_VSCROLL,
};
use windows::core::{PCWSTR, w};

/// Opens the in-text find bar (`/`). Sent by the `PreviewKeyHandler` of `KeyEventFilter`.
pub const NFPV_OPEN_FIND: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x120;
/// Closes the find bar and returns the focus to the body (`Esc`).
pub const NFPV_CLOSE_FIND: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x121;
/// Goes to the next candidate (`Enter`).
pub const NFPV_FIND_NEXT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x122;
/// Goes to the previous candidate (`Shift+Enter`).
pub const NFPV_FIND_PREV: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x123;
/// The word changed, so match again. The host that received `EN_CHANGE` **posts it to itself**
/// (to cut re-entry; handling it directly would overlap with the `&mut HostState` of
/// `set_content`).
const NFPV_FIND_REQUERY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x124;
/// Selects the whole body (`Ctrl+A`). **A read-only EDIT does not implement `Ctrl+A`**, so it is
/// sent explicitly from `PreviewKeyHandler` instead of being left to the default handling.
pub const NFPV_SELECT_ALL: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x125;
/// Changes the orientation / zoom of the image (#1488). Carries an [`ImageOp`] in `wparam`.
///
/// The key lane (`PreviewKeyHandler`) holds only the `HWND` of the host, so it sends this, and
/// the command lane calls [`PreviewHost::apply_image_op`] directly. **Both end up in the single
/// function [`apply_image_op`]** (the merge point is kept at this one place).
pub const NFPV_IMAGE_OP: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x126;
/// Discards the rectangular selection (#2003) (`Esc`, only when the bar is closed / absent).
///
/// There is no private message for **copying** the rectangle. In the key lane, `Ctrl+C` is
/// turned into a `WM_COMMAND` of `IDM_PREVIEW_COPY_TEXT` and sent to the main window, and it
/// lands in the same `PreviewController::copy_text` as the right-click — the toast that tells
/// the user about a failure can be shown only there (the host has no `WindowState`).
pub const NFPV_CLEAR_BLOCK: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x127;
/// Moves the diagonal corner of the rectangular selection one step from the keyboard (#2050,
/// `Alt+Shift+Arrow/Home/End`). Carries a [`block_selection::BlockStep`] in `wparam`. If there is
/// no rectangle, it starts with the caret as the anchor. Does nothing when no text is shown.
pub const NFPV_BLOCK_STEP: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x128;
/// Moves the selection of the tag chips of the Details tab one step (#2611, `←` `→` `Home`
/// `End`). Carries an [`info_view::ChipStep`] in `wparam`.
pub const NFPV_CHIP_STEP: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x12A;
/// Presses the selected chip (#2611, `Enter`). Opens the tag / the popup of "+". It merges into
/// `post_info_pane_chip`, the same as the mouse.
pub const NFPV_CHIP_ACTIVATE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x12B;
/// Presses the "×" of the selected chip (#2611, `Delete`). Does nothing for a chip without "×".
pub const NFPV_CHIP_REMOVE: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x12C;
/// Scrolls the rows of the Details tab (#3382, `↑` `↓` `PageUp` `PageDown`). Carries an
/// [`info_view::InfoScroll`] in `wparam`.
pub const NFPV_INFO_SCROLL: u32 = windows::Win32::UI::WindowsAndMessaging::WM_USER + 0x12D;

/// An operation applied to the image preview (#1488).
///
/// The four that change the orientation and the two that decide the zoom are gathered into one
/// vocabulary. Even if the entry points (keys, menus, the command palette) increase, only the
/// routes that pass a value here increase, and the side that applies it stays
/// [`apply_image_op`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageOp {
    /// 90 degrees counterclockwise.
    RotateLeft,
    /// 90 degrees clockwise.
    RotateRight,
    /// Flip horizontally.
    FlipHorizontal,
    /// Flip vertically.
    FlipVertical,
    /// Show at actual size (100%).
    ActualSize,
    /// Return to the fit display that fits in the frame.
    Fit,
}

impl ImageOp {
    /// The order carried in `wparam` (paired with [`Self::from_wparam`]). **Reordering changes
    /// the meaning of the private message**, so add new ones at the end.
    const ALL: [ImageOp; 6] = [
        ImageOp::RotateLeft,
        ImageOp::RotateRight,
        ImageOp::FlipHorizontal,
        ImageOp::FlipVertical,
        ImageOp::ActualSize,
        ImageOp::Fit,
    ];

    /// Carries it in `wparam` of [`NFPV_IMAGE_OP`].
    pub fn to_wparam(self) -> WPARAM {
        WPARAM(Self::ALL.iter().position(|&o| o == self).unwrap_or(0))
    }

    /// Restores it from `wparam` of [`NFPV_IMAGE_OP`]. Out of range is `None` (nothing is done
    /// for an unknown value).
    pub fn from_wparam(wparam: WPARAM) -> Option<Self> {
        Self::ALL.get(wparam.0).copied()
    }

    /// Whether this operation rebuilds the reordered DIB (i.e. whether a scan of one whole image
    /// runs).
    ///
    /// The caller (`PreviewController::image_op`) uses it to decide whether to show the hourglass.
    /// An operation that only changes the zoom rewrites a single piece of state, so it is false.
    pub fn rebuilds_bitmap(self) -> bool {
        self.changes_orientation()
    }

    /// Whether this operation changes the orientation (i.e. whether the reordered DIB has to be
    /// rebuilt).
    ///
    /// The rebuild scans one image three times, so the caller looks at this to show the
    /// hourglass ([`Self::rebuilds_bitmap`] is the public name of the same decision).
    fn changes_orientation(self) -> bool {
        matches!(
            self,
            ImageOp::RotateLeft
                | ImageOp::RotateRight
                | ImageOp::FlipHorizontal
                | ImageOp::FlipVertical
        )
    }
}

/// The focus position inside the preview pane (#1362).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewFocus {
    /// The host itself, or the EDIT of the body.
    Body,
    /// The input field of the find bar (only while it is open).
    Find,
}

/// The result of [`PreviewHost::copy_text_selection`] (#1362/#2003).
///
/// "Did not land" is split into two because the caller (`PreviewController::copy_text`) shows a
/// different message for each cause. The command is `enabled: always`, so it also arrives from the
/// command palette while an image or a PDF is shown — and being asked to select text there is
/// no use, since there is no text to select.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyTextOutcome {
    /// It landed on the clipboard (either the rectangle or the linear selection).
    Copied,
    /// No text is shown (an image, a PDF, a meta display, or the host is not created).
    NotText,
    /// Text is shown, but there is neither a rectangular nor a linear selection.
    NoSelection,
    /// Putting the contents of the rectangular selection on the clipboard failed.
    Failed,
}

/// The control ID of the EDIT child of the body ([`text_body`]).
const ID_TEXT_BODY: i32 = 1;
/// The control ID of the input field of the find bar ([`find_bar`]).
const ID_FIND_INPUT: i32 = 2;

/// The margin around the content (96 DPI logical pixels).
const PADDING: i32 = 12;
/// One side of the icon of the meta display (logical pixels).
const META_ICON_SIZE: i32 = 48;

/// The colors for drawing the placeholder (`COLORREF` = 0x00BBGGRR).
///
/// A thin derived view of [`ColorTokens`]. It is passed to [`PreviewHost::create`] at creation,
/// and later changes are distributed by `LayoutController::apply_theme_all` to
/// [`PreviewHost::apply_theme`] (#1109).
///
/// It has no special handling for high contrast. There is no decoration such as rounded corners,
/// Mica or hover here, and no multi-valued state distinguishable only by color (like the four
/// colors of the toast kinds, #1108); there are only the three elements background / line / text,
/// so a plain copy of the tokens is enough.
#[derive(Clone, Copy)]
pub struct PreviewColors {
    /// The background of the whole pane.
    pub bg: COLORREF,
    /// Body text (the text preview, the title of the meta display, the values of the details).
    pub text: COLORREF,
    /// Auxiliary text (the center message, the info lines of the meta display, the labels of the
    /// details).
    pub muted: COLORREF,
    /// The divider line at the left edge, and the divider line at the top edge of the details
    /// strip.
    pub border: COLORREF,
    /// The text color that shows there is no match in a search (#1362).
    ///
    /// If it were the same dimmed color as the count (`3 / 17`), "0 matches" would be overlooked,
    /// so a separate warning color is kept. In high contrast all the system colors collapse to the
    /// same value, but there the **wording** ("No matches") carries the distinction, so it does not
    /// rely on color (#905).
    pub warning: COLORREF,
    /// Whether it is a dark theme.
    ///
    /// The four colors so far are enough for surfaces and text, but **the scrollbar and the border
    /// of the child controls (the EDIT of the body, the input field of the search) cannot be
    /// changed with `WM_CTLCOLOREDIT`** — they are on the non-client side, so `SetWindowTheme`
    /// has to be switched between light and dark (#1362). Guessing light or dark from the colors
    /// makes the decision wobble on the white-on-black / black-on-white of high contrast, so it
    /// is carried explicitly from the source of the derivation.
    pub dark: bool,
}

impl PreviewColors {
    /// Derives the colors of the preview from the color tokens.
    ///
    /// `dark` is not held by [`ColorTokens`] (the tokens are a set of colors, and the mode is
    /// information on the [`Theme`](crate::presentation::theme::Theme) side), so the caller passes
    /// it from the current theme mode.
    pub fn from_tokens(tokens: &ColorTokens, dark: bool) -> Self {
        Self {
            dark,
            // The surface of the same content layer as the list itself. The two are separated by
            // the 1px line of `border` below.
            bg: tokens.layer_fill_default,
            text: tokens.text_primary,
            muted: tokens.text_secondary,
            // The line is drawn on top of the same layer color as `bg`, so it uses this one,
            // composited onto the layer, rather than `control_stroke_default`, composited onto
            // the base (so it does not sink into the surface).
            border: tokens.control_stroke_on_layer,
            warning: tokens.system_fill_caution,
        }
    }
}

/// The drawing context carried between the drawing helpers. The colors and the DPI are always
/// needed as a pair, so they are gathered into one (passing them separately would push
/// `draw_meta` over clippy's argument limit).
struct PaintCtx<'a> {
    colors: &'a PreviewColors,
    dpi: u32,
}

static PREVIEW_CLASS_ONCE: Once = Once::new();
const CLASS_NAME: PCWSTR = w!("NextFilerPreviewHost");

/// The resolved preview content drawn into the host. The i18n and the formatting are done by the
/// caller (the controller), and only displayable strings / handles are passed here (keeping the
/// component independent of i18n).
pub enum PreviewContent {
    /// A short message shown dimmed in the center (nothing selected, loading, an error, …).
    Message(String),
    /// A natively decoded image (an owned DIB). Composited and drawn in the center, keeping the
    /// aspect ratio.
    Image(Box<dyn PreviewBitmap>),
    /// The text / code body (decoded). Drawn from the top left in a monospaced font.
    Text(String),
    /// The fallback meta display. If `icon_path` is present, it draws the system icon (only for
    /// real local files).
    Meta {
        icon_path: Option<std::path::PathBuf>,
        title: String,
        lines: Vec<String>,
    },
    /// Hosted by the OS's IPreviewHandler (PDF and so on, #849). `set_content` has a dedicated
    /// worker thread create the COM handler and shows `loading` **without waiting for the
    /// completion** (#1363). If creation fails it falls to `fallback`, and if there is no response
    /// by the deadline it falls to `unresponsive_fallback`.
    Handler {
        /// The CLSID of the preview handler (a `GUID` expressed as a `u128`).
        clsid: u128,
        /// The real file path passed to the handler (the original path for a local file, a
        /// temporary file for a virtual one).
        file_path: std::path::PathBuf,
        /// The guard of the temporary directory of a virtual file. It is handed to the worker and
        /// dropped after the handler has been cleaned up.
        tempdir: Option<tempfile::TempDir>,
        /// The text shown while waiting for creation.
        loading: String,
        /// The fallback content (`Meta`) shown when the hosting fails.
        fallback: Box<PreviewContent>,
        /// The fallback content (`Meta`, #1363) shown when the handler did not respond.
        unresponsive_fallback: Box<PreviewContent>,
    },
}

/// A handle to an IPreviewHandler (PDF and so on) hosted on a worker thread (#1363).
///
/// The worker owns the handler itself and the holder window, and this only posts commands. On
/// drop it posts `Unload` to the worker and hides the holder (it does not wait).
struct HostedHandler {
    session: handler_session::HandlerSession,
    /// The content shown when creation fails.
    fallback: Option<Box<PreviewContent>>,
    /// The content shown when it did not respond.
    unresponsive_fallback: Option<Box<PreviewContent>>,
    /// Whether creation is done and the holder has been shown. Until then, the own drawing
    /// ("Loading…") continues.
    shown: bool,
}

/// The detail information shown alongside the content preview when a single file is selected
/// (#796). It holds only i18n-resolved strings, and the host draws the received labels / values
/// as they are in two columns (keeping the component independent of i18n).
///
/// When `Some`, the host reserves a fixed-height details strip at the bottom and draws it
/// separated from the content preview above by a divider line. In a state without details, such
/// as the multi-selection digest or folder information, it is `None`, and the content area uses
/// the whole pane.
pub struct PreviewDetails {
    /// The heading (the file name). Drawn on one line, with an ellipsis at the end.
    pub title: String,
    /// The sequence of information rows (label, value): type / size / modified / attributes and
    /// so on.
    pub rows: Vec<(String, String)>,
}

/// The two fonts that follow the DPI. Ownership and release are confined to this one type
/// (#1126).
///
/// They are rebuilt at every DPI change, so a missed release becomes a GDI leak as it is. The
/// replacement is done by [`HostFonts::update_dpi`] with `*self = …`, and the `DeleteObject` of
/// the old handle is carried by the `Drop` of this type **at one place only** (the creating side
/// does not write a release).
struct HostFonts {
    /// The monospaced font for drawing text. `None` when creation fails (falls back to the system
    /// default).
    mono: Option<HFONT>,
    /// The UI font used for the heading / labels / values of the detail information (#796).
    /// `None` when creation fails.
    ui: Option<HFONT>,
    /// The SemiBold UI font used for the heading of the selected tab (#1507). `None` when creation
    /// fails (the underline shows the selection then, too).
    ui_bold: Option<HFONT>,
}

impl HostFonts {
    fn for_dpi(dpi: u32) -> Self {
        Self {
            mono: create_mono_font(dpi),
            ui: create_ui_font(dpi, TextStyle::Body),
            ui_bold: create_ui_font(dpi, TextStyle::BodyStrong),
        }
    }

    /// Rebuilds both at the new DPI. The old handles are dropped and released by the
    /// replacement.
    fn update_dpi(&mut self, dpi: u32) {
        *self = Self::for_dpi(dpi);
    }
}

impl Drop for HostFonts {
    fn drop(&mut self) {
        for font in [self.mono.take(), self.ui.take(), self.ui_bold.take()]
            .into_iter()
            .flatten()
        {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
        }
    }
}

/// The background brush that `WM_CTLCOLOREDIT` returns (#1362).
///
/// The returned brush must stay alive until the EDIT has finished painting, so it cannot be
/// created inside `WM_CTLCOLOREDIT` and returned (i.e. it could not be released). Only one is
/// held per theme, the replacement is done with `*self = …`, and the `DeleteObject` of the old
/// handle is confined to **one place**, [`Drop`] (the same pattern as [`HostFonts`]).
struct BgBrush(HBRUSH);

impl BgBrush {
    fn new(color: COLORREF) -> Self {
        Self(unsafe { CreateSolidBrush(color) })
    }
}

impl Drop for BgBrush {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

/// The state the window owns through `GWLP_USERDATA`. Touched only from the UI thread
/// (`set_content`, `WM_PAINT` and `WM_SIZE` are serialized on the same thread).
struct HostState {
    content: PreviewContent,
    /// The hosted IPreviewHandler. `Some` while being created and while shown. Dropped (i.e. an
    /// `Unload` is posted) when the content is replaced.
    active_handler: Option<HostedHandler>,
    /// The deadline for handler creation, and the quarantine of handlers that did not respond
    /// (#1363).
    handler_sessions: handler_session::SessionTable,
    /// The request to be shown now that was held back because creation of the same handler was
    /// already running up to the limit (#2482). When the earlier one settles, [`resume_pending`]
    /// starts it, or falls to the fallback if it has been quarantined.
    pending_handler: Option<PendingHandler>,
    /// Whether the deadline watch timer is armed ([`arm_watch`]).
    watch_armed: bool,
    /// The number of times the watch timer was armed (for a test that detects re-arming).
    #[cfg(test)]
    watch_arm_count: u32,
    /// The detail information when a single file is selected (#796). When `None`, the details
    /// strip is not drawn.
    details: Option<PreviewDetails>,
    /// The fonts of the body (monospaced) and the details (UI). Updated as a pair with `dpi`
    /// (#1126).
    fonts: HostFonts,
    /// The colors derived from the current theme (#1109). `WM_PAINT` reads them from this state
    /// owned by the window, so they are placed here rather than on the `PreviewHost` side.
    colors: PreviewColors,
    dpi: u32,
    /// The read-only EDIT that carries the body (#1362). `None` only when creation fails.
    text_body: Option<TextBody>,
    /// The in-text find bar (#1362). `None` only when creation fails.
    find: Option<FindBar>,
    /// The table of the body opened for searching (#2002). **Held only while the bar is open.**
    ///
    /// The table eats 8 bytes per character of the body (`char` 4B + `u32` 4B), so for a body of
    /// only 1-byte characters it is 8 times the plain size — 64MB for an 8MiB log read in full.
    /// So as not to hold it even while not searching, it is built when opening (`open_find`) and
    /// dropped when closing (`close_find`), when the content changes (`set_content`), and **when
    /// the pane is closed** (`release_search_index`).
    find_index: Option<search::BodyIndex>,
    /// The background brush of the child controls (returned by `WM_CTLCOLOR*`). Rebuilt when the
    /// colors are replaced.
    field_brush: BgBrush,
    /// The zoom and pan of the image (#1362). Returned to fit at every content replacement.
    image: ImageView,
    /// The previous cursor position (client coordinates) during a drag pan of the image. `None`
    /// means not dragging.
    pan_anchor: Option<(i32, i32)>,
    /// The orientation of the image (#1488). Returned to the original at every content
    /// replacement.
    orientation: Orientation,
    /// The DIB reordered to [`Self::orientation`]. **`None` while the orientation is the
    /// identity**, in which case the original [`PreviewContent::Image`] is drawn as it is (no
    /// memory for a second image is held).
    rotated: Option<OwnedDib>,
    /// The tab being shown (#1507). While it is `Details`, the content (image, body, handler) is
    /// not drawn and [`Self::info`] is drawn instead. The source of truth is
    /// `LayoutState::side_pane_tab`; this is the copy received through [`PreviewHost::set_tab`].
    tab: SidePaneTab,
    /// The content drawn on the Details tab (#1507). Holds only i18n-resolved strings.
    info: Option<InfoView>,
    /// The position of the chip selected by keys (#2611; an index into
    /// [`info_view::chip_stops`]). Clamped to the number of stops at each use. It returns to 0
    /// when the tab is switched and is kept by `set_info` (after a tag is removed, the frame stays
    /// at the same position = the next chip).
    chip_focus: usize,
    /// How far the rows of the Details tab are scrolled (#3382), in physical pixels.
    ///
    /// **It is the position the user chose, and may be past the end of the rows.** It is limited
    /// at each use ([`info_view::DetailsLayout::scroll`]) and not written back, so that the
    /// position returns when rows that go away for a moment (metadata being read again) come back.
    info_scroll: i32,
    /// The part of the wheel rotation that was less than a pixel (see [`wheel_pixels`]).
    info_wheel_rest: i32,
    /// The same for the vertical pan of the image (#3385).
    image_wheel_rest: i32,
    /// The scroll bar of the Details tab (#3382). It is a child control, not the `WS_VSCROLL` of
    /// this window, so that the [Preview] tab keeps its whole width. `None` only when creation
    /// fails.
    info_scroll_bar: Option<HWND>,
    /// The wording of the tab headings (Details, Preview). The host is independent of i18n, so
    /// the caller passes them.
    tab_labels: (String, String),
    /// The signature at the time assistive technology was last notified (#2612). A WinEvent is
    /// sent only when there is a change.
    last_a11y: crate::presentation::accessibility::bar::BarSignature,
    /// Whether it is laid in the right dock of the main window (#1443). False = inside the
    /// floating window ([`super::preview_window`]). The divider line at the left edge (the
    /// boundary between the dock and the list) is drawn only when docked.
    docked: bool,
}

/// The owning handle of a DIB we made ourselves (#1488).
///
/// The `HBITMAP` of the original image is owned by `PreviewBitmap`, and this is the **second image
/// rebuilt every time the orientation changes**, so the responsibility for releasing it is on the
/// host side. If it is confined to one `Drop`, a replacement drops the old handle with just the
/// assignment `state.rotated = Some(new)` (the same pattern as the font bundle of #1126).
struct OwnedDib {
    hbitmap: HBITMAP,
    width: i32,
    height: i32,
}

impl Drop for OwnedDib {
    fn drop(&mut self) {
        if !self.hbitmap.0.is_null() {
            // SAFETY: A handle returned by `CreateDIBSection` and held only by this wrapper.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.hbitmap.0));
            }
        }
    }
}

impl HostState {
    /// Whether `ctl` is a child control this host created (the dispatch of `WM_CTLCOLOR*`).
    fn owns_control(&self, ctl: HWND) -> bool {
        self.text_body.as_ref().is_some_and(|b| b.hwnd() == ctl)
            || self.find.as_ref().is_some_and(|f| f.input_hwnd() == ctl)
    }

    /// Whether text is shown (whether it can be searched).
    fn shows_text(&self) -> bool {
        matches!(self.content, PreviewContent::Text(_))
    }

    /// Whether an image is shown (whether the rotate / flip / zoom operations take effect, #1488).
    fn shows_image(&self) -> bool {
        matches!(self.content, PreviewContent::Image(_))
    }

    /// The image to draw now (the handle and its actual size). If the orientation was changed, it
    /// returns the reordered DIB.
    ///
    /// **Drawing ([`draw_image`]) and geometry ([`image_geometry`]) must always take it from
    /// here.** If each decided "original or rotated" separately, a mismatch would appear: the
    /// picture is rotated but the zoom and pan bounds act on the original width and height.
    fn displayed_image(&self) -> Option<(HBITMAP, i32, i32)> {
        let PreviewContent::Image(bmp) = &self.content else {
            return None;
        };
        match self.rotated.as_ref() {
            Some(dib) => Some((dib.hbitmap, dib.width, dib.height)),
            None => Some((
                HBITMAP(bmp.hbitmap() as *mut core::ffi::c_void),
                bmp.width(),
                bmp.height(),
            )),
        }
    }
}

impl Drop for HostState {
    fn drop(&mut self) {
        // Release the handler first (Unload), then clean up the fonts (#849). The release of the
        // fonts themselves is carried by the drop of `fonts` (which runs afterwards, in field
        // order).
        self.active_handler = None;
    }
}

/// The preview drawing host. Draws the content into the child window it owns (`hwnd`).
pub struct PreviewHost {
    hwnd: HWND,
    /// A raw pointer to the state the window owns (released in `WM_DESTROY`). Referenced only on
    /// the UI thread.
    state: *mut HostState,
    visible: bool,
}

impl PreviewHost {
    /// Creates it hidden as a child of the parent window. The caller derives the colors from the
    /// current theme and passes them (#1109. The host is created lazily, so the distribution of
    /// `apply_theme` alone would not arrive in time for the first paint).
    pub fn create(parent: HWND, colors: PreviewColors) -> windows::core::Result<Self> {
        ensure_class_registered();
        let dpi = unsafe { GetDpiForWindow(parent) }.max(96);
        let state = Box::new(HostState {
            content: PreviewContent::Message(String::new()),
            active_handler: None,
            handler_sessions: handler_session::SessionTable::default(),
            pending_handler: None,
            watch_armed: false,
            #[cfg(test)]
            watch_arm_count: 0,
            details: None,
            fonts: HostFonts::for_dpi(dpi),
            colors,
            dpi,
            // The children are created after `WM_NCCREATE` (i.e. once the HWND of the host is
            // settled), so they are left empty here.
            text_body: None,
            find: None,
            find_index: None,
            field_brush: BgBrush::new(colors.bg),
            image: ImageView::new(),
            pan_anchor: None,
            orientation: Orientation::IDENTITY,
            rotated: None,
            tab: SidePaneTab::Preview,
            info: None,
            chip_focus: 0,
            info_scroll: 0,
            info_wheel_rest: 0,
            image_wheel_rest: 0,
            info_scroll_bar: None,
            tab_labels: (String::new(), String::new()),
            last_a11y: crate::presentation::accessibility::bar::BarSignature::default(),
            docked: true,
        });
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                CLASS_NAME,
                w!(""),
                // WS_CLIPCHILDREN: keeps our own background drawing from overwriting the area of
                // the child window the handler creates inside the host (avoids a conflict with
                // the rendering of PDF and so on, and flicker).
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                None,
                Some(Box::into_raw(state) as *mut _),
            )?
        };
        Self::apply_accessible_name_to(hwnd, SidePaneTab::Preview);
        // Take back and keep the raw pointer set into USERDATA in WM_NCCREATE.
        let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState };
        // Create the EDIT of the body and the find bar (#1362). Both start hidden, and appear when
        // the content becomes Text and when opened by a key, respectively.
        //
        // SAFETY: `state` points to the live Box that the window owns. Touched only on the UI
        // thread.
        if !state.is_null() {
            unsafe {
                let s = &mut *state;
                let body = TextBody::create(hwnd, ID_TEXT_BODY);
                if let Some(body) = &body {
                    body.set_font(s.fonts.mono);
                    body.apply_theme(s.colors.dark);
                }
                s.text_body = body;

                let find = FindBar::create(hwnd, ID_FIND_INPUT);
                if let Some(find) = &find {
                    find.set_font(s.fonts.ui);
                    find.apply_theme(s.colors.dark);
                }
                s.find = find;

                s.info_scroll_bar = create_info_scroll_bar(hwnd);
                if let Some(bar) = s.info_scroll_bar {
                    text_body::apply_scroll_bar_theme(bar, s.colors.dark);
                }
            }
        }
        Ok(Self {
            hwnd,
            state,
            visible: false,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// Sets the name for assistive technology (#802) to match the tab being shown (#2618). This
    /// class does not draw window text.
    ///
    /// **Creation, a tab switch and a locale switch (#1667) — three routes — pass through here.**
    /// It sends `EVENT_OBJECT_NAMECHANGE` only when the name actually changed, to have the name of
    /// the pane that was already read aloud read again.
    ///
    /// Call it from a place that does not borrow the state of the host (a WinEvent hook can run
    /// synchronously in-process, and within it the provider of [Details] reads the state back; the
    /// same reason as `accessibility::bar::emit`).
    fn apply_accessible_name_to(hwnd: HWND, tab: SidePaneTab) {
        let name = pane_accessible_name(tab);
        if crate::presentation::accessibility::accessible_name(hwnd) == name {
            return;
        }
        crate::presentation::accessibility::set_accessible_name(hwnd, &name);
        unsafe {
            NotifyWinEvent(
                EVENT_OBJECT_NAMECHANGE,
                hwnd,
                OBJID_CLIENT.0,
                CHILDID_SELF as i32,
            );
        }
        #[cfg(test)]
        NAME_CHANGES_SENT.with(|n| n.set(n.get() + 1));
    }

    /// The tab being shown. If there is no state, the default at creation (`Preview`).
    fn current_tab(&self) -> SidePaneTab {
        if self.state.is_null() {
            return SidePaneTab::Preview;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread). It only reads
        // and leaves no borrow behind.
        unsafe { (*self.state).tab }
    }

    /// Sets the name for assistive technology (#802) again in the current locale (#1667). The name
    /// is that of the tab being shown (#2618) — setting it again with a fixed key would return to
    /// "Preview" on a language switch while [Details] is shown.
    ///
    /// The placeholder of the find bar also changes with the locale, so it is set again at the same
    /// single point. If the call sites were split, then when one is forgotten on the
    /// locale_controller side only the placeholder would remain in the old locale.
    pub fn apply_accessible_name(&self) {
        Self::apply_accessible_name_to(self.hwnd, self.current_tab());
        if self.state.is_null() {
            return;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        unsafe {
            if let Some(find) = (*self.state).find.as_ref() {
                find.apply_cue_banner();
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Where in this pane `hwnd` holds the focus (#1362). `None` if it is outside the pane.
    ///
    /// The key dispatch (`KeyEventFilter`) and the hit test of the `Tab` cycle look it up here.
    /// **Separating the body from the input field of the search** is the point: if the two were
    /// merged into the single "Preview", `/` and letters could not be typed into the search word
    /// (they would be intercepted as keys of the body side).
    pub fn focus_kind(&self, hwnd: HWND) -> Option<PreviewFocus> {
        if hwnd.is_invalid() || self.state.is_null() {
            return None;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        let state = unsafe { &*self.state };
        if state
            .find
            .as_ref()
            .is_some_and(|f| f.input_hwnd() == hwnd && f.is_open())
        {
            return Some(PreviewFocus::Find);
        }
        if hwnd == self.hwnd || state.text_body.as_ref().is_some_and(|b| b.hwnd() == hwnd) {
            return Some(PreviewFocus::Body);
        }
        None
    }

    /// Opens the find bar (test only).
    ///
    /// The only entry point on a real machine is a key (`/` → [`NFPV_OPEN_FIND`]), but a test that
    /// pins down the "dispatch while in the bar" of `KeyEventFilter` needs **a real HWND with the
    /// bar open**.
    #[cfg(test)]
    pub fn open_find_for_test(&mut self) {
        // SAFETY: Same as focus_kind (serialized with WM_PAINT on the UI thread).
        unsafe { open_find(self.hwnd) };
    }

    /// The HWND of the input field of the search (test only).
    #[cfg(test)]
    pub fn find_input_hwnd_for_test(&self) -> Option<HWND> {
        if self.state.is_null() {
            return None;
        }
        // SAFETY: Same as focus_kind.
        unsafe { (*self.state).find.as_ref().map(|f| f.input_hwnd()) }
    }

    /// The HWND of the body EDIT (test only). A test that pins down the `ActiveControl::Preview`
    /// lane of `KeyEventFilter` with a real HWND needs it.
    #[cfg(test)]
    pub fn body_hwnd_for_test(&self) -> Option<HWND> {
        if self.state.is_null() {
            return None;
        }
        // SAFETY: Same as focus_kind.
        unsafe { (*self.state).text_body.as_ref().map(|b| b.hwnd()) }
    }

    /// The state that the key handling of the body looks at (#1362). These two are all that is
    /// exposed outside the host.
    pub fn body_key_state(
        &self,
    ) -> crate::presentation::keyboard::handlers::preview::PreviewBodyState {
        use crate::presentation::keyboard::handlers::preview::PreviewBodyState;
        if self.state.is_null() {
            return PreviewBodyState {
                shows_text: false,
                shows_image: false,
                find_open: false,
                block_selected: false,
                chips: false,
                chip_removable: false,
                rows_overflow: false,
                floating_window: None,
            };
        }
        // SAFETY: Same as focus_kind (serialized with WM_PAINT on the UI thread).
        let state = unsafe { &*self.state };
        let (chips, chip_removable) = unsafe { chip_key_state(self.hwnd, state) };
        PreviewBodyState {
            shows_text: state.shows_text(),
            shows_image: state.shows_image(),
            find_open: state.find.as_ref().is_some_and(|f| f.is_open()),
            block_selected: state
                .text_body
                .as_ref()
                .is_some_and(|b| b.has_block_selection()),
            chips,
            chip_removable,
            rows_overflow: unsafe { details_layout_of(self.hwnd, state) }
                .is_some_and(|l| l.max_scroll > 0),
            floating_window: None,
        }
    }

    /// Whether it is waiting for an IPreviewHandler to be created (#1363; it still shows
    /// "Loading…"). The slideshow does not advance to the next one during this time.
    pub fn is_awaiting_handler(&self) -> bool {
        if self.state.is_null() {
            return false;
        }
        // SAFETY: `state` points to the live Box that the window owns (UI thread only).
        unsafe {
            let state = &*self.state;
            // A held-back one (#2482) still shows "Loading…" too.
            state.pending_handler.is_some()
                || state.active_handler.as_ref().is_some_and(|h| !h.shown)
        }
    }

    /// Whether an image is shown (#1488). Used to branch the right-click menu.
    pub fn shows_image(&self) -> bool {
        if self.state.is_null() {
            return false;
        }
        // SAFETY: Same as `body_key_state` (on the UI thread only).
        unsafe { (*self.state).shows_image() }
    }

    /// Whether text is shown and there is either a rectangular or a linear selection (#2003).
    pub fn has_text_selection(&self) -> bool {
        if self.state.is_null() {
            return false;
        }
        // SAFETY: Same as `body_key_state` (on the UI thread only).
        unsafe {
            let state = &*self.state;
            state.shows_text()
                && state
                    .text_body
                    .as_ref()
                    .is_some_and(|b| b.has_block_selection() || b.has_linear_selection())
        }
    }

    /// Puts the selection of the body (the rectangle takes priority, otherwise the linear one) on
    /// the clipboard (#1362/#2003).
    ///
    /// The rectangle calls [`crate::presentation::itemviews::clipboard::set_clipboard_text`]
    /// itself, so success and failure can be told apart, but the linear one is left to the EDIT's
    /// `WM_COPY`, so it is always treated as a success.
    pub fn copy_text_selection(&self) -> CopyTextOutcome {
        if self.state.is_null() {
            return CopyTextOutcome::NotText;
        }
        // SAFETY: Same as `body_key_state` (on the UI thread only).
        unsafe {
            let state = &*self.state;
            if !state.shows_text() {
                return CopyTextOutcome::NotText;
            }
            let Some(body) = state.text_body.as_ref() else {
                return CopyTextOutcome::NotText;
            };
            if let Some(text) = body.block_text() {
                return if crate::presentation::itemviews::clipboard::set_clipboard_text(
                    self.hwnd, &text,
                ) {
                    CopyTextOutcome::Copied
                } else {
                    CopyTextOutcome::Failed
                };
            }
            if body.has_linear_selection() {
                body.copy_linear_selection();
                return CopyTextOutcome::Copied;
            }
            CopyTextOutcome::NoSelection
        }
    }

    /// Changes the orientation / zoom of the image (#1488). The entry point of the command side
    /// (`PreviewController`).
    ///
    /// The return value is "whether it was applied", and `false` if no image is shown. The key
    /// side sends [`NFPV_IMAGE_OP`], but it lands in the same function.
    pub fn apply_image_op(&mut self, op: ImageOp) -> bool {
        if self.state.is_null() {
            return false;
        }
        // SAFETY: Same as `set_content` (on the UI thread only, serialized with `WM_PAINT`). The
        // free function re-fetches the state with `state_of` — releasing the capture synchronously
        // raises `WM_CAPTURECHANGED`, so a borrow cannot be held across it.
        unsafe { apply_image_op(self.hwnd, op) }
    }

    /// Returns a copy of the image being shown now, **in the orientation it is seen** (#1488, for
    /// the clipboard).
    ///
    /// It returns `(pixels, width, height)`, laid out as top-down 32bpp PBGRA. `None` when no image
    /// is shown.
    pub fn image_snapshot(&self) -> Option<(Vec<u32>, i32, i32)> {
        if self.state.is_null() {
            return None;
        }
        // SAFETY: Same as above.
        unsafe {
            let state = &*self.state;
            let (hbmp, w, h) = state.displayed_image()?;
            let pixels = read_dib_pixels(hbmp, w, h)?;
            Some((pixels, w, h))
        }
    }

    /// Re-parents it (#1443). It goes back and forth between the right dock of the main window
    /// (`docked = true`) and the floating window
    /// ([`super::preview_window::PreviewWindow`]).
    ///
    /// The host is not rebuilt. Only the container changes while it keeps owning the content (the
    /// DIB of the image, the IPreviewHandler, the state of the search), so it keeps showing the
    /// same thing before and after the re-parenting. The window of the IPreviewHandler inside (even
    /// in another process) moves along with its child. The caller then does the placement and
    /// showing.
    pub fn set_parent(&mut self, parent: HWND, docked: bool) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetParent(self.hwnd, Some(parent));
        }
        if !self.state.is_null() {
            // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
            unsafe { (*self.state).docked = docked };
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Sets the placement rectangle (parent client coordinates, physical pixels).
    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = MoveWindow(self.hwnd, x, y, width.max(0), height.max(0), true);
        }
    }

    /// Switches between shown and hidden.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
        }
    }

    /// Replaces the colors and repaints at a theme change (from
    /// `LayoutController::apply_theme_all`, #1109).
    ///
    /// It invalidates itself explicitly. Even if `apply_theme_all` invalidates the parent's client
    /// area, a child window is a separate window, so no `WM_PAINT` comes and the old colors would
    /// remain until the next incidental repaint.
    ///
    /// The colors of the real preview content hosted by an [`IPreviewHandler`] (PDF and so on,
    /// #849) are the handler's domain and are not handled here.
    pub fn apply_theme(&mut self, colors: PreviewColors) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        unsafe {
            let state = &mut *self.state;
            state.colors = colors;
            // `WM_CTLCOLOREDIT` returns this brush to paint the background of the child controls.
            // The replacement drops and releases the old handle (#1362).
            state.field_brush = BgBrush::new(colors.bg);
            // The scrollbar and the border cannot be changed with `WM_CTLCOLOREDIT`, so the
            // light/dark mode is distributed again.
            if let Some(body) = state.text_body.as_ref() {
                body.apply_theme(colors.dark);
            }
            if let Some(find) = state.find.as_ref() {
                find.apply_theme(colors.dark);
            }
            if let Some(bar) = state.info_scroll_bar {
                text_body::apply_scroll_bar_theme(bar, colors.dark);
            }
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Replaces the scale and repaints at a DPI change (from `LayoutController::apply_theme_all`,
    /// #1126).
    ///
    /// `dpi` enters not only the text size but also the computation of the margin, the meta icon,
    /// the row height and the details strip height (= the bottom edge of the content area), so
    /// without following it the whole layout shifts. The fonts are rebuilt at the new DPI
    /// ([`HostFonts::update_dpi`] releases the old handles).
    ///
    /// It does nothing when there is no change. `apply_theme_all` is also reached from routes
    /// unrelated to the DPI, such as `WM_SETTINGCHANGE` / `WM_THEMECHANGED`, so the fonts are not
    /// rebuilt each time.
    pub fn update_dpi(&mut self, dpi: u32) {
        if self.state.is_null() {
            return;
        }
        // The same lower clamp as `create`. If 0 comes, the font height falls to the default size.
        let dpi = dpi.max(96);
        // SAFETY: Same as apply_theme (serialized with WM_PAINT on the UI thread).
        unsafe {
            let state = &mut *self.state;
            if state.dpi == dpi {
                return;
            }
            state.dpi = dpi;
            state.fonts.update_dpi(dpi);
            // Distribute the new fonts to the child controls as well. `update_dpi` has already
            // released the old handles, so skipping this would leave the EDIT holding a released
            // font (#1362).
            if let Some(body) = state.text_body.as_ref() {
                body.set_font(state.fonts.mono);
            }
            if let Some(find) = state.find.as_ref() {
                find.set_font(state.fonts.ui);
            }
            layout_children(self.hwnd, state);
            sync_info_scroll_bar(self.hwnd, state);
            // This is a child window, so the invalidation of the parent does not propagate
            // (#1109). Invalidate it explicitly.
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Replaces the drawn content and requests a repaint. The old content (an image handle and so
    /// on) is dropped and released here.
    ///
    /// When a [`PreviewContent::Handler`] is received, a dedicated worker thread is made to start
    /// creating the IPreviewHandler and `DoPreview`, and "Loading…" is shown **without waiting**
    /// (#1363). The completion arrives as [`handler_session::NFPV_HANDLER_DONE`]; on failure it
    /// falls to `fallback`, and if it does not arrive by the deadline, to `unresponsive_fallback`
    /// (both are the meta display). Whichever content it switches to, it first releases the old
    /// handler (posts `Unload`).
    pub fn set_content(&mut self, content: PreviewContent) {
        if self.state.is_null() {
            return;
        }
        // When the content is replaced, the drag grab ends too. **It goes as far as releasing the
        // capture** — if only the mark were cleared here, the release condition of `WM_LBUTTONUP`
        // would become false, the capture would remain, and every click would be absorbed by this
        // window (a hole present since #1362; moved into `release_pan_grab` in #1488). It is done
        // before taking hold of the state because `ReleaseCapture` raises `WM_CAPTURECHANGED`
        // synchronously.
        // SAFETY: On the UI thread only.
        unsafe { release_pan_grab(self.hwnd) };
        // SAFETY: `state` points to the live Box that the window owns. It is touched only on the UI
        // thread and is serialized with WM_PAINT and WM_SIZE, so no exclusion is needed.
        unsafe {
            let state = &mut *self.state;
            // When the content is replaced, always release the old handler before going on (Drop
            // hides the holder and posts Unload to the worker. It does not wait, #1363).
            state.handler_sessions.release_current();
            state.active_handler = None;
            state.pending_handler = None;
            // Another file is shown, so the operation state for the previous content is not
            // carried over (#1362). The image returns to fit, and the search closes and drops
            // its word too.
            //
            // **The table for matching is always dropped here, too** (#2002). If the table of the
            // previous body remained after the body was replaced, the search would return
            // positions in "a string that is not shown now", and the selection would land in a
            // completely different place. The `find.close()` below drops it as well, but the
            // content is replaced even when the bar is not open, so it is dropped here too.
            state.find_index = None;
            state.image.reset();
            // The drag grab has been dropped, capture included, by `release_pan_grab` above.
            // The orientation is not carried over either (#1488). **The reordered DIB is also
            // always dropped here** — if the next content is not an image there is no chance to
            // rebuild it, and memory for a picture that is not shown (the same size as the
            // original image) would stay held.
            state.orientation = Orientation::IDENTITY;
            state.rotated = None;
            // **Remember whether the bar being closed had the focus.** A hidden window merely
            // gives up the focus and hands it to no one, so unless it is taken over, keys reach
            // nowhere. The takeover itself is done once the new content is decided (the later
            // `restore_focus`).
            let find_had_focus = state
                .find
                .as_ref()
                .is_some_and(|f| f.is_open() && GetFocus() == f.input_hwnd());
            if let Some(find) = state.find.as_mut() {
                find.close();
            }

            match content {
                PreviewContent::Handler {
                    clsid,
                    file_path,
                    tempdir,
                    loading,
                    fallback,
                    unresponsive_fallback,
                } => {
                    let host = self.hwnd;
                    state.content = start_handler(
                        host,
                        state,
                        HandlerStart {
                            clsid,
                            tempdir,
                            loading,
                            fallback,
                            unresponsive_fallback,
                        },
                        // If it is held back (#2482) it is called later, so bring in what it
                        // needs.
                        move |rect| {
                            Box::new(handler_session::ComLoader {
                                host: host.0 as isize,
                                clsid,
                                file_path,
                                rect,
                            })
                        },
                        std::time::Instant::now(),
                    );
                }
                // The body is poured into the EDIT (#1362). **The target of matching is the single
                // normalized string** — if the string the EDIT holds and the string the search
                // counts drift apart, the selection lands in a different place.
                PreviewContent::Text(body) => {
                    let normalized = text_body::to_edit_text(&body);
                    if let Some(edit) = state.text_body.as_ref() {
                        edit.set_text(&normalized);
                        // Do not carry over the selection position and scroll of the previous file.
                        edit.select(0, 0);
                    }
                    // **Hold only the single normalized string.** If the original body were also
                    // remembered, the string the EDIT displays and the string the search counts
                    // would be different things, and the selection would shift earlier by one unit
                    // per `\n`.
                    state.content = PreviewContent::Text(normalized);
                }
                other => {
                    state.content = other;
                }
            }
            sync_children(self.hwnd, state);
            // **Take over the focus only after the showing and hiding of the children is done.**
            // `SetFocus` raises `WM_SETFOCUS` synchronously, and the decision inside it reads
            // `state.content`. Calling it before the content is updated would pass the focus to the
            // EDIT of the body on the judgment "the old content is text", and the `sync_children`
            // right after would hide that EDIT and the focus would vanish (the route that switches
            // from text to an image).
            if find_had_focus {
                // If the new content is text, `WM_SETFOCUS` forwards it again to the EDIT of the
                // body; otherwise the host itself holds it.
                let _ = SetFocus(Some(self.hwnd));
            }
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Releases the derived caches — the matching table of the search (#2002) and the DIB of the
    /// rotated image (#1488). It does not touch the content being shown.
    ///
    /// Both are copies that can be rebuilt from the original content at any time, yet they are
    /// large. The table is up to 8 times the body (`char` 4B + `u32` 4B for a body of 1-byte
    /// characters), and the rotated DIB is the same size as the original image (160MB at the limit
    /// of 40 million pixels). They normally go when the content changes (`set_content`), but
    /// **the route that closes the pane does not pass through there**, so this is the entry point
    /// to call explicitly from it. When needed next, `open_find` and `apply_image_op` rebuild them
    /// respectively.
    ///
    /// **The orientation is returned together.** If only the caches were dropped and `orientation`
    /// left, then on reopening "the orientation that should be rotated" and "the picture drawn
    /// as the original" would disagree, and it would be off by one operation.
    pub fn release_derived_caches(&mut self) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        unsafe {
            let state = &mut *self.state;
            state.find_index = None;
            state.orientation = Orientation::IDENTITY;
            state.rotated = None;
        }
    }

    /// Switches the tab to show (#1507). While it is `Details`, the content is not drawn and the
    /// EDIT of the body is hidden too.
    ///
    /// The caller finishes releasing the content (so that the holder of the handler and the find
    /// bar do not overlap the details) with [`set_content`](Self::set_content) before calling.
    pub fn set_tab(&mut self, tab: SidePaneTab) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        unsafe {
            let state = &mut *self.state;
            state.tab = tab;
            state.chip_focus = 0;
            state.info_scroll = 0;
            sync_children(self.hwnd, state);
            sync_info_scroll_bar(self.hwnd, state);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
        // Match the name of the pane to the tab as well (#2618). After releasing the borrow of the
        // state (it is read back inside the notification).
        Self::apply_accessible_name_to(self.hwnd, tab);
    }

    /// Replaces the content drawn on the Details tab (#1507). With `None`, neither the heading nor
    /// the rows are drawn.
    ///
    /// `scroll`: the position the rows start at (#3382). The caller passes [`Self::info_scroll`] to
    /// keep it, because only the caller knows whether the target is the same as before.
    pub fn set_info(&mut self, info: Option<InfoView>, scroll: i32) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        unsafe {
            let state = &mut *self.state;
            state.info = info;
            state.info_scroll = scroll;
            sync_info_scroll_bar(self.hwnd, state);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// The scroll position of the rows of the Details tab, as the user left it (#3382).
    pub fn info_scroll(&self) -> i32 {
        if self.state.is_null() {
            return 0;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        unsafe { (*self.state).info_scroll }
    }

    /// Replaces the wording of the tab headings (#1507). Called both at creation and at a locale
    /// switch.
    pub fn set_tab_labels(&mut self, details: String, preview: String) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        unsafe {
            (*self.state).tab_labels = (details, preview);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Replaces the detail information at the bottom and requests a repaint (#796). With `None`,
    /// the details strip is removed. It can be updated independently of the content preview
    /// (`set_content`) and can be called synchronously right after a selection.
    pub fn set_details(&mut self, details: Option<PreviewDetails>) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        unsafe {
            let state = &mut *self.state;
            state.details = details;
            // When the height of the details strip changes, the bottom edge of the content area
            // moves too. Unless the EDIT of the body follows, it stays sticking out over the
            // details (#1362).
            layout_children(self.hwnd, state);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }

    /// Replaces one row of the detail information if the same label exists, otherwise appends it
    /// at the end (#1361).
    ///
    /// The details strip is assembled together with the selection
    /// ([`set_details`](Self::set_details)), but the character encoding becomes known only after
    /// the decoding of the content is done, and then changes many times at the user's request. By
    /// making it possible to update row by row afterwards, the whole details need not be rebuilt
    /// each time.
    ///
    /// It does nothing in a state without details (folder information, the multi-selection
    /// digest).
    pub fn upsert_detail_row(&mut self, label: String, value: String) {
        if self.state.is_null() {
            return;
        }
        // SAFETY: Same as set_content (serialized with WM_PAINT on the UI thread).
        unsafe {
            let state = &mut *self.state;
            let Some(details) = state.details.as_mut() else {
                return;
            };
            match details.rows.iter_mut().find(|(l, _)| *l == label) {
                Some(row) => row.1 = value,
                None => details.rows.push((label, value)),
            }
            // More rows make the strip taller, so make the children follow as `set_details` does.
            layout_children(self.hwnd, state);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }
    }
}

impl Drop for PreviewHost {
    fn drop(&mut self) {
        // DestroyWindow → WM_DESTROY releases the Box of HostState. `state` is not used after
        // this.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Creates the monospaced font scaled by the DPI. `None` on failure.
fn create_mono_font(dpi: u32) -> Option<HFONT> {
    // Equivalent to 13px at the 96 DPI base.
    let height = -(13 * dpi as i32 / 96);
    let face = w!("Consolas");
    let font = unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_TT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (FIXED_PITCH.0 | FF_MODERN.0) as u32,
            face,
        )
    };
    if font.0.is_null() { None } else { Some(font) }
}

/// Creates the UI font for the detail information (heading / label / value) scaled by the DPI.
/// `None` on failure. `style` is `Body`, or `BodyStrong` used for the selected display of a tab
/// (#1507).
fn create_ui_font(dpi: u32, style: TextStyle) -> Option<HFONT> {
    // Create it with the same type ramp as the list (Body 14px, Segoe UI Variable, or Segoe UI if
    // absent) (#1507). With the earlier custom Segoe UI 13px, when Japanese fell to another face
    // through GDI font linking, **the glyphs swelled only at 13px** (9px digits against 15px
    // kanji; at 14px it is 14 to 10, nearly the same ratio as 13 to 10 of the fallback Yu Gothic
    // UI alone), and the sizes of the details' labels (Japanese) and values (digits) did not look
    // matched.
    let font = crate::presentation::theme::typography::create_font(style, dpi, None, None);
    if font.0.is_null() { None } else { Some(font) }
}

fn ensure_class_registered() {
    PREVIEW_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(preview_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            // Without `CS_DBLCLKS`, `WM_LBUTTONDBLCLK` **never arrives** and becomes two quick
            // `WM_LBUTTONDOWN`s (the fit ⇄ actual size toggle of the image looks unresponsive,
            // #1362).
            style: CS_DBLCLKS,
            // The class cursor (#1746). A window whose `hCursor` is NULL declares "keep the cursor
            // in its previous shape", and `DefWindowProc` does not call `SetCursor` on
            // `WM_SETCURSOR`. This pane is always placed at the right edge of the client area
            // (`set_bounds(width - preview_width, …)` of `main_window_layout`), so it **touches the
            // right resize border of the window directly**, and when the pointer enters from the
            // border toward the left, `IDC_SIZEWE` is carried into the pane and does not return.
            // Unlike the popup of #1741 there is no mouse capture, so this is the ordinary route
            // that the class cursor fixes.
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

/// The window procedure proper. The message handling itself is done by [`preview_dispatch`]; here,
/// after handling, a WinEvent for assistive technology is emitted (#2612). The tab switch happens
/// from another route (the main window), so the side that caused the change is not made to
/// remember to notify; after every message the current value is derived and compared with the
/// previous one.
///
/// It does not notify after `WM_NCCREATE` (there is no state yet), `WM_DESTROY` (the state
/// disappears) or `WM_GETOBJECT` (notifying while answering the query would re-enter). The
/// hit-test family that accompanies mouse movement (`WM_NCHITTEST` / `WM_SETCURSOR` /
/// `WM_MOUSEMOVE`) also skips the derivation because it does not change what is exposed (the
/// derivation of [Details] measures the placement of the chips and so involves `GetDC`).
unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = unsafe { preview_dispatch(hwnd, msg, wparam, lparam) };
    if !matches!(
        msg,
        WM_NCCREATE | WM_DESTROY | WM_GETOBJECT | WM_NCHITTEST | WM_SETCURSOR | WM_MOUSEMOVE
    ) {
        accessible::notify_changes(hwnd);
    }
    result
}

unsafe fn preview_dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        // The query from assistive technology (#2612). Our own provider is returned only while the
        // [Details] tab is shown. While [Preview] is shown, the child windows (the body EDIT, the
        // find bar, the handler) are left in the MSAA tree, so it is passed to the default
        // handling as before.
        if msg == WM_GETOBJECT
            && crate::presentation::accessibility::bar::is_client_object(lparam)
            && state_of_ref(hwnd).is_some_and(|s| s.tab == SidePaneTab::Details)
        {
            return accessible::on_get_object(hwnd, wparam);
        }
        match msg {
            WM_NCCREATE => {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PAINT => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HostState;
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !state_ptr.is_null() && !hdc.is_invalid() {
                    let state = &*state_ptr;
                    if state.tab == SidePaneTab::Details {
                        paint_details_at_once(hwnd, hdc, state);
                    } else {
                        paint_host(hwnd, hdc, state);
                    }
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_SIZE => {
                // While a handler is held, make the holder child window and the drawing rectangle
                // of the preview handler follow the new client rectangle.
                // The holder is owned by the worker, so both the move and the `SetRect` to the
                // handler are done by posting only (it does not wait even if the other side is
                // stuck, #1363).
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HostState;
                if !state_ptr.is_null()
                    && let Some(hosted) = (*state_ptr).active_handler.as_ref()
                {
                    let mut rc = RECT::default();
                    let _ = GetClientRect(hwnd, &mut rc);
                    // Pass only the part below the tab strip (#1507) to the handler.
                    hosted
                        .session
                        .set_bounds(info_view::body_client(&rc, (*state_ptr).dpi));
                }
                // Make the EDIT of the body and the find bar follow the new client rectangle too
                // (#1362).
                if let Some(state) = state_of(hwnd) {
                    layout_children(hwnd, state);
                    sync_info_scroll_bar(hwnd, state);
                }
                // The whole drawing depends on the size (centering of the image, the underline of
                // the tab strip, the position of the details strip). The class has no
                // `CS_HREDRAW | CS_VREDRAW`, so even when enlarged only the newly exposed strip is
                // invalidated, and the picture of the old placement remains (the rows of the
                // details strip appear twice). It became conspicuous with the floating window
                // (#1443), because the user grabs the border and resizes it.
                let _ = InvalidateRect(Some(hwnd), None, true);
                LRESULT(0)
            }

            // --- Input (#1362) ---
            //
            // The focus is sent to the EDIT of the body only while text is shown. For an image or
            // the meta display the host itself receives it, and the keys / wheel for `/` and image
            // operations arrive here.
            WM_SETFOCUS => {
                if let Some(state) = state_of(hwnd) {
                    if state.tab == SidePaneTab::Details {
                        // Show the focus frame of the chip (#2611).
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                    if state.shows_text()
                        && let Some(body) = state.text_body.as_ref()
                    {
                        body.set_focus();
                    } else if let Some(hosted) = state.active_handler.as_ref().filter(|h| h.shown) {
                        // For PDF and so on (#849) the handler window draws the contents, and page
                        // turning does not work even if we hold the focus. Hand it to the handler
                        // so that it makes sense as a place to stop by. The worker does the
                        // handing; here we only post (#1363).
                        hosted.session.set_focus();
                    }
                }
                LRESULT(0)
            }
            WM_KILLFOCUS => {
                if let Some(state) = state_of_ref(hwnd)
                    && state.tab == SidePaneTab::Details
                {
                    // Remove the focus frame of the chip (#2611).
                    let _ = InvalidateRect(Some(hwnd), None, true);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_LBUTTONDOWN => {
                // A self-drawn window does not take the focus even when clicked. Without it neither
                // `/` nor `Ctrl+wheel` would arrive, so take it explicitly here.
                //
                // Handle the chip hit first, then take the focus (#2612). Notification to
                // assistive technology also runs after the `WM_SETFOCUS` inside `SetFocus`, so
                // taking the focus first would send FOCUS to the chip selected just before and
                // then once more to the chip that was pressed.
                let on_strip_or_chip = click_tab_strip_or_chip(hwnd, lparam);
                let _ = SetFocus(Some(hwnd));
                if on_strip_or_chip {
                    return LRESULT(0);
                }
                if let Some(state) = state_of(hwnd)
                    && let Some(geo) = image_geometry(hwnd, state)
                    && state.image.can_pan(geo.view, geo.image)
                {
                    let _ = SetCapture(hwnd);
                    state.pan_anchor = Some(geo.to_local(client_point(lparam)));
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if let Some(state) = state_of(hwnd)
                    && let Some(anchor) = state.pan_anchor
                    && let Some(geo) = image_geometry(hwnd, state)
                {
                    let now = geo.to_local(client_point(lparam));
                    state
                        .image
                        .pan(geo.view, geo.image, (now.0 - anchor.0, now.1 - anchor.1));
                    state.pan_anchor = Some(now);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                release_pan_grab(hwnd);
                LRESULT(0)
            }
            // The capture was taken away from outside (Alt+Tab, opening a modal, and so on).
            // `WM_LBUTTONUP` will not come anymore, so unless the grab is dropped here **the
            // picture moves just by the pointer coming over the pane next time**.
            WM_CAPTURECHANGED => {
                if let Some(state) = state_of(hwnd) {
                    state.pan_anchor = None;
                }
                LRESULT(0)
            }
            WM_LBUTTONDBLCLK => {
                // A quick second click on the tab strip or a chip is treated as the same operation
                // as the first (#1507). So that it does not become the zoom toggle of the image,
                // and so that rapid clicks on a chip are not missed.
                if click_tab_strip_or_chip(hwnd, lparam) {
                    return LRESULT(0);
                }
                if let Some(state) = state_of(hwnd)
                    && let Some(geo) = image_geometry(hwnd, state)
                {
                    let cursor = geo.to_local(client_point(lparam));
                    state.image.toggle_actual_size(geo.view, geo.image, cursor);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => on_mouse_wheel(hwnd, wparam, lparam),
            WM_VSCROLL => {
                if let Some(state) = state_of(hwnd) {
                    on_info_scroll_bar(hwnd, state, wparam);
                }
                LRESULT(0)
            }
            NFPV_INFO_SCROLL => {
                if let Some(op) = info_view::InfoScroll::from_wparam(wparam.0)
                    && let Some(state) = state_of(hwnd)
                    && let Some(layout) = details_layout_of(hwnd, state)
                {
                    let to = layout.scroll + op.distance(state.dpi, layout.page());
                    scroll_info_to(hwnd, state, &layout, to);
                }
                LRESULT(0)
            }
            // The background / text color of the child controls. The brush returned is the single
            // one the state holds (if it were created here, it could not be released before the
            // EDIT finishes painting, and would leak every time).
            //
            // **`WM_CTLCOLORSTATIC` is also accepted.** What a read-only (`ES_READONLY`) EDIT sends
            // to its parent is `WM_CTLCOLORSTATIC`, not `WM_CTLCOLOREDIT`, and the body is exactly
            // that case (`dialog_theme::on_ctl_color` branches by the same rule). Looking at only
            // one of them would color the input field of the search but make **only the body a
            // light plate in the OS default**.
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let ctl = HWND(lparam.0 as *mut _);
                match state_of_ref(hwnd) {
                    // Paint only our own children (the body and the input field of the search). To
                    // avoid collateral coloring with the same colors when a STATIC is added in
                    // the future.
                    Some(state) if state.owns_control(ctl) => {
                        let hdc = HDC(wparam.0 as *mut _);
                        SetTextColor(hdc, state.colors.text);
                        SetBkColor(hdc, state.colors.bg);
                        LRESULT(state.field_brush.0.0 as isize)
                    }
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                }
            }
            WM_COMMAND => {
                // Every time the search word changes, match again and jump to the next candidate
                // (incremental search).
                //
                // **Do not handle it on the spot; post it to ourselves.** `EN_CHANGE` is also
                // raised from `SetWindowTextW`, so if `set_content` clears the word while holding
                // `&mut HostState`, this would create a second `&mut` to the same state. If
                // posted, it runs after the outer borrow has ended.
                let id = (wparam.0 & 0xFFFF) as i32;
                let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
                if id == ID_FIND_INPUT && code == EN_CHANGE {
                    let _ = PostMessageW(Some(hwnd), NFPV_FIND_REQUERY, WPARAM(0), LPARAM(0));
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            NFPV_FIND_REQUERY => {
                find_step(hwnd, FindStep::Requery);
                LRESULT(0)
            }
            NFPV_SELECT_ALL => {
                if let Some(state) = state_of_ref(hwnd)
                    && state.shows_text()
                    && let Some(body) = state.text_body.as_ref()
                {
                    body.select_all();
                }
                LRESULT(0)
            }
            NFPV_CLEAR_BLOCK => {
                if let Some(state) = state_of_ref(hwnd)
                    && let Some(body) = state.text_body.as_ref()
                {
                    body.clear_block_selection();
                }
                LRESULT(0)
            }
            NFPV_BLOCK_STEP => {
                if let Some(step) = block_selection::BlockStep::from_wparam(wparam.0)
                    && let Some(state) = state_of_ref(hwnd)
                    && state.shows_text()
                    && let Some(body) = state.text_body.as_ref()
                {
                    body.extend_block_by(step);
                }
                LRESULT(0)
            }
            NFPV_CHIP_STEP => {
                if let Some(step) = info_view::ChipStep::from_wparam(wparam.0)
                    && let Some(state) = state_of(hwnd)
                    && let Some(stops) = chip_stops_of(hwnd, state)
                {
                    let cur = state.chip_focus.min(stops.len().saturating_sub(1));
                    let next = info_view::step_chip_focus(cur, stops.len(), step);
                    if next != state.chip_focus {
                        state.chip_focus = next;
                        let _ = InvalidateRect(Some(hwnd), None, true);
                    }
                }
                LRESULT(0)
            }
            NFPV_CHIP_ACTIVATE => {
                if let Some(state) = state_of_ref(hwnd)
                    && let Some((stop, _)) = selected_chip(hwnd, state)
                {
                    post_info_pane_chip(hwnd, state, stop);
                }
                LRESULT(0)
            }
            NFPV_CHIP_REMOVE => {
                if let Some(state) = state_of_ref(hwnd)
                    && let Some((_, Some(remove))) = selected_chip(hwnd, state)
                {
                    post_info_pane_chip(hwnd, state, remove);
                }
                LRESULT(0)
            }
            NFPV_OPEN_FIND => {
                open_find(hwnd);
                LRESULT(0)
            }
            NFPV_CLOSE_FIND => {
                close_find(hwnd);
                LRESULT(0)
            }
            NFPV_FIND_NEXT => {
                find_step(hwnd, FindStep::Next);
                LRESULT(0)
            }
            NFPV_FIND_PREV => {
                find_step(hwnd, FindStep::Prev);
                LRESULT(0)
            }
            // Rotation, flip and zoom of the image (#1488). Arrives from the key lane.
            NFPV_IMAGE_OP => {
                if let Some(op) = ImageOp::from_wparam(wparam) {
                    apply_image_op(hwnd, op);
                }
                LRESULT(0)
            }
            WM_CONTEXTMENU => {
                // **Connect to the menu regardless of the kind.** It used to be connected only
                // while text (#2002) or an image (#1488) was shown — because at the time, even if
                // the menu came up on an `IPreviewHandler` or the meta display, not one of the
                // items it carried could be chosen. In #1408 the advance (next / previous file)
                // was added, and that is an **operation on the cursor of the list, not on the
                // content being shown**, so that premise vanished. If left blocked, the only
                // entry for paging through a PDF would be "the command palette, which has no
                // default key" (confirmed on a real machine: the gate sits before the
                // controller-side branch, so fixing only that side would not make the
                // right-click arrive).
                //
                // What to put in is asked of the host again by the controller side, which then
                // branches (if the kind were put in here, it would disagree when the content is
                // replaced before the menu opens).
                //
                // The host has no `WindowState`, so the real handling is entrusted to the main
                // window. **Post an `AppMessage`, not a `WM_COMMAND`** — this is not a command but
                // "a right-click menu built at the pressed position", and raising one command id
                // would line up "Open the preview's right-click menu" in the command palette too.
                //
                // The destination is [`notify_target`], the same as the other notifications (it
                // reaches the main window both in the right dock and inside the floating window,
                // #1443).
                if let Some(target) = notify_target(hwnd) {
                    use crate::presentation::windows::main_window::app_message::{
                        AppMessage, PopupMenuKind, post_app_message,
                    };
                    post_app_message(
                        target,
                        AppMessage::ShowPopupMenu(PopupMenuKind::PreviewContext),
                    );
                }
                LRESULT(0)
            }
            // --- The worker of IPreviewHandler (#1363) ---
            handler_session::NFPV_HANDLER_DONE => {
                if let Some(state) = state_of(hwnd) {
                    on_handler_done(
                        hwnd,
                        state,
                        wparam.0 as handler_session::SessionId,
                        std::time::Instant::now(),
                    );
                }
                LRESULT(0)
            }
            WM_TIMER if wparam.0 == handler_session::HANDLER_WATCH_TIMER => {
                if let Some(state) = state_of(hwnd) {
                    on_handler_watch(hwnd, state, std::time::Instant::now());
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState;
                if !state_ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(state_ptr));
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Paints the Details tab off screen and copies it in one step (#3384). It is rebuilt on every write
/// to the file it shows, and painting straight to the window let the screen show the moment after
/// the background was filled, without the rows (measured: 5 of 708 captured frames). Falls back to
/// painting directly if the bitmap cannot be created.
unsafe fn paint_details_at_once(hwnd: HWND, hdc: HDC, state: &HostState) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
        if mem.is_invalid() || bmp.is_invalid() {
            paint_host(hwnd, hdc, state);
        } else {
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            paint_host(hwnd, mem, state);
            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
        }
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
    }
}

/// Paints the whole client area with the background color, draws the divider line at the left
/// edge, and then draws the content.
unsafe fn paint_host(hwnd: HWND, hdc: HDC, state: &HostState) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);

        // The background.
        let bg = CreateSolidBrush(state.colors.bg);
        FillRect(hdc, &rc, bg);
        let _ = DeleteObject(HGDIOBJ(bg.0));

        // The divider line at the left edge (1px). It is the boundary with the list, so only when
        // in the right dock (#1443).
        if state.docked {
            let border = CreateSolidBrush(state.colors.border);
            let border_rc = RECT {
                left: rc.left,
                top: rc.top,
                right: rc.left + 1,
                bottom: rc.bottom,
            };
            FillRect(hdc, &border_rc, border);
            let _ = DeleteObject(HGDIOBJ(border.0));
        }

        // The tab strip (#1507). Drawn before the content (before the early return while a
        // handler is shown).
        info_view::draw_tab_strip(hdc, &rc, state);
        if state.tab == SidePaneTab::Details {
            info_view::draw_info(hdc, &rc, state, GetFocus() == hwnd);
            return;
        }

        let pad = padding(state.dpi);
        let layout = layout_for(&rc, state);
        let content_rc = layout.content;
        let content_full = layout.content_full;
        let details_h = layout
            .details_top
            .map(|top| (rc.bottom - top).max(0))
            .unwrap_or(0);

        // While the handler is drawing, we do not draw the content ourselves (the child window
        // covers the client area). The painting of the background / divider line is done while
        // avoiding the handler child window's area, thanks to WS_CLIPCHILDREN. While waiting for
        // creation (before the holder is shown), "Loading…" keeps being drawn (#1363).
        if state.active_handler.as_ref().is_some_and(|h| h.shown) {
            return;
        }

        SetBkMode(hdc, TRANSPARENT);
        match &state.content {
            PreviewContent::Message(msg) => {
                draw_centered(hdc, &content_full, msg, state.colors.muted, None);
            }
            PreviewContent::Image(_) => {
                // The picture to draw is decided by `displayed_image` (#1488). If the orientation
                // was changed, the reordered DIB is returned and `ImageView` works with its actual
                // size, so both the fit and the clamp match as they are.
                if let Some((hbmp, iw, ih)) = state.displayed_image() {
                    draw_image(hdc, &content_rc, hbmp, (iw, ih), &state.image);
                }
            }
            // The body is drawn by the read-only EDIT child (#1362). If drawn over it here, the
            // inversion of the selection would be painted over by our own drawn characters.
            PreviewContent::Text(_) => {}
            PreviewContent::Meta {
                icon_path,
                title,
                lines,
            } => {
                draw_meta(
                    hdc,
                    &content_full,
                    &content_rc,
                    icon_path.as_deref(),
                    title,
                    lines,
                    &PaintCtx {
                        colors: &state.colors,
                        dpi: state.dpi,
                    },
                );
            }
            // Handler has already been converted by set_content into the host (an empty message on
            // success, the fallback meta on failure), so it does not remain in content. Nothing
            // is done, for exhaustiveness.
            PreviewContent::Handler { .. } => {}
        }

        // The strip of the find bar (#1362): the divider line on the top edge, the border of the
        // input field and the count at the right end. The input field itself is an EDIT child,
        // so it is not drawn here.
        if let (Some(strip), Some(input), Some(status_rc)) =
            (layout.find_strip, layout.find_input, layout.find_status)
            && let Some(find) = state.find.as_ref()
        {
            let sep = CreateSolidBrush(state.colors.border);
            let sep_rc = RECT {
                left: strip.left,
                top: strip.top,
                right: strip.right,
                bottom: strip.top + 1,
            };
            FillRect(hdc, &sep_rc, sep);
            // The border of the input field (1px). The EDIT is created without a border, so
            // without this the input field would melt into the background.
            let frame = RECT {
                left: input.left - 1,
                top: input.top - 1,
                right: input.right + 1,
                bottom: input.bottom + 1,
            };
            FrameRect(hdc, &frame, sep);
            let _ = DeleteObject(HGDIOBJ(sep.0));

            let status = find.status();
            let text = status.text();
            if !text.is_empty() {
                // Show that there is no match by color too (it would be overlooked in the same
                // dimmed color as the count).
                let color = match status {
                    FindStatus::NoMatches => state.colors.warning,
                    _ => state.colors.muted,
                };
                let old = state.fonts.ui.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
                SetTextColor(hdc, color);
                let mut rc_text = status_rc;
                crate::presentation::text_draw::draw_text(
                    hdc,
                    &text,
                    &mut rc_text,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
                if let Some(old) = old {
                    SelectObject(hdc, old);
                }
            }
        }

        // The details strip (#796): draw the divider line, then the labels / values in two
        // columns.
        if let Some(details) = &state.details {
            let strip_top = (rc.bottom - details_h).max(rc.top);
            // The divider line (horizontal, 1px; from the inside of the left-edge line to the right
            // edge).
            let sep = CreateSolidBrush(state.colors.border);
            let sep_rc = RECT {
                left: rc.left + 1,
                top: strip_top,
                right: rc.right,
                bottom: strip_top + 1,
            };
            FillRect(hdc, &sep_rc, sep);
            let _ = DeleteObject(HGDIOBJ(sep.0));

            let strip_rc = RECT {
                left: rc.left + 1 + pad,
                top: strip_top + pad,
                right: (rc.right - pad).max(rc.left + 1),
                bottom: (rc.bottom - pad).max(strip_top),
            };
            draw_details(
                hdc,
                &strip_rc,
                &details.title,
                details
                    .rows
                    .iter()
                    .map(|(l, v)| (l.as_str(), v.as_str(), false)),
                state.fonts.ui,
                &PaintCtx {
                    colors: &state.colors,
                    dpi: state.dpi,
                },
            );
        }
    }
}

/// Composites the image into the rectangle (`AlphaBlend` of PBGRA).
///
/// The destination rectangle is decided by [`ImageView`] (#1362). While fitting it is centered
/// keeping the aspect ratio; while zoomed it is a rectangle shifted by the zoom and the pan
/// offset.
///
/// **Draw after clipping to `area`.** `AlphaBlend` clips only outside the DC, so a picture that
/// sticks out of `area` by zooming would, as it is, overflow into the margin, the divider line at
/// the left edge and the strips below (the find bar / the details strip). While fitting, the
/// rectangle fits in the frame and no symptom appears, so **it breaks only when enlarged**.
unsafe fn draw_image(hdc: HDC, area: &RECT, hbmp: HBITMAP, size: (i32, i32), view: &ImageView) {
    unsafe {
        let (iw, ih) = size;
        if iw <= 0 || ih <= 0 {
            return;
        }
        let aw = (area.right - area.left).max(1);
        let ah = (area.bottom - area.top).max(1);
        let (ox, oy, dw, dh) = view.dest_rect((aw, ah), (iw, ih));
        // The coordinate system of `ImageView` has its origin at the top left of the content
        // rectangle, so the top left is added back when drawing.
        let dx = area.left + ox;
        let dy = area.top + oy;

        let mem = CreateCompatibleDC(Some(hdc));
        if mem.is_invalid() {
            return;
        }
        // From here until `SelectClipRgn(None)`, drawing to this DC is limited to the inside of
        // `area`.
        let clipped = SaveDC(hdc);
        IntersectClipRect(hdc, area.left, area.top, area.right, area.bottom);
        let old = SelectObject(mem, HGDIOBJ(hbmp.0));
        SetStretchBltMode(hdc, HALFTONE);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = AlphaBlend(hdc, dx, dy, dw, dh, mem, 0, 0, iw, ih, blend);
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
        // Restore the clip region and `SetStretchBltMode` together. The caller reuses the `hdc`
        // that `BeginPaint` returned, so leaving them here would drag in the drawing of the
        // following strips.
        let _ = RestoreDC(hdc, clipped);
    }
}

/// The meta display: draws the icon (if any) + the title + the info lines, centered.
unsafe fn draw_meta(
    hdc: HDC,
    full: &RECT,
    area: &RECT,
    icon_path: Option<&std::path::Path>,
    title: &str,
    lines: &[String],
    ctx: &PaintCtx,
) {
    unsafe {
        let (colors, dpi) = (ctx.colors, ctx.dpi);
        let icon = icon_size(dpi);
        let cx = (full.left + full.right) / 2;
        let mut y = area.top + (area.bottom - area.top) / 3;

        if let Some(path) = icon_path
            && draw_system_icon(hdc, path, cx - icon / 2, y, icon)
        {
            y += icon + padding(dpi);
        }

        // The title (normal color).
        let title_rc = RECT {
            left: area.left,
            top: y,
            right: area.right,
            bottom: y + line_height(dpi) * 2,
        };
        draw_centered(hdc, &title_rc, title, colors.text, None);
        y = title_rc.bottom;

        // The info lines (dimmed).
        for line in lines {
            let lr = RECT {
                left: area.left,
                top: y,
                right: area.right,
                bottom: y + line_height(dpi),
            };
            draw_centered(hdc, &lr, line, colors.muted, None);
            y = lr.bottom;
        }
    }
}

/// Draws the system icon (of a real local file). Returns `true` on success.
unsafe fn draw_system_icon(hdc: HDC, path: &std::path::Path, x: i32, y: i32, size: i32) -> bool {
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::UI::Shell::{SHGFI_ICON, SHGFI_LARGEICON};
    use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx};
    unsafe {
        let (ok, info) = crate::infrastructure::system_icon::shell_file_info(
            path,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok == 0 || info.hIcon.is_invalid() {
            return false;
        }
        let drawn = DrawIconEx(hdc, x, y, info.hIcon, size, size, 0, None, DI_NORMAL).is_ok();
        let _ = DestroyIcon(info.hIcon);
        drawn
    }
}

/// Centered single-line text (for messages / info lines).
unsafe fn draw_centered(hdc: HDC, area: &RECT, text: &str, color: COLORREF, font: Option<HFONT>) {
    unsafe {
        let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        SetTextColor(hdc, color);
        let mut rc = *area;
        crate::presentation::text_draw::draw_text(
            hdc,
            text,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
    }
}

/// A click on the tab strip or on the chips of the Details tab (#1507). The common body of
/// `WM_LBUTTONDOWN` and `WM_LBUTTONDBLCLK` (the second click, which arrives as a double click, is
/// made the same operation as the first). Returns `true` if handled.
///
/// - Tab strip: if the tab hit differs from the current one, posts the switch to the main window
///   (the host has no `WindowState`). Neither pan nor zoom toggle is started on the strip.
/// - Chips: finds the hit from the same placement as the drawing.
unsafe fn click_tab_strip_or_chip(hwnd: HWND, lparam: LPARAM) -> bool {
    // SAFETY: Called only from the window procedure (the UI thread). The state `state_of` returns
    // belongs to this window.
    unsafe {
        let Some(state) = state_of(hwnd) else {
            return false;
        };
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let (x, y) = client_point(lparam);
        if info_view::in_tab_strip(&rc, state.dpi, y) {
            if let Some(hit) = info_view::tab_at(&rc, state.dpi, x, y)
                && hit != state.tab
            {
                post_info_pane_select(hwnd, hit);
            }
            return true;
        }
        // Measure the placement only once and use it for both the hit test and the key selection
        // position.
        if let Some(layout) = info_view::chip_layout(hwnd, &rc, state)
            && let Some(chip) = info_view::chip_at(&layout, x, y)
        {
            // Move the key selection to the pressed chip too (Remove(i) is the stop of Open(i)).
            let own = match chip.kind {
                info_view::ChipKind::Remove(i) => info_view::ChipKind::Open(i),
                kind => kind,
            };
            if let Some(pos) = info_view::chip_stops(&layout)
                .iter()
                .position(|c| c.kind == own)
            {
                state.chip_focus = pos;
            }
            post_info_pane_chip(hwnd, state, chip);
            return true;
        }
        false
    }
}

/// Of the tag chips of the Details tab, the stops that can be chosen by keys (#2611). `None` if
/// there is no tag field on the Details tab.
///
/// Built from the same placement as the drawing and the hit test ([`info_view::chip_layout`]).
unsafe fn chip_stops_of(hwnd: HWND, state: &HostState) -> Option<Vec<info_view::ChipRect>> {
    let mut rc = RECT::default();
    // SAFETY: A valid window handle and a RECT to write into.
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let layout = unsafe { info_view::chip_layout(hwnd, &rc, state) }?;
    Some(info_view::chip_stops(&layout))
}

/// The selected stop and the rectangle of its "×" (`Some` only when it is `Open(i)` and the
/// placement has `Remove(i)`). `None` if there is no stop at all.
unsafe fn selected_chip(
    hwnd: HWND,
    state: &HostState,
) -> Option<(info_view::ChipRect, Option<info_view::ChipRect>)> {
    let mut rc = RECT::default();
    // SAFETY: A valid window handle and a RECT to write into.
    let _ = unsafe { GetClientRect(hwnd, &mut rc) };
    let layout = unsafe { info_view::chip_layout(hwnd, &rc, state) }?;
    let stops = info_view::chip_stops(&layout);
    let stop = *stops.get(state.chip_focus.min(stops.len().saturating_sub(1)))?;
    let remove = match stop.kind {
        info_view::ChipKind::Open(i) => layout
            .iter()
            .find(|c| c.kind == info_view::ChipKind::Remove(i))
            .copied(),
        _ => None,
    };
    Some((stop, remove))
}

/// What is passed to the key handling (whether there are chips, whether the selected one has a
/// "×") (#2611).
unsafe fn chip_key_state(hwnd: HWND, state: &HostState) -> (bool, bool) {
    match unsafe { selected_chip(hwnd, state) } {
        Some((_, remove)) => (true, remove.is_some()),
        None => (false, false),
    }
}

/// Draws the detail information (the heading + two columns of label / value) from the top left
/// (#796). The caller has already selected the UI font.
unsafe fn draw_details<'a>(
    hdc: HDC,
    area: &RECT,
    title: &str,
    rows: impl IntoIterator<Item = (&'a str, &'a str, bool)>,
    font: Option<HFONT>,
    ctx: &PaintCtx,
) {
    unsafe {
        let colors = ctx.colors;
        let old = font.map(|f| SelectObject(hdc, HGDIOBJ(f.0)));
        let lh = line_height(ctx.dpi);
        let title_h = lh + lh / 3;
        let mut y = area.top;

        // The heading (file name, one line, ellipsis at the end).
        let title_rc = RECT {
            left: area.left,
            top: y,
            right: area.right,
            bottom: y + title_h,
        };
        draw_line_ellipsis(hdc, &title_rc, title, colors.text, false);
        y += title_h;

        // The width of the label column (leaving room for the value on the right).
        let avail = (area.right - area.left).max(1);
        let label_w = (avail / 3).clamp(0, avail - 1);
        for (label, value, is_path) in rows {
            if y + lh > area.bottom {
                break;
            }
            let label_rc = RECT {
                left: area.left,
                top: y,
                right: area.left + label_w,
                bottom: y + lh,
            };
            draw_line_ellipsis(hdc, &label_rc, label, colors.muted, false);
            let value_rc = RECT {
                left: area.left + label_w,
                top: y,
                right: area.right,
                bottom: y + lh,
            };
            draw_line_ellipsis(hdc, &value_rc, value, colors.text, is_path);
            y += lh;
        }
        if let Some(old) = old {
            SelectObject(hdc, old);
        }
    }
}

/// Draws single-line text left-aligned with an ellipsis at the end (`…`) (for the heading /
/// label / value of the details strip). With `is_path` the middle is shortened first
/// (`DT_PATH_ELLIPSIS`) so the file name at the end stays visible; the end ellipsis still applies
/// when even the name does not fit.
unsafe fn draw_line_ellipsis(hdc: HDC, area: &RECT, text: &str, color: COLORREF, is_path: bool) {
    unsafe {
        SetTextColor(hdc, color);
        let mut rc = *area;
        let base = DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS;
        let format = if is_path {
            base | DT_PATH_ELLIPSIS
        } else {
            base
        };
        crate::presentation::text_draw::draw_text(hdc, text, &mut rc, format);
    }
}

/// Whether the destination of `WM_MOUSEWHEEL` should be redirected to "the window under the
/// cursor" (the rule of [`retarget_wheel`]).
///
/// The wheel goes to the window that holds the focus by specification, so the directions that
/// involve the preview must be fixed in **both** ways.
///
/// - `under_is_pane`: the wheel was turned over the pane while the list had the focus → bring it
///   to this side (the same pattern as #1257).
/// - `current_is_pane`: **the wheel was turned outside the pane while the preview had the focus →
///   return it to the other side.** This direction became reachable only after the pane could take
///   the focus in #1362; without it, after clicking the body, the body would scroll even when
///   the wheel is turned over the list.
///
/// **`same_top_level` applies to both directions.** `DispatchMessage` cannot deliver to a window of
/// another thread, so the moment another top-level window is made the destination, that wheel
/// silently vanishes. Since the pane is recognized by its class name, "the pane is under the
/// cursor" can be true even for **the pane of a NextFiler in another process**, so letting only
/// the bring-over side pass would leave a route to the loss (a review finding of PR#2001).
fn should_retarget_wheel(under_is_pane: bool, current_is_pane: bool, same_top_level: bool) -> bool {
    same_top_level && (under_is_pane || current_is_pane)
}

/// Whether `hwnd` is the preview pane (the host itself, or its child EDIT).
fn is_preview_pane(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    crate::presentation::accessibility::bar::is_class(hwnd, CLASS_NAME)
        || unsafe { GetParent(hwnd) }.is_ok_and(|parent| {
            crate::presentation::accessibility::bar::is_class(parent, CLASS_NAME)
        })
}

/// Redirects the destination of `WM_MOUSEWHEEL` to "the window under the cursor" (#1362).
///
/// **Called for every message from the message loop (`MainWindow::run`).** This is the only place
/// that decides the destination, and the `WM_MOUSEWHEEL` handler on the host side may assume that
/// "it reached me = the cursor is over me". The reason and the shape are the same as the tab bar
/// ([`retarget_wheel`] of #1257), but the difference is that **there are two directions**
/// ([`should_retarget_wheel`]).
///
/// The redirect target is **the window directly under the cursor itself**. Over the EDIT of the
/// body it goes to the EDIT and scrolls as it is; over the margin or an image it goes to the host
/// and becomes zoom / pan.
///
/// [`retarget_wheel`]: crate::presentation::components::tab_control::retarget_wheel
pub(crate) fn retarget_wheel(message: &mut MSG) {
    if message.message != WM_MOUSEWHEEL {
        return;
    }
    // The coordinates of the wheel are screen coordinates.
    let pt = POINT {
        x: (message.lParam.0 & 0xFFFF) as i16 as i32,
        y: ((message.lParam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    let under_cursor = unsafe { WindowFromPoint(pt) };
    if under_cursor.0.is_null() || under_cursor == message.hwnd {
        return;
    }
    let same_top_level =
        unsafe { GetAncestor(under_cursor, GA_ROOT) == GetAncestor(message.hwnd, GA_ROOT) };
    if should_retarget_wheel(
        is_preview_pane(under_cursor),
        is_preview_pane(message.hwnd),
        same_top_level,
    ) {
        message.hwnd = under_cursor;
    }
}

// ─── Layout and input (#1362) ────────────────────────────────────────────────

/// The result of allocating the client area of the host to the content, the find bar and the
/// details strip.
///
/// **The allocation is shared by `WM_PAINT` and the placement of the children
/// ([`layout_children`]).** If computed separately, a mismatch such as "the EDIT of the body
/// shrank but the background is painted at the previous height" appears the moment the find bar
/// is opened. It deals only with plain [`RECT`]s that do not touch Win32, so it can be unit
/// tested.
///
/// `RECT` does not implement `Eq`, so only `PartialEq` is derived.
#[derive(Debug, Clone, Copy, PartialEq)]
struct HostLayout {
    /// The rectangle where the content (image, text) is placed (inside the margin). The EDIT of
    /// the body is also fitted here.
    content: RECT,
    /// The frame for centering (message, meta). Inside by the width of the left-edge divider
    /// line.
    content_full: RECT,
    /// The strip of the find bar (only while it is open).
    find_strip: Option<RECT>,
    /// The input field of the find bar.
    find_input: Option<RECT>,
    /// The count display of the find bar.
    find_status: Option<RECT>,
    /// The top edge of the details strip (only when it has details).
    details_top: Option<i32>,
}

/// The height of the find bar strip (top and bottom padding + one line).
fn find_strip_height(dpi: u32) -> i32 {
    line_height(dpi) + padding(dpi)
}

/// The width reserved for the count display (`3 / 17`).
fn find_status_width(dpi: u32) -> i32 {
    88 * dpi as i32 / 96
}

/// The image pan amount for one line of the wheel (logical px at 96 DPI); a notch pans the lines
/// set in Windows, scaled once per notch ([`scaled_notch_distance`]).
const PAN_LINE: i32 = 16;

/// Allocates the client rectangle to each region.
///
/// From the bottom: the details strip → the find bar → the content. If neither exists, the content
/// uses the whole client area.
fn compute_layout(
    client: &RECT,
    dpi: u32,
    details_rows: Option<usize>,
    find_open: bool,
) -> HostLayout {
    let pad = padding(dpi);
    let details_h = details_rows
        .map(|rows| details_region_height(dpi, rows))
        .unwrap_or(0);
    let details_top = (details_h > 0).then(|| (client.bottom - details_h).max(client.top));

    // The find bar is stacked above the details strip.
    let find_bottom = details_top.unwrap_or(client.bottom);
    let find_h = if find_open { find_strip_height(dpi) } else { 0 };
    let find_top = (find_bottom - find_h).max(client.top);
    let content_bottom = if find_h > 0 { find_top } else { find_bottom };

    let (find_strip, find_input, find_status) = if find_h > 0 {
        let strip = RECT {
            left: client.left + 1,
            top: find_top,
            right: client.right,
            bottom: find_bottom,
        };
        let inner_top = strip.top + pad / 2;
        let inner_bottom = (strip.bottom - pad / 2).max(inner_top);
        let status_w = find_status_width(dpi);
        // Always reserve at least the left half of the strip for the input field (so it is not
        // squeezed out by the count in a narrow pane).
        let input_right = (strip.right - pad - status_w).max(strip.left + pad);
        let input = RECT {
            left: strip.left + pad,
            top: inner_top,
            right: input_right,
            bottom: inner_bottom,
        };
        let status = RECT {
            left: (input.right + pad / 2).min(strip.right),
            top: inner_top,
            right: (strip.right - pad).max(input.right),
            bottom: inner_bottom,
        };
        (Some(strip), Some(input), Some(status))
    } else {
        (None, None, None)
    };

    // Clamp the content area on **both sides**. Since #796 only the right and bottom edges were
    // clamped, but when the pane is squashed with the splitter (width 0) the left edge overtakes
    // the right edge and the rectangle inverts. For drawing alone, `DrawTextW` got by drawing
    // nothing, but this rectangle is now also used for the placement of the EDIT of the body
    // (#1362), so consistency is ensured here.
    let content_right = (client.right - pad).max(client.left + 1);
    let content_bottom_inner = (content_bottom - pad).max(client.top);
    HostLayout {
        content: RECT {
            left: (client.left + 1 + pad).min(content_right),
            top: (client.top + pad).min(content_bottom_inner),
            right: content_right,
            bottom: content_bottom_inner,
        },
        content_full: RECT {
            left: client.left + 1,
            top: client.top,
            right: client.right,
            bottom: content_bottom,
        },
        find_strip,
        find_input,
        find_status,
        details_top,
    }
}

/// Finds the allocation from the current state.
unsafe fn layout_of(hwnd: HWND, state: &HostState) -> HostLayout {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    layout_for(&rc, state)
}

/// Allocates, with [`compute_layout`], the body of the client rectangle excluding the tab strip
/// (#1507). The single point through which the drawing (`paint_host`) and the placement of the
/// children (`layout_of`) draw the same allocation.
fn layout_for(client: &RECT, state: &HostState) -> HostLayout {
    compute_layout(
        &info_view::body_client(client, state.dpi),
        state.dpi,
        state.details.as_ref().map(|d| d.rows.len()),
        state.find.as_ref().is_some_and(|f| f.is_open()),
    )
}

/// A mutable reference to the state held in `GWLP_USERDATA`.
///
/// # Safety
/// Call it only on the UI thread, and use up the returned reference within the handling of one
/// message (it is serialized with `WM_PAINT` / `set_content`, so no exclusion is needed).
unsafe fn state_of<'a>(hwnd: HWND) -> Option<&'a mut HostState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut HostState;
    (!ptr.is_null()).then(|| unsafe { &mut *ptr })
}

/// The shared-reference version of [`state_of`].
///
/// # Safety
/// Same as [`state_of`].
unsafe fn state_of_ref<'a>(hwnd: HWND) -> Option<&'a HostState> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const HostState;
    (!ptr.is_null()).then(|| unsafe { &*ptr })
}

/// Extracts the client coordinates from the `LPARAM` of a mouse message.
fn client_point(lparam: LPARAM) -> (i32, i32) {
    (
        (lparam.0 & 0xFFFF) as i16 as i32,
        ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    )
}

/// The geometry needed for operating the image preview (#1362).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImageGeometry {
    /// The size of the content rectangle (= the "frame" of zoom and pan).
    view: (i32, i32),
    /// The size of the image itself.
    image: (i32, i32),
    /// The top left of the content rectangle (client coordinates).
    ///
    /// The coordinate system of [`ImageView`] has its origin at the top left of the content
    /// rectangle, so the mouse position that arrives in client coordinates is passed after
    /// subtracting this with [`ImageGeometry::to_local`].
    origin: (i32, i32),
}

impl ImageGeometry {
    /// Moves client coordinates to content-rectangle-local ones.
    fn to_local(self, client: (i32, i32)) -> (i32, i32) {
        (client.0 - self.origin.0, client.1 - self.origin.1)
    }
}

/// Returns the geometry only while an image is shown. `None` for anything but an image (= there is
/// no zoom or pan).
unsafe fn image_geometry(hwnd: HWND, state: &HostState) -> Option<ImageGeometry> {
    // Take the dimensions from **the picture being drawn now** (#1488). If this returned the
    // original width and height after a 90-degree rotation, the picture would be rotated while
    // only the fit and the pan limits stayed as before the rotation.
    let (_, iw, ih) = state.displayed_image()?;
    let layout = unsafe { layout_of(hwnd, state) };
    let c = layout.content;
    Some(ImageGeometry {
        view: (c.right - c.left, c.bottom - c.top),
        image: (iw, ih),
        origin: (c.left, c.top),
    })
}

/// Changes the orientation / zoom of the image (#1488). **The merge point of keys and commands is
/// this one function.**
///
/// The return value is "whether it was actually applied". When no image is shown or the DIB could
/// not be created, it returns `false`, and the caller (the controller) shows the reason in a
/// toast.
///
/// # Safety
/// Same as [`state_of`] (call it only on the UI thread, serialized with `WM_PAINT`).
unsafe fn apply_image_op(hwnd: HWND, op: ImageOp) -> bool {
    unsafe {
        // **Drop the grab before taking hold of the state.** A route that types `]` in the middle
        // of a drag really exists — the capture does not stop the keyboard, so this message
        // arrives even with the button held down. If only [`HostState::pan_anchor`] were cleared
        // here, the release condition of `WM_LBUTTONUP` ("if the mark was set") would become
        // false and **no one would let go of the capture**. From then on every click would be
        // absorbed by this host, and neither the list nor the tree could be pressed.
        release_pan_grab(hwnd);
        let Some(state) = state_of(hwnd) else {
            return false;
        };
        if !state.shows_image() {
            return false;
        }
        if op.changes_orientation() {
            let before = state.orientation;
            state.orientation = match op {
                ImageOp::RotateLeft => before.rotate_ccw(),
                ImageOp::RotateRight => before.rotate_cw(),
                ImageOp::FlipHorizontal => before.flip_horizontal(),
                _ => before.flip_vertical(),
            };
            if !rebuild_rotated(state) {
                // If it could not be created, **return the orientation too**. If only the
                // orientation were advanced here, later operations would be composed from an
                // orientation that disagrees with "the picture actually visible".
                state.orientation = before;
                let _ = rebuild_rotated(state);
                return false;
            }
            // When the orientation changes, the width and height of the picture are swapped. The
            // previous zoom and pan position lose what they pointed to, so return to fit.
            state.image.reset();
        } else {
            let Some(geo) = image_geometry(hwnd, state) else {
                return false;
            };
            match op {
                ImageOp::ActualSize => state.image.set_actual_size(geo.view, geo.image),
                _ => state.image.reset(),
            }
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
        true
    }
}

/// Drops the drag-pan grab, and releases the capture if it was held (#1488).
///
/// **The mark ([`HostState::pan_anchor`]) and the capture are always dropped as a pair.** If there
/// were a route that cleared only one, the release condition of `WM_LBUTTONUP` would become false,
/// the capture would remain, and from then on every click would be absorbed by this host. There
/// are several places that drop the grab (releasing the button, changing the orientation, the
/// content being replaced), so it is gathered at this one place.
///
/// **`ReleaseCapture` raises `WM_CAPTURECHANGED` synchronously** (the same nature as #838). Inside
/// it, [`state_of`] creates a second `&mut HostState`, so call it **after closing the borrow that
/// drops the mark**.
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn release_pan_grab(hwnd: HWND) {
    // Close the block to end the borrow, then `ReleaseCapture`.
    let had_grab = {
        match unsafe { state_of(hwnd) } {
            Some(state) => state.pan_anchor.take().is_some(),
            None => false,
        }
    };
    if had_grab {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
}

/// Rebuilds the DIB reordered to match [`HostState::orientation`].
///
/// For the identity orientation it puts `None` so that the original image is drawn as it is (no
/// second image is held). The return value is success or failure, and on failure it returns
/// `false` without touching the state (so that the caller can roll the orientation back).
unsafe fn rebuild_rotated(state: &mut HostState) -> bool {
    unsafe {
        if state.orientation.is_identity() {
            state.rotated = None;
            return true;
        }
        let PreviewContent::Image(bmp) = &state.content else {
            state.rotated = None;
            return false;
        };
        let (src_w, src_h) = (bmp.width(), bmp.height());
        let src = match read_dib_pixels(
            HBITMAP(bmp.hbitmap() as *mut core::ffi::c_void),
            src_w,
            src_h,
        ) {
            Some(p) => p,
            None => return false,
        };
        let pixels = state.orientation.transform_pbgra(&src, src_w, src_h);
        if pixels.is_empty() {
            return false;
        }
        let (ow, oh) = state.orientation.output_size(src_w, src_h);
        match create_pbgra_dib(&pixels, ow, oh) {
            // The assignment `Drop`s the old handle (the release is at the one place in
            // `OwnedDib` only).
            Some(dib) => {
                state.rotated = Some(dib);
                true
            }
            None => false,
        }
    }
}

/// Reads out the pixels of a DIB section (32bpp, read **as top-down by decision**).
///
/// ## The vertical orientation cannot be known from `GetObjectW` (measured)
///
/// Even for a DIB created with `CreateDIBSection` with a negative `biHeight` (= top-down), the
/// `dsBm.bmHeight` and `dsBmih.biHeight` of the `DIBSECTION` that `GetObjectW` returns are
/// **both positive** (`bmHeight = 3` / `biHeight = 3` for a 4×3 DIB). GDI normalizes the sign, so
/// **an implementation that tells the orientation from the sign reads it as "always bottom-up"
/// and returns every row upside down.**
///
/// The implementation of #1488 was first written in that form, and a branch meant as a defense
/// "in case a DIB from another route is passed" **fired all the time, and the rotated picture was
/// upside down every time**. It went unnoticed until a round-trip test was added, and not one
/// unit test failed (because the pure function side of the reordering was correct).
///
/// There are only two sources it reads, and both create the DIB with a negative `biHeight`
/// (`wic_image::decode_image_to_dib` and [`create_pbgra_dib`]). If a bottom-up DIB were passed it
/// would come out upside down, but **since it cannot be told apart, writing that it is "told
/// apart" does more harm.**
///
/// The row padding (`bmWidthBytes`) is read from the declaration. It does not matter at 32bpp,
/// but hard-coding it would shift by one row each when a DIB of another bpp is grabbed.
unsafe fn read_dib_pixels(hbmp: HBITMAP, width: i32, height: i32) -> Option<Vec<u32>> {
    unsafe {
        if width <= 0 || height <= 0 {
            return None;
        }
        let mut ds = DIBSECTION::default();
        let written = GetObjectW(
            HGDIOBJ(hbmp.0),
            std::mem::size_of::<DIBSECTION>() as i32,
            Some(&mut ds as *mut _ as *mut core::ffi::c_void),
        );
        if written != std::mem::size_of::<DIBSECTION>() as i32
            || ds.dsBm.bmBits.is_null()
            || ds.dsBmih.biBitCount != 32
            || ds.dsBm.bmWidth != width
            // GDI drops the sign of the orientation and returns a positive value (see the doc), so
            // compare here as a magnitude as well.
            || ds.dsBm.bmHeight.unsigned_abs() != height.unsigned_abs()
        {
            return None;
        }
        let stride = usize::try_from(ds.dsBm.bmWidthBytes).ok()?;
        if stride < (width as usize).checked_mul(4)? {
            return None;
        }
        let total = stride.checked_mul(height as usize)?;
        let bytes = std::slice::from_raw_parts(ds.dsBm.bmBits as *const u8, total);
        let mut out = Vec::with_capacity((width as usize) * (height as usize));
        for y in 0..height as usize {
            let start = y * stride;
            for x in 0..width as usize {
                let p = start + x * 4;
                out.push(u32::from_le_bytes([
                    bytes[p],
                    bytes[p + 1],
                    bytes[p + 2],
                    bytes[p + 3],
                ]));
            }
        }
        Some(out)
    }
}

/// Creates a top-down 32bpp PBGRA DIB and writes `pixels` into it.
///
/// It has the same format as the original image, so the drawing side can composite with
/// `AlphaBlend` (`AC_SRC_ALPHA`) as before.
unsafe fn create_pbgra_dib(pixels: &[u32], width: i32, height: i32) -> Option<OwnedDib> {
    unsafe {
        if width <= 0 || height <= 0 || pixels.len() < (width as usize) * (height as usize) {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // negative = top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            bmiColors: [RGBQUAD::default(); 1],
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        // Wrap later failures in `OwnedDib` before returning too (the handle does not leak even
        // with an early return midway).
        let dib = OwnedDib {
            hbitmap,
            width,
            height,
        };
        if bits.is_null() {
            return None;
        }
        let count = (width as usize) * (height as usize);
        let dst = std::slice::from_raw_parts_mut(bits as *mut u32, count);
        dst.copy_from_slice(&pixels[..count]);
        Some(dib)
    }
}

/// Decides whether to show or hide the children according to the kind of content, and places
/// them again.
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn sync_children(hwnd: HWND, state: &HostState) {
    // Show the EDIT of the body only while text is shown. If it remained over an image, the meta
    // display or an IPreviewHandler, it would become an empty input field covering the content.
    if let Some(body) = state.text_body.as_ref() {
        body.set_visible(state.shows_text() && state.tab == SidePaneTab::Preview);
    }
    unsafe { layout_children(hwnd, state) };
}

/// Fits the child controls to the current allocation.
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn layout_children(hwnd: HWND, state: &HostState) {
    let layout = unsafe { layout_of(hwnd, state) };
    if let Some(body) = state.text_body.as_ref() {
        body.set_bounds(&layout.content);
    }
    if let (Some(find), Some(input)) = (state.find.as_ref(), layout.find_input) {
        find.set_bounds(&input);
    }
}

/// One operation of the search. Every one goes through the same three stages: "match → choose
/// a candidate → select in the body".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindStep {
    /// The word changed (at every keystroke). Search again from the position currently looked at.
    Requery,
    /// To the next candidate.
    Next,
    /// To the previous candidate.
    Prev,
}

/// Opens the find bar (`/`). Does nothing when no text is shown.
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn open_find(hwnd: HWND) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    // While an image or a PDF is shown, there is no body to search. Without rejecting it here, the
    // opened bar would remain hitting nothing (the key side also stops consuming the key with the
    // same decision).
    if !state.shows_text() {
        return;
    }
    if state.find.is_none() {
        return;
    }
    // Build the table for matching here (#2002). The cost proportional to the length of the body
    // (measured 7.4 ms/MiB) is paid **only once, when opening**, and later keystrokes only scan.
    ensure_find_index(state);
    if let Some(find) = state.find.as_mut() {
        find.open();
    }
    unsafe {
        // The content area shrinks by the bar, so place everything again, the EDIT of the body
        // included, and then repaint. **Move the focus after the placement** — the input field
        // just after opening is still 0×0, and moving the focus first would put the caret outside
        // the frame.
        layout_children(hwnd, state);
        if let Some(find) = state.find.as_ref() {
            find.focus_input();
        }
        let _ = InvalidateRect(Some(hwnd), None, true);
        // If the previous word remains, show its candidates at the moment of opening.
        find_step(hwnd, FindStep::Requery);
    }
}

/// If the table for matching ([`search::BodyIndex`]) does not exist, builds it from the body
/// being shown now (#2002).
///
/// **The source it is built from must be the normalized body that `PreviewContent::Text` holds,
/// as it is.** It is the same single string that `set_content` poured into the EDIT, and if it
/// were built from a different string, the selection would land in a different place of the body
/// (the convention of #1362). It is not built while something other than text is shown.
fn ensure_find_index(state: &mut HostState) {
    if state.find_index.is_some() {
        return;
    }
    if let PreviewContent::Text(body) = &state.content {
        state.find_index = Some(search::BodyIndex::build(body));
    }
}

/// Closes the find bar and returns the focus to the body (`Esc`).
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn close_find(hwnd: HWND) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    match state.find.as_mut() {
        Some(find) if find.is_open() => find.close(),
        // An `Esc` while not open is not swallowed (the caller decides, for example to return to
        // the list).
        _ => return,
    }
    // The table is held only while the bar is open (#2002). For a body read in full it exceeds
    // 50MiB, so release it when closing.
    state.find_index = None;
    // Return the focus to the body so that it is not left behind in the closed bar.
    if let Some(body) = state.text_body.as_ref() {
        body.set_focus();
    }
    unsafe {
        layout_children(hwnd, state);
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

/// Executes one operation of the search and selects the range found in the body.
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn find_step(hwnd: HWND, step: FindStep) {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return;
    };
    // **Do nothing if not open. This comes before building the table** (#2002). `EN_CHANGE` is
    // also raised by the `SetWindowTextW` of `FindBar::close` (clearing the word), so in the
    // reverse order "build a table for the body right after closing, and drop it immediately"
    // would happen every time (59 ms for an 8MiB body).
    if !state.find.as_ref().is_some_and(|f| f.is_open()) {
        return;
    }
    // Build the table if it does not exist — but **currently this is not reached**. `open_find`
    // always builds it when opening, and `set_content` drops the table and closes the bar as a
    // pair, so "open ⇒ the table exists" is maintained. It is kept as insurance for when that
    // invariant breaks; without it, with the table `None`, `find_step` would silently do nothing
    // (appearing as the search not responding).
    ensure_find_index(state);
    {
        // The table of the body (`find_index`), the search state (`find`) and the EDIT
        // (`text_body`) are touched at the same time, so borrow them separately per field.
        let HostState {
            find_index,
            find,
            text_body,
            ..
        } = &mut *state;
        let Some(body) = find_index.as_ref() else {
            return;
        };
        // That it is open was confirmed above.
        let Some(find) = find.as_mut() else {
            return;
        };
        let (sel_start, sel_end) = text_body.as_ref().map(|b| b.selection()).unwrap_or((0, 0));
        let found = match step {
            // While the word is being extended we want to stay on the same candidate, so search
            // from the **start** of the selection.
            FindStep::Requery => {
                find.recompute(body, sel_start);
                find.current_match()
            }
            // Next searches from the **end** of the selection. Searching from the start would pick
            // the currently selected candidate itself again and not advance.
            FindStep::Next => find.go_next(body, sel_end),
            FindStep::Prev => find.go_prev(body, sel_start),
        };
        if let (Some(m), Some(edit)) = (found, text_body.as_ref()) {
            edit.select(m.start, m.end);
        }
    }
    // Redraw the count display (`3 / 17`). While text is shown, the EDIT covers the content area,
    // so even invalidating the whole repaints only the bar and the border.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// The wheel. On the Details tab it scrolls the rows. For an image, `Ctrl` zooms and without it
/// pans vertically; for the body, it is left to the scrolling of the EDIT itself.
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn on_mouse_wheel(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(state) = (unsafe { state_of(hwnd) }) else {
        return LRESULT(0);
    };
    // A high-resolution wheel sends a delta of less than one notch, so handle it as a ratio rather
    // than branching by the number of steps.
    let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
    let ctrl = (wparam.0 & MK_CONTROL.0 as usize) != 0;

    // The Details tab scrolls its rows (#3382). It has no image and no body, so nothing below
    // applies to it. `Ctrl`+wheel does nothing there.
    if state.tab == SidePaneTab::Details {
        if !ctrl && let Some(layout) = unsafe { details_layout_of(hwnd, state) } {
            let notch = wheel_scroll_distance(wheel_lines(), state.dpi, layout.page());
            let (pixels, rest) = wheel_pixels(delta, notch, state.info_wheel_rest);
            state.info_wheel_rest = rest;
            unsafe { scroll_info_to(hwnd, state, &layout, layout.scroll - pixels) };
        }
        return LRESULT(0);
    }

    // **The coordinates of the wheel are screen coordinates** (unlike the other mouse messages).
    let (sx, sy) = client_point(lparam);
    let screen = POINT { x: sx, y: sy };

    // Reached here = the cursor is over this pane. The decision of the destination is taken over
    // in both directions by [`retarget_wheel`] of the message loop, so "forward if outside" is not
    // held here (deciding in two places would make the directions disagree when only one is
    // fixed).
    if let Some(geo) = unsafe { image_geometry(hwnd, state) } {
        let mut pt = screen;
        unsafe {
            let _ = ScreenToClient(hwnd, &mut pt);
        }
        let cursor = geo.to_local((pt.x, pt.y));
        if ctrl {
            let factor = image_view::ZOOM_STEP.powf(delta as f64 / WHEEL_DELTA as f64);
            state.image.zoom_at(geo.view, geo.image, cursor, factor);
        } else {
            let notch = scaled_notch_distance(wheel_lines(), PAN_LINE, state.dpi, geo.view.1);
            // The wheel is turned off in Windows: nothing pans and no rest is kept.
            if notch == 0 {
                return LRESULT(0);
            }
            let (pixels, rest) = wheel_pixels(delta, notch, state.image_wheel_rest);
            state.image_wheel_rest = rest;
            state.image.pan(geo.view, geo.image, (0, pixels));
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        return LRESULT(0);
    }

    // Forward the body to the EDIT so that the pane under the cursor scrolls (`retarget_wheel`
    // redirects the destination here so that it can be scrolled even when the host does not have
    // the focus).
    if state.shows_text()
        && let Some(body) = state.text_body.as_ref()
    {
        unsafe {
            SendMessageW(body.hwnd(), WM_MOUSEWHEEL, Some(wparam), Some(lparam));
        }
    }
    LRESULT(0)
}

/// How far one notch of the wheel scrolls the rows of the Details tab, for the setting
/// [`wheel_lines`]. However many lines are set, a notch does not skip past a page.
fn wheel_scroll_distance(lines: u32, dpi: u32, page: i32) -> i32 {
    notch_distance(
        lines,
        line_height(dpi),
        info_view::InfoScroll::PageDown.distance(dpi, page),
    )
}

/// Creates the scroll bar of the Details tab, hidden.
fn create_info_scroll_bar(parent: HWND) -> Option<HWND> {
    // SAFETY: `parent` is the live host window, created on this thread.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("SCROLLBAR"),
            w!(""),
            WS_CHILD | WS_CLIPSIBLINGS | WINDOW_STYLE(SBS_VERT as u32),
            0,
            0,
            0,
            0,
            Some(parent),
            None,
            None,
            None,
        )
    }
    .inspect_err(|e| log::warn!("preview: failed to create the details scroll bar: {e}"))
    .ok()
}

/// The placement of the body of the Details tab, for the current size of the window.
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn details_layout_of(hwnd: HWND, state: &HostState) -> Option<info_view::DetailsLayout> {
    let mut rc = RECT::default();
    // SAFETY: A valid window handle and a RECT to write into.
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
        info_view::details_layout(hwnd, &rc, state)
    }
}

/// Matches the scroll bar of the Details tab to the current placement: its position, its range and
/// whether it is shown at all. Called whenever the content, the size, the DPI or the tab changes.
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn sync_info_scroll_bar(hwnd: HWND, state: &HostState) {
    let Some(bar) = state.info_scroll_bar else {
        return;
    };
    unsafe {
        let layout = details_layout_of(hwnd, state);
        let Some((layout, rc)) = layout.and_then(|l| l.scroll_bar.map(|rc| (l, rc))) else {
            let _ = ShowWindow(bar, SW_HIDE);
            return;
        };
        let _ = MoveWindow(
            bar,
            rc.left,
            rc.top,
            rc.right - rc.left,
            rc.bottom - rc.top,
            true,
        );
        set_info_scroll_bar(bar, &layout, layout.scroll);
        let _ = ShowWindow(bar, SW_SHOW);
    }
}

/// Sets the range, the page and the position of the scroll bar.
fn set_info_scroll_bar(bar: HWND, layout: &info_view::DetailsLayout, position: i32) {
    let page = layout.page().max(0);
    let info = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
        nMin: 0,
        nMax: page + layout.max_scroll - 1,
        nPage: page as u32,
        nPos: position,
        ..Default::default()
    };
    // SAFETY: `bar` is the live child control of the host.
    unsafe {
        SetScrollInfo(bar, SB_CTL, &info, true);
    }
}

/// Scrolls the rows of the Details tab to `to`, limited to their range. **The wheel, the keys and
/// the scroll bar all end up here.**
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn scroll_info_to(
    hwnd: HWND,
    state: &mut HostState,
    layout: &info_view::DetailsLayout,
    to: i32,
) {
    let to = to.clamp(0, layout.max_scroll);
    if to == layout.scroll {
        return;
    }
    state.info_scroll = to;
    if let Some(bar) = state.info_scroll_bar {
        set_info_scroll_bar(bar, layout, to);
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), Some(&layout.rows_rect()), false);
    }
}

/// `WM_VSCROLL` from the scroll bar of the Details tab.
///
/// # Safety
/// Same as [`state_of`] (on the UI thread only).
unsafe fn on_info_scroll_bar(hwnd: HWND, state: &mut HostState, wparam: WPARAM) {
    use info_view::InfoScroll;
    let Some(layout) = (unsafe { details_layout_of(hwnd, state) }) else {
        return;
    };
    let code = (wparam.0 & 0xFFFF) as i32;
    let dpi = state.dpi;
    let step = |op: InfoScroll| layout.scroll + op.distance(dpi, layout.page());
    let to = match code {
        c if c == SB_LINEUP.0 => step(InfoScroll::LineUp),
        c if c == SB_LINEDOWN.0 => step(InfoScroll::LineDown),
        c if c == SB_PAGEUP.0 => step(InfoScroll::PageUp),
        c if c == SB_PAGEDOWN.0 => step(InfoScroll::PageDown),
        c if c == SB_TOP.0 => 0,
        c if c == SB_BOTTOM.0 => layout.max_scroll,
        // 16 bits are enough for the position: the rows are limited in number.
        c if c == SB_THUMBTRACK.0 || c == SB_THUMBPOSITION.0 => (wparam.0 >> 16) as u16 as i32,
        _ => return,
    };
    unsafe { scroll_info_to(hwnd, state, &layout, to) };
}

/// The height of the details strip (top and bottom padding + heading + rows × row height).
fn details_region_height(dpi: u32, rows: usize) -> i32 {
    let lh = line_height(dpi);
    let pad = padding(dpi);
    let title_h = lh + lh / 3;
    pad + title_h + rows as i32 * lh + pad
}

fn padding(dpi: u32) -> i32 {
    PADDING * dpi as i32 / 96
}

fn line_height(dpi: u32) -> i32 {
    20 * dpi as i32 / 96
}

fn icon_size(dpi: u32) -> i32 {
    META_ICON_SIZE * dpi as i32 / 96
}

// ─── IPreviewHandler hosting (#849 / #1363) ─────────────────────────────

/// What is needed to start displaying with a handler ([`PreviewContent::Handler`] minus the file
/// path. The loader holds the path).
struct HandlerStart {
    clsid: u128,
    tempdir: Option<tempfile::TempDir>,
    loading: String,
    fallback: Box<PreviewContent>,
    unresponsive_fallback: Box<PreviewContent>,
}

/// Receives the client rectangle of the host and creates a loader (a fake is returned in tests).
type LoaderFactory = Box<dyn FnOnce(RECT) -> Box<dyn handler_session::HandlerLoader>>;

/// A display request that hit the limit and was held back (#2482). The rectangle at the start
/// should match the pane at that time, so the loader is not created; only how to create it is
/// kept.
struct PendingHandler {
    req: HandlerStart,
    loader: LoaderFactory,
}

/// Starts creating the handler on a worker thread, and returns the content to show in the
/// meantime (#1363).
///
/// For a handler that did not respond (a quarantined CLSID), it returns `unresponsive_fallback`
/// without starting a thread. If creation of the same handler is already running up to the limit,
/// it holds the request back without starting a thread and returns "Loading…" (#2482;
/// [`resume_pending`] starts it later). When a thread could not be started, `fallback`.
fn start_handler(
    host: HWND,
    state: &mut HostState,
    req: HandlerStart,
    loader: impl FnOnce(RECT) -> Box<dyn handler_session::HandlerLoader> + 'static,
    now: std::time::Instant,
) -> PreviewContent {
    use handler_session::Begin;

    state.pending_handler = None;
    match state.handler_sessions.begin(req.clsid, now) {
        Begin::Start(id) => spawn_session(host, state, id, req, loader),
        Begin::Quarantined => {
            log::debug!("preview: handler quarantined clsid={:032x}", req.clsid);
            *req.unresponsive_fallback
        }
        Begin::Deferred => {
            log::debug!("preview: handler deferred clsid={:032x}", req.clsid);
            let loading = PreviewContent::Message(req.loading.clone());
            state.pending_handler = Some(PendingHandler {
                req,
                loader: Box::new(loader),
            });
            loading
        }
    }
}

/// Advances the held-back request upon the settling of the earlier one (#2482). Called after
/// `on_handler_done` / `on_handler_watch`.
fn resume_pending(host: HWND, state: &mut HostState, now: std::time::Instant) {
    use handler_session::Pending;

    match state.handler_sessions.poll_pending(now) {
        Pending::Idle | Pending::Waiting => {}
        Pending::Start(id) => {
            let Some(PendingHandler { req, loader }) = state.pending_handler.take() else {
                // The table and the handle are set and dropped at the same time, so this does not
                // happen. Even if it did, there would be nothing to start.
                state.handler_sessions.abandon(id);
                return;
            };
            log::debug!("preview: deferred handler starts id={id}");
            state.content = spawn_session(host, state, id, req, loader);
            // Redraw in case a thread could not be started and it became `fallback` (if it stays
            // "Loading…", it is just the same picture).
            // SAFETY: Only requests a repaint of our own window.
            unsafe {
                let _ = InvalidateRect(Some(host), None, true);
            }
            if state.active_handler.is_none() {
                notify_settled(host);
            }
        }
        Pending::Quarantined => {
            if let Some(PendingHandler { req, .. }) = state.pending_handler.take() {
                log::debug!(
                    "preview: deferred handler quarantined clsid={:032x}",
                    req.clsid
                );
                state.content = *req.unresponsive_fallback;
            }
            // SAFETY: Only requests a repaint of our own window.
            unsafe {
                let _ = InvalidateRect(Some(host), None, true);
            }
            notify_settled(host);
        }
    }
}

/// Starts the worker for the `id` placed in the table, and returns the content to show in the
/// meantime. If it could not be started, removes it from the table and returns `fallback`.
fn spawn_session(
    host: HWND,
    state: &mut HostState,
    id: handler_session::SessionId,
    req: HandlerStart,
    loader: impl FnOnce(RECT) -> Box<dyn handler_session::HandlerLoader>,
) -> PreviewContent {
    use handler_session::{HandlerSession, post_done_to};

    let HandlerStart {
        clsid: _,
        tempdir,
        loading,
        fallback,
        unresponsive_fallback,
    } = req;
    let mut rect = RECT::default();
    // SAFETY: Only reads the client rectangle of our own window from the UI thread.
    unsafe {
        let _ = GetClientRect(host, &mut rect);
    }
    // Pass only the part below the tab strip (#1507) to the handler.
    let rect = info_view::body_client(&rect, state.dpi);
    match HandlerSession::start(id, loader(rect), tempdir, post_done_to(host, id)) {
        Ok(session) => {
            state.active_handler = Some(HostedHandler {
                session,
                fallback: Some(fallback),
                unresponsive_fallback: Some(unresponsive_fallback),
                shown: false,
            });
            arm_watch(host, state);
            PreviewContent::Message(loading)
        }
        Err(e) => {
            log::warn!("preview: failed to spawn handler worker: {e}");
            // Remove it from the deadline table too. If left, the completion never arrives and that
            // CLSID is quarantined permanently.
            state.handler_sessions.abandon(id);
            *fallback
        }
    }
}

/// The worker finished creation ([`handler_session::NFPV_HANDLER_DONE`]).
fn on_handler_done(
    host: HWND,
    state: &mut HostState,
    id: handler_session::SessionId,
    now: std::time::Instant,
) {
    use handler_session::{DoneAction, Outcome};

    let ok = match state.active_handler.as_ref() {
        Some(h) if h.session.id() == id => h.session.outcome() == Outcome::Ok,
        // A session after it was released. It is not shown whether it succeeded or not, so it is
        // enough to tell the table only that it "came back" (for an abandoned one, the quarantine
        // is lifted).
        _ => false,
    };
    let action = state.handler_sessions.on_done(id, ok);
    log::debug!("preview: handler done id={id} ok={ok} action={action:?}");
    match action {
        DoneAction::Show => {
            let dpi = state.dpi;
            if let Some(h) = state.active_handler.as_mut() {
                h.shown = true;
                let mut rc = RECT::default();
                // SAFETY: Only reads the client rectangle of our own window from the UI thread.
                unsafe {
                    let _ = GetClientRect(host, &mut rc);
                }
                // Send the rectangle again before showing, so that it fits even if the size of the
                // pane changed during creation.
                h.session.set_bounds(info_view::body_client(&rc, dpi));
                h.session.show();
                // If the focus came to the pane while loading, pass it to the handler once it is
                // shown (`WM_SETFOCUS` is not passed on before showing, so catch up here).
                // SAFETY: Only reads the focus owner from the UI thread.
                if unsafe { GetFocus() } == host {
                    h.session.set_focus();
                }
            }
        }
        DoneAction::Fallback => {
            log::debug!("preview: handler failed id={id}; showing fallback");
            let fallback = state
                .active_handler
                .take()
                .and_then(|mut h| h.fallback.take());
            if let Some(content) = fallback {
                state.content = *content;
            }
            // SAFETY: Only requests a repaint of our own window.
            unsafe {
                let _ = InvalidateRect(Some(host), None, true);
            }
        }
        DoneAction::Discard => {}
    }
    if matches!(action, DoneAction::Show | DoneAction::Fallback) {
        notify_settled(host);
    }
    // If the earlier one came back and a slot opened, start the held-back request (#2482).
    resume_pending(host, state, now);
    stop_watch_if_idle(host, state);
}

/// The deadline watch ([`handler_session::HANDLER_WATCH_TIMER`]).
fn on_handler_watch(host: HWND, state: &mut HostState, now: std::time::Instant) {
    if let Some(id) = state.handler_sessions.on_tick(now) {
        log::debug!("preview: handler timed out id={id}; showing unresponsive fallback");
        // The session that should be shown did not respond. Drop the handle (hide the holder and
        // post Unload; if the worker comes back, pick it up and clean up) and switch to the
        // unresponsive display.
        if let Some(mut h) = state.active_handler.take_if(|h| h.session.id() == id)
            && let Some(content) = h.unresponsive_fallback.take()
        {
            state.content = *content;
        }
        // SAFETY: Only requests a repaint of our own window.
        unsafe {
            let _ = InvalidateRect(Some(host), None, true);
        }
        notify_settled(host);
    }
    // If the earlier one passed its deadline and was quarantined, the held-back request also falls
    // to the unresponsive display (#2482).
    resume_pending(host, state, now);
    stop_watch_if_idle(host, state);
}

/// Arms the deadline watch. **If already armed, it is not armed again** — `SetTimer` with the
/// same ID resets the elapsed time to 0, so if selections keep being sent faster than the watch
/// interval, `WM_TIMER` never fires, and loads past their deadline are not quarantined while
/// dangling threads pile up (PR review P2).
fn arm_watch(host: HWND, state: &mut HostState) {
    if state.watch_armed {
        return;
    }
    state.watch_armed = true;
    #[cfg(test)]
    {
        state.watch_arm_count += 1;
    }
    // SAFETY: A timer on our own window.
    unsafe {
        SetTimer(
            Some(host),
            handler_session::HANDLER_WATCH_TIMER,
            handler_session::HANDLER_WATCH_INTERVAL_MS,
            None,
        );
    }
}

fn stop_watch_if_idle(host: HWND, state: &mut HostState) {
    if state.watch_armed && !state.handler_sessions.is_watching() {
        state.watch_armed = false;
        // SAFETY: Only stops the timer of our own window.
        unsafe {
            let _ = KillTimer(Some(host), handler_session::HANDLER_WATCH_TIMER);
        }
    }
}

/// The name of the pane that corresponds to the tab being shown (#2618). It is aligned with the
/// names in the menu ("Details Pane", "Preview Pane"). While [Preview] is shown, the tab strip
/// does not appear in MSAA (see the head of the `accessible` module), so this name is the only
/// thing that tells assistive technology which one is being shown.
fn pane_accessible_name(tab: SidePaneTab) -> String {
    match tab {
        SidePaneTab::Details => crate::fl!("acc-name-info-pane"),
        SidePaneTab::Preview => crate::fl!("acc-name-preview-pane"),
    }
}

#[cfg(test)]
thread_local! {
    /// The number of `EVENT_OBJECT_NAMECHANGE` sent on this thread (#2618). A WinEvent cannot be
    /// received from a test, so it is counted right after sending, to assert "send only when it
    /// changes".
    pub(super) static NAME_CHANGES_SENT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// On a click of the tab strip, tells the main window which tab to switch to (#1507).
///
/// `WM_COMMAND` is not used (raising a command id would line it up in the command palette too).
/// The real work of switching (canceling jobs, releasing the content, updating the persisted
/// state) is done by the side that has the `WindowState`.
fn post_info_pane_select(host: HWND, tab: SidePaneTab) {
    use crate::presentation::windows::main_window::app_message::InfoPaneAction;
    post_info_pane_action(host, InfoPaneAction::SelectTab(tab));
}

/// Tells the main window about a click on a tag chip of the Details tab (#1507).
///
/// "+" is an operation that opens a popup, but **here it only posts, without opening** (so as not
/// to enter a modal loop on a route that holds `&mut WindowState`, #1725). The anchor is the
/// bottom left of "+" converted to screen coordinates.
fn post_info_pane_chip(host: HWND, state: &HostState, chip: info_view::ChipRect) {
    use crate::presentation::windows::main_window::app_message::InfoPaneAction;
    use info_view::ChipKind;
    let tag_id = |index: usize| {
        state
            .info
            .as_ref()
            .and_then(|info| info.tags.as_ref())
            .and_then(|section| section.tags.get(index))
            .map(|tag| crate::domain::tag::TagId::new(tag.id.clone()))
    };
    let action = match chip.kind {
        ChipKind::Open(i) => tag_id(i).map(InfoPaneAction::OpenTag),
        ChipKind::Remove(i) => tag_id(i).map(InfoPaneAction::RemoveTag),
        ChipKind::Add => {
            let mut anchor = POINT {
                x: chip.rect.left,
                y: chip.rect.bottom,
            };
            // SAFETY: A valid window handle and a POINT to write into.
            let _ = unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(host, &mut anchor) };
            Some(InfoPaneAction::AddTag {
                screen_x: anchor.x,
                screen_y: anchor.y,
            })
        }
    };
    if let Some(action) = action {
        post_info_pane_action(host, action);
    }
}

fn post_info_pane_action(
    host: HWND,
    action: crate::presentation::windows::main_window::app_message::InfoPaneAction,
) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    if let Some(top) = notify_target(host) {
        post_app_message(top, AppMessage::InfoPaneAction(action));
    }
}

/// Tells the main window that the creation of the handler has settled (to recount the slideshow
/// interval).
fn notify_settled(host: HWND) {
    use crate::presentation::windows::main_window::app_message::{AppMessage, post_app_message};
    if let Some(top) = notify_target(host) {
        post_app_message(top, AppMessage::PreviewHandlerSettled);
    }
}

/// The destination of notifications from the host (`AppMessage`) = the main window (#1443).
///
/// **Follow with `GA_ROOTOWNER`, not `GA_ROOT`.** In the right dock the host is a direct child of
/// the main window, so either reaches the main window, but inside the floating window
/// ([`super::preview_window`]) `GA_ROOT` returns the floating window itself, and a post to a
/// window without a `WindowState` silently vanishes. `GA_ROOTOWNER`, which follows the parents to
/// the end and then goes on to the owner, reaches the main window in either container.
pub(crate) fn notify_target(host: HWND) -> Option<HWND> {
    // SAFETY: Only looks up the ancestor.
    let top = unsafe { GetAncestor(host, GA_ROOTOWNER) };
    (!top.0.is_null() && top != host).then_some(top)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::theme::{AccentColors, SystemColors};
    use windows::Win32::Graphics::Gdi::{GetObjectW, LOGFONTW};
    use windows::Win32::UI::WindowsAndMessaging::GetClassInfoW;

    fn light() -> PreviewColors {
        PreviewColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT), false)
    }

    fn dark() -> PreviewColors {
        PreviewColors::from_tokens(&ColorTokens::new(true, AccentColors::DEFAULT), true)
    }

    /// A synthetic system color scheme close to high-contrast black. It looks only at the
    /// derivation rule, without depending on `GetSysColor`.
    fn high_contrast_sys() -> SystemColors {
        SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        }
    }

    fn high_contrast() -> PreviewColors {
        PreviewColors::from_tokens(&ColorTokens::high_contrast(high_contrast_sys()), false)
    }

    /// The sum of the channels. Used only to see the direction of light and dark (`COLORREF` =
    /// 0x00BBGGRR).
    fn brightness(c: COLORREF) -> u32 {
        (c.0 & 0xFF) + ((c.0 >> 8) & 0xFF) + ((c.0 >> 16) & 0xFF)
    }

    #[test]
    fn every_palette_separates_the_face_from_what_is_drawn_on_it() {
        // The core of the acceptance criteria: in every mode, the placeholder's text and divider
        // line must not be buried in the face.
        for (name, colors) in [
            ("light", light()),
            ("dark", dark()),
            ("hc", high_contrast()),
        ] {
            assert_ne!(
                colors.bg, colors.text,
                "{name}: body text same color as the background"
            );
            assert_ne!(
                colors.bg, colors.muted,
                "{name}: auxiliary text same color as the background"
            );
            assert_ne!(
                colors.bg, colors.border,
                "{name}: divider line same color as the background"
            );
        }
    }

    #[test]
    fn dark_mode_darkens_the_face_and_lightens_the_text() {
        // The original defect was "a white face remains in dark mode". The face is darker than
        // light, and the text moves to the lighter side.
        assert!(brightness(dark().bg) < brightness(light().bg));
        assert!(brightness(dark().text) > brightness(light().text));
    }

    #[test]
    fn high_contrast_is_a_plain_copy_of_the_system_colors() {
        // Do not bring custom colors into high contrast. There is no decoration and no multi-valued
        // state distinguishable only by color, so using the tokens (= a copy of `GetSysColor`) as
        // they are is enough.
        let sys = high_contrast_sys();
        let hc = high_contrast();
        assert_eq!(hc.bg, sys.window);
        assert_eq!(hc.text, sys.window_text);
        // The auxiliary text is not dimmed either (the moment it is dimmed, the meaning of high
        // contrast is gone).
        assert_eq!(hc.muted, sys.window_text);
        assert_eq!(hc.border, sys.window_text);
    }

    /// The `lfHeight` of a live font. `None` if the handle has already been released.
    fn font_height(font: HFONT) -> Option<i32> {
        let mut lf = LOGFONTW::default();
        let read = unsafe {
            GetObjectW(
                HGDIOBJ(font.0),
                std::mem::size_of::<LOGFONTW>() as i32,
                Some(&mut lf as *mut LOGFONTW as *mut _),
            )
        };
        (read > 0).then_some(lf.lfHeight)
    }

    #[test]
    fn update_dpi_rebuilds_both_fonts_at_the_new_scale() {
        // The original defect was "fixed at the DPI at creation". Both fonts are rebuilt at the new
        // scale.
        let mut fonts = HostFonts::for_dpi(96);
        let (mono, ui) = (fonts.mono.expect("mono"), fonts.ui.expect("ui"));
        assert_eq!(font_height(mono), Some(-13));
        // The UI is Body of the same type ramp as the list (14px, #1507). At 13px only the
        // Japanese that fell to the font-linked face swelled, and the sizes of the label and the
        // value did not match.
        assert_eq!(font_height(ui), Some(-14));

        fonts.update_dpi(144);
        assert_eq!(
            font_height(fonts.mono.expect("mono")),
            Some(-(13 * 144 / 96))
        );
        assert_eq!(font_height(fonts.ui.expect("ui")), Some(-(14 * 144 / 96)));
    }

    #[test]
    fn dropping_the_fonts_releases_both_handles() {
        // The backing for the acceptance criterion "GDI handles do not increase even when the DPI
        // is switched repeatedly". The replacement is `*self = …`, so the release of the old
        // handles is unified into this Drop.
        let fonts = HostFonts::for_dpi(96);
        let (mono, ui) = (fonts.mono.expect("mono"), fonts.ui.expect("ui"));
        drop(fonts);
        // After the release GetObjectW fails (it is read right after, so there is no window for the
        // handle value to be reused).
        assert_eq!(font_height(mono), None);
        assert_eq!(font_height(ui), None);
    }

    #[test]
    fn dpi_moves_the_layout_not_only_the_glyph_size() {
        // The reason for distributing the DPI. If it were only the text size, a repaint would be
        // enough, but the margin, the icon, the row height and the details strip height (= the
        // bottom edge of the content area, `content_bottom`) also move, so without following it the
        // boundary shifts.
        assert!(padding(144) > padding(96));
        assert!(icon_size(144) > icon_size(96));
        assert!(line_height(144) > line_height(96));
        assert!(details_region_height(144, 3) > details_region_height(96, 3));
    }

    /// The class cursor is an arrow (#1746).
    ///
    /// If `hCursor` is NULL, `DefWindowProc` does not call `SetCursor` on `WM_SETCURSOR`, and the
    /// cursor shape from just before entering this window remains. The pane is always at the right
    /// edge of the client area = touching the right resize border of the window, so an
    /// `IDC_SIZEWE` that entered from the border stayed across the whole pane. It reads the class
    /// registration directly without creating a window, so neither a theme nor an owner window is
    /// needed. The symptom itself is checked by an in-app verification that carries a real cursor.
    #[test]
    fn preview_host_class_has_the_arrow_cursor() {
        ensure_class_registered();
        let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let mut wc = WNDCLASSW::default();
        unsafe { GetClassInfoW(Some(instance.into()), CLASS_NAME, &mut wc) }
            .expect("the class of the preview host is registered");
        let arrow = unsafe { LoadCursorW(None, IDC_ARROW) }.expect("IDC_ARROW");
        assert_eq!(
            wc.hCursor, arrow,
            "unless the class cursor is an arrow, a resize cursor from the right resize border stays in the pane"
        );
    }

    /// The class has `CS_DBLCLKS` (#1362).
    ///
    /// Without it `WM_LBUTTONDBLCLK` **never arrives** and becomes two quick `WM_LBUTTONDOWN`s.
    /// Only the fit ⇄ actual size toggle of the image becomes unresponsive while taking the focus
    /// by clicking still works, so it looks like "the double-click implementation is bad".
    #[test]
    fn preview_host_class_receives_double_clicks() {
        ensure_class_registered();
        let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
        let mut wc = WNDCLASSW::default();
        unsafe { GetClassInfoW(Some(instance.into()), CLASS_NAME, &mut wc) }
            .expect("the class of the preview host is registered");
        assert!(
            wc.style.contains(CS_DBLCLKS),
            "without CS_DBLCLKS a double click becomes two WM_LBUTTONDOWNs"
        );
    }

    // ─── The destination of the wheel (#1362) ──────────────────────────────────────

    /// The distance of a notch follows the Windows setting up to a page (#3382).
    #[test]
    fn the_details_wheel_follows_the_setting() {
        let line = line_height(96);
        let page = 10 * line;
        for (lines, expected) in [
            (0, 0),
            (1, line),
            (3, 3 * line),
            (100, 9 * line),
            (u32::MAX, 9 * line),
        ] {
            assert_eq!(wheel_scroll_distance(lines, 96, page), expected, "{lines}");
        }
    }

    /// A notch sent in small parts pans the image as far as a whole one (#3385).
    #[test]
    fn small_wheel_rotations_pan_the_image_by_a_notch() {
        use crate::presentation::wheel::test_support;
        use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, HWND_MESSAGE};

        /// The wheel needs only the size of the image.
        #[derive(Debug)]
        struct Tall;
        impl PreviewBitmap for Tall {
            fn hbitmap(&self) -> isize {
                0
            }
            fn width(&self) -> i32 {
                100
            }
            fn height(&self) -> i32 {
                1000
            }
        }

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
        let mut host = PreviewHost::create(parent, light()).expect("preview host");
        host.update_dpi(96);
        unsafe { MoveWindow(host.hwnd, 0, 0, 300, 300, false) }.expect("resize");
        host.set_tab(SidePaneTab::Preview);
        host.set_content(PreviewContent::Image(Box::new(Tall)));
        let geo = unsafe { image_geometry(host.hwnd, &*host.state) }.expect("geometry");
        // Larger than the frame and away from both ends, so that it can pan both ways.
        let state = host.state;
        unsafe {
            (*state).image.zoom_at(geo.view, geo.image, (0, 0), 10.0);
            (*state).image.pan(geo.view, geo.image, (0, -300));
        }
        test_support::assert_small_rotations_add_up(host.hwnd, 3 * PAN_LINE, || {
            -unsafe { (*state).image.dest_rect(geo.view, geo.image) }.1
        });
        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// A notch pans the image by the lines set in Windows (16 px each) up to the height of the
    /// frame (#3417). With the wheel turned off nothing pans and Ctrl+wheel still zooms.
    #[test]
    fn the_image_pan_follows_the_setting() {
        use crate::presentation::wheel::{WHEEL_PAGESCROLL, test_support};
        use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, HWND_MESSAGE};

        #[derive(Debug)]
        struct Tall;
        impl PreviewBitmap for Tall {
            fn hbitmap(&self) -> isize {
                0
            }
            fn width(&self) -> i32 {
                100
            }
            fn height(&self) -> i32 {
                1000
            }
        }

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
        let mut host = PreviewHost::create(parent, light()).expect("preview host");
        host.update_dpi(96);
        unsafe { MoveWindow(host.hwnd, 0, 0, 300, 110, false) }.expect("resize");
        host.set_tab(SidePaneTab::Preview);
        host.set_content(PreviewContent::Image(Box::new(Tall)));
        let geo = unsafe { image_geometry(host.hwnd, &*host.state) }.expect("geometry");
        let state = host.state;
        // Larger than the frame and away from both ends, so that it can pan both ways.
        unsafe {
            (*state).image.zoom_at(geo.view, geo.image, (0, 0), 10.0);
            (*state).image.pan(geo.view, geo.image, (0, -300));
        }
        let line = PAN_LINE;
        let page = geo.view.1;
        assert_eq!(3 * line, 48, "3 lines are the 48 px a notch always was");
        assert!(
            3 * line < page && page < 10 * line,
            "page {page}, line {line}"
        );
        let top = move || -unsafe { (*state).image.dest_rect(geo.view, geo.image) }.1;
        let send = |delta: i32, keys: usize| unsafe {
            SendMessageW(
                host.hwnd,
                WM_MOUSEWHEEL,
                Some(WPARAM(((delta as i16 as u16 as usize) << 16) | keys)),
                Some(LPARAM(0)),
            );
        };
        for lines in [0, 1, 3, 10, WHEEL_PAGESCROLL] {
            test_support::set_wheel_lines(lines);
            let expected = match lines {
                WHEEL_PAGESCROLL => page,
                _ => (lines as i32 * line).min(page),
            };
            for sign in [-1, 1] {
                unsafe { (*state).image_wheel_rest = 0 };
                let before = top();
                send(sign * 120, 0);
                assert_eq!(
                    top(),
                    before - sign * expected,
                    "{lines} lines, direction {sign}"
                );
            }
        }
        // Turned off: Ctrl+wheel still zooms.
        test_support::set_wheel_lines(0);
        let size = move || unsafe { (*state).image.dest_rect(geo.view, geo.image) }.3;
        let before = size();
        send(120, MK_CONTROL.0 as usize);
        assert_ne!(size(), before, "Ctrl+wheel zooms");
        drop(host);
        let _ = unsafe { DestroyWindow(parent) };
    }

    /// The redirection of the wheel exists in **both directions**.
    ///
    /// With only one (outside → pane), after clicking the body and handing over the focus, the body
    /// would scroll even when the wheel is turned over the list (a review finding of PR#2001). All
    /// 8 combinations of the table are pinned so that a change dropping either direction fails.
    #[test]
    fn the_wheel_is_retargeted_in_both_directions() {
        // (the pane is under the cursor, the current destination is the pane, same top level) →
        // whether to redirect
        let cases = [
            // The cursor is over the pane → bring it to this side (the same pattern as #1257).
            ((true, false, true), true),
            ((true, true, true), true),
            // The cursor is outside and the destination is the pane → return it to the other side
            // (the direction newly reached in #1362).
            ((false, true, true), true),
            // If neither is the pane, do not touch it (do not change the meaning of the routes of
            // other controls).
            ((false, false, true), false),
            // **Do not touch any combination that involves another top-level window.**
            // Regardless of direction (if only the bring-over side were let through, the
            // destination would move to the pane of a NextFiler in another process and the wheel
            // would vanish).
            ((true, false, false), false),
            ((true, true, false), false),
            ((false, true, false), false),
            ((false, false, false), false),
        ];
        for ((under, current, same), expected) in cases {
            assert_eq!(
                should_retarget_wheel(under, current, same),
                expected,
                "under_is_pane={under} current_is_pane={current} same_top_level={same}"
            );
        }
    }

    /// The destination is never handed to another top-level window (including another process) —
    /// **regardless of direction**.
    ///
    /// `DispatchMessage` cannot deliver to a window of another thread, so the moment it is made the
    /// destination, that wheel silently vanishes. Since the pane is recognized by its class name,
    /// "the pane is under the cursor" can be true even for **the pane of a NextFiler in another
    /// process**, so the bring-over side needs the same gate.
    ///
    /// This check used to look at only one combination, `current_is_pane`, and passed while being
    /// **narrower than the range its name claims** (a review finding of PR#2001). The two
    /// combinations on the `under_is_pane` side are added.
    #[test]
    fn the_wheel_never_leaves_this_top_level_window() {
        for (under, current) in [(false, true), (true, false), (true, true)] {
            assert!(
                !should_retarget_wheel(under, current, false),
                "under_is_pane={under} current_is_pane={current}: handed to another window"
            );
        }
    }

    // ─── Layout (#1362) ────────────────────────────────────────────────────

    const DPI: u32 = 96;

    fn client() -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: 300,
            bottom: 400,
        }
    }

    /// The allocation when there is neither a find bar nor details is the same as before #796 (a
    /// non-regression test).
    ///
    /// The expected values are written not as an expression but as "the client rectangle minus the
    /// margin". Written as an expression, it would be a copy of `compute_layout`, and would pass
    /// even if both broke in the same direction.
    #[test]
    fn a_bare_pane_gives_the_whole_client_to_the_content() {
        let rc = client();
        let l = compute_layout(&rc, DPI, None, false);
        assert_eq!(l.content.top, PADDING);
        assert_eq!(l.content.bottom, 400 - PADDING);
        assert_eq!(
            l.content.left,
            1 + PADDING,
            "inside by the left divider line"
        );
        assert_eq!(l.content.right, 300 - PADDING);
        assert_eq!(l.find_strip, None);
        assert_eq!(l.details_top, None);
    }

    /// Opening the find bar **shrinks the content area by its height**.
    ///
    /// If this drifts, the EDIT of the body sinks under the bar and hides the input field (the
    /// drawing does not overwrite the bar, so the symptom is "the input field is invisible but
    /// keystrokes still work").
    #[test]
    fn opening_the_find_bar_shrinks_the_content_by_its_height() {
        let rc = client();
        let closed = compute_layout(&rc, DPI, None, false);
        let open = compute_layout(&rc, DPI, None, true);
        let strip = open.find_strip.expect("when open there is a bar");
        assert_eq!(
            closed.content.bottom - open.content.bottom,
            find_strip_height(DPI),
            "it shrinks by exactly the height of the bar"
        );
        assert_eq!(strip.top, open.content.bottom + PADDING);
        assert_eq!(
            strip.bottom, rc.bottom,
            "without details the bar reaches the bottom edge"
        );
    }

    /// When both the details strip and the find bar exist, they are stacked from the bottom in the
    /// order details → search → content.
    #[test]
    fn the_find_bar_sits_between_the_content_and_the_details_strip() {
        let rc = client();
        let l = compute_layout(&rc, DPI, Some(3), true);
        let strip = l.find_strip.expect("the bar");
        let details_top = l.details_top.expect("the details");
        assert_eq!(details_top, rc.bottom - details_region_height(DPI, 3));
        assert_eq!(
            strip.bottom, details_top,
            "the bottom of the bar is the top of the details"
        );
        assert_eq!(strip.top, strip.bottom - find_strip_height(DPI));
        assert!(
            l.content.bottom <= strip.top,
            "the content is above the bar"
        );
    }

    /// The input field and the count display do not overlap, and both fit inside the bar.
    #[test]
    fn the_input_and_the_counter_share_the_strip_without_overlapping() {
        let rc = client();
        let l = compute_layout(&rc, DPI, None, true);
        let strip = l.find_strip.expect("the bar");
        let input = l.find_input.expect("the input field");
        let status = l.find_status.expect("the count");
        assert!(
            input.left >= strip.left,
            "the input field does not stick out of the bar's left"
        );
        assert!(
            input.right <= status.left,
            "the input field and the count do not overlap"
        );
        assert!(
            status.right <= strip.right,
            "the count does not stick out of the bar's right"
        );
        assert!(input.top >= strip.top && input.bottom <= strip.bottom);
    }

    /// The rectangle does not invert even if the pane is made extremely narrow (a negative width
    /// makes `MoveWindow` misbehave).
    ///
    /// The user can squash the pane with the splitter, so this is reachable.
    #[test]
    fn a_very_narrow_pane_never_produces_an_inverted_rect() {
        for width in [0, 1, 8, 40, 100] {
            let rc = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: 400,
            };
            let l = compute_layout(&rc, DPI, Some(2), true);
            let input = l.find_input.expect("the input field");
            let status = l.find_status.expect("the count");
            let why = format!("width={width}");
            assert!(input.right >= input.left, "{why}: input field");
            assert!(status.right >= status.left, "{why}: count");
            assert!(l.content.right >= l.content.left, "{why}: content");
            assert!(l.content.bottom >= l.content.top, "{why}: content height");
        }
    }

    /// The rectangle does not invert vertically either when the pane is too short to hold the bar
    /// and the details.
    #[test]
    fn a_very_short_pane_never_produces_an_inverted_rect() {
        for height in [0, 1, 10, 60] {
            let rc = RECT {
                left: 0,
                top: 0,
                right: 300,
                bottom: height,
            };
            let l = compute_layout(&rc, DPI, Some(4), true);
            let why = format!("height={height}");
            assert!(l.content.bottom >= l.content.top, "{why}: content");
            let strip = l.find_strip.expect("the bar");
            assert!(strip.bottom >= strip.top, "{why}: bar");
            let input = l.find_input.expect("the input field");
            assert!(input.bottom >= input.top, "{why}: input field");
        }
    }

    /// When the DPI rises, the bar and the margin grow together (the same rule as #1126).
    #[test]
    fn the_find_bar_scales_with_dpi() {
        let rc = client();
        let base = compute_layout(&rc, 96, None, true);
        let hi = compute_layout(&rc, 144, None, true);
        assert!(
            find_strip_height(144) > find_strip_height(96),
            "the height of the bar grows with the DPI"
        );
        assert!(
            hi.content.bottom < base.content.bottom,
            "the content shrinks by the amount the bar got taller"
        );
        assert!(hi.content.top > base.content.top, "the margin grows too");
    }

    /// The color of "No matches" differs from the dimmed color of the count (#1362).
    ///
    /// With the same color, 0 matches would be overlooked. **High contrast is out of scope** — it
    /// is by specification (#905) that all the system colors collapse to the same value, and there
    /// the wording carries the distinction.
    #[test]
    fn the_no_match_color_differs_from_the_counter_color() {
        for (name, colors) in [("light", light()), ("dark", dark())] {
            assert_ne!(
                colors.warning.0, colors.muted.0,
                "{name}: 0 matches would be overlooked in the same color as the count"
            );
        }
    }

    /// The light/dark flag is carried into the palette as it is. The scrollbar of a child control
    /// can be switched only by this value (`WM_CTLCOLOR*` does not act on the non-client side).
    ///
    /// That high contrast does not turn dark is **not checked here** — passing `false` to
    /// `from_tokens` and confirming `false` comes back would merely verify the argument that was
    /// passed (`0 == 0`). That guarantee lies in the source of the derivation, so the test on the
    /// `Theme::is_dark` side holds it (`theme::tests::high_contrast_never_reports_dark`).
    #[test]
    fn the_dark_flag_is_carried_into_the_palette() {
        assert!(!light().dark);
        assert!(dark().dark);
    }

    // ---- The DIB bridge (#1488) ----
    //
    // The reordering in `orientation.rs` is pinned in 8 combinations as a pure function, but **the
    // side that interprets the dimensions, stride and vertical orientation** touches Win32 and so
    // cannot be measured there. Here `CreateDIBSection` is hit directly for a round trip (with the
    // same standing as the same `mod tests` hitting `GetClassInfoW` / `CreateFontW` directly).

    /// Creates a top-down DIB of width `w` × height `h` and reads it back with `read_dib_pixels`.
    fn round_trip(pixels: &[u32], w: i32, h: i32) -> Option<Vec<u32>> {
        // SAFETY: The created DIB is owned by `OwnedDib` and released when leaving this function.
        unsafe {
            let dib = create_pbgra_dib(pixels, w, h)?;
            read_dib_pixels(dib.hbitmap, w, h)
        }
    }

    /// The pixels written are read back as they are. **Widths that are not a multiple of 4 are
    /// included** — at 32bpp no row padding is inserted, but an implementation that hard-codes
    /// `w * 4` instead of reading it from `bmWidthBytes` shows a difference only here.
    #[test]
    fn writing_and_reading_a_dib_round_trips_every_pixel() {
        for (w, h) in [(4, 3), (3, 2), (1, 1), (5, 7)] {
            let pixels: Vec<u32> = (0..(w * h) as u32).map(|i| i | 0xFF00_0000).collect();
            assert_eq!(
                round_trip(&pixels, w, h),
                Some(pixels.clone()),
                "{w}x{h} does not round-trip"
            );
        }
    }

    /// **`GetObjectW` does not tell the vertical orientation** (pins a measurement, #1488).
    ///
    /// Even for a DIB created with a negative `biHeight` (top-down), the `bmHeight` and `biHeight`
    /// of the returned `DIBSECTION` are **both positive**. This is the basis for
    /// [`read_dib_pixels`] "reading as top-down by decision"; the first implementation tried to
    /// tell it from the sign and **read it as always bottom-up, so the rotated picture was upside
    /// down every time**.
    ///
    /// If this test fails, it means the behavior on the Windows side changed, so re-read the doc of
    /// [`read_dib_pixels`] along with it (if it became possible to tell, the defense can be
    /// restored).
    #[test]
    fn a_dibsection_does_not_report_whether_it_is_top_down() {
        // SAFETY: The created DIB is released by `OwnedDib`.
        unsafe {
            let dib = create_pbgra_dib(&[0u32; 12], 4, 3).expect("create it top-down");
            let mut ds = DIBSECTION::default();
            let written = GetObjectW(
                HGDIOBJ(dib.hbitmap.0),
                std::mem::size_of::<DIBSECTION>() as i32,
                Some(&mut ds as *mut _ as *mut core::ffi::c_void),
            );
            assert_eq!(written, std::mem::size_of::<DIBSECTION>() as i32);
            assert_eq!(
                ds.dsBm.bmHeight, 3,
                "the sign is dropped and a positive value comes back"
            );
            assert_eq!(ds.dsBmih.biHeight, 3, "-3 is passed at creation");
            assert_eq!(
                ds.dsBm.bmWidthBytes, 16,
                "32bpp, width 4, so there is no padding"
            );
        }
    }

    /// A bitmap whose dimensions disagree is not read (`None`, without touching out of bounds).
    #[test]
    fn a_dib_whose_size_does_not_match_is_rejected() {
        let pixels = vec![0u32; 12];
        // SAFETY: The created DIB is released by `OwnedDib`.
        unsafe {
            let dib = create_pbgra_dib(&pixels, 4, 3).expect("it can be created");
            assert_eq!(
                read_dib_pixels(dib.hbitmap, 5, 3),
                None,
                "the width differs"
            );
            assert_eq!(
                read_dib_pixels(dib.hbitmap, 4, 4),
                None,
                "the height differs"
            );
            assert_eq!(read_dib_pixels(dib.hbitmap, 0, 3), None);
            assert_eq!(read_dib_pixels(dib.hbitmap, 4, -3), None);
        }
    }

    /// A bitmap that is not a DIB section (a DDB from `CreateBitmap`) is not read.
    ///
    /// `GetObjectW` writes only the size of a `BITMAP`, so the return value falls short of the size
    /// of a `DIBSECTION`. If this were read as "use even just what could be written", an index
    /// would be built with `bmBits` still null.
    #[test]
    fn a_plain_ddb_is_rejected() {
        use windows::Win32::Graphics::Gdi::CreateBitmap;
        // SAFETY: The bitmap created is deleted at the end of this function.
        unsafe {
            let hbmp = CreateBitmap(4, 3, 1, 32, None);
            assert!(!hbmp.0.is_null(), "a DDB can be created");
            let read = read_dib_pixels(hbmp, 4, 3);
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            assert_eq!(read, None);
        }
    }

    /// No DIB is created from input with too few pixels (to prevent allocating it with undefined
    /// contents).
    #[test]
    fn creating_a_dib_needs_enough_pixels() {
        // SAFETY: On every route either no handle is created or `OwnedDib` releases it.
        unsafe {
            assert!(
                create_pbgra_dib(&[0u32; 3], 4, 3).is_none(),
                "too few pixels"
            );
            assert!(create_pbgra_dib(&[0u32; 12], 0, 3).is_none());
            assert!(create_pbgra_dib(&[0u32; 12], 4, 0).is_none());
        }
    }

    /// [`ImageOp`] stays the same operation after a round trip through `wparam` (#1488).
    ///
    /// The key lane hands it to the host by a private message, so if this drifts, **an operation
    /// different from the pressed key runs** (it breaks as, for example, a rotate right that
    /// becomes a vertical flip). This test watches over the reordering of `ALL`.
    #[test]
    fn every_image_op_survives_the_wparam_round_trip() {
        for op in ImageOp::ALL {
            assert_eq!(ImageOp::from_wparam(op.to_wparam()), Some(op), "{op:?}");
        }
    }

    /// Nothing is done for an out-of-range `wparam`. Anyone can send a private message, so this
    /// pins that an unknown value does not fall to the default operation (`ALL[0]` = rotate
    /// left).
    #[test]
    fn an_unknown_image_op_is_ignored() {
        assert_eq!(ImageOp::from_wparam(WPARAM(ImageOp::ALL.len())), None);
        assert_eq!(ImageOp::from_wparam(WPARAM(usize::MAX)), None);
    }

    /// The separation of the operations that change the orientation from the zoom-only ones. **If
    /// the two zoom ones got mixed into `changes_orientation`, the DIB would be rebuilt on every
    /// press** (just switching to actual size would run a copy of one whole image).
    #[test]
    fn only_the_four_orientation_ops_rebuild_the_bitmap() {
        let rebuilding: Vec<ImageOp> = ImageOp::ALL
            .into_iter()
            .filter(|op| op.changes_orientation())
            .collect();
        assert_eq!(
            rebuilding,
            vec![
                ImageOp::RotateLeft,
                ImageOp::RotateRight,
                ImageOp::FlipHorizontal,
                ImageOp::FlipVertical
            ]
        );
    }

    // ─── Wiring with the IPreviewHandler worker (#1363) ───

    mod handler_wiring {
        use super::super::handler_session::{HANDLER_TIMEOUT, HandlerLoader, HostedOps, Outcome};
        use super::*;
        use std::sync::atomic::AtomicIsize;
        use std::sync::mpsc::{Receiver, Sender, channel};
        use std::time::Instant;
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
        };

        const CLSID: u128 = 0x1363;
        const OTHER_CLSID: u128 = 0x2482;

        struct NoopOps;
        impl HostedOps for NoopOps {
            fn set_rect(&self, _: RECT) {}
            fn set_focus(&self) {}
            fn unload(self: Box<Self>) {}
        }

        /// A fake loader that returns success or failure immediately.
        struct Immediate(bool);
        impl HandlerLoader for Immediate {
            fn load(self: Box<Self>, _: &AtomicIsize) -> Option<Box<dyn HostedOps>> {
                self.0.then(|| Box::new(NoopOps) as Box<dyn HostedOps>)
            }
        }

        /// A fake loader that does not return until a signal comes (a handler that does not
        /// respond).
        struct Gated(Receiver<()>);
        impl HandlerLoader for Gated {
            fn load(self: Box<Self>, _: &AtomicIsize) -> Option<Box<dyn HostedOps>> {
                self.0
                    .recv()
                    .ok()
                    .map(|_| Box::new(NoopOps) as Box<dyn HostedOps>)
            }
        }

        fn meta(title: &str) -> Box<PreviewContent> {
            Box::new(PreviewContent::Meta {
                icon_path: None,
                title: title.into(),
                lines: Vec::new(),
            })
        }

        fn req_for(clsid: u128) -> HandlerStart {
            HandlerStart {
                clsid,
                tempdir: None,
                loading: "loading".into(),
                fallback: meta("failed"),
                unresponsive_fallback: meta("unresponsive"),
            }
        }

        /// The heading of the content (the title for meta, the wording itself for a message).
        fn label(content: &PreviewContent) -> &str {
            match content {
                PreviewContent::Meta { title, .. } => title,
                PreviewContent::Message(m) => m,
                _ => "<other>",
            }
        }

        fn host() -> PreviewHost {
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
            .expect("a message-only parent window");
            PreviewHost::create(parent, light()).expect("the preview host")
        }

        /// Starts the display through `start_handler` and puts it into the content of the host (the
        /// same shape as `set_content`).
        fn start(host: &PreviewHost, loader: Box<dyn HandlerLoader>, now: Instant) {
            start_for(host, CLSID, loader, now);
        }

        fn start_for(
            host: &PreviewHost,
            clsid: u128,
            loader: Box<dyn HandlerLoader>,
            now: Instant,
        ) {
            let state = unsafe { &mut *host.state };
            // As with `set_content`, release the previous display before starting.
            state.handler_sessions.release_current();
            state.active_handler = None;
            state.pending_handler = None;
            state.content = start_handler(host.hwnd, state, req_for(clsid), move |_| loader, now);
        }

        // The state of the host lies behind a raw pointer that the window owns (held the same way
        // as the wnd_proc of the main body). The test is single-threaded and never holds two of
        // the returned references at the same time.
        #[allow(clippy::mut_from_ref)]
        fn state(host: &PreviewHost) -> &mut HostState {
            unsafe { &mut *host.state }
        }

        fn current_id(host: &PreviewHost) -> u64 {
            state(host)
                .active_handler
                .as_ref()
                .expect("the handle being created")
                .session
                .id()
        }

        fn wait_settled(host: &PreviewHost) {
            crate::tests::wait::until(
                || {
                    state(host)
                        .active_handler
                        .as_ref()
                        .is_some_and(|h| h.session.outcome() != Outcome::Pending)
                },
                "completion of the worker",
            );
        }

        #[test]
        fn failed_handler_shows_its_fallback_and_stops_watching() {
            let host = host();
            start(&host, Box::new(Immediate(false)), Instant::now());
            assert_eq!(label(&state(&host).content), "loading");
            let id = current_id(&host);
            wait_settled(&host);
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            assert_eq!(label(&state(&host).content), "failed");
            assert!(state(&host).active_handler.is_none());
            assert!(!state(&host).handler_sessions.is_watching());
        }

        #[test]
        fn successful_handler_is_shown() {
            let host = host();
            start(&host, Box::new(Immediate(true)), Instant::now());
            let id = current_id(&host);
            wait_settled(&host);
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            assert!(
                state(&host)
                    .active_handler
                    .as_ref()
                    .is_some_and(|h| h.shown)
            );
            assert!(!state(&host).handler_sessions.is_watching());
        }

        /// Starting the next display while the watch is armed does not arm it again (re-arming
        /// resets the elapsed time to 0, and while sending quickly the deadline is never watched.
        /// PR review P2).
        #[test]
        fn starting_while_watching_does_not_rearm_the_watch() {
            let host = host();
            let (gate_a, rx_a) = channel();
            let (gate_b, rx_b) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx_a)), t0);
            assert_eq!(state(&host).watch_arm_count, 1);
            // The same handler would be held back (#2482) and have no chance to arm at all, so
            // start with a different handler.
            start_for(&host, OTHER_CLSID, Box::new(Gated(rx_b)), t0);
            assert!(state(&host).pending_handler.is_none());
            assert_eq!(
                state(&host).watch_arm_count,
                1,
                "if armed, it is not armed again"
            );

            // If both pass their deadlines and are abandoned, the watch stops and is armed again at
            // the next start.
            on_handler_watch(host.hwnd, state(&host), t0 + HANDLER_TIMEOUT);
            assert!(!state(&host).watch_armed);
            gate_a.send(()).unwrap();
            gate_b.send(()).unwrap();
            start(&host, Box::new(Immediate(true)), t0 + HANDLER_TIMEOUT);
            // The CLSID is quarantined, so it does not start. It does not arm.
            assert_eq!(state(&host).watch_arm_count, 1);
        }

        /// Answers "waiting" only while waiting for creation (the slideshow does not advance during
        /// that time).
        #[test]
        fn awaiting_handler_until_settled() {
            let host = host();
            assert!(!host.is_awaiting_handler());
            start(&host, Box::new(Immediate(true)), Instant::now());
            assert!(host.is_awaiting_handler());
            let id = current_id(&host);
            wait_settled(&host);
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            assert!(!host.is_awaiting_handler());
        }

        #[test]
        fn completion_after_replacement_is_ignored() {
            let mut host = host();
            start(&host, Box::new(Immediate(true)), Instant::now());
            let id = current_id(&host);
            host.set_content(PreviewContent::Message("other".into()));
            assert!(state(&host).active_handler.is_none());
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            assert_eq!(label(&state(&host).content), "other");
            assert!(state(&host).active_handler.is_none());
        }

        #[test]
        fn unresponsive_handler_times_out_quarantines_then_recovers() {
            let host = host();
            let (gate, rx): (Sender<()>, Receiver<()>) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx)), t0);
            let id = current_id(&host);

            // Nothing happens just before the deadline.
            on_handler_watch(
                host.hwnd,
                state(&host),
                t0 + HANDLER_TIMEOUT - std::time::Duration::from_millis(1),
            );
            assert_eq!(label(&state(&host).content), "loading");

            on_handler_watch(host.hwnd, state(&host), t0 + HANDLER_TIMEOUT);
            assert_eq!(label(&state(&host).content), "unresponsive");
            assert!(state(&host).active_handler.is_none());

            // Until it comes back, the same handler is not called (no thread is started).
            start(&host, Box::new(Immediate(true)), t0 + HANDLER_TIMEOUT);
            assert_eq!(label(&state(&host).content), "unresponsive");
            assert!(state(&host).active_handler.is_none());

            // Once it comes back, the quarantine is lifted and the next one starts normally.
            gate.send(()).unwrap();
            on_handler_done(host.hwnd, state(&host), id, Instant::now());
            start(&host, Box::new(Immediate(true)), t0 + HANDLER_TIMEOUT);
            assert_eq!(label(&state(&host).content), "loading");
            assert!(state(&host).active_handler.is_some());
        }

        /// A request made while creation of the same handler is running is held back without
        /// starting a thread, and when the earlier one comes back, **only the last request** is
        /// started (#2482). Without restarting the held-back one, the file selected last would
        /// stay at "Loading…".
        #[test]
        fn same_clsid_while_loading_waits_then_shows_latest() {
            let host = host();
            let (gate, rx) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx)), t0);
            let first = current_id(&host);

            // The middle one (a failing loader) is overwritten by the last request and does not
            // start.
            start(&host, Box::new(Immediate(false)), t0);
            start(&host, Box::new(Immediate(true)), t0);
            assert!(
                state(&host).active_handler.is_none(),
                "no thread has been started"
            );
            assert!(state(&host).pending_handler.is_some());
            assert_eq!(label(&state(&host).content), "loading");
            assert!(
                host.is_awaiting_handler(),
                "the slideshow does not advance while held back, either"
            );

            gate.send(()).unwrap();
            on_handler_done(host.hwnd, state(&host), first, t0);
            assert!(state(&host).pending_handler.is_none());
            let latest = current_id(&host);
            assert_ne!(latest, first);
            wait_settled(&host);
            on_handler_done(host.hwnd, state(&host), latest, t0);
            assert!(
                state(&host)
                    .active_handler
                    .as_ref()
                    .is_some_and(|h| h.shown),
                "the last request (the succeeding loader) is shown"
            );
            assert!(!host.is_awaiting_handler());
        }

        /// If the content is replaced while a request is held back (the real `set_content`), the
        /// held request is dropped too and is not started even when the earlier one comes back. If
        /// the drop is forgotten, the handle and the table drift apart, `is_awaiting_handler`
        /// stays true, and the slideshow stops.
        #[test]
        fn set_content_drops_the_deferred_request() {
            let mut host = host();
            let (gate, rx) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx)), t0);
            let first = current_id(&host);
            start(&host, Box::new(Immediate(true)), t0);
            assert!(host.is_awaiting_handler());

            host.set_content(PreviewContent::Message("other".into()));
            assert!(state(&host).pending_handler.is_none());
            assert!(!host.is_awaiting_handler());

            gate.send(()).unwrap();
            on_handler_done(host.hwnd, state(&host), first, t0);
            assert!(
                state(&host).active_handler.is_none(),
                "a dropped request is not started"
            );
            assert_eq!(label(&state(&host).content), "other");
        }

        /// If the earlier one passes its deadline and the handler is quarantined, the held-back
        /// request also falls to the unresponsive display. Without that, nobody starts it and it
        /// stays at "Loading…".
        #[test]
        fn deferred_request_shows_unresponsive_when_occupant_times_out() {
            let host = host();
            let (gate, rx) = channel();
            let t0 = Instant::now();
            start(&host, Box::new(Gated(rx)), t0);
            start(&host, Box::new(Immediate(true)), t0);
            assert!(state(&host).pending_handler.is_some());

            on_handler_watch(host.hwnd, state(&host), t0 + HANDLER_TIMEOUT);
            assert_eq!(label(&state(&host).content), "unresponsive");
            assert!(state(&host).pending_handler.is_none());
            assert!(state(&host).active_handler.is_none());
            assert!(!state(&host).watch_armed);
            assert!(!host.is_awaiting_handler());
            gate.send(()).unwrap();
        }
    }
}
