//! A Windows 11 style custom popup menu (#853 / #678 Phase 2).
//!
//! The drawing and interaction layer that `show_popup` of
//! [`MenuBuilder`](super::menu_builder::MenuBuilder) uses instead of `TrackPopupMenu`. It takes
//! back by itself the look that the OS provided with the standard menu (8px rounded corners,
//! Acrylic, wide margins, rounded hover) and the interaction (↑↓/Enter/Esc/accelerators,
//! submenus, scrolling).
//!
//! # How the responsibilities are divided
//!
//! | Module | Owns |
//! | --- | --- |
//! | [`layout`] | Dimensions, placement, keyboard stepping (**pure logic with no HWND or DC**) |
//! | [`window`] | The window class, creation/destruction, receivers for `WM_PAINT` and the like |
//! | [`render`] | The content of one `WM_PAINT` |
//! | [`session`] | Nesting of popups and the **own modal loop** (traffic control of input) |
//! | [`accessible`] | Exposure to assistive technology (`WM_GETOBJECT`) |
//!
//! # Only shell submenus stay the standard menu
//!
//! `IContextMenu::QueryContextMenu` (#797) fills the owner-draw items and lazily created submenus
//! of shell extensions directly into an `HMENU`, and their drawing depends on
//! `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM`, which **the menu modal loop
//! dispatches**. A custom window cannot supply them, so only [`PopupItemKind::OsSubmenu`] is
//! opened with `TrackPopupMenu`. Windows 11 itself falls back to the legacy menu through "Show
//! more options", so the visual lineage matches this way too.
//!
//! # High contrast
//!
//! Neither rounded corners nor Acrylic are applied; the background, text and selection are drawn
//! with the system colors (`COLOR_WINDOW` / `COLOR_HIGHLIGHT`). **The icon changes its color
//! according to the state of the item**, so a single static color could not satisfy both states
//! — the constraint that made #1110 drop the icons altogether is resolved here.

pub(crate) mod accessible;
pub(crate) mod layout;
pub(crate) mod render;
pub(crate) mod session;
pub(crate) mod window;

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::HMENU;

use crate::presentation::theme::{ColorTokens, Theme};

/// The theme information needed to draw a popup.
///
/// [`Theme`] itself is not carried around because `MenuBuilder` is also used where no
/// `WindowState` can be borrowed (the drive bar #832, for example). It is `Copy`, so it can be
/// passed by value everywhere.
#[derive(Clone, Copy)]
pub struct MenuPopupStyle {
    /// Color tokens (they also tell whether high contrast is on).
    pub tokens: ColorTokens,
    /// The DPI of the drawing target. Every dimension is derived from it.
    pub dpi: u32,
    /// Whether the effective theme is dark.
    ///
    /// **This is needed separately from the color tokens.** Whether the DWM draws the Acrylic of
    /// `DWMSBT_TRANSIENTWINDOW` light or dark is decided by `DWMWA_USE_IMMERSIVE_DARK_MODE` and
    /// cannot be derived from the tokens. Without passing it, only the material stays light even
    /// under the dark theme and the white text becomes almost unreadable (confirmed on a real
    /// machine).
    pub dark: bool,
    /// Whether Acrylic (`DWMSBT_TRANSIENTWINDOW`) may be requested (#1421).
    ///
    /// It is taken from **the same single decision** as the Mica of the main window
    /// (`Theme::backdrop_requested`). The reasons to turn off a translucent backdrop (rendering
    /// defects, low-end machines, Remote Desktop) do not change with the kind of window, so this
    /// avoids the half-way state where Mica is off but the menu stays translucent.
    pub backdrop: bool,
}

impl MenuPopupStyle {
    /// Takes the style from the current theme.
    pub fn from_theme(theme: &Theme) -> Self {
        Self {
            tokens: *theme.colors(),
            dpi: theme.dpi(),
            dark: theme.get_current_mode() == crate::presentation::theme::ThemeMode::Dark,
            backdrop: theme.backdrop_requested(),
        }
    }
}

/// The content of one popup item.
pub enum PopupItemKind {
    /// An item that returns a command. When it is chosen, `id` becomes the return value of
    /// [`track`].
    Command {
        /// The command id passed to `MenuBuilder`.
        id: usize,
    },
    /// A submenu drawn by ourselves.
    Submenu(Vec<PopupItem>),
    /// A submenu whose content the OS (`IContextMenu`) filled into an `HMENU` (#797).
    /// It is delegated to `TrackPopupMenu` only when it opens.
    OsSubmenu(HMENU),
    /// A submenu whose content is fetched from [`LazySubmenuSource`] **when it opens** (#1359).
    ///
    /// `key` is an identifier assigned by the supplier, and the session does not know its
    /// meaning. The content is re-fetched with [`LazySubmenuSource::snapshot`] every time it
    /// opens, and when the supplier reports that it is "ready"
    /// ([`WM_POPUP_LAZY_READY`](window::WM_POPUP_LAZY_READY)), the open levels are redrawn.
    LazySubmenu {
        /// The identifier of the supplier.
        key: usize,
    },
    /// A separator line. It is neither selected nor hovered.
    Separator,
}

/// The side that supplies the content of a lazy submenu ([`PopupItemKind::LazySubmenu`])
/// (#1359).
///
/// # Why "the current content" and "go and fetch" are separated
///
/// Fetching the content (enumerating a folder, for example) can take tens of seconds on a slow
/// FS, so it cannot be waited for inside the modal loop (UI thread stall, #1087). The session
/// shows the content at the moment of opening (a provisional form that includes "Loading…" while
/// the fetch is in progress) at once, receives the completion of the fetch as a message, and
/// redraws.
///
/// The supplier stays borrowed for the whole modal loop, so it keeps its state with interior
/// mutability (`RefCell` and the like).
pub trait LazySubmenuSource {
    /// The current content of `key`. It may change before, during and after the fetch. If it is
    /// empty, the submenu does not open.
    fn snapshot(&self, key: usize) -> Vec<PopupItem>;

    /// Starts fetching the content of `key`. **It must be idempotent** (it is called every time
    /// the submenu is reopened).
    ///
    /// When the content is ready, `PostMessageW`
    /// [`WM_POPUP_LAZY_READY`](window::WM_POPUP_LAZY_READY) (`wParam` = `key`) to `notify`.
    /// `SendMessageW` is not used — the receiver is not the window procedure of `notify` but the
    /// modal loop of the session (`GetMessageW`).
    fn request(&self, key: usize, notify: HWND);
}

/// One popup item.
pub struct PopupItem {
    /// The display text.
    pub label: String,
    /// The Fluent glyph drawn in the icon column on the left (#672). With `None` there is no
    /// icon.
    pub glyph: Option<u16>,
    /// Whether it can be selected. If false, it is drawn dimmed and the keyboard skips it too.
    pub enabled: bool,
    /// Whether it is checked. If true, a check mark is drawn in the icon column
    /// (it takes precedence over [`glyph`](Self::glyph); the same position as `MF_CHECKED` of the
    /// standard menu).
    pub checked: bool,
    /// The kind.
    pub kind: PopupItemKind,
}

impl PopupItem {
    /// Whether this is a separator line.
    fn is_separator(&self) -> bool {
        matches!(self.kind, PopupItemKind::Separator)
    }

    /// Whether it has a submenu (custom or OS alike).
    fn has_submenu(&self) -> bool {
        matches!(
            self.kind,
            PopupItemKind::Submenu(_)
                | PopupItemKind::OsSubmenu(_)
                | PopupItemKind::LazySubmenu { .. }
        )
    }

    /// Whether this is an item that can be chosen with the keyboard / mouse.
    fn selectable(&self) -> bool {
        !self.is_separator() && self.enabled
    }
}

/// Shows the popup at `anchor` (screen coordinates) and returns the chosen command id.
///
/// The return value has the same semantics as `TrackPopupMenu(TPM_RETURNCMD)`: **0 means "nothing
/// was chosen"**. `None` is returned only when the window could not be created (the caller falls
/// back to the standard menu).
///
/// `owner` is the owner window. It also becomes the owner of `TrackPopupMenu` when an OS submenu
/// (#797) is opened, so when a shell menu is attached, pass the main window that receives the
/// message forwarding.
///
/// # Safety
///
/// Call it from the UI thread with a valid `owner`. Because it runs its own modal loop inside,
/// the caller's stack returns only after the menu has closed (the same as `TrackPopupMenu`).
///
/// `lazy` is the supplier of the content of [`PopupItemKind::LazySubmenu`] (#1359). A menu
/// without lazy items passes `None` (if there is a lazy item but `None` is passed, that item does
/// not open).
///
/// `exclude` is a screen rectangle that must not be covered (equivalent to
/// `TPMPARAMS.rcExclude`, #2558). A dropdown that opens at the bottom edge of the control that
/// was pressed passes it. A menu that opens at the cursor position passes `None`.
pub unsafe fn track(
    items: &[PopupItem],
    style: MenuPopupStyle,
    owner: HWND,
    anchor: (i32, i32),
    exclude: Option<RECT>,
    lazy: Option<&dyn LazySubmenuSource>,
) -> Option<usize> {
    unsafe { session::run(items, style, owner, anchor, exclude, lazy) }
}

/// The `DT_*` flags used when measuring / drawing the text of an item.
///
/// **Always use the same flags for measuring and drawing** (if only one side drops
/// `DT_HIDEPREFIX`, the width is off by one `&` character and the end is cut with an
/// ellipsis).
///
/// `DT_HIDEPREFIX` specifies that the `&` of the text (the accelerator notation of `開く(&O)`)
/// is **drawn erased**. The standard menu of Windows 11 also does not show the accelerator
/// underline by default (it appears when Alt is pressed), so this gives the same look as before
/// the replacement. With `DT_NOPREFIX`, the `&` would be displayed as it is.
pub(crate) const LABEL_TEXT_FLAGS: u32 = {
    use windows::Win32::Graphics::Gdi::{DT_HIDEPREFIX, DT_LEFT, DT_SINGLELINE, DT_VCENTER};
    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_HIDEPREFIX.0
};

/// The popup colors. The derivation rules from the tokens are kept in this one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MenuColors {
    /// The background color. It is not painted while Acrylic is in effect.
    pub background: COLORREF,
    /// The 1px outer border.
    pub border: COLORREF,
    /// The text and icon of a normal item.
    pub text: COLORREF,
    /// The text and icon of a disabled item.
    pub text_disabled: COLORREF,
    /// The backplate of hover / selection.
    pub hover_fill: COLORREF,
    /// The text and icon of hover / selection.
    pub hover_text: COLORREF,
    /// The separator line.
    pub separator: COLORREF,
    /// Whether this is high contrast. Used to decide whether to apply rounded corners and
    /// Acrylic.
    pub high_contrast: bool,
}

impl MenuColors {
    /// Derives the colors from the color tokens.
    ///
    /// The hover of light/dark is Fluent's `SubtleFillSecondary` (a light tint a few steps off the
    /// background), and the text color stays as it is. **Only in high contrast does the
    /// selection background jump to `COLOR_HIGHLIGHT`**, so the text and icon are also switched to
    /// `COLOR_HIGHLIGHTTEXT`. Being able to make this distinction is the reason the custom popup
    /// can show icons in high contrast too (#1110).
    pub fn from_tokens(t: &ColorTokens) -> Self {
        Self {
            background: t.solid_background_base,
            border: t.control_stroke_default,
            text: t.text_primary,
            text_disabled: t.text_disabled,
            hover_fill: if t.high_contrast {
                t.selection_fill
            } else {
                t.subtle_fill_secondary
            },
            hover_text: if t.high_contrast {
                t.selection_text
            } else {
                t.text_primary
            },
            separator: t.divider_stroke_default,
            high_contrast: t.high_contrast,
        }
    }

    /// Chooses the text / icon color from the pair of `enabled` / `selected`.
    pub fn foreground(&self, enabled: bool, selected: bool) -> COLORREF {
        if !enabled {
            self.text_disabled
        } else if selected {
            self.hover_text
        } else {
            self.text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::theme::{AccentColors, SystemColors};

    /// A synthetic system palette close to the high contrast "Desert" theme (the same values as
    /// the tests of `menu_builder`).
    fn high_contrast_sys() -> SystemColors {
        SystemColors {
            window: COLORREF(0x00_FF_FF_FF),
            window_text: COLORREF(0x00_3D_3D_3D),
            highlight: COLORREF(0x00_09_39_90),
            highlight_text: COLORREF(0x00_FF_FF_FF),
            gray_text: COLORREF(0x00_A0_A0_A0),
            hotlight: COLORREF(0x00_00_66_00),
        }
    }

    /// The relative luminance of a `COLORREF` (0x00BBGGRR).
    fn luminance(c: COLORREF) -> f64 {
        let channel = |v: u32| {
            let s = (v & 0xFF) as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        let r = channel(c.0);
        let g = channel(c.0 >> 8);
        let b = channel(c.0 >> 16);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// The WCAG contrast ratio.
    fn contrast(a: COLORREF, b: COLORREF) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        let (hi, lo) = if x > y { (x, y) } else { (y, x) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn high_contrast_flips_the_foreground_with_the_selection() {
        // The core of the acceptance criterion (resolving #1110): in high contrast the background
        // of the selected item jumps to `COLOR_HIGHLIGHT`, so the text and icon also move to
        // `COLOR_HIGHLIGHTTEXT`. If this were fixed to one color, the icon would become unreadable
        // in either the selected or the unselected state.
        let tokens = ColorTokens::high_contrast(high_contrast_sys());
        let colors = MenuColors::from_tokens(&tokens);
        assert!(colors.high_contrast);
        assert_eq!(colors.foreground(true, false), tokens.text_primary);
        assert_eq!(colors.foreground(true, true), tokens.selection_text);
        assert_eq!(colors.hover_fill, tokens.selection_fill);

        // The contrast is ensured in both states (4.5:1 = WCAG AA).
        assert!(
            contrast(colors.foreground(true, false), colors.background) >= 4.5,
            "unselected"
        );
        assert!(
            contrast(colors.foreground(true, true), colors.hover_fill) >= 4.5,
            "selected"
        );
    }

    #[test]
    fn light_and_dark_keep_one_foreground_across_states() {
        // The hover of light/dark is a light tint a few steps off the background, so leaving the
        // text color as it is suffices.
        for is_dark in [false, true] {
            let tokens = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let colors = MenuColors::from_tokens(&tokens);
            assert!(!colors.high_contrast, "is_dark={is_dark}");
            assert_eq!(colors.foreground(true, false), tokens.text_primary);
            assert_eq!(colors.foreground(true, true), tokens.text_primary);
            assert_eq!(colors.hover_fill, tokens.subtle_fill_secondary);

            // The body-text contrast is kept on the hover background too.
            assert!(
                contrast(colors.foreground(true, true), colors.hover_fill) >= 4.5,
                "is_dark={is_dark}"
            );
        }
    }

    /// Whether Acrylic is allowed is carried as it is from a single predicate of the theme
    /// (#1421).
    ///
    /// `MenuPopupStyle::from_theme` is the only entrance that builds the popup style, so if this
    /// fails, we get the state "Mica is off but only the menu stays translucent".
    #[test]
    fn the_style_carries_the_backdrop_decision_from_the_theme() {
        use crate::domain::config::ThemeConfig;

        let auto = Theme::new(&None);
        assert_eq!(
            MenuPopupStyle::from_theme(&auto).backdrop,
            auto.backdrop_requested()
        );

        let off = Theme::new(&Some(ThemeConfig {
            backdrop: "off".to_string(),
            ..Default::default()
        }));
        assert!(!MenuPopupStyle::from_theme(&off).backdrop);
    }

    #[test]
    fn disabled_items_use_the_disabled_token_in_every_theme() {
        for tokens in [
            ColorTokens::new(false, AccentColors::DEFAULT),
            ColorTokens::new(true, AccentColors::DEFAULT),
            ColorTokens::high_contrast(high_contrast_sys()),
        ] {
            let colors = MenuColors::from_tokens(&tokens);
            // A disabled item is dimmed regardless of the selection state (a disabled item cannot
            // be selected in the first place).
            assert_eq!(colors.foreground(false, false), tokens.text_disabled);
            assert_eq!(colors.foreground(false, true), tokens.text_disabled);
        }
    }
}
