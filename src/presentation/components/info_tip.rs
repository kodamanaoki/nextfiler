//! The info chip for hovering over a file item (#896).
//!
//! The equivalent of Explorer's infotip. When the mouse rests on a row of the list, a popup shows
//! the name (the full text, not abbreviated) and the type / size / modified time. For an image or
//! video file, a thumbnail is attached above it (#1435). The thumbnail is made asynchronously, so
//! until it arrives the chip is shown with text only, and when it arrives the chip is shown again
//! at the same position.
//!
//! The existing [`Tooltip`](super::tooltip::Tooltip) is of the form that "pre-registers a tool for
//! each rectangle" with `TOOLTIPS_CLASS` and is meant for toolbars with a fixed number of tools.
//! It cannot be used for a list that virtual-scrolls tens of thousands of items, so this is a
//! self-drawn popup window (the same type as [`super::toast_notification`]). Drawing it ourselves
//! lets the colors derived from [`ColorTokens`] take effect as they are and reliably follow dark
//! mode.
//!
//! It does not take the mouse (`WM_NCHITTEST` returns `HTTRANSPARENT`). This is to avoid a
//! flicker loop in which the chip appears under the cursor, the list receives `WM_MOUSELEAVE`,
//! the chip disappears and appears again, and so on.

use std::rc::Rc;
use std::sync::Once;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BACKGROUND_MODE, BeginPaint, CreateSolidBrush, DT_CALCRECT, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_WORDBREAK, DeleteObject, EndPaint, FillRect, FrameRect, GetDC,
    GetMonitorInfoW, HDC, HFONT, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    PAINTSTRUCT, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CS_SAVEBITS, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, HTTRANSPARENT, HWND_TOPMOST, IsWindow,
    RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, WM_DESTROY, WM_NCCREATE, WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::application::item_model::ItemRoles;
use crate::application::preview::{PreviewCategory, classify_ext};
use crate::application::roles_updater::ThumbBitmap;
use crate::presentation::theme::{ColorTokens, TextStyle, typography};

// ---- Layout constants (logical pixel values at 96 DPI) ----
/// The left and right padding of the content.
const PAD_X: i32 = 10;
/// The top and bottom padding of the content.
const PAD_Y: i32 = 8;
/// The spacing between detail lines.
const LINE_GAP: i32 = 2;
/// The spacing between the name line and the detail lines.
const NAME_GAP: i32 = 4;
/// The maximum width of the content (excluding the padding). A name longer than this wraps.
const MAX_CONTENT_WIDTH: i32 = 420;
/// The offset from the cursor to the top-left of the chip. It is placed where it does not overlap
/// the cursor itself.
const CURSOR_OFFSET_X: i32 = 16;
const CURSOR_OFFSET_Y: i32 = 22;
/// The gap from the cursor when the chip is flipped upward at the bottom edge of the screen.
const FLIP_GAP: i32 = 8;
/// The side of the square frame that holds the thumbnail (#1435). The requested size for
/// generation is also this converted by the DPI. It is made larger than the largest step of the
/// grid (192) so that the chip is a surface for "looking larger" even in the grid view.
pub const TIP_THUMB_PX: i32 = 256;
/// The spacing between the thumbnail and the name line.
const IMAGE_GAP: i32 = 8;
/// The number of chip thumbnails to remember. A number enough to go back and forth comparing is
/// sufficient.
const TIP_THUMB_CACHE_CAPACITY: usize = 16;

/// The extensions of videos that get a thumbnail (lowercase, no dot). Images follow the
/// classification of [`classify_ext`]. `ts` is not included because it collides with TypeScript.
const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "avi", "wmv", "asf", "mkv", "webm", "mpg", "mpeg", "m2ts", "mts", "3gp",
    "3g2", "flv",
];

static TIP_CLASS_ONCE: Once = Once::new();
const TIP_CLASS: windows::core::PCWSTR = w!("NextFilerInfoTip");

// ============================================================
// Public API
// ============================================================

/// The colors of the info chip (`COLORREF` = 0x00BBGGRR).
#[derive(Clone, Copy)]
pub struct TipPalette {
    /// The body background.
    pub bg: COLORREF,
    /// The 1px border on the outer edge.
    pub border: COLORREF,
    /// The text of the name and the values.
    pub text: COLORREF,
    /// The text of labels such as "Type" (one step lighter).
    pub label: COLORREF,
}

impl TipPalette {
    /// Derives the chip colors from the color tokens. The tokens hold the dark/light difference.
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            bg: tokens.solid_background_base,
            border: tokens.control_stroke_default,
            text: tokens.text_primary,
            label: tokens.text_secondary,
        }
    }
}

/// The thumbnail attached to the chip (#1435). The cache ([`TipThumbCache`]) and the chip's
/// drawing state share it, and the `HBITMAP` is freed by the drop of whichever side lets go last.
/// Even right after it leaves the cache, the handle that the displayed chip redraws is alive.
pub type TipImage = Rc<Box<dyn ThumbBitmap>>;

/// Whether to attach a thumbnail to the item of this name (#1435). Only images
/// ([`PreviewCategory::Image`]) and video extensions are targets; folders are not. The judgment
/// uses the extension only and does not look at the contents.
pub fn wants_thumbnail(name: &str, is_dir: bool) -> bool {
    if is_dir {
        return false;
    }
    let Some(ext) = std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
    else {
        return false;
    };
    classify_ext(Some(ext)) == PreviewCategory::Image
        || VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
}

/// The dimensions of an image of pixel size `(sw, sh)` fitted into a square frame of side `max`
/// while keeping the aspect ratio. **It is not enlarged** — stretching a small icon image or
/// pixel art to fill the frame blurs it until the original look is lost. Each side is 1 or more.
pub fn fit_image(sw: i32, sh: i32, max: i32) -> (i32, i32) {
    if sw <= 0 || sh <= 0 || max <= 0 {
        return (0, 0);
    }
    let scale = f64::min(
        1.0,
        f64::min(max as f64 / sw as f64, max as f64 / sh as f64),
    );
    (
        ((sw as f64 * scale).round() as i32).max(1),
        ((sh as f64 * scale).round() as i32).max(1),
    )
}

/// How the thumbnail is handled when the chip is shown (#1435). `wants` is the result of
/// [`wants_thumbnail`], and `cached` is the result of [`TipThumbCache::get`]. The return value is
/// (the image to attach, whether to request generation).
///
/// If a picture is at hand it is attached from the start, and if the record says "could not be
/// made" it is not requested again. If there is no record, the chip is shown without a picture
/// and generation is requested.
pub fn plan_tip_image(wants: bool, cached: Option<Option<TipImage>>) -> (Option<TipImage>, bool) {
    match (wants, cached) {
        (false, _) => (None, false),
        (true, Some(cached)) => (cached, false),
        (true, None) => (None, true),
    }
}

/// The item for which the view last requested generation (#1435). A delivered result is accepted
/// only when it matches this.
///
/// Matching the parent's job ID alone is not enough. On navigation the tab's `view_id` does not
/// change and stable IDs are also reassigned in the new list, so a result requested before the
/// move attaches to a different item with the same stable ID at the destination. A result
/// requested before a differential update (a content update or a rename) is also a stale
/// picture, and a result requested before a DPI change is too small. So the request is dropped
/// with [`forget`](Self::forget) on a list replacement, a DPI change and a differential update,
/// and acceptance passes through [`accept`](Self::accept) only once.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct TipThumbRequest(Option<usize>);

impl TipThumbRequest {
    /// Generation was requested for `source_id`. What was requested before is no longer accepted.
    pub fn ask(&mut self, source_id: usize) {
        self.0 = Some(source_id);
    }

    /// Discards the record of the request (a list replacement).
    pub fn forget(&mut self) {
        self.0 = None;
    }

    /// Discards it if `source_id` was the one requested (a differential update of that item).
    pub fn forget_if(&mut self, source_id: usize) {
        if self.0 == Some(source_id) {
            self.0 = None;
        }
    }

    /// Whether to accept a delivered result. If it is the requested item, returns `true` and
    /// clears the record.
    pub fn accept(&mut self, source_id: usize) -> bool {
        if self.0 == Some(source_id) {
            self.0 = None;
            true
        } else {
            false
        }
    }
}

/// The cache of chip thumbnails (keyed by stable ID, LRU, #1435). A value of `None` is the record
/// of "could not be made", kept so that generation is not requested again every time the cursor
/// rests on the same item.
///
/// It is kept separate from the grid's
/// [`ThumbnailCache`](crate::presentation::itemviews::thumbnail_cache::ThumbnailCache). The
/// requested sizes differ (this one is fixed at [`TIP_THUMB_PX`]), and mixing them would give the
/// grid images that are too large and the chip images that are too small.
pub struct TipThumbCache {
    capacity: usize,
    /// In order of use (front = oldest / back = newest). The capacity is a dozen or so, so a
    /// linear search is enough.
    entries: Vec<(usize, Option<TipImage>)>,
}

impl TipThumbCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: Vec::new(),
        }
    }

    /// Looks up the record of `source_id` and treats it as the newest. `None` if there is no
    /// record, and `Some(None)` if the record says it could not be made.
    pub fn get(&mut self, source_id: usize) -> Option<Option<TipImage>> {
        let pos = self.entries.iter().position(|(k, _)| *k == source_id)?;
        let entry = self.entries.remove(pos);
        let value = entry.1.clone();
        self.entries.push(entry);
        Some(value)
    }

    /// Records the result for `source_id`. `None` is a record that it could not be made. When the
    /// capacity is exceeded, the oldest is removed.
    pub fn insert(&mut self, source_id: usize, thumb: Option<Box<dyn ThumbBitmap>>) {
        self.remove(source_id);
        self.entries.push((source_id, thumb.map(Rc::new)));
        while self.entries.len() > self.capacity {
            self.entries.remove(0);
        }
    }

    pub fn remove(&mut self, source_id: usize) {
        self.entries.retain(|(k, _)| *k != source_id);
    }

    /// Discards everything. Called on a list replacement (stable IDs become different things) and
    /// on a DPI change (the requested size changes).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl Default for TipThumbCache {
    fn default() -> Self {
        Self::new(TIP_THUMB_CACHE_CAPACITY)
    }
}

/// The content shown in the chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoTipContent {
    /// The name shown in bold at the top. Even if it is abbreviated (…) in the list, this is
    /// always the full text (it only wraps at the width limit and the number of lines is not
    /// cut).
    pub name: String,
    /// The "label" and "value" of the second line onward. It is never empty ([`build_content`]
    /// returns `None`).
    pub details: Vec<(String, String)>,
}

/// Builds the chip content from the display roles. `None` for an item whose only information is
/// the name.
///
/// - Type and modified time are not shown as a line when empty (such as the parent directory row
///   `..`).
/// - Size is not shown for a directory (the value is the `<DIR>` placeholder and carries no
///   information).
/// - If there is not a single detail line, the chip itself is not shown. A chip with only a name
///   would just repeat information already visible in the list.
pub fn build_content(roles: &ItemRoles) -> Option<InfoTipContent> {
    let mut details = Vec::new();
    if !roles.type_text.is_empty() {
        details.push((crate::fl!("preview-details-type"), roles.type_text.clone()));
    }
    if !roles.is_dir && !roles.size_text.trim().is_empty() {
        details.push((
            crate::fl!("preview-details-size"),
            roles.size_text.trim().to_string(),
        ));
    }
    if !roles.modified_text.is_empty() {
        details.push((
            crate::fl!("preview-details-modified"),
            roles.modified_text.clone(),
        ));
    }
    // The attached tags (#1317). A tag badge cannot hold a `label_key` — the name is given by the
    // user, so it cannot be expressed by a static message ID — so it does not become text in the
    // loop below. To avoid ending with a colored dot alone, the name is shown here. It can be
    // read on hover even when the column is not shown.
    if !roles.tags_text.is_empty() {
        details.push((
            crate::infrastructure::i18n::tr("label-col-tags"),
            roles.tags_text.clone(),
        ));
    }
    // The meaning of the state overlays (#479). A colored dot alone does not convey what it
    // stands for, so badges that can show a name are turned into text here. Badges that have no
    // label (tags, folder-comparison marks, etc.) are skipped.
    for overlay in &roles.overlays {
        if let Some(key) = overlay.label_key {
            details.push((
                crate::fl!("overlay-tip-label"),
                crate::infrastructure::i18n::tr(key),
            ));
        }
    }
    if details.is_empty() {
        return None;
    }
    Some(InfoTipContent {
        // The chip is a surface that wraps and shows the whole name, so the tail cut off in the
        // list can be read here for the first time. It is shown with the same spelling as the
        // list (#1987).
        name: crate::domain::suspicious_name::display_safe(&roles.name).into_owned(),
        details,
    })
}

/// The info chip popup. One is held per view and reused on every display.
///
/// The window is not created until the first [`show`](Self::show). A view that does not use the
/// chip, such as the tree pane, gets by without creating any window.
#[derive(Default)]
pub struct InfoTip {
    /// The HWND of the popup. `None` if not created yet.
    hwnd: Option<HWND>,
}

impl InfoTip {
    /// Shows the chip near `anchor` (screen coordinates; normally the cursor position), with
    /// `owner` as its owner. If there is an `image`, it is attached above the name (#1435).
    ///
    /// If it would protrude from the work area of the screen (the monitor containing `anchor`),
    /// it is pulled inward, and if it does not fit at the bottom edge, it is flipped above the
    /// cursor.
    pub fn show(
        &mut self,
        owner: HWND,
        content: &InfoTipContent,
        image: Option<TipImage>,
        palette: TipPalette,
        dpi: u32,
        anchor: POINT,
    ) {
        let hwnd = match self.ensure_window(owner) {
            Some(hwnd) => hwnd,
            None => return,
        };

        let name_font = typography::create_font(TextStyle::BodyStrong, dpi, None, None);
        let detail_font = typography::create_font(TextStyle::Caption, dpi, None, None);
        // An image whose size cannot be obtained is laid out as if absent (so the chip does not
        // end up with an empty frame only).
        let image = image.and_then(|img| {
            crate::presentation::paint::bitmap_size(img.hbitmap()).map(|size| (img, size))
        });
        let layout = measure(
            content,
            image.as_ref().map(|(_, size)| *size),
            name_font,
            detail_font,
            dpi,
        );

        // Free the fonts of the old state, then replace it.
        let state = Box::new(TipWindowState {
            content: content.clone(),
            image: image.map(|(img, _)| img),
            layout,
            palette,
            name_font,
            detail_font,
        });
        let (width, height) = (state.layout.width, state.layout.height);
        unsafe {
            let old = SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize)
                as *mut TipWindowState;
            if !old.is_null() {
                drop(Box::from_raw(old));
            }
        }

        let (x, y) = place(anchor, width, height, work_area(anchor), dpi);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
            // Paint synchronously right after showing. If this is deferred, a popup with no content
            // is visible for a moment.
            let _ = UpdateWindow(hwnd);
        }
    }

    /// Hides it if shown. The window is kept for next time.
    pub fn hide(&mut self) {
        if let Some(hwnd) = self.hwnd {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }

    /// Creates the popup (first time only) and returns the handle. `None` if creation fails.
    fn ensure_window(&mut self, owner: HWND) -> Option<HWND> {
        if let Some(hwnd) = self.hwnd
            && unsafe { IsWindow(Some(hwnd)) }.as_bool()
        {
            return Some(hwnd);
        }
        ensure_class_registered();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
                TIP_CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                Some(owner),
                None,
                None,
                None,
            )
        }
        .ok()?;
        apply_rounded_corners(hwnd);
        self.hwnd = Some(hwnd);
        Some(hwnd)
    }
}

impl Drop for InfoTip {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd.take() {
            unsafe {
                if IsWindow(Some(hwnd)).as_bool() {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

// ============================================================
// Internal implementation
// ============================================================

/// The drawing state the popup holds in `GWLP_USERDATA`.
struct TipWindowState {
    content: InfoTipContent,
    /// The attached thumbnail (#1435). It is used on every redraw, so while shown this keeps
    /// holding the reference.
    image: Option<TipImage>,
    layout: TipLayout,
    palette: TipPalette,
    /// The font of the name line (owned and destroyed by this state).
    name_font: HFONT,
    /// The font of the detail lines (owned and destroyed by this state).
    detail_font: HFONT,
}

impl Drop for TipWindowState {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.name_font.into());
            let _ = DeleteObject(self.detail_font.into());
        }
    }
}

/// The measured layout (device px, origin at the top-left of the client area).
struct TipLayout {
    /// The width and height of the whole window.
    width: i32,
    height: i32,
    /// The rectangle where the thumbnail is drawn (#1435). `None` if there is no image.
    image: Option<RECT>,
    /// The rectangle of the name line.
    name: RECT,
    /// The (label rectangle, value rectangle) of the detail lines.
    details: Vec<(RECT, RECT)>,
}

fn scale(dpi: u32, px: i32) -> i32 {
    px * dpi as i32 / 96
}

/// Measures the content and decides the layout. The caller owns the fonts. `image` is the pixel
/// size of the thumbnail to attach (#1435).
fn measure(
    content: &InfoTipContent,
    image: Option<(i32, i32)>,
    name_font: HFONT,
    detail_font: HFONT,
    dpi: u32,
) -> TipLayout {
    let pad_x = scale(dpi, PAD_X);
    let pad_y = scale(dpi, PAD_Y);
    let line_gap = scale(dpi, LINE_GAP);
    let name_gap = scale(dpi, NAME_GAP);
    let max_w = scale(dpi, MAX_CONTENT_WIDTH);

    unsafe {
        let hdc = GetDC(None);

        let old = SelectObject(hdc, name_font.into());
        // The width is measured as one line (when wrapping, it sticks to the maximum width), and
        // the height uses the measurement after wrapping as is. The number of lines is not cut —
        // showing the name without abbreviation is the purpose of this chip (the acceptance
        // criterion of #896), and setting a limit would abbreviate it again for a name with a
        // run of wide characters. The file name length is finite (255 characters on NTFS), so
        // even wrapped, the height is bounded.
        let (name_w, _) = measure_text(hdc, &content.name, max_w, false);
        let (_, name_h) = measure_text(hdc, &content.name, max_w, true);

        SelectObject(hdc, detail_font.into());
        // Measure the label width and the value width separately (because the label is drawn
        // in a lighter color and the value in the normal color, in two separate draws).
        let measured: Vec<(i32, i32, i32)> = content
            .details
            .iter()
            .map(|(label, value)| {
                let (label_w, label_h) = measure_text(hdc, &label_text(label), max_w, false);
                let (value_w, value_h) = measure_text(hdc, value, max_w, false);
                (label_w, value_w, label_h.max(value_h))
            })
            .collect();

        SelectObject(hdc, old);
        ReleaseDC(None, hdc);

        let image_size = image.map(|(w, h)| fit_image(w, h, scale(dpi, TIP_THUMB_PX)));
        let content_w = measured
            .iter()
            .map(|(lw, vw, _)| lw + vw)
            .chain(std::iter::once(name_w))
            .chain(image_size.map(|(w, _)| w))
            .max()
            .unwrap_or(0)
            .min(max_w);

        let mut y = pad_y;
        // The thumbnail is placed horizontally centered within the content width. If the name is
        // wider, it is centered to the width of the name.
        let image = image_size.map(|(w, h)| {
            let left = pad_x + (content_w - w) / 2;
            let rect = RECT {
                left,
                top: y,
                right: left + w,
                bottom: y + h,
            };
            y += h + scale(dpi, IMAGE_GAP);
            rect
        });
        let name = RECT {
            left: pad_x,
            top: y,
            right: pad_x + content_w,
            bottom: y + name_h,
        };
        y += name_h + name_gap;

        let mut details = Vec::with_capacity(measured.len());
        for (i, (label_w, value_w, line_h)) in measured.iter().enumerate() {
            if i > 0 {
                y += line_gap;
            }
            let label_w = split_label_width(*label_w, *value_w, content_w);
            let label_rect = RECT {
                left: pad_x,
                top: y,
                right: pad_x + label_w,
                bottom: y + line_h,
            };
            let value_rect = RECT {
                left: pad_x + label_w,
                top: y,
                right: pad_x + content_w,
                bottom: y + line_h,
            };
            details.push((label_rect, value_rect));
            y += line_h;
        }

        TipLayout {
            width: content_w + pad_x * 2,
            height: y + pad_y,
            image,
            name,
            details,
        }
    }
}

/// Measures `text` with the font currently selected into `hdc`. If `wrap`, it wraps at `max_w`.
///
/// The return value is (width, height). An empty string gives (0, 0).
unsafe fn measure_text(hdc: HDC, text: &str, max_w: i32, wrap: bool) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: max_w,
        bottom: 0,
    };
    let format = if wrap {
        DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX
    } else {
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX
    };
    unsafe {
        crate::presentation::text_draw::draw_text(hdc, text, &mut rc, format);
    }
    ((rc.right - rc.left).min(max_w), rc.bottom - rc.top)
}

/// The display string of a label with its separator added (`Type` → `Type: `).
fn label_text(label: &str) -> String {
    format!("{label}: ")
}

/// Decides the width the label takes within one detail line.
///
/// If the label and the value fit in the content width, the label is as measured (the value gets
/// all the rest). The ones that do not fit are only lines whose content width was cut at
/// [`MAX_CONTENT_WIDTH`], and then 1/3 of the content width is left to the value so that the
/// label does not take over the line and make the value disappear.
fn split_label_width(label_w: i32, value_w: i32, content_w: i32) -> i32 {
    if label_w + value_w <= content_w {
        label_w
    } else {
        label_w.min(content_w - content_w / 3)
    }
}

/// The work area (screen coordinates) of the monitor containing `anchor`. If it cannot be
/// obtained, it treats the whole virtual screen as the area and returns a wide rectangle for
/// which the clamp has no effect.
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

/// Decides the screen coordinates of the top-left of the chip. It is placed to the lower right of
/// the cursor, and the part protruding from the work area is pulled inward. When it does not fit
/// at the bottom edge, it is flipped above the cursor.
fn place(anchor: POINT, width: i32, height: i32, work: RECT, dpi: u32) -> (i32, i32) {
    let mut x = anchor.x + scale(dpi, CURSOR_OFFSET_X);
    let mut y = anchor.y + scale(dpi, CURSOR_OFFSET_Y);

    if x + width > work.right {
        x = work.right - width;
    }
    if x < work.left {
        x = work.left;
    }
    if y + height > work.bottom {
        // If it does not fit below, put it above the cursor.
        y = anchor.y - scale(dpi, FLIP_GAP) - height;
    }
    if y < work.top {
        y = work.top;
    }
    (x, y)
}

/// Requests the rounded corners of Windows 11. On earlier OSes the attribute is unknown and the
/// call just fails (the corners stay square).
fn apply_rounded_corners(hwnd: HWND) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute,
    };
    let pref = DWMWCP_ROUNDSMALL;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const std::ffi::c_void,
            std::mem::size_of_val(&pref) as u32,
        );
    }
}

fn ensure_class_registered() {
    TIP_CLASS_ONCE.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            // The drop shadow and the saved background are the same as the native tooltip (so
            // that a popup that keeps appearing and disappearing does not make the area behind it
            // be repainted).
            style: CS_DROPSHADOW | CS_SAVEBITS,
            lpfnWndProc: Some(tip_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: TIP_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    });
}

unsafe extern "system" fn tip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCREATE => {
                let create = &*(lparam.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            // The cursor passes through this chip and reaches the list behind it (same UI
            // thread). `WS_EX_TRANSPARENT` is originally a style that decides the drawing order
            // among siblings, and it is not guaranteed to take a top-level popup out of
            // hit-testing. Unless `HTTRANSPARENT` is returned explicitly here, the chip becomes
            // the mouse target as soon as the cursor enters it, the list receives
            // `WM_MOUSELEAVE` and dismisses the chip → the row is hovered again and the chip is
            // shown again 500ms later, which makes a disappear/reappear loop (clicks on the chip
            // would also stop reaching the list).
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_PAINT => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TipWindowState;
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !state_ptr.is_null() {
                    paint_tip(hwnd, hdc, &*state_ptr);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TipWindowState;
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

fn paint_tip(hwnd: HWND, hdc: HDC, state: &TipWindowState) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);

        let bg = CreateSolidBrush(state.palette.bg);
        FillRect(hdc, &client, bg);
        let _ = DeleteObject(bg.into());
        let border = CreateSolidBrush(state.palette.border);
        FrameRect(hdc, &client, border);
        let _ = DeleteObject(border.into());

        if let (Some(img), Some(rect)) = (state.image.as_ref(), state.layout.image) {
            crate::presentation::paint::blit_bitmap(hdc, img.hbitmap(), rect);
        }

        SetBkMode(hdc, BACKGROUND_MODE(TRANSPARENT.0));

        let old = SelectObject(hdc, state.name_font.into());
        SetTextColor(hdc, state.palette.text);
        // The name is not abbreviated (no `DT_END_ELLIPSIS`). The rectangle has the measured
        // height after wrapping, so all lines fit.
        draw_text(
            hdc,
            &state.content.name,
            state.layout.name,
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX,
        );

        SelectObject(hdc, state.detail_font.into());
        for ((label, value), (label_rect, value_rect)) in
            state.content.details.iter().zip(&state.layout.details)
        {
            SetTextColor(hdc, state.palette.label);
            draw_text(
                hdc,
                &label_text(label),
                *label_rect,
                DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            SetTextColor(hdc, state.palette.text);
            draw_text(
                hdc,
                value,
                *value_rect,
                DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
        }
        SelectObject(hdc, old);
    }
}

fn draw_text(
    hdc: HDC,
    text: &str,
    rect: RECT,
    format: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    let mut rc = rect;
    unsafe {
        crate::presentation::text_draw::draw_text(hdc, text, &mut rc, format);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(name: &str, size: &str, type_text: &str, modified: &str, is_dir: bool) -> ItemRoles {
        ItemRoles {
            name: name.to_string(),
            size_text: size.to_string(),
            type_text: type_text.to_string(),
            modified_text: modified.to_string(),
            is_dir,
            ..Default::default()
        }
    }

    /// The meaning of the state badges (#479) appears in the chip as text. A colored dot alone
    /// does not convey what it stands for, and leaves no clue for users who have trouble telling
    /// colors apart (hover cannot be verified automatically in the running app, because
    /// synthetic input does not reach the self-drawn view; this is the only gate).
    #[test]
    fn overlay_badges_add_their_meaning_as_a_row() {
        use crate::application::item_model::{OverlayCorner, OverlayKind, RowOverlay};

        let mut r = roles("a.txt", "3", "TXT ファイル", "2026/07/26 10:00", false);
        r.overlays.push(RowOverlay {
            kind: OverlayKind::Dot { color: 0 },
            corner: OverlayCorner::BottomRight,
            label_key: Some(crate::domain::overlay_state::OverlayState::Modified.label_key()),
        });
        // A badge that has no label (such as the folder comparison mark, #861) does not add a
        // row.
        r.overlays.push(RowOverlay {
            kind: OverlayKind::Dot { color: 0 },
            corner: OverlayCorner::TopLeft,
            label_key: None,
        });

        let content = build_content(&r).expect("a chip is shown");
        assert_eq!(
            content.details.len(),
            4,
            "exactly one state row must be added: {:?}",
            content.details
        );
    }

    /// The attached tags (#1317) appear in the chip as text.
    ///
    /// A tag badge cannot hold a `label_key` (the name is given by the user, so it cannot be
    /// expressed by a static message ID), so the badge route above adds no row at all. Without
    /// this, the tag's dot would remain with no clue other than its color.
    #[test]
    fn assigned_tags_add_a_row_even_though_their_badges_have_no_label_key() {
        use crate::application::item_model::{OverlayCorner, OverlayKind, RowOverlay};

        let mut r = roles("a.txt", "3", "TXT ファイル", "2026/07/26 10:00", false);
        r.tags_text = "作業中, あとで読む".to_string();
        r.overlays.push(RowOverlay {
            kind: OverlayKind::Dot { color: 0 },
            corner: OverlayCorner::TopRight,
            label_key: None,
        });

        let content = build_content(&r).expect("a chip is shown");
        assert_eq!(
            content.details.len(),
            4,
            "exactly one tag row must be added: {:?}",
            content.details
        );
        assert!(
            content
                .details
                .iter()
                .any(|(_, v)| v == "作業中, あとで読む"),
            "{:?}",
            content.details
        );
    }

    /// Without tags, no row is added.
    #[test]
    fn no_tags_means_no_tag_row() {
        let content = build_content(&roles("a.txt", "3", "TXT", "2026/07/26 10:00", false))
            .expect("a chip is shown");
        assert_eq!(content.details.len(), 3);
    }

    #[test]
    fn file_shows_type_size_and_modified() {
        let content = build_content(&roles(
            "report.txt",
            "1,234",
            "テキスト ドキュメント",
            "2026/07/26 10:00",
            false,
        ))
        .expect("a file shows a chip");
        assert_eq!(content.name, "report.txt");
        let values: Vec<&str> = content.details.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(
            values,
            vec!["テキスト ドキュメント", "1,234", "2026/07/26 10:00"]
        );
    }

    /// #1987: the name in the chip is also shown with the same spelling as the list.
    ///
    /// The chip is the only surface that **wraps and shows the whole name**, and the tail cut off
    /// by the column width can be read here for the first time. If only this showed the raw name,
    /// it would take the most confusing form: "neutralized in the list but reversed in the
    /// chip".
    #[test]
    fn the_tip_opens_bidi_controls_in_the_name() {
        let content = build_content(&roles(
            "photo\u{202E}gnp.exe",
            "1,234",
            "アプリケーション",
            "2026/07/26 10:00",
            false,
        ))
        .expect("a file shows a chip");
        assert_eq!(content.name, "photo<U+202E>gnp.exe");
    }

    #[test]
    fn directory_omits_size_row() {
        let content = build_content(&roles(
            "Documents",
            " <DIR>",
            "ファイルフォルダー",
            "2026/07/26 10:00",
            true,
        ))
        .expect("a folder shows a chip too");
        let values: Vec<&str> = content.details.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(values, vec!["ファイルフォルダー", "2026/07/26 10:00"]);
    }

    #[test]
    fn parent_dir_row_has_no_tip() {
        // `..` has an empty type and modified time. A chip with only a name is not shown.
        assert!(build_content(&roles("..", "", "", "", true)).is_none());
    }

    #[test]
    fn empty_size_text_is_skipped() {
        let content = build_content(&roles("a.bin", "   ", "BIN ファイル", "", false))
            .expect("a chip is shown even with only a type");
        let values: Vec<&str> = content.details.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(values, vec!["BIN ファイル"]);
    }

    #[test]
    fn label_keeps_measured_width_when_line_fits() {
        // A line that fits does not trim the label. Even a label wider than half the content
        // width is as measured.
        assert_eq!(split_label_width(70, 30, 200), 70);
        assert_eq!(split_label_width(52, 8, 60), 52);
    }

    #[test]
    fn label_yields_a_third_to_the_value_when_line_overflows() {
        // Only a line cut at the maximum trims the label, leaving 1/3 to the value.
        assert_eq!(split_label_width(300, 200, 420), 420 - 140);
        // Even when trimming, it is not widened beyond the measured width.
        assert_eq!(split_label_width(100, 400, 420), 100);
    }

    const WORK: RECT = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1040,
    };

    #[test]
    fn placed_below_right_of_cursor() {
        let (x, y) = place(POINT { x: 100, y: 200 }, 300, 80, WORK, 96);
        assert_eq!((x, y), (100 + CURSOR_OFFSET_X, 200 + CURSOR_OFFSET_Y));
    }

    #[test]
    fn clamped_to_right_edge() {
        let (x, _) = place(POINT { x: 1900, y: 200 }, 300, 80, WORK, 96);
        assert_eq!(x, 1920 - 300);
    }

    #[test]
    fn flipped_above_cursor_at_bottom_edge() {
        let (_, y) = place(POINT { x: 100, y: 1030 }, 300, 80, WORK, 96);
        assert_eq!(y, 1030 - FLIP_GAP - 80);
    }

    #[test]
    fn never_leaves_work_area_when_too_large() {
        // Even a chip larger than the work area is fitted to the top-left (it is not let protrude
        // into negative coordinates).
        let (x, y) = place(POINT { x: 100, y: 200 }, 3000, 2000, WORK, 96);
        assert_eq!((x, y), (0, 0));
    }

    #[test]
    fn offsets_scale_with_dpi() {
        let (x, y) = place(POINT { x: 100, y: 200 }, 300, 80, WORK, 192);
        assert_eq!(
            (x, y),
            (100 + CURSOR_OFFSET_X * 2, 200 + CURSOR_OFFSET_Y * 2)
        );
    }

    // ---- Thumbnails (#1435) ----

    #[test]
    fn wants_thumbnail_for_images_and_videos_only() {
        for name in [
            "a.png", "B.JPG", "c.jpeg", "d.webp", "e.mp4", "f.MOV", "g.mkv",
        ] {
            assert!(wants_thumbnail(name, false), "{name}");
        }
        // Extensions that are neither image nor video, no extension, .ts which collides with
        // TypeScript, and folders.
        for name in ["a.txt", "b.pdf", "README", ".gitignore", "c.ts", "d.exe"] {
            assert!(!wants_thumbnail(name, false), "{name}");
        }
        assert!(
            !wants_thumbnail("photos.png", true),
            "a folder is excluded even if its name looks like an image"
        );
    }

    #[test]
    fn fit_image_keeps_aspect_and_never_upscales() {
        // Wide and tall images fit the long side to the frame and keep the ratio.
        assert_eq!(fit_image(1024, 512, 256), (256, 128));
        assert_eq!(fit_image(300, 600, 256), (128, 256));
        // An image smaller than the frame is not enlarged.
        assert_eq!(fit_image(48, 32, 256), (48, 32));
        // Even with an extreme ratio, a side does not become 0.
        assert_eq!(fit_image(10_000, 1, 256), (256, 1));
        // Invalid dimensions give empty.
        assert_eq!(fit_image(0, 10, 256), (0, 0));
    }

    type Freed = std::sync::Arc<std::sync::atomic::AtomicUsize>;

    #[derive(Debug)]
    struct MockThumb {
        id: isize,
        freed: Freed,
    }

    impl ThumbBitmap for MockThumb {
        fn hbitmap(&self) -> isize {
            self.id
        }
    }

    impl Drop for MockThumb {
        fn drop(&mut self) {
            self.freed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn thumb(id: isize, freed: &Freed) -> Option<Box<dyn ThumbBitmap>> {
        Some(Box::new(MockThumb {
            id,
            freed: freed.clone(),
        }))
    }

    fn freed_count(freed: &Freed) -> usize {
        freed.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[test]
    fn tip_thumb_cache_remembers_images_and_failures() {
        let freed = Freed::default();
        let mut cache = TipThumbCache::new(4);
        assert!(cache.get(1).is_none(), "no record");
        cache.insert(1, thumb(11, &freed));
        cache.insert(2, None);
        assert_eq!(cache.get(1).unwrap().unwrap().hbitmap(), 11);
        assert!(
            matches!(cache.get(2), Some(None)),
            "a 'could not be made' record differs from 'no record' (so it is not re-requested)"
        );
    }

    #[test]
    fn tip_thumb_cache_evicts_least_recently_used() {
        let freed = Freed::default();
        let mut cache = TipThumbCache::new(2);
        cache.insert(1, thumb(11, &freed));
        cache.insert(2, thumb(12, &freed));
        // Look up 1 to make it the newest → the one removed by the next insertion is 2.
        let _ = cache.get(1);
        cache.insert(3, thumb(13, &freed));
        assert_eq!(cache.len(), 2);
        assert!(cache.get(2).is_none(), "the oldest (2) is removed");
        assert!(cache.get(1).is_some());
        assert_eq!(freed_count(&freed), 1, "the removed one is freed");
    }

    #[test]
    fn tip_image_outlives_eviction_while_shown() {
        // The reference held by the displayed chip is not freed even when it leaves the cache. It
        // is freed only once it is let go.
        let freed = Freed::default();
        let mut cache = TipThumbCache::new(1);
        cache.insert(1, thumb(11, &freed));
        let shown = cache.get(1).unwrap().unwrap();
        cache.insert(2, thumb(12, &freed));
        cache.clear();
        assert_eq!(freed_count(&freed), 1, "only 2 is freed");
        assert_eq!(shown.hbitmap(), 11);
        drop(shown);
        assert_eq!(freed_count(&freed), 2);
    }

    #[test]
    fn plan_requests_only_unrecorded_media() {
        let freed = Freed::default();
        let image: TipImage = Rc::new(thumb(5, &freed).unwrap());
        // A non-target gets neither a picture nor a request, even if there is a record.
        assert!(matches!(
            plan_tip_image(false, Some(Some(image.clone()))),
            (None, false)
        ));
        // A picture at hand is attached as is and not requested again.
        let (img, request) = plan_tip_image(true, Some(Some(image)));
        assert_eq!(img.map(|i| i.hbitmap()), Some(5));
        assert!(!request);
        // A "could not be made" record is not requested again.
        assert!(matches!(plan_tip_image(true, Some(None)), (None, false)));
        // With no record, request it.
        assert!(matches!(plan_tip_image(true, None), (None, true)));
    }

    #[test]
    fn request_accepts_only_the_latest_ask_once() {
        let mut req = TipThumbRequest::default();
        assert!(
            !req.accept(1),
            "a result that was not requested is not accepted"
        );
        req.ask(1);
        req.ask(2);
        assert!(
            !req.accept(1),
            "the earlier request that was replaced is not accepted"
        );
        assert!(req.accept(2));
        assert!(!req.accept(2), "it is accepted only once");
    }

    #[test]
    fn request_is_forgotten_on_list_change_and_on_its_diff() {
        let mut req = TipThumbRequest::default();
        // A list replacement (navigation): it must not attach to the item with the same stable ID
        // at the destination.
        req.ask(1);
        req.forget();
        assert!(!req.accept(1));
        // A differential update discards only the item concerned.
        req.ask(3);
        req.forget_if(4);
        assert!(
            req.accept(3),
            "a differential update of another item does not discard it"
        );
        req.ask(3);
        req.forget_if(3);
        assert!(
            !req.accept(3),
            "a stale result for an item whose content changed is not accepted"
        );
    }

    #[test]
    fn replacing_an_entry_releases_the_old_image() {
        let freed = Freed::default();
        let mut cache = TipThumbCache::new(4);
        cache.insert(1, thumb(11, &freed));
        cache.insert(1, thumb(21, &freed));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get(1).unwrap().unwrap().hbitmap(), 21);
        assert_eq!(freed_count(&freed), 1);
        cache.remove(1);
        assert!(cache.is_empty());
    }
}
