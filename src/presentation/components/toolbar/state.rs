//! Window state of the command bar (#677).

use super::commands::CommandContext;
use crate::presentation::accessibility::bar::BarSignature;
use crate::presentation::motion::WindowHoverFade;
use crate::presentation::theme::CommandBarColors;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::HICON;

/// One button placed on the bar.
pub(crate) struct ButtonItem {
    /// `menu::IDM_*`. Sent as `WM_COMMAND(id)` on click.
    pub(crate) id: usize,
    /// Whether it can run. When false the button is grayed out and clicks are ignored.
    pub(crate) enabled: bool,
    /// The glyph drawn in the current theme color and DPI (when enabled).
    pub(crate) icon: Option<HICON>,
    /// Same, for the disabled state. Two are kept because the color differs between enabled and
    /// disabled.
    pub(crate) icon_disabled: Option<HICON>,
}

/// The placement of one button. All in the bar's client coordinates.
///
/// Only `PartialEq` is derived, because `RECT` does not implement `Eq`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ButtonLayout {
    /// The rectangle of the backplate and of the hit test.
    pub(crate) rect: RECT,
    /// The canvas rectangle the glyph is drawn in (the center of `rect`).
    pub(crate) icon_rect: RECT,
}

/// Mutable state the window procedure touches through `GWLP_USERDATA`.
pub(crate) struct CommandBarState {
    /// The primary buttons (the commands of the effective configuration
    /// `CommandBarLayout::primary`, in the same order, #2604).
    pub(crate) buttons: Vec<ButtonItem>,
    /// The positions in `buttons` that **get a separator right before them**
    /// ([`split_primary`](super::commands::split_primary) builds them from the separators of the
    /// effective configuration). They divide groups of different nature (#1038).
    pub(crate) group_breaks: Vec<usize>,
    /// The "…" overflow button. Always exactly one. Disabled only in a configuration with no
    /// command to put on it (#2604).
    pub(crate) overflow: ButtonItem,
    /// The placements actually laid out on the bar. The first `primary_shown` correspond to
    /// `buttons`, and the next one (i.e. the last) is the placement of `overflow`. When the width
    /// is short, `primary_shown < buttons.len()`.
    pub(crate) layouts: Vec<ButtonLayout>,
    /// How many leading entries of `layouts` correspond to `buttons`. It is also the position of
    /// `overflow`.
    pub(crate) primary_shown: usize,
    /// The separators. It holds, from the left, the group boundaries (`group_breaks`, #1038) and
    /// the one "between the primary buttons and the '…'". Empty when the width is too short to
    /// lay out even one button.
    pub(crate) separators: Vec<RECT>,
    /// The hovered button (an index into `layouts`) and the fade in and out of it (#682).
    pub(crate) hover: WindowHoverFade<usize>,
    /// The pressed button (an index into `layouts`).
    pub(crate) pressed: Option<usize>,
    /// The button with keyboard focus (an index into `layouts`). `None` on a bar without focus.
    pub(crate) focused: Option<usize>,
    /// Whether `TrackMouseEvent(TME_LEAVE)` is subscribed. Released when `WM_MOUSELEAVE` arrives.
    pub(crate) tracking_mouse: bool,
    /// The command-availability context reflected last. Nothing is repainted when it is the same.
    pub(crate) context: CommandContext,
    pub(crate) colors: CommandBarColors,
    pub(crate) dpi: u32,
    /// Whether Mica is extended into the header band (#822). When true, the bar background is not
    /// painted so the glass shows through, and the icons and backplates are drawn with alpha.
    /// When false (an unsupported OS), it is opaque as before.
    pub(crate) mica_active: bool,
    /// The state when a WinEvent was last sent to assistive technology (#1222).
    /// Only [`accessible::notify_changes`](super::accessible::notify_changes) reads and writes it.
    pub(crate) last_a11y: BarSignature,
}

impl CommandBarState {
    /// The index of the "…" button within `layouts`.
    ///
    /// It is the **number laid out** (`primary_shown`), not `buttons.len()`. The two differ when
    /// the width is short and primary buttons were dropped.
    pub(crate) fn overflow_index(&self) -> usize {
        self.primary_shown
    }

    /// Returns the button at `index`. For `overflow_index()` it is the "…".
    pub(crate) fn button_at(&self, index: usize) -> Option<&ButtonItem> {
        if index == self.overflow_index() {
            Some(&self.overflow)
        } else {
            self.buttons.get(index)
        }
    }

    /// A hit test that targets enabled buttons only. A disabled button is neither hovered nor
    /// pressed.
    pub(crate) fn enabled_at(&self, index: usize) -> bool {
        self.button_at(index).is_some_and(|b| b.enabled)
    }

    /// Replaces the primary buttons (the configuration change of #2604) and returns the old buttons
    /// that were removed (the caller destroys the icons).
    ///
    /// Pressed and focus are held as **indices into the layout**, so when the order changes the
    /// same index points at a different button. They are dropped so that a button held down does
    /// not fire as a different command on `WM_LBUTTONUP`. The layouts (`layouts`) belong to the
    /// old order too, so they are emptied and nothing is hit until the next `recompute_layout`.
    /// Hover owns the window's timer, so the caller stops it.
    pub(crate) fn replace_buttons(
        &mut self,
        buttons: Vec<ButtonItem>,
        group_breaks: Vec<usize>,
    ) -> Vec<ButtonItem> {
        self.pressed = None;
        self.focused = None;
        self.layouts.clear();
        self.separators.clear();
        self.primary_shown = 0;
        self.group_breaks = group_breaks;
        std::mem::replace(&mut self.buttons, buttons)
    }
}
