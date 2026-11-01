use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::components::specs::FolderBarItem;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::CommandBarColors;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::HFONT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

/// Which part of the band was hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum HitZone {
    /// A bookmark button. The value is the **bookmark index** (an index into
    /// [`FolderBarState::items`]), not the placement index (when the tail goes into the "»"
    /// because of insufficient width the two do not drift — they coincide because buttons are
    /// laid out from the front — but they are kept distinct in meaning).
    Button(usize),
    /// The "»" that shows the bookmarks that did not fit.
    Chevron,
}

/// The rectangles for one button placed on screen.
pub(crate) struct ButtonLayout {
    /// An index into [`FolderBarState::items`].
    pub index: usize,
    /// The rectangle for hit testing and the backplate (in the bar's client coordinates).
    pub rect: RECT,
    /// The folder glyph.
    pub icon_rect: RECT,
    /// The label.
    pub text_rect: RECT,
}

/// The colors of the text and the glyph. It holds only what the command bar's colors (backplate,
/// border) lack.
#[derive(Clone, Copy)]
pub(crate) struct FolderBarColors {
    pub bar: CommandBarColors,
    /// The label color.
    pub text: COLORREF,
    /// The color of the hint text for zero bookmarks (one step weaker than the label).
    pub hint: COLORREF,
}

impl Default for FolderBarColors {
    fn default() -> Self {
        Self {
            bar: CommandBarColors::default(),
            text: COLORREF(0),
            hint: COLORREF(0x0080_8080),
        }
    }
}

pub(crate) struct FolderBarState {
    /// The bookmarks to lay out (in registration order).
    pub items: Vec<FolderBarItem>,
    /// The generation of the bookmarks when `items` was built (#1431). `None` if none has been
    /// received yet.
    pub generation: Option<u64>,
    /// The buttons actually laid out (`shown` of them from the front).
    pub layouts: Vec<ButtonLayout>,
    /// The rectangle of the "»" when not everything fit. `None` if everything fit.
    pub chevron_rect: Option<RECT>,
    /// The rectangle of the hint text for zero bookmarks.
    pub hint_rect: Option<RECT>,
    /// The hover position and the fade in and out of it (#682).
    pub hover: WindowHoverFade<HitZone>,
    /// The press position of the left button.
    pub pressed: Option<HitZone>,
    /// The press position of the middle button (open in a new tab). Held separately from the
    /// left.
    pub middle_pressed: Option<HitZone>,
    /// The press position of the right button (context menu). Held separately from the left (the
    /// same reason as #1714).
    pub right_pressed: Option<HitZone>,
    /// The item that has keyboard focus.
    pub focused: Option<HitZone>,
    /// The button that a file drag is pointing at (the bookmark index).
    pub drag_hover: Option<usize>,
    pub font: HFONT,
    pub dpi: u32,
    pub colors: FolderBarColors,
    /// The folder glyph (rendered with the current color and DPI).
    pub folder_icon: Option<HICON>,
    pub tracking_mouse: bool,
    pub client_width: i32,
    pub client_height: i32,
    /// Whether Mica has been extended into the header band (#822).
    pub mica_active: bool,
    /// The state when a WinEvent was last sent to assistive technology (#1222).
    pub last_a11y: BarSignature,
}

impl FolderBarState {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            generation: None,
            layouts: Vec::new(),
            chevron_rect: None,
            hint_rect: None,
            hover: WindowHoverFade::new(super::HOVER_FADE_TIMER_ID),
            pressed: None,
            middle_pressed: None,
            right_pressed: None,
            focused: None,
            drag_hover: None,
            font: HFONT::default(),
            dpi: 96,
            colors: FolderBarColors::default(),
            folder_icon: None,
            tracking_mouse: false,
            client_width: 0,
            client_height: 0,
            mica_active: false,
            last_a11y: BarSignature::default(),
        }
    }

    /// Among the laid-out buttons, the one for bookmark `index`.
    pub fn layout_of(&self, index: usize) -> Option<&ButtonLayout> {
        self.layouts.iter().find(|l| l.index == index)
    }

    /// The order of the laid-out items (the keyboard traversal order). The "»" comes after the
    /// buttons.
    pub fn focus_order(&self) -> Vec<HitZone> {
        let mut order: Vec<HitZone> = self
            .layouts
            .iter()
            .map(|l| HitZone::Button(l.index))
            .collect();
        if self.chevron_rect.is_some() {
            order.push(HitZone::Chevron);
        }
        order
    }

    /// The indexes of the bookmarks that did not fit and went into the "»" (in registration
    /// order).
    pub fn hidden_indices(&self) -> Vec<usize> {
        (0..self.items.len())
            .filter(|&i| self.layout_of(i).is_none())
            .collect()
    }
}
