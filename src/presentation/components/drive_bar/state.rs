//! The window state of the DriveBar (#832).
//!
//! All methods of the trait
//! [`DriveBarOperation`](crate::presentation::components::specs::DriveBarOperation) take
//! `&self`, so the mutable state shared with the window procedure is held through the interior
//! mutability of `Cell` / `RefCell`. It is touched only on the single UI thread, and drawing
//! (`WM_PAINT`) and state updates (`add_drive` etc.) are never nested, so borrows never
//! conflict.

use super::capacity::{CapacityCache, new_cache};
use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::components::popup_menu::MenuPopupStyle;
use crate::presentation::components::tooltip::Tooltip;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::DriveBarColors;
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::HFONT;

/// The mutable state the window procedure touches via `GWLP_USERDATA`.
pub(crate) struct DriveBarState {
    /// The drive strings to display. Updated by `add_drive` / `clear_drives`. The values are the
    /// return value of the source `FileSystem::list_drives()` as is, and locally they are in the
    /// **`"C:\"` form** (with a trailing separator). When matching, this trailing separator is
    /// dropped before comparing (#972).
    pub(crate) drives: RefCell<Vec<String>>,
    /// The selected index. Updated by `set_cur_sel` / `select_drive_from_path`.
    /// These only synchronize the display and do not send `CBN_SELCHANGE` to the parent (the same
    /// semantics as `CB_SETCURSEL`).
    pub(crate) selected: Cell<Option<usize>>,
    /// The hover of the field and the fade in and out of it (#682).
    ///
    /// This island has only one hover target, so the key is `()`. Reads and writes go through
    /// [`set_hover`](Self::set_hover) / [`hover_alpha`](Self::hover_alpha) (a `Cell` requires
    /// taking the content out and writing it back, so touching it raw easily drops an update).
    pub(crate) hover: Cell<WindowHoverFade<()>>,
    /// Whether it has keyboard focus.
    pub(crate) focused: Cell<bool>,
    /// Whether `TrackMouseEvent(TME_LEAVE)` is already subscribed. Cleared on receiving
    /// `WM_MOUSELEAVE`.
    pub(crate) tracking_mouse: Cell<bool>,
    /// The current colors. Swapped in from `Toolbar` on a theme switch.
    pub(crate) colors: Cell<DriveBarColors>,
    /// The theme for drawing the dropdown with the self-drawn popup (#853). Before the theme is
    /// applied (right after startup, when `apply_theme` has never been passed), it is `None`, and
    /// only then is the standard menu shown.
    pub(crate) menu_style: Cell<Option<MenuPopupStyle>>,
    pub(crate) dpi: Cell<u32>,
    /// Whether Mica has been extended into the header band (#822). When true, the outer edge of
    /// the island is not painted and the glass is left, and the island and text are drawn with
    /// alpha. When false (an unsupported OS), it is opaque as before.
    pub(crate) mica_active: Cell<bool>,
    /// The font for drawing drive names (the body UI font).
    pub(crate) font: Cell<HFONT>,
    /// The free-space tooltip tied to the island (#881). There is one tool (the island's client
    /// rectangle). `None` if creation failed, in which case only the capacity tooltip no longer
    /// appears. It is held in a `RefCell` because updating the string (which needs
    /// `&mut Tooltip`) is done from the `&self` trait methods and `wnd_proc`.
    pub(crate) tooltip: RefCell<Option<Tooltip>>,
    /// The per-drive free-space cache (#881). A background thread writes it and the UI thread
    /// reads it. The foundation that keeps the UI from being blocked by queries to slow drives
    /// (see the `capacity` module).
    pub(crate) capacities: CapacityCache,
    /// The state when a WinEvent was last sent to assistive technology (#1222).
    /// Only [`accessible::notify_changes`](super::accessible::notify_changes) reads and writes it.
    pub(crate) last_a11y: Cell<BarSignature>,
}

impl DriveBarState {
    pub(crate) fn new() -> Self {
        Self {
            drives: RefCell::new(Vec::new()),
            selected: Cell::new(None),
            hover: Cell::new(WindowHoverFade::new(super::HOVER_FADE_TIMER_ID)),
            focused: Cell::new(false),
            tracking_mouse: Cell::new(false),
            colors: Cell::new(DriveBarColors::default()),
            menu_style: Cell::new(None),
            dpi: Cell::new(96),
            mica_active: Cell::new(false),
            font: Cell::new(HFONT(std::ptr::null_mut())),
            tooltip: RefCell::new(None),
            capacities: new_cache(),
            last_a11y: Cell::new(BarSignature::default()),
        }
    }

    /// The selected drive string. `None` if nothing is selected.
    pub(crate) fn selected_drive(&self) -> Option<String> {
        let idx = self.selected.get()?;
        self.drives.borrow().get(idx).cloned()
    }

    /// Switches the hover (#682). Returns `true` if the state changed. Redrawing and the
    /// frame-by-frame advance timer are taken care of by [`WindowHoverFade`].
    pub(crate) fn set_hover(&self, window: HWND, hovered: bool) -> bool {
        let mut fade = self.hover.get();
        let changed = fade.set_target(
            window,
            hovered.then_some(()),
            self.colors.get().high_contrast,
        );
        self.hover.set(fade);
        changed
    }

    /// Advances the fade by one frame (#682).
    pub(crate) fn tick_hover(&self, window: HWND) {
        let mut fade = self.hover.get();
        fade.tick(window);
        self.hover.set(fade);
    }

    /// The current hover intensity (0..=1, #682).
    pub(crate) fn hover_alpha(&self) -> f32 {
        self.hover.get().alpha(())
    }

    /// Kills the fade timer (`Drop`, #682).
    pub(crate) fn stop_hover(&self, window: HWND) {
        let mut fade = self.hover.get();
        fade.stop(window);
        self.hover.set(fade);
    }
}
