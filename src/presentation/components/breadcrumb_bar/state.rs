use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::breadcrumb::BreadcrumbSegment;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::BreadcrumbColors;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::HFONT;

/// Where in the bar a click landed.
///
/// Distinguishes a chevron from true blank space. If the two were mixed, a click on a chevron
/// would be treated as blank and enter edit mode (the entry to editing is "a click on blank
/// space", while a chevron opens a flyout).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HitZone {
    /// On a segment's label / backplate. The value is the absolute index into `segments`.
    Segment(usize),
    /// On the chevron right after a segment. The value is the absolute index of **the segment
    /// whose children that chevron lists** (#825). The chevron of the last segment lists the
    /// children under the current location.
    Chevron(usize),
    /// On the "…" that stands for ancestors omitted for lack of width (#825). The omitted
    /// ancestors can be navigated to directly.
    Overflow,
    /// Blank space that hits neither a segment nor a chevron.
    Blank,
}

/// The rectangles of one segment placed on screen.
///
/// When the width is short, segments on the leading side are omitted, so this is **not** 1:1 with
/// `segments`. [`SegmentLayout::index`] holds which segment it points at.
pub(crate) struct SegmentLayout {
    /// The absolute index in [`BreadcrumbState::segments`].
    pub index: usize,
    /// The rectangle of the click test and of the hover backplate.
    pub segment_rect: RECT,
    /// The label drawing rectangle (the inside, without the left and right padding).
    pub text_rect: RECT,
    /// The chevron rectangle right after it. **Also placed for the last segment** (it lists the
    /// children under the current location, #825). `None` only when no width is left at the right
    /// edge of the bar and it collapsed (neither drawn nor hit-tested).
    pub chevron_rect: Option<RECT>,
}

pub(crate) struct BreadcrumbState {
    /// The topmost ancestor comes first and the current location last.
    pub segments: Vec<BreadcrumbSegment>,
    pub layouts: Vec<SegmentLayout>,
    /// The rectangle of the "…" when leading segments were omitted for lack of width. `None` when
    /// nothing was omitted. Clicking it shows the flyout of the omitted ancestors (#825).
    pub overflow_rect: Option<RECT>,
    /// The hovered position (the target the backplate is drawn for) and the fade in and out of it
    /// (#682). `None` over blank space.
    pub hover: WindowHoverFade<HitZone>,
    /// Hover over the whole bar (#2609). A fade that changes the surface of the input field's
    /// island. Regardless of position, `Some(())` while the cursor is over the bar. Its timer is
    /// separate from that of the segments' [`Self::hover`].
    pub field_hover: WindowHoverFade<()>,
    /// The chevron waiting for its list of children to be fetched (#825). The value is the
    /// segment's absolute index. It is drawn in the pressed state to show "Loading" (the UI thread
    /// is not blocked).
    pub pending_chevron: Option<usize>,
    /// The position where a press began. `None` means no button is pressed, which is distinct from
    /// `Some(HitZone::Blank)` (pressed on blank space).
    pub pressed: Option<HitZone>,
    /// The position where a right-button press began (#1714). It is held **separately** from the
    /// left [`Self::pressed`]. If the two were merged, pressing with the left and releasing with
    /// the right (or the reverse) would make the press and release zones match, and the action of
    /// a button that was not pressed would run.
    pub right_pressed: Option<HitZone>,
    pub font: HFONT,
    pub dpi: u32,
    pub colors: BreadcrumbColors,
    pub tracking_mouse: bool,
    /// The most recent client width. Used by the layout computation.
    pub client_width: i32,
    /// The bar height used by the most recent layout computation (#2609). The segment rectangles
    /// are shrunk vertically to sit inside the island's frame, so the vertical extent of the click
    /// test uses this (the whole bar).
    pub client_height: i32,
    /// Whether Mica is extended into the header band (#822). When true, the background is not
    /// painted so the glass shows through, and the text is drawn with alpha (`DrawThemeTextEx`).
    /// When false (an unsupported OS), it is an opaque background plus ordinary text as before.
    pub mica_active: bool,
    /// The state when a WinEvent was last sent to assistive technology (#1222).
    /// Only [`accessible::notify_changes`](super::accessible::notify_changes) reads and writes it.
    pub last_a11y: BarSignature,
}

impl BreadcrumbState {
    pub fn new() -> Self {
        Self {
            segments: Vec::new(),
            layouts: Vec::new(),
            overflow_rect: None,
            hover: WindowHoverFade::new(super::HOVER_FADE_TIMER_ID),
            field_hover: WindowHoverFade::new(super::FIELD_HOVER_FADE_TIMER_ID),
            pending_chevron: None,
            pressed: None,
            right_pressed: None,
            font: HFONT::default(),
            dpi: 96,
            colors: BreadcrumbColors::default(),
            tracking_mouse: false,
            client_width: 0,
            client_height: 0,
            mica_active: false,
            last_a11y: BarSignature::default(),
        }
    }
}
