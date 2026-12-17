//! The window state of the home view (#681).
//!
//! As with the DriveBar (#832), all public methods take `&self`, so the mutable state shared
//! with the window procedure is held through the interior mutability of `Cell` / `RefCell`. It
//! is touched only on the single UI thread.

use super::layout::{HomeLayout, HomeMetrics};
use crate::application::home_model::HomeModel;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::HomeColors;
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{DeleteObject, HFONT};

/// The contents the view displays (the model + the icon index of each card).
///
/// The icon indexes (`iIcon` of the system image list) are received **together with the model**
/// because resolving them needs `SHGetFileInfoW`, which can block for a long time on a
/// disconnected drive or a pin on the network. It is finished on the background thread together
/// with building the model, and the UI thread only draws (the lesson of #1198).
#[derive(Debug, Clone, Default)]
pub struct HomeContent {
    /// Whether collection has finished even once. **The default is `false`** (= nothing has been
    /// read yet).
    ///
    /// Held to distinguish "not read yet" from "read, and the result has no cards at all". Without
    /// the distinction, during collection (measured: around 5 seconds in a configuration that
    /// includes a NAS) "Nothing to show here" would be shown the whole time, and then the cards
    /// would appear right after. Collection always returns it as `true`, in
    /// [`collect_content`](crate::presentation::windows::window_state::home_controller).
    pub loaded: bool,
    pub model: HomeModel,
    /// The icon index corresponding to the card's **serial number** (the same flat order as
    /// [`layout`](super::layout)). If its length does not match the number of cards in the model,
    /// the missing ones are drawn with the default icon.
    pub icons: Vec<i32>,
}

/// The mutable state the window procedure touches via `GWLP_USERDATA`.
pub(crate) struct HomeViewState {
    /// The contents being displayed.
    pub(crate) content: RefCell<HomeContent>,
    /// The layout computed for the current client dimensions. Rebuilt when `content` / the client
    /// width / the DPI changes (not rebuilt on scroll).
    pub(crate) layout: RefCell<HomeLayout>,
    /// The layout dimensions after scaling. Rebuilt on a DPI change.
    pub(crate) metrics: Cell<HomeMetrics>,
    /// The vertical scroll amount (px, 0 or more).
    pub(crate) scroll_offset: Cell<i32>,
    /// The part of the wheel rotation that was less than a pixel (#3385).
    pub(crate) wheel_rest: Cell<i32>,
    pub(crate) client_width: Cell<i32>,
    pub(crate) client_height: Cell<i32>,
    pub(crate) dpi: Cell<u32>,
    pub(crate) colors: Cell<HomeColors>,
    /// The dimming amount of the inactive pane (#1429). After the contents are drawn, the
    /// background color is laid over them with this opacity. **0 means no dimming** (the
    /// default, high contrast, the active pane). The value is distributed by
    /// [`PaneManager`](crate::presentation::windows::window_state::PaneManager).
    pub(crate) inactive_dim: Cell<u8>,
    /// The serial number of the card being hovered, and the fade in and out of it (#682).
    ///
    /// Reads and writes go through [`set_hover`](Self::set_hover) /
    /// [`hover_alpha`](Self::hover_alpha) (a `Cell` requires taking the content out and writing
    /// it back, so touching it raw easily drops an update).
    pub(crate) hover: Cell<WindowHoverFade<usize>>,
    /// The serial number of the card with keyboard focus. Whether the view itself has focus is
    /// held separately by [`focused`](Self::focused) (needed to decide whether to show the focus
    /// frame).
    pub(crate) focused_card: Cell<Option<usize>>,
    /// Whether this view has keyboard focus.
    pub(crate) focused: Cell<bool>,
    /// Whether `TrackMouseEvent(TME_LEAVE)` is already subscribed.
    pub(crate) tracking_mouse: Cell<bool>,
    /// The serial number of a card that was activated but that the parent has not yet taken over.
    ///
    /// The window procedure can hold only `&HomeViewState`, so before sending
    /// `HVN_ITEM_ACTIVATED` it is placed here, and the parent takes it over with
    /// [`HomeView::take_activated_target`](super::HomeView::take_activated_target) (the same
    /// hand-off as `take_pending_*` of `ItemListView`).
    pub(crate) pending_activation: Cell<Option<usize>>,
    /// The font of section headings and card headings (`BodyStrong`).
    pub(crate) header_font: Cell<HFONT>,
    /// The font of subtitles (`Caption`).
    pub(crate) sub_font: Cell<HFONT>,
}

impl HomeViewState {
    /// Moves the hover target (#682). Redrawing and the frame-by-frame advance timer are taken
    /// care of by [`WindowHoverFade`].
    pub(crate) fn set_hover(&self, window: HWND, card: Option<usize>) {
        let mut fade = self.hover.get();
        fade.set_target(window, card, self.colors.get().high_contrast);
        self.hover.set(fade);
    }

    /// Advances the fade by one frame (#682).
    pub(crate) fn tick_hover(&self, window: HWND) {
        let mut fade = self.hover.get();
        fade.tick(window);
        self.hover.set(fade);
    }

    /// The hover intensity on card `index` (0..=1, #682).
    pub(crate) fn hover_alpha(&self, index: usize) -> f32 {
        self.hover.get().alpha(index)
    }

    /// Kills the fade timer (`Drop`, #682).
    pub(crate) fn stop_hover(&self, window: HWND) {
        let mut fade = self.hover.get();
        fade.stop(window);
        self.hover.set(fade);
    }

    pub(crate) fn new() -> Self {
        Self {
            content: RefCell::new(HomeContent::default()),
            layout: RefCell::new(HomeLayout::default()),
            metrics: Cell::new(HomeMetrics::scaled(|v| v)),
            scroll_offset: Cell::new(0),
            wheel_rest: Cell::new(0),
            client_width: Cell::new(0),
            client_height: Cell::new(0),
            dpi: Cell::new(96),
            colors: Cell::new(HomeColors::default()),
            inactive_dim: Cell::new(0),
            hover: Cell::new(WindowHoverFade::new(super::HOVER_FADE_TIMER_ID)),
            focused_card: Cell::new(None),
            focused: Cell::new(false),
            tracking_mouse: Cell::new(false),
            pending_activation: Cell::new(None),
            header_font: Cell::new(HFONT(std::ptr::null_mut())),
            sub_font: Cell::new(HFONT(std::ptr::null_mut())),
        }
    }

    /// The total number of cards.
    pub(crate) fn card_count(&self) -> usize {
        self.content.borrow().model.card_count()
    }

    /// The maximum amount that can be scrolled (px). 0 if the contents fit entirely.
    pub(crate) fn max_scroll(&self) -> i32 {
        (self.layout.borrow().content_height - self.client_height.get()).max(0)
    }

    /// Sets the scroll amount, rounded into the valid range. Returns `true` if the value moved.
    pub(crate) fn set_scroll(&self, offset: i32) -> bool {
        let clamped = offset.clamp(0, self.max_scroll());
        let changed = clamped != self.scroll_offset.get();
        self.scroll_offset.set(clamped);
        changed
    }

    /// Recomputes the layout with the current client width and DPI. The scroll amount is rounded
    /// into the new range.
    pub(crate) fn relayout(&self) {
        let metrics = self.metrics.get();
        let layout = super::layout::layout(
            &self.content.borrow().model,
            &metrics,
            self.client_width.get(),
        );
        *self.layout.borrow_mut() = layout;
        // The contents may have shrunk, leaving the current scroll amount out of range.
        let clamped = self.scroll_offset.get().clamp(0, self.max_scroll());
        self.scroll_offset.set(clamped);
        // If the focus position exceeds the number of cards, drop it (when the count decreased
        // because of a model swap).
        if let Some(index) = self.focused_card.get()
            && index >= self.card_count()
        {
            self.focused_card.set(None);
        }
        // The hover is looked up again from the mouse position every time, but it becomes invalid
        // the moment the layout changes. Discard the fade (#682) too (the key is the serial
        // number, so if it were kept, a different card would light up and fade away).
        let mut fade = self.hover.get();
        fade.clear();
        self.hover.set(fade);
    }

    /// Replaces the fonts. **The old fonts are always destroyed** (`CreateFontIndirectW` is called
    /// on every theme or DPI change, so unless they are discarded, GDI handles pile up).
    pub(crate) fn set_fonts(&self, header: HFONT, sub: HFONT) {
        for (slot, next) in [(&self.header_font, header), (&self.sub_font, sub)] {
            let old = slot.replace(next);
            if !old.is_invalid() {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
    }

    /// Releases the GDI objects held (`WM_DESTROY`).
    pub(crate) fn release_fonts(&self) {
        for slot in [&self.header_font, &self.sub_font] {
            let old = slot.replace(HFONT(std::ptr::null_mut()));
            if !old.is_invalid() {
                unsafe {
                    let _ = DeleteObject(old.into());
                }
            }
        }
    }
}
