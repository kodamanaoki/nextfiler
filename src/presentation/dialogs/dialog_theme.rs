//! The theme palette shared by the dialogs (#903).
//!
//! None of the dialogs in `src/presentation/dialogs/` is a true Win32 dialog; each is a popup
//! window of its own class registered with
//! [`DialogHelper::register_and_create_window`](super::dialog_helper::DialogHelper::register_and_create_window).
//! Therefore `WM_CTLCOLORDLG` is never sent, and the background is painted with
//! `WNDCLASS.hbrBackground` (fixed to `COLOR_WINDOW+1`). Dark mode is realized by the shared
//! wnd_proc ([`super::handler::dialog_wnd_proc`]) in 3 points:
//!
//! 1. It paints `WM_ERASEBKGND` by itself
//! 2. It returns a dark brush for `WM_CTLCOLOR*` ([`on_ctl_color`])
//! 3. After `WM_CREATE` it hands `SetWindowTheme` to the child controls ([`apply_to_dialog`])
//!
//! This module manages that palette ([`DialogPalette`]) and the brushes in one place.
//!
//! The only thing that cannot be left to the OS theme is the label of a radio button, and only
//! that is drawn by ourselves ([`needs_own_label`] has the reason and the measurement; #1671).
//!
//! # Light mode is almost unchanged
//!
//! The acceptance criteria require the dark theme only, and the layouts of the 19 kinds of dialogs
//! are built on the premise of a white background (`COLOR_WINDOW`). The light palette holds
//! exactly the system colors that the current drawing uses, and the shared wnd_proc also falls to
//! the previous route in light for the most part.
//!
//! The only exception is `WM_CTLCOLORSTATIC`, which is answered even in light (#1263). What the
//! default processing returns is the class background brush = `COLOR_BTNFACE`, so if it were
//! dropped, labels would float off the dialog background and form a gray band. For the same reason
//! the descendant scan of [`apply_to_dialog`] is also done in light — the children of a container
//! (a `STATIC` that holds children) do not reach the dialog body, and the container itself has to
//! answer.
//!
//! # High contrast (#905)
//!
//! **A third branch is not needed.** The light palette is exactly a copy of `GetSysColor`, and in
//! high contrast its return values are the high-contrast colors, so the light route returns the
//! correct colors as it is. With `is_dark == false`, [`on_ctl_color`] only aligns the background
//! of `WM_CTLCOLORSTATIC` to `COLOR_WINDOW` without touching the text color, and otherwise returns
//! `None` and falls to the OS default drawing, so the system controls are also drawn in the OS
//! high-contrast theme.
//!
//! Only 2 points are needed:
//!
//! 1. During high contrast, do not let it go to the dark route even if the setting is `Dark`
//!    ([`resolve_is_dark`])
//! 2. When the colors change, rebuild the [`Surface`] ([`publish`] and [`CacheKey`]). The values of
//!    `GetSysColor` are burned into the cache together with the brushes, so unless it is rebuilt
//!    the old colors remain. The judgment is made not by high contrast ON/OFF but by **the derived
//!    light palette itself** (if only the theme is swapped while high contrast stays enabled,
//!    neither ON/OFF nor the accent changes and only the colors change. For the design that lists
//!    the individual system colors, see the section of [`CacheKey`])
//!
//! # Timing of following
//!
//! The theme setting is poured in from `LayoutController::apply_theme_all` through [`publish`].
//! This is the single point that startup, applying settings, system setting changes
//! (`WM_SETTINGCHANGE "ImmersiveColorSet"` / `WM_SETTINGCHANGE SPI_SETHIGHCONTRAST` /
//! `WM_THEMECHANGED`) and DPI changes (`WM_DPICHANGED`) all pass through.
//!
//! Deciding the effective mode (resolving `ThemeMode::System`) is done at the single point
//! [`apply_to_dialog`], and the decided value is frozen into a window property until that dialog
//! is closed ([`palette_for`]). If it were designed to resolve again at every query, then in a
//! dialog left open only the background and `WM_CTLCOLOR*` would move to the new mode, while the
//! children on which `SetWindowTheme` or a subclass is applied only at creation (nested panels,
//! buttons, the borders of input fields) would be left in the old mode, and the two would mix.
//! With the freeze, an open window stays consistent to the end, and the next window opened comes up
//! in the new mode (the acceptance criterion too is "follow at the next display"). Even if the
//! system switched before the setting, the resolution runs at dialog creation, so it follows.

use std::sync::Mutex;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_BTNFACE, COLOR_BTNSHADOW, COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT,
    COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, CreateSolidBrush, DeleteObject, GetSysColor,
    GetSysColorBrush, HBRUSH, HDC, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::WindowsAndMessaging::{
    GW_CHILD, GW_HWNDNEXT, GetClassNameW, GetWindow, WM_CTLCOLORBTN, WM_CTLCOLOREDIT,
    WM_CTLCOLORLISTBOX, WM_CTLCOLORSTATIC,
};
use windows::core::{PCWSTR, w};

use crate::presentation::dark_mode;
use crate::presentation::theme::color_tokens::{self, AccentColors};
use crate::presentation::theme::{ColorTokens, ThemeMode, is_system_dark_mode};

/// The colors of a dialog and its child controls.
///
/// Dark is derived from the color tokens of #671, and light from the system colors that the
/// current drawing uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogPalette {
    /// Whether it is the dark theme. The shared wnd_proc uses this to split the previous route from
    /// the dark route.
    pub is_dark: bool,
    /// The dialog background. The brush returned for `WM_ERASEBKGND` and `WM_CTLCOLORSTATIC`.
    pub window_bg: COLORREF,
    /// The text color of labels and the like.
    pub text: COLORREF,
    /// The text color of disabled / read-only items.
    pub text_disabled: COLORREF,
    /// The background of input fields (EDIT / LISTBOX).
    pub field_bg: COLORREF,
    /// The text color of input fields.
    pub field_text: COLORREF,
    /// The 1px border of an input field (the color that [`install_field_border_subclass`] paints
    /// over the recessed frame of `WS_EX_CLIENTEDGE`).
    pub field_border: COLORREF,
    /// The background of the selected part inside an input field (the selected field of the date
    /// and time input field, #996).
    pub field_selection: COLORREF,
    /// The text color of the same.
    pub field_selection_text: COLORREF,
    /// The background of the button row
    /// ([`DialogHandler::button_area_top`](super::handler::DialogHandler::button_area_top)).
    pub button_area_bg: COLORREF,
    /// The separator line on the top edge of the button row.
    pub separator: COLORREF,
    /// The color of the "emphasis text" placed on the background (the "newer" / "larger" of #801).
    ///
    /// In high contrast `COLOR_HOTLIGHT` goes in as it is. A high-contrast theme defines only
    /// "foreground colors that can be read on the background", so bringing in an arbitrary color
    /// would make it unreadable. Note that the color is decoration, and the meaning itself is
    /// carried by the wording of the label (it is conveyed without looking at the color; #905).
    pub emphasis: COLORREF,
}

impl DialogPalette {
    /// Builds the palette from the effective mode.
    fn build(is_dark: bool, accent: AccentColors) -> Self {
        if is_dark {
            let t = ColorTokens::new(true, accent);
            Self {
                is_dark: true,
                window_bg: t.solid_background_base,
                text: t.text_primary,
                text_disabled: t.text_disabled,
                // An input field is put on a content layer that comes one step in front of the
                // dialog background.
                field_bg: t.layer_fill_default,
                field_text: t.text_primary,
                field_border: t.control_stroke_on_layer,
                // The selected part is painted with the accent (the same role as the OS input
                // field using `COLOR_HIGHLIGHT`). The user can change the accent, so the text is
                // chosen from the lightness.
                field_selection: t.accent_fill_default,
                field_selection_text: readable_on(t.accent_fill_default),
                // The same relation as light's `COLOR_BTNFACE` sinking slightly from
                // `COLOR_WINDOW` is made in dark by lifting one step above the background.
                button_area_bg: t.subtle_fill_secondary,
                separator: t.divider_stroke_default,
                // The "information emphasis" token. Used as a text color placed on the background.
                emphasis: t.system_fill_attention,
            }
        } else {
            // Light uses the same system colors as the current drawing. It is a copy meant to
            // change the look not at all, and moving this to color tokens is outside the scope of
            // this Issue.
            let sys = |i| COLORREF(unsafe { GetSysColor(i) });
            Self {
                is_dark: false,
                window_bg: sys(COLOR_WINDOW),
                text: sys(COLOR_WINDOWTEXT),
                text_disabled: sys(COLOR_GRAYTEXT),
                field_bg: sys(COLOR_WINDOW),
                field_text: sys(COLOR_WINDOWTEXT),
                field_border: sys(COLOR_BTNSHADOW),
                field_selection: sys(COLOR_HIGHLIGHT),
                field_selection_text: sys(COLOR_HIGHLIGHTTEXT),
                button_area_bg: sys(COLOR_BTNFACE),
                separator: sys(COLOR_BTNSHADOW),
                emphasis: sys(COLOR_HOTLIGHT),
            }
        }
    }
}

/// Returns a text color (black or white) that can be read on `bg`.
///
/// A surface derived from the accent can become light or dark depending on the user's setting, so
/// fixed white / black would be unreadable. The coefficients are the luma of ITU-R BT.601.
fn readable_on(bg: COLORREF) -> COLORREF {
    // COLORREF is 0x00BBGGRR.
    let r = bg.0 & 0xFF;
    let g = (bg.0 >> 8) & 0xFF;
    let b = (bg.0 >> 16) & 0xFF;
    let luma = (299 * r + 587 * g + 114 * b) / 1000;
    if luma > 140 {
        COLORREF(0x000000)
    } else {
        COLORREF(0x00FFFFFF)
    }
}

/// The palette for either one of light or dark, and the brushes painted with those colors.
///
/// `HBRUSH` is not `Send`, so it is held as an `isize` (used on the UI thread alone).
struct Surface {
    palette: DialogPalette,
    window_brush: isize,
    field_brush: isize,
}

impl Surface {
    fn new(is_dark: bool, accent: AccentColors) -> Self {
        let palette = DialogPalette::build(is_dark, accent);
        unsafe {
            Self {
                window_brush: CreateSolidBrush(palette.window_bg).0 as isize,
                field_brush: CreateSolidBrush(palette.field_bg).0 as isize,
                palette,
            }
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            for h in [self.window_brush, self.field_brush] {
                if h != 0 {
                    let _ = DeleteObject(HBRUSH(h as *mut _).into());
                }
            }
        }
    }
}

/// The configured theme, and the palette cache for light and dark.
///
/// The point is to keep **both** light and dark, so that a dialog on display can keep painting with
/// its own creation-time mode frozen ([`palette_for`]). With a design that held only one surface
/// and swapped it by the effective mode, a dialog left open would have only its background change
/// to the new mode while the children already given `SetWindowTheme` stay in the old mode, a mix.
struct ThemeCache {
    mode: ThemeMode,
    key: CacheKey,
    dark: Surface,
    light: Surface,
}

/// The full set of inputs that decides whether a cached [`Surface`] is still correct (#905).
///
/// [`Surface`] burns colors into an `HBRUSH`, so **it is rebuilt if even one of the values it was
/// built from changes**. On the main UI side `Theme::refresh_colors()` re-reads the system colors
/// every time, so if this is missed only the dialogs are left behind with the old colors.
///
/// # Why hold the palette itself rather than a list of system colors
///
/// The light surface reads several `GetSysColor` values (`COLOR_WINDOW` / `COLOR_WINDOWTEXT` /
/// `COLOR_GRAYTEXT` / `COLOR_BTNSHADOW` / `COLOR_HIGHLIGHT` / `COLOR_HIGHLIGHTTEXT` /
/// `COLOR_BTNFACE`). If the key were built by listing "the colors it is supposed to read", then
/// every time a color is added or removed on the [`DialogPalette::build`] side a double management
/// arises, and whatever was forgotten on one side becomes a "brush that is never rebuilt" as it
/// is.
///
/// So it holds **the derived palette itself**. However many colors the light surface reads, if the
/// values change the palette changes, and so does the key. A miss cannot happen structurally.
///
/// The dark surface is derived from `ColorTokens::new(true, accent)` and reads no system color at
/// all, so [`accent`](Self::accent) alone is enough to represent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    accent: AccentColors,
    /// Whether high contrast is enabled. [`resolve_is_dark`] uses it to decide the effective mode.
    high_contrast: bool,
    /// The real colors of the light surface. It is the only surface that reads system colors, so it
    /// is rebuilt when this changes.
    light: DialogPalette,
}

impl CacheKey {
    /// Builds the key from the current OS state and the given accent.
    fn current(accent: AccentColors) -> Self {
        Self {
            accent,
            high_contrast: crate::presentation::theme::is_high_contrast(),
            light: DialogPalette::build(false, accent),
        }
    }
}

impl ThemeCache {
    fn new(mode: ThemeMode, key: CacheKey) -> Self {
        Self {
            mode,
            key,
            dark: Surface::new(true, key.accent),
            light: Surface::new(false, key.accent),
        }
    }

    fn surface(&self, is_dark: bool) -> &Surface {
        if is_dark { &self.dark } else { &self.light }
    }
}

static CACHE: Mutex<Option<ThemeCache>> = Mutex::new(None);

/// Resolves `ThemeMode` to an effective light or dark. `System` reads the registry.
///
/// If `high_contrast` is true it falls to light (= the route that uses the system colors as they
/// are) regardless of the setting. This is so that the colors the user chose for accessibility are
/// not overwritten by the app's theme setting (#905).
fn resolve_is_dark(mode: ThemeMode, high_contrast: bool) -> bool {
    if high_contrast {
        return false;
    }
    match mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => is_system_dark_mode(),
    }
}

/// Pours the app's theme setting into the dialog side.
///
/// Called from `LayoutController::apply_theme_all`. It receives `accent` so that the tokens can be
/// rebuilt without hitting WinRT's `UISettings` at every query.
pub fn publish(mode: ThemeMode, accent: AccentColors) {
    let key = CacheKey::current(accent);
    with_cache_mut(|cache| {
        // A surface burns colors into brushes, so it is rebuilt when what it was built from
        // ([`CacheKey`]) changes. If this is missed, even a dialog reopened after the switch comes
        // up in the old colors (#905).
        if cache.key != key {
            *cache = ThemeCache::new(mode, key);
        } else {
            cache.mode = mode;
        }
    });
}

fn with_cache_mut<R>(f: impl FnOnce(&mut ThemeCache) -> R) -> R {
    // Drawing breaks unless the palette can be returned even from a poisoned Mutex, so the
    // contents are taken out and it continues. The critical section is only the building of colors,
    // and there is no route that panics midway.
    let mut guard = match CACHE.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let cache = guard.get_or_insert_with(|| {
        ThemeCache::new(
            ThemeMode::System,
            CacheKey::current(color_tokens::system_accent()),
        )
    });
    f(cache)
}

/// Resolves the effective mode from the setting mode. Call it **only at the moment a dialog is
/// created** (a dialog on display does not call it and uses the frozen value).
fn resolve_current() -> bool {
    with_cache_mut(|c| resolve_is_dark(c.mode, c.key.high_contrast))
}

/// The palette for the specified mode.
///
/// Normal drawing uses [`palette_for`], which reads the mode frozen on the window. Asking for light
/// or dark by name is only for when behavior must be pinned across light and dark (tests and the
/// like).
pub(crate) fn palette_of(is_dark: bool) -> DialogPalette {
    with_cache_mut(|c| c.surface(is_dark).palette)
}

/// The palette frozen on `window`. If it is not frozen, it is resolved with the current effective
/// mode (a fallback for drawing messages that arrive before [`apply_to_dialog`]).
pub fn palette_for(window: HWND) -> DialogPalette {
    palette_of(frozen_is_dark(window).unwrap_or_else(resolve_current))
}

/// The brush that paints the dialog background. Used for the return value of `WM_ERASEBKGND` /
/// `WM_CTLCOLOR*`.
pub fn window_brush(is_dark: bool) -> HBRUSH {
    with_cache_mut(|c| HBRUSH(c.surface(is_dark).window_brush as *mut _))
}

/// The brush that paints the background of input fields.
pub fn field_brush(is_dark: bool) -> HBRUSH {
    with_cache_mut(|c| HBRUSH(c.surface(is_dark).field_brush as *mut _))
}

// ============================================================
// Freezing the mode
// ============================================================

/// The name of the property that holds the light or dark resolved at creation.
///
/// The value is stored as 1 (light) / 2 (dark) to tell it apart from 0, "not set".
const PROP_IS_DARK: PCWSTR = w!("nextfiler_dlg_theme_is_dark");

/// Burns the creation-time mode into `window`. From then on the drawing of this window does not
/// follow setting changes or the system's light/dark switch (the acceptance criterion is "follow
/// at the next display").
fn freeze_is_dark(window: HWND, is_dark: bool) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::WindowsAndMessaging::SetPropW;
    let value = if is_dark { 2usize } else { 1usize };
    unsafe {
        let _ = SetPropW(window, PROP_IS_DARK, Some(HANDLE(value as *mut _)));
    }
}

fn frozen_is_dark(window: HWND) -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::GetPropW;
    match unsafe { GetPropW(window, PROP_IS_DARK).0 } as usize {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}

/// Removes the burned-in mode. Call it when the window is destroyed (`WM_NCDESTROY`).
pub fn release(window: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::RemovePropW;
    unsafe {
        let _ = RemovePropW(window, PROP_IS_DARK);
    }
}

// ============================================================
// WM_CTLCOLOR*
// ============================================================

/// What surface to paint for `WM_CTLCOLOR*`. The result of a judgment separated from drawing
/// ([`ctl_color_fill`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CtlColorFill {
    /// Paint with the input field surface ([`DialogPalette::field_bg`]).
    Field,
    /// Paint with the dialog background ([`static_bg_brush`]).
    Window,
    /// Do not answer, and fall to the caller's default processing.
    Default,
}

/// Decides the response to `WM_CTLCOLOR*`.
///
/// `is_edit` is whether the control that is the source of the message is of the `EDIT` class (a
/// read-only / disabled EDIT comes as `WM_CTLCOLORSTATIC`, so it only matters for
/// `WM_CTLCOLORSTATIC`).
///
/// # `WM_CTLCOLORSTATIC` is answered in light too (#1263)
///
/// The light palette is a copy of `GetSysColor`, so for input fields and buttons the OS default
/// drawing is the correct answer as it is and can fall to `Default`. **Only `STATIC` cannot be
/// dropped** — what the default processing returns is the class background brush =
/// `COLOR_BTNFACE`, which floats off the dialog background (`COLOR_WINDOW`) and forms a gray band.
/// The dialog body originally had this branch on its own, but the children of a container (a panel
/// of the settings dialog) do not reach the dialog body, so only the labels stayed as a band. The
/// branch is gathered here so that the body and the container return the same answer.
///
/// Note that `STATIC` is answered with the background color regardless of the class (in light
/// `field_bg == window_bg`, so there is no need to separate a read-only EDIT). If an EDIT were
/// dropped to `Default` here, a disabled input field in light would regress to `COLOR_BTNFACE`.
fn ctl_color_fill(is_dark: bool, message: u32, is_edit: bool) -> CtlColorFill {
    match message {
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX if is_dark => CtlColorFill::Field,
        // A read-only / disabled EDIT comes as WM_CTLCOLORSTATIC. In dark, melting into the dialog
        // background would make it stop looking like an input field, so only an EDIT is sorted to
        // the field color.
        WM_CTLCOLORSTATIC if is_dark && is_edit => CtlColorFill::Field,
        WM_CTLCOLORSTATIC => CtlColorFill::Window,
        WM_CTLCOLORBTN if is_dark => CtlColorFill::Window,
        _ => CtlColorFill::Default,
    }
}

/// Gives the theme palette to `WM_CTLCOLOR*`.
///
/// `host` is the side that received the message (the dialog body, or a container), and it paints
/// with the mode frozen there. For a message out of scope, or a combination that brings in no
/// palette, it returns `None` and falls to the caller's previous route (the judgment is
/// [`ctl_color_fill`]). It is used from both the shared wnd_proc and the container subclass
/// ([`install_container_subclass`]).
pub fn on_ctl_color(host: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let p = palette_for(host);
    let hdc = HDC(wparam.0 as *mut _);
    let ctl = HWND(lparam.0 as *mut _);
    // Getting the class name is needed only for the dark `WM_CTLCOLORSTATIC`, so the cost is paid
    // only there.
    let is_edit = p.is_dark
        && message == WM_CTLCOLORSTATIC
        && class_name_of(ctl).eq_ignore_ascii_case("EDIT");

    match ctl_color_fill(p.is_dark, message, is_edit) {
        CtlColorFill::Field => {
            // Enabled/disabled is looked at only for an EDIT that arrived disguised as
            // `WM_CTLCOLORSTATIC`. While an EDIT / LISTBOX arrives with its own message it is
            // painted as enabled (`WM_CTLCOLORLISTBOX` does not disguise itself as
            // `WM_CTLCOLORSTATIC` even when disabled, so looking at `is_enabled` here would change
            // the text color of a disabled LISTBOX from #903).
            let enabled = message != WM_CTLCOLORSTATIC || is_enabled(ctl);
            Some(fill_field(hdc, &p, enabled))
        }
        CtlColorFill::Window => {
            unsafe {
                let _ = SetBkMode(hdc, TRANSPARENT);
            }
            if p.is_dark {
                // The text color is brought in only for dark. In light and high contrast the OS
                // default (`COLOR_WINDOWTEXT` if enabled, `COLOR_GRAYTEXT` if disabled) is the
                // correct answer as it is, and painting from the burned-in palette would only
                // create room for drift after a setting change.
                unsafe {
                    SetTextColor(
                        hdc,
                        if is_enabled(ctl) {
                            p.text
                        } else {
                            p.text_disabled
                        },
                    );
                    SetBkColor(hdc, p.window_bg);
                }
            }
            Some(LRESULT(static_bg_brush(&p).0 as isize))
        }
        CtlColorFill::Default => None,
    }
}

/// The brush that paints the dialog background (the return value of `WM_CTLCOLORSTATIC` /
/// `WM_CTLCOLORBTN`).
///
/// For light it returns `GetSysColorBrush`, not the cache of [`window_brush`]. The cached brush
/// holds the `GetSysColor` value at build time until [`publish`] sees a change of [`CacheKey`] and
/// rebuilds it, whereas a system brush always paints with the current system colors. The light
/// background is `COLOR_WINDOW` itself ([`DialogPalette::build`]), so the one with no room for
/// delayed following is chosen. The dark background cannot be derived from the system colors, so
/// there is no choice but to use the cached brush.
pub fn static_bg_brush(p: &DialogPalette) -> HBRUSH {
    if p.is_dark {
        window_brush(true)
    } else {
        unsafe { GetSysColorBrush(COLOR_WINDOW) }
    }
}

fn fill_field(hdc: HDC, p: &DialogPalette, enabled: bool) -> LRESULT {
    unsafe {
        SetTextColor(
            hdc,
            if enabled {
                p.field_text
            } else {
                p.text_disabled
            },
        );
        SetBkColor(hdc, p.field_bg);
    }
    LRESULT(field_brush(p.is_dark).0 as isize)
}

fn is_enabled(hwnd: HWND) -> bool {
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(hwnd).as_bool() }
}

// ============================================================
// Distribution of SetWindowTheme
// ============================================================

/// Applies the theme to the dialog body and all descendant controls.
///
/// Called once from `WM_CREATE` (= after each dialog has finished creating its controls in
/// `on_create`). This is the only point that resolves the effective mode, and the resolved value
/// is frozen until this dialog is closed ([`freeze_is_dark`]).
///
/// # Descendants are walked in light too (#1263)
///
/// The processing that brings in dark colors (the distribution of `SetWindowTheme`, the border
/// drawing of input fields) concerns dark only, but **installing the container subclass is needed
/// in both light and dark**. The `WM_CTLCOLORSTATIC` issued by a child of a `STATIC` that holds
/// children (a panel of the settings dialog) goes to the container, not the dialog body, so
/// unless it is walked here, labels in light get the default processing's `COLOR_BTNFACE` and
/// become a gray band. This function used to return early in light, and even after making
/// [`on_ctl_color`] light-aware it had no effect while the container had no subclass.
pub fn apply_to_dialog(window: HWND) {
    let is_dark = resolve_current();
    freeze_is_dark(window, is_dark);
    set_immersive_dark_titlebar(window, is_dark);
    if is_dark {
        dark_mode::allow_dark_mode_for_window(window, true);
    }
    theme_children(window, &palette_of(is_dark));
}

/// Aligns the light/dark of the title bar to the theme.
fn set_immersive_dark_titlebar(window: HWND, is_dark: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let dark: u32 = u32::from(is_dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            window,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const u32 as *const core::ffi::c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Walks the direct children in order from the left and applies the theme.
fn theme_children(parent: HWND, p: &DialogPalette) {
    let mut child = unsafe { GetWindow(parent, GW_CHILD) }.unwrap_or_default();
    while !child.0.is_null() {
        theme_control(child, p);
        child = unsafe { GetWindow(child, GW_HWNDNEXT) }.unwrap_or_default();
    }
}

/// Handles one control. Darkening is for dark only; the container scan is common to light and dark.
fn theme_control(hwnd: HWND, p: &DialogPalette) {
    let class = class_name_of(hwnd);
    if p.is_dark {
        darken_control(hwnd, &class, p);
    }

    if is_composite(&class) {
        // If `SetWindowTheme` is applied to the inner EDIT of a COMBOBOX, `WM_CTLCOLOREDIT` is no
        // longer sent and a dark brush cannot be returned (measured in #833). The header of a
        // ListView and the like are internal structure too, so it does not descend into the inside
        // of a composite control.
        return;
    }
    if has_children(hwnd) {
        // A STATIC that holds children, like a panel of the settings dialog, behaves as a
        // "container". The `WM_CTLCOLOR*` of the children goes to this container, not the dialog,
        // so it is subclassed to answer by itself (needed in light too; #1263).
        install_container_subclass(hwnd, p.is_dark);
        theme_children(hwnd, p);
    }
}

/// Applies the per-class dark theme to one control. Called only in dark.
fn darken_control(hwnd: HWND, class: &str, p: &DialogPalette) {
    dark_mode::allow_dark_mode_for_window(hwnd, true);

    match class {
        // Push buttons, check boxes and radios. The theme draws the glyph and the text color in
        // dark — **the label of a radio is the only exception**, and since the theme has no text
        // color for it, it is drawn by ourselves (#1671).
        "Button" | "BUTTON" | "ScrollBar" | "SCROLLBAR" => {
            set_theme(hwnd, w!("DarkMode_Explorer"));
            if needs_own_label(class, window_style(hwnd)) {
                install_radio_label_subclass(hwnd);
            }
        }
        // Input fields with a border. The dark border of `CFD` (Common File Dialog) is borrowed.
        // LISTBOX is treated the same as the list of the file dialog, and with `DarkMode_Explorer`
        // the `WS_EX_CLIENTEDGE` stays light (measured).
        "Edit" | "EDIT" | "ListBox" | "LISTBOX" | "ComboBox" | "COMBOBOX" | "ComboBoxEx32"
        | "SysDateTimePick32" => {
            set_theme(hwnd, w!("DarkMode_CFD"));
            install_field_border_subclass(hwnd);
        }
        "SysListView32" => {
            set_theme(hwnd, w!("DarkMode_Explorer"));
            use windows::Win32::UI::Controls::{
                LVM_GETHEADER, LVM_SETBKCOLOR, LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR,
            };
            send_color(hwnd, LVM_SETBKCOLOR, p.field_bg);
            send_color(hwnd, LVM_SETTEXTBKCOLOR, p.field_bg);
            send_color(hwnd, LVM_SETTEXTCOLOR, p.field_text);
            // The header is a separate window that the ListView creates internally, and it does not
            // inherit the parent's theme. Unless it is fetched explicitly it stays white
            // (measured).
            let header = send_message(hwnd, LVM_GETHEADER);
            if !header.0.is_null() {
                dark_mode::allow_dark_mode_for_window(header, true);
                set_theme(header, w!("DarkMode_ItemsView"));
            }
            install_field_border_subclass(hwnd);
        }
        "SysTreeView32" => {
            set_theme(hwnd, w!("DarkMode_Explorer"));
            use windows::Win32::UI::Controls::{TVM_SETBKCOLOR, TVM_SETTEXTCOLOR};
            send_color(hwnd, TVM_SETBKCOLOR, p.field_bg);
            send_color(hwnd, TVM_SETTEXTCOLOR, p.field_text);
        }
        // The progress bar has no OS dark theme (no `DarkMode_*` class exists). It is left with its
        // plain look.
        "msctls_progress32" => {}
        _ => {}
    }
}

/// Whether it is a control that has child windows of its own inside and must not be touched from
/// outside.
fn is_composite(class: &str) -> bool {
    matches!(
        class,
        "ComboBox"
            | "COMBOBOX"
            | "ComboBoxEx32"
            | "SysListView32"
            | "SysTreeView32"
            | "SysDateTimePick32"
            | "SysHeader32"
            | "msctls_updown32"
    )
}

fn set_theme(hwnd: HWND, name: PCWSTR) {
    unsafe {
        let _ = SetWindowTheme(hwnd, name, PCWSTR::null());
    }
}

fn send_color(hwnd: HWND, message: u32, color: COLORREF) {
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    unsafe {
        SendMessageW(hwnd, message, None, Some(LPARAM(color.0 as isize)));
    }
}

/// Sends a message whose return value is a window handle (`LVM_GETHEADER` and the like).
fn send_message(hwnd: HWND, message: u32) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    HWND(unsafe { SendMessageW(hwnd, message, None, None) }.0 as *mut _)
}

fn has_children(hwnd: HWND) -> bool {
    !unsafe { GetWindow(hwnd, GW_CHILD) }
        .unwrap_or_default()
        .0
        .is_null()
}

/// Gets the window class name. An empty string if it cannot be obtained.
fn class_name_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

// ============================================================
// Container subclass
// ============================================================

/// The name of the property that sets aside the pre-subclass wnd_proc. For containers.
const PROP_OLD_PROC: PCWSTR = w!("nextfiler_dlg_theme_old_proc");
/// Same as above. For the border drawing of input fields.
const PROP_FIELD_OLD_PROC: PCWSTR = w!("nextfiler_dlg_field_old_proc");

/// Applies the subclass and returns the wnd_proc that was set aside. Returns 0 if it is already
/// applied.
fn subclass(
    hwnd: HWND,
    prop: PCWSTR,
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> isize {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWLP_WNDPROC, GetPropW, SetPropW, SetWindowLongPtrW,
    };

    unsafe {
        if !GetPropW(hwnd, prop).is_invalid() {
            return 0;
        }
        let old = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc as *const () as usize as isize);
        if old != 0 {
            let _ = SetPropW(hwnd, prop, Some(HANDLE(old as *mut _)));
        }
        old
    }
}

/// Forwards to the wnd_proc that was set aside. At `WM_NCDESTROY` the subclass is removed.
fn forward(hwnd: HWND, prop: PCWSTR, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, GetPropW, RemovePropW, SetWindowLongPtrW,
        WM_NCDESTROY,
    };

    let old_proc = unsafe { GetPropW(hwnd, prop).0 } as isize;
    if old_proc == 0 {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    if message == WM_NCDESTROY {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, old_proc);
            let _ = RemovePropW(hwnd, prop);
        }
        release(hwnd);
    }
    // SAFETY: `old_proc` is the previous wnd_proc returned by `SetWindowLongPtrW(GWLP_WNDPROC)`,
    //         and can be called as a function pointer of the same signature.
    unsafe {
        CallWindowProcW(
            Some(std::mem::transmute::<
                isize,
                unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
            >(old_proc)),
            hwnd,
            message,
            wparam,
            lparam,
        )
    }
}

// ============================================================
// Border of input fields
// ============================================================

/// Applies a subclass that replaces the recessed frame of `WS_EX_CLIENTEDGE` of an input field with
/// a 1px frame in the theme color.
///
/// The recessed frame is drawn by `DefWindowProc` in the non-client area, and that never looks at
/// the dark theme (measured: depending on the control, pure white #FFFFFF or #9B9B9B remains). On
/// the other hand, removing `WS_EX_CLIENTEDGE` makes the frame vanish completely and the field no
/// longer looks like an input field (`DarkMode_CFD` does not draw a border on a borderless EDIT),
/// so the recessed frame is kept and painted over from above.
fn install_field_border_subclass(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowPos, WS_EX_CLIENTEDGE,
    };

    // A control without a recessed frame (an input field placed borderless) has no place to paint.
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if ex & WS_EX_CLIENTEDGE.0 as isize == 0 {
        return;
    }
    if subclass(hwnd, PROP_FIELD_OLD_PROC, field_border_subclass_proc) == 0 {
        return;
    }
    // The border is drawn by our own `WM_NCPAINT`, so the mode is burned into this control itself.
    freeze_is_dark(hwnd, true);
    // Make it redraw the border (erase the light recessed frame drawn before the subclass).
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

unsafe extern "system" fn field_border_subclass_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::WM_NCPAINT;

    let res = forward(window, PROP_FIELD_OLD_PROC, message, wparam, lparam);
    if message == WM_NCPAINT {
        // After passing through the default drawing (the recessed frame and the scroll bar), only
        // the outer 2px is painted over. The scroll bar is inside the frame, so it is not covered.
        paint_field_border(window);
    }
    res
}

/// Paints the outer 2px of the non-client area with the theme's border color (outer 1px) and the
/// background of the input field (inner 1px).
fn paint_field_border(window: HWND) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{FrameRect, GetWindowDC, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

    let p = palette_for(window);
    if !p.is_dark {
        return;
    }
    unsafe {
        let mut wr = RECT::default();
        if GetWindowRect(window, &mut wr).is_err() {
            return;
        }
        let hdc = GetWindowDC(Some(window));
        if hdc.is_invalid() {
            return;
        }
        // The origin of GetWindowDC is the top-left of the window, so the rectangle is also folded
        // into window-relative coordinates.
        let outer = RECT {
            left: 0,
            top: 0,
            right: wr.right - wr.left,
            bottom: wr.bottom - wr.top,
        };
        let border = CreateSolidBrush(p.field_border);
        let _ = FrameRect(hdc, &outer, border);
        let _ = DeleteObject(border.into());

        let inner = RECT {
            left: outer.left + 1,
            top: outer.top + 1,
            right: outer.right - 1,
            bottom: outer.bottom - 1,
        };
        let _ = FrameRect(hdc, &inner, field_brush(true));
        ReleaseDC(Some(window), hdc);
    }
}

/// Applies a subclass that handles `WM_CTLCOLOR*` to a container that holds children.
///
/// Double application is prevented by the presence of the set-aside property. Even if an existing
/// subclass (such as `bm_panel_subclass_proc` of the settings dialog) is there, this only sits in
/// front of it and forwards the rest, so nothing is broken.
///
/// It is applied in light (`is_dark == false`) too. [`on_ctl_color`] answers light's
/// `WM_CTLCOLORSTATIC` through this subclass, and if it were not applied, the default processing's
/// `COLOR_BTNFACE` would be returned and the labels would become a gray band (#1263). Other
/// messages that light does not answer are passed straight through to the set-aside destination by
/// [`forward`], so the behavior does not change even though subclasses increase.
fn install_container_subclass(hwnd: HWND, is_dark: bool) {
    if subclass(hwnd, PROP_OLD_PROC, container_subclass_proc) == 0 {
        return;
    }
    // This container is what answers the `WM_CTLCOLOR*` of the children, so the mode is burned in
    // here too.
    freeze_is_dark(hwnd, is_dark);
}

unsafe extern "system" fn container_subclass_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(
        message,
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN
    ) && let Some(res) = on_ctl_color(window, message, wparam, lparam)
    {
        return res;
    }
    forward(window, PROP_OLD_PROC, message, wparam, lparam)
}

// ============================================================
// Labels of radio buttons (#1671)
// ============================================================

/// The `BP_RADIOBUTTON` part of the `Button` theme.
const BP_RADIOBUTTON: i32 = 2;
/// `RBS_UNCHECKEDNORMAL`. The base state of unselected; hot / pressed / disabled follow as +1 / +2
/// / +3.
const RBS_UNCHECKED_NORMAL: i32 = 1;
/// `RBS_CHECKEDNORMAL`. The base state of selected. The order is the same as the unselected side.
const RBS_CHECKED_NORMAL: i32 = 5;

/// The name of the property that sets aside the pre-subclass wnd_proc. For the label drawing of
/// radios.
const PROP_RADIO_OLD_PROC: PCWSTR = w!("nextfiler_dlg_radio_old_proc");

/// Whether it is a control whose label must be drawn by ourselves.
///
/// # Why only radios (#1671)
///
/// A themed `BUTTON` draws its label by itself and takes the text color from
/// `GetThemeColor(part, state, TMT_TEXTCOLOR)`. But **the `BP_RADIOBUTTON` part does not have this
/// attribute** — whether it is opened with `DarkMode_Explorer` / `DarkMode_CFD` / `Explorer` or
/// the default, `E_ELEMENTNOTFOUND (0x80070490)` is returned (measured). Without the attribute it
/// falls to the default black, which is correct in light but sinks into the background in dark.
/// `BP_CHECKBOX` has `#FFFFFF`, so even with the same theme name it comes out white.
///
/// Passing a text color with `WM_CTLCOLORSTATIC` has no effect (a themed button does not look at
/// the color of the DC). Calling `SetTextColor` in `CDDS_PREPAINT` of `NM_CUSTOMDRAW` stays black
/// in the same way, and removing the theme fixes the text color but drops the glyph to classic
/// drawing (a white circle) — each was ruled out by measurement. What remains is only the form
/// **where the theme draws the glyph and we draw only the label**, and that is what this subclass
/// is.
///
/// The judgment does not include light/dark because the caller is the single place
/// [`darken_control`] (which is passed only in dark), and bringing `is_dark` in here would make the
/// same condition appear in 2 places.
fn needs_own_label(class: &str, style: u32) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        BS_AUTORADIOBUTTON, BS_LEFTTEXT, BS_MULTILINE, BS_PUSHLIKE, BS_RADIOBUTTON, BS_TYPEMASK,
    };

    if !class.eq_ignore_ascii_case("BUTTON") {
        return false;
    }
    // A radio drawn as a push button (`BS_PUSHLIKE`) is drawn with the `BP_PUSHBUTTON` part, for
    // which the theme has a text color (measured `#FFFFFF`), so it is not touched.
    //
    // **Layouts that [`paint_radio`] cannot build are excluded too** — `BS_LEFTTEXT`, which puts
    // the glyph on the right, and `BS_MULTILINE`, which wraps the label. Taking them on would fix
    // the color but break the arrangement (the former reverses left and right, the latter
    // collapses to one row and gets cut off), so the arrangement is prioritized over the color
    // and they are left to the default drawing. None of the app's 12 radios uses these forms, and
    // if one starts to, this and [`paint_radio`] will have to be extended as a pair.
    if style & (BS_PUSHLIKE as u32 | BS_LEFTTEXT as u32 | BS_MULTILINE as u32) != 0 {
        return false;
    }
    matches!(
        (style & BS_TYPEMASK as u32) as i32,
        BS_RADIOBUTTON | BS_AUTORADIOBUTTON
    )
}

/// Decides the part state of the theme. `RBS_*` has 4 unselected and 4 selected states lined up in
/// the order "normal / hot / pressed / disabled", so they can be expressed relative to the base
/// value.
fn radio_part_state(checked: bool, enabled: bool, pushed: bool, hot: bool) -> i32 {
    let base = if checked {
        RBS_CHECKED_NORMAL
    } else {
        RBS_UNCHECKED_NORMAL
    };
    if !enabled {
        base + 3
    } else if pushed {
        base + 2
    } else if hot {
        base + 1
    } else {
        base
    }
}

/// The gap from the glyph width to the left edge of the label.
///
/// Decided by measuring the OS drawing (at 144dpi with a glyph width of 20px the leftmost ink of
/// the label is at x=26, which matches the position with `glyph_w / 4 == 5` added). The DPI is
/// carried in the glyph width, so holding it as a ratio follows other DPIs too.
fn radio_label_gap(glyph_width: i32) -> i32 {
    glyph_width / 4
}

fn window_style(hwnd: HWND) -> u32 {
    use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongPtrW};
    unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 }
}

/// Applies a subclass that draws the label of a radio by ourselves. Called only in dark.
fn install_radio_label_subclass(hwnd: HWND) {
    if subclass(hwnd, PROP_RADIO_OLD_PROC, radio_label_subclass_proc) == 0 {
        return;
    }
    // This control itself does the drawing, so the mode is burned in here (see [`palette_for`]).
    freeze_is_dark(hwnd, true);
}

unsafe extern "system" fn radio_label_subclass_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
    use windows::Win32::UI::Controls::{CloseThemeData, OpenThemeData};
    use windows::Win32::UI::WindowsAndMessaging::{WM_ERASEBKGND, WM_PAINT, WM_PRINTCLIENT};

    // Everything other than the 3 related to drawing passes straight through without opening the
    // theme (`OpenThemeData` is not a price that may be paid at every mouse move).
    if !matches!(message, WM_ERASEBKGND | WM_PAINT | WM_PRINTCLIENT) {
        return forward(window, PROP_RADIO_OLD_PROC, message, wparam, lparam);
    }
    // Only the theme can draw the glyph. If it cannot be opened, it does not enter its own drawing
    // and returns to the default — when there is no theme, the text color of `WM_CTLCOLORSTATIC`
    // takes effect as it is, so the color is correct even with the default drawing (measured).
    let theme = unsafe { OpenThemeData(Some(window), w!("Button")) };
    if theme.0 == 0 {
        return forward(window, PROP_RADIO_OLD_PROC, message, wparam, lparam);
    }

    let result = match message {
        // The background is repainted entirely at `WM_PAINT`, so it is not erased first (the gap
        // between erasing and drawing is a seed of flicker. `WM_ERASEBKGND` is a message separate
        // from `WM_PAINT`, and only it can end up in the composition).
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let hdc = BeginPaint(window, &mut ps);
                paint_radio(window, hdc, theme);
                let _ = EndPaint(window, &ps);
            }
            LRESULT(0)
        }
        // `PrintWindow` / `WM_PRINTCLIENT` is a route that asks for the same picture as the screen.
        // Unless it goes through the same drawing as `WM_PAINT`, only the images captured in
        // real-machine verification come out with the default drawing (black text).
        _ => {
            paint_radio(window, HDC(wparam.0 as *mut _), theme);
            LRESULT(0)
        }
    };
    unsafe {
        let _ = CloseThemeData(theme);
    }
    result
}

/// Draws one radio. The glyph is by the theme, and the label is drawn by ourselves with the theme's
/// colors.
fn paint_radio(window: HWND, hdc: HDC, theme: windows::Win32::UI::Controls::HTHEME) {
    use windows::Win32::Foundation::{RECT, SIZE};
    use windows::Win32::Graphics::Gdi::{
        DT_HIDEPREFIX, DT_LEFT, DT_SINGLELINE, DT_VCENTER, DrawTextW, FillRect, HFONT, SelectObject,
    };
    use windows::Win32::UI::Controls::{DrawThemeBackground, GetThemePartSize, TS_DRAW};
    use windows::Win32::UI::WindowsAndMessaging::{
        BM_GETSTATE, BST_FOCUS, BST_PUSHED, GetClientRect, SendMessageW, UISF_HIDEACCEL,
        UISF_HIDEFOCUS, WM_GETFONT, WM_QUERYUISTATE,
    };
    // `BST_CHECKED` / `BST_HOT` are on the `Win32::UI::Controls` side (the former is an enumeration
    // type of states).
    use windows::Win32::UI::Controls::{BST_CHECKED, BST_HOT};

    let p = palette_for(window);
    let mut rc = RECT::default();
    unsafe {
        if GetClientRect(window, &mut rc).is_err() {
            return;
        }
        let _ = FillRect(hdc, &rc, window_brush(p.is_dark));
    }

    let btn_state = unsafe { SendMessageW(window, BM_GETSTATE, None, None) }.0 as u32;
    let enabled = is_enabled(window);
    let state = radio_part_state(
        btn_state & BST_CHECKED.0 != 0,
        enabled,
        btn_state & BST_PUSHED != 0,
        btn_state & BST_HOT != 0,
    );

    // The glyph. It is not expected that the theme has no dimensions, but if it has none, only the
    // label is drawn and it is left at that (losing the circle is lighter than losing the text).
    let glyph: SIZE =
        unsafe { GetThemePartSize(theme, Some(hdc), BP_RADIOBUTTON, state, None, TS_DRAW) }
            .unwrap_or(SIZE { cx: 0, cy: 0 });
    if glyph.cx > 0 {
        let top = rc.top + (rc.bottom - rc.top - glyph.cy) / 2;
        let glyph_rect = RECT {
            left: rc.left,
            top,
            right: rc.left + glyph.cx,
            bottom: top + glyph.cy,
        };
        unsafe {
            let _ = DrawThemeBackground(theme, hdc, BP_RADIOBUTTON, state, &glyph_rect, None);
        }
    }

    // The label. How the `&` underline and the focus rectangle are shown follows the OS default
    // (`WM_QUERYUISTATE`).
    let ui_state = unsafe { SendMessageW(window, WM_QUERYUISTATE, None, None) }.0 as u32;
    let mut format = DT_LEFT | DT_SINGLELINE | DT_VCENTER;
    if ui_state & UISF_HIDEACCEL != 0 {
        format |= DT_HIDEPREFIX;
    }
    let mut text = window_text(window);
    if text.is_empty() {
        return;
    }
    let mut text_rect = RECT {
        left: rc.left + glyph.cx + radio_label_gap(glyph.cx),
        ..rc
    };

    let font = HFONT(unsafe { SendMessageW(window, WM_GETFONT, None, None) }.0 as *mut _);
    unsafe {
        let old_font = (!font.is_invalid()).then(|| SelectObject(hdc, font.into()));
        let _ = SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, if enabled { p.text } else { p.text_disabled });
        DrawTextW(hdc, &mut text, &mut text_rect, format);

        if btn_state & BST_FOCUS != 0 && ui_state & UISF_HIDEFOCUS == 0 {
            draw_focus_rect(hdc, &rc, &text_rect, &mut text, format);
        }
        if let Some(old) = old_font {
            SelectObject(hdc, old);
        }
    }
}

/// Measures the real size of the label and draws the focus rectangle.
fn draw_focus_rect(
    hdc: HDC,
    client: &windows::Win32::Foundation::RECT,
    text_rect: &windows::Win32::Foundation::RECT,
    text: &mut [u16],
    format: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{DT_CALCRECT, DrawFocusRect, DrawTextW};

    let mut measured = *text_rect;
    unsafe {
        DrawTextW(hdc, text, &mut measured, format | DT_CALCRECT);
    }
    let width = measured.right - measured.left;
    let height = measured.bottom - measured.top;
    let top = client.top + (client.bottom - client.top - height) / 2;
    let focus = RECT {
        left: text_rect.left - 1,
        top: top - 1,
        right: text_rect.left + width + 1,
        bottom: top + height + 1,
    };
    unsafe {
        let _ = DrawFocusRect(hdc, &focus);
    }
}

/// Reads the window text without the terminating NUL.
fn window_text(window: HWND) -> Vec<u16> {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
    let len = unsafe { GetWindowTextLengthW(window) };
    if len <= 0 {
        return Vec::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let read = unsafe { GetWindowTextW(window, &mut buf) };
    buf.truncate(read.max(0) as usize);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::WM_CTLCOLORDLG;

    #[test]
    fn explicit_modes_ignore_the_system_setting() {
        assert!(resolve_is_dark(ThemeMode::Dark, false));
        assert!(!resolve_is_dark(ThemeMode::Light, false));
    }

    #[test]
    fn system_mode_follows_the_registry() {
        assert_eq!(
            resolve_is_dark(ThemeMode::System, false),
            is_system_dark_mode()
        );
    }

    #[test]
    fn high_contrast_overrides_every_theme_setting() {
        // In high contrast only the light route (= `GetSysColor` as it is) is used. Even if the
        // setting is Dark it is not let go to the dark palette (#905).
        for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
            assert!(!resolve_is_dark(mode, true), "{mode:?} fell to dark");
        }
    }

    /// A synthetic light palette close to high contrast black. It does not depend on `GetSysColor`
    /// and only looks at the key comparison.
    fn hc_black_palette() -> DialogPalette {
        DialogPalette {
            is_dark: false,
            window_bg: COLORREF(0x00_00_00_00),
            text: COLORREF(0x00_FF_FF_FF),
            text_disabled: COLORREF(0x00_3F_F2_3F),
            field_bg: COLORREF(0x00_00_00_00),
            field_text: COLORREF(0x00_FF_FF_FF),
            field_border: COLORREF(0x00_FF_FF_FF),
            field_selection: COLORREF(0x00_FF_EB_1A),
            field_selection_text: COLORREF(0x00_00_00_00),
            button_area_bg: COLORREF(0x00_00_00_00),
            separator: COLORREF(0x00_FF_FF_FF),
            emphasis: COLORREF(0x00_FF_EB_1A),
        }
    }

    fn hc_black_key() -> CacheKey {
        CacheKey {
            accent: AccentColors::DEFAULT,
            high_contrast: true,
            light: hc_black_palette(),
        }
    }

    #[test]
    fn cache_key_notices_a_palette_swap_within_high_contrast() {
        // If the theme moves from a black one to a white one while high contrast stays enabled,
        // neither `high_contrast` nor the accent changes and only the colors change. If this is
        // missed, even a dialog closed and reopened keeps being painted with brushes of the old
        // colors (pointed out in the PR#1107 review).
        let black = hc_black_key();
        let white = CacheKey {
            light: DialogPalette {
                window_bg: COLORREF(0x00_EF_FA_FF),
                text: COLORREF(0x00_3D_3D_3D),
                ..hc_black_palette()
            },
            ..black
        };
        assert_ne!(black, white, "a swap of the palette was not detected");
    }

    #[test]
    fn cache_key_notices_the_button_area_colors_alone() {
        // `COLOR_BTNFACE` / `COLOR_BTNSHADOW` are burned into `button_area_bg` / `field_border` /
        // `separator` separately from `window_bg`. A design that lists "the system colors it is
        // supposed to read" in the key would forget these 2 colors, and only the button row and
        // the border would stay in the old colors (pointed out again in the PR#1107 review). It
        // can be detected if the palette itself is the key.
        let base = hc_black_key();
        for changed in [
            DialogPalette {
                button_area_bg: COLORREF(0x00_12_34_56),
                ..hc_black_palette()
            },
            DialogPalette {
                field_border: COLORREF(0x00_12_34_56),
                ..hc_black_palette()
            },
            DialogPalette {
                separator: COLORREF(0x00_12_34_56),
                ..hc_black_palette()
            },
            DialogPalette {
                emphasis: COLORREF(0x00_12_34_56),
                ..hc_black_palette()
            },
        ] {
            assert_ne!(
                base,
                CacheKey {
                    light: changed,
                    ..base
                },
                "a change of only the button row / border color was not detected: {changed:?}"
            );
        }
    }

    #[test]
    fn cache_key_covers_every_system_color_the_light_palette_reads() {
        // Pins that the key is "the derived palette itself". If this goes back to a copy of the
        // individual system colors, the miss comes back when the colors that
        // `DialogPalette::build` reads increase.
        let key = CacheKey::current(AccentColors::DEFAULT);
        assert_eq!(
            key.light,
            DialogPalette::build(false, AccentColors::DEFAULT)
        );
    }

    #[test]
    fn cache_key_is_stable_when_nothing_changed() {
        // Conversely, if nothing changed it is not rebuilt (so that the brushes of an open dialog
        // are not swapped out).
        let key = CacheKey {
            high_contrast: false,
            ..hc_black_key()
        };
        assert_eq!(key, key);
        // A rebuild happens for each input that changes.
        assert_ne!(
            key,
            CacheKey {
                high_contrast: true,
                ..key
            }
        );
        assert_ne!(
            key,
            CacheKey {
                accent: AccentColors {
                    accent: 0xC30052,
                    ..AccentColors::DEFAULT
                },
                ..key
            }
        );
    }

    #[test]
    fn light_palette_is_the_high_contrast_palette() {
        // The foundation of high contrast support is "the light branch is a copy of the system
        // colors". If this changes to fixed values, only the dialogs return to a white background
        // in high contrast (#905).
        let p = DialogPalette::build(false, AccentColors::DEFAULT);
        let sys = |i| COLORREF(unsafe { GetSysColor(i) });
        assert_eq!(p.window_bg, sys(COLOR_WINDOW));
        assert_eq!(p.text, sys(COLOR_WINDOWTEXT));
        assert_eq!(p.field_selection, sys(COLOR_HIGHLIGHT));
        assert_eq!(p.field_selection_text, sys(COLOR_HIGHLIGHTTEXT));
    }

    #[test]
    fn both_surfaces_stay_available_at_once() {
        // So that a dialog on display can keep painting in its creation-time mode, the palettes and
        // brushes of light and dark must be alive at the same time (a design that swaps one by the
        // effective mode would mix them).
        let dark = palette_of(true);
        let light = palette_of(false);
        assert!(dark.is_dark);
        assert!(!light.is_dark);
        assert_ne!(dark.window_bg, light.window_bg);
        assert!(!window_brush(true).is_invalid());
        assert!(!window_brush(false).is_invalid());
        assert_ne!(window_brush(true), window_brush(false));
        assert_ne!(field_brush(true), field_brush(false));
    }

    #[test]
    fn dark_palette_comes_from_the_color_tokens() {
        let accent = AccentColors::DEFAULT;
        let tokens = ColorTokens::new(true, accent);
        let p = DialogPalette::build(true, accent);

        assert!(p.is_dark);
        assert_eq!(p.window_bg, tokens.solid_background_base);
        assert_eq!(p.text, tokens.text_primary);
        assert_eq!(p.field_bg, tokens.layer_fill_default);
        assert_eq!(p.separator, tokens.divider_stroke_default);
    }

    #[test]
    fn dark_palette_separates_the_field_from_the_dialog_ground() {
        // If the input field melts into the background, a borderless EDIT becomes invisible. Pins
        // that the surfaces are separate.
        let p = DialogPalette::build(true, AccentColors::DEFAULT);
        assert_ne!(p.field_bg, p.window_bg);
        assert_ne!(p.button_area_bg, p.window_bg);
        // The border must be distinguishable from both the input field's background and the
        // dialog background (the recessed frame of `WS_EX_CLIENTEDGE` is painted over with this.
        // If it were the same color, the outline of the input field would vanish).
        assert_ne!(p.field_border, p.field_bg);
        assert_ne!(p.field_border, p.window_bg);
    }

    #[test]
    fn dark_field_selection_stays_readable() {
        // The selected field of the date and time input field (#996). If it were the same color as
        // the background the selection would be invisible, and if the text sank into the
        // background the value could not be read. Pins that neither happens.
        let p = DialogPalette::build(true, AccentColors::DEFAULT);
        assert_ne!(p.field_selection, p.field_bg);
        assert_ne!(p.field_selection_text, p.field_selection);
    }

    #[test]
    fn readable_text_follows_the_background_brightness() {
        // Black for a light accent, white for a dark accent.
        assert_eq!(readable_on(COLORREF(0x00FFFFFF)), COLORREF(0x000000));
        assert_eq!(readable_on(COLORREF(0x00000000)), COLORREF(0x00FFFFFF));
    }

    #[test]
    fn light_palette_keeps_the_current_system_colors() {
        // Light is a copy of the current drawing. If this breaks, the look of the existing dialogs
        // changes.
        let p = DialogPalette::build(false, AccentColors::DEFAULT);
        assert!(!p.is_dark);
        assert_eq!(p.window_bg, COLORREF(unsafe { GetSysColor(COLOR_WINDOW) }));
        assert_eq!(p.field_bg, p.window_bg);
        assert_eq!(
            p.field_selection,
            COLORREF(unsafe { GetSysColor(COLOR_HIGHLIGHT) })
        );
        assert_eq!(
            p.button_area_bg,
            COLORREF(unsafe { GetSysColor(COLOR_BTNFACE) })
        );
        assert_eq!(
            p.separator,
            COLORREF(unsafe { GetSysColor(COLOR_BTNSHADOW) })
        );
        // The emphasis text (#801) borrows a foreground color that is readable in high contrast
        // too. If it were changed to a fixed color it would sink into the background in high
        // contrast.
        assert_eq!(p.emphasis, COLORREF(unsafe { GetSysColor(COLOR_HOTLIGHT) }));
    }

    #[test]
    fn emphasis_is_distinguishable_from_the_plain_text() {
        // If the emphasis is the same color as the normal text, the aid by color vanishes and only
        // the wording is relied on (the meaning gets across with the wording alone, but since it
        // has a color, it must be distinguishable).
        for is_dark in [true, false] {
            let p = DialogPalette::build(is_dark, AccentColors::DEFAULT);
            assert_ne!(p.emphasis, p.text, "is_dark={is_dark}");
            assert_ne!(p.emphasis, p.window_bg, "is_dark={is_dark}");
        }
    }

    /// The inputs and expected values of `ctl_color_fill`. `(is_dark, message, is_edit) -> fill`.
    fn fill_cases() -> Vec<(bool, u32, bool, CtlColorFill, &'static str)> {
        vec![
            // --- The heart of #1263: a STATIC in light is answered ---
            (
                false,
                WM_CTLCOLORSTATIC,
                false,
                CtlColorFill::Window,
                "label in light: dropping it to the default processing makes a COLOR_BTNFACE gray band",
            ),
            (
                false,
                WM_CTLCOLORSTATIC,
                true,
                CtlColorFill::Window,
                "read-only/disabled EDIT in light: light has field_bg == window_bg, so it is answered with the background color",
            ),
            // --- The rest of light: the OS default drawing is the correct answer as it is ---
            (
                false,
                WM_CTLCOLOREDIT,
                false,
                CtlColorFill::Default,
                "input field in light",
            ),
            (
                false,
                WM_CTLCOLORLISTBOX,
                false,
                CtlColorFill::Default,
                "list box in light",
            ),
            (
                false,
                WM_CTLCOLORBTN,
                false,
                CtlColorFill::Default,
                "button in light",
            ),
            // --- Dark is as before in #903 ---
            (
                true,
                WM_CTLCOLORSTATIC,
                false,
                CtlColorFill::Window,
                "label in dark",
            ),
            (
                true,
                WM_CTLCOLORSTATIC,
                true,
                CtlColorFill::Field,
                "read-only/disabled EDIT in dark: melting into the background it would not look like an input field",
            ),
            (
                true,
                WM_CTLCOLOREDIT,
                false,
                CtlColorFill::Field,
                "input field in dark",
            ),
            (
                true,
                WM_CTLCOLORLISTBOX,
                false,
                CtlColorFill::Field,
                "list box in dark",
            ),
            (
                true,
                WM_CTLCOLORBTN,
                false,
                CtlColorFill::Window,
                "button in dark",
            ),
        ]
    }

    #[test]
    fn ctl_color_fill_answers_per_mode_and_message() {
        for (is_dark, message, is_edit, expected, what) in fill_cases() {
            assert_eq!(
                ctl_color_fill(is_dark, message, is_edit),
                expected,
                "{what} (is_dark={is_dark}, is_edit={is_edit})"
            );
        }
    }

    #[test]
    fn light_never_falls_back_for_a_label() {
        // The regression guard for #1263. If light's `WM_CTLCOLORSTATIC` is returned to `Default`,
        // the default processing returns the class background brush (`COLOR_BTNFACE`) and the
        // labels become a gray band. It must be answered whether or not it is an EDIT (if only the
        // EDIT is dropped in light, a disabled input field regresses).
        for is_edit in [false, true] {
            assert_ne!(
                ctl_color_fill(false, WM_CTLCOLORSTATIC, is_edit),
                CtlColorFill::Default,
                "a STATIC in light fell to the default processing (is_edit={is_edit})"
            );
        }
    }

    #[test]
    fn unrelated_messages_are_left_alone() {
        // If anything other than `WM_CTLCOLOR*` is grabbed, the container subclass takes even
        // unrelated messages.
        for is_dark in [true, false] {
            assert_eq!(
                ctl_color_fill(is_dark, WM_CTLCOLORDLG, false),
                CtlColorFill::Default,
                "is_dark={is_dark}"
            );
        }
    }

    #[test]
    fn composite_controls_are_not_descended_into() {
        // If the theme is applied to the inner EDIT of a COMBOBOX, WM_CTLCOLOREDIT stops (#833).
        for class in [
            "COMBOBOX",
            "ComboBoxEx32",
            "SysListView32",
            "SysTreeView32",
            "SysDateTimePick32",
        ] {
            assert!(
                is_composite(class),
                "{class} should be treated as a composite control"
            );
        }
        for class in ["EDIT", "BUTTON", "STATIC", "LISTBOX"] {
            assert!(!is_composite(class), "{class} is not a composite control");
        }
    }

    // ============================================================
    // Labels of radio buttons (#1671)
    // ============================================================

    #[test]
    fn only_radio_buttons_draw_their_own_label() {
        use windows::Win32::UI::WindowsAndMessaging::{
            BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_LEFTTEXT, BS_MULTILINE, BS_PUSHBUTTON,
            BS_PUSHLIKE, BS_RADIOBUTTON,
        };

        let radio = BS_AUTORADIOBUTTON as u32;
        assert!(needs_own_label("BUTTON", radio));
        assert!(needs_own_label("Button", BS_RADIOBUTTON as u32));
        // A radio drawn as a push button is drawn with the `BP_PUSHBUTTON` part, for which the
        // theme has a text color. Taking it over would force us to rebuild the look of a push
        // button by ourselves.
        assert!(!needs_own_label("BUTTON", radio | BS_PUSHLIKE as u32));
        // `paint_radio` cannot build either the arrangement with the glyph on the right and the
        // label on the left, or the wrapping. The arrangement breaks worse than the color, so
        // they are not taken on.
        assert!(!needs_own_label("BUTTON", radio | BS_LEFTTEXT as u32));
        assert!(!needs_own_label("BUTTON", radio | BS_MULTILINE as u32));
        // For check boxes and push buttons the theme's text color takes effect (the side where the
        // symptom of #1671 does not appear).
        assert!(!needs_own_label("BUTTON", BS_AUTOCHECKBOX as u32));
        assert!(!needs_own_label("BUTTON", BS_PUSHBUTTON as u32));
        // Anything other than BUTTON is out of scope even if bits that look like a "radio style
        // value" are set.
        assert!(!needs_own_label("STATIC", radio));
        assert!(!needs_own_label("ScrollBar", radio));
    }

    #[test]
    fn the_radio_part_state_follows_the_button_state() {
        // `RBS_*` has 4 unselected and 4 selected states lined up in the order "normal / hot /
        // pressed / disabled". This pins them including the priority (disabled > pressed > hot).
        assert_eq!(radio_part_state(false, true, false, false), 1);
        assert_eq!(radio_part_state(false, true, false, true), 2);
        assert_eq!(radio_part_state(false, true, true, true), 3);
        assert_eq!(radio_part_state(false, false, true, true), 4);
        assert_eq!(radio_part_state(true, true, false, false), 5);
        assert_eq!(radio_part_state(true, true, false, true), 6);
        assert_eq!(radio_part_state(true, true, true, true), 7);
        assert_eq!(radio_part_state(true, false, true, true), 8);
    }

    #[test]
    fn the_label_gap_matches_the_os_layout() {
        // The ratio decided by measuring the OS drawing (at 144dpi with a glyph width of 20px the
        // left edge of the label is +5px).
        assert_eq!(radio_label_gap(20), 5);
        assert_eq!(radio_label_gap(13), 3);
    }

    /// A stand-in for a dialog for verification. The parent is set to answer in dark, as the
    /// dialog body does.
    fn dark_host() -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WS_CLIPCHILDREN, WS_POPUP,
        };
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                400,
                120,
                None,
                None,
                None,
                None,
            )
        }
        .expect("cannot create the verification window");
        freeze_is_dark(host, true);
        install_container_subclass(host, true);
        host
    }

    fn button(host: HWND, style_bits: u32, text: PCWSTR, y: i32) -> HWND {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
        };
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                text,
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style_bits),
                0,
                y,
                400,
                28,
                Some(host),
                None,
                None,
                None,
            )
        }
        .expect("cannot create the verification button")
    }

    fn has_radio_subclass(hwnd: HWND) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetPropW;
        !unsafe { GetPropW(hwnd, PROP_RADIO_OLD_PROC) }.is_invalid()
    }

    #[test]
    fn theming_installs_the_label_subclass_on_radios_only() {
        use windows::Win32::UI::WindowsAndMessaging::{
            BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, DestroyWindow,
        };

        let host = dark_host();
        let radio = button(host, BS_AUTORADIOBUTTON as u32, w!("radio"), 0);
        let check = button(host, BS_AUTOCHECKBOX as u32, w!("check"), 30);

        theme_children(host, &palette_of(true));

        assert!(
            has_radio_subclass(radio),
            "the label-drawing subclass is not on the radio"
        );
        assert!(
            !has_radio_subclass(check),
            "it takes over even the check box (the side where the theme's text color takes effect)"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    #[test]
    fn theming_leaves_light_mode_untouched() {
        // In light (and high contrast) the black of the default drawing is correct. It must not go
        // into our own drawing.
        use windows::Win32::UI::WindowsAndMessaging::{BS_AUTORADIOBUTTON, DestroyWindow};

        let host = dark_host();
        let radio = button(host, BS_AUTORADIOBUTTON as u32, w!("radio"), 0);

        theme_children(host, &palette_of(false));

        assert!(
            !has_radio_subclass(radio),
            "it enters its own drawing even in light"
        );

        unsafe {
            let _ = DestroyWindow(host);
        }
    }

    /// The width of the glyph. Failing to get it = the `Button` theme could not be opened, and then
    /// it falls to the default drawing and the symptom itself does not appear (= nothing is being
    /// measured), so it is made to fail instead of passing silently.
    fn radio_glyph_width(radio: HWND) -> i32 {
        use windows::Win32::UI::Controls::{
            CloseThemeData, GetThemePartSize, OpenThemeData, TS_DRAW,
        };
        unsafe {
            let theme = OpenThemeData(Some(radio), w!("Button"));
            assert_ne!(
                theme.0, 0,
                "cannot open the Button theme. This verification looks at the drawing of a themed \
                 button, and in an environment where it cannot be opened the symptom does not \
                 reproduce"
            );
            let size = GetThemePartSize(
                theme,
                None,
                BP_RADIOBUTTON,
                RBS_UNCHECKED_NORMAL,
                None,
                TS_DRAW,
            )
            .expect("cannot get the glyph size");
            let _ = CloseThemeData(theme);
            size.cx
        }
    }

    #[test]
    fn the_dark_radio_label_is_drawn_in_the_palette_text_color() {
        // The heart of #1671. The theme's `BP_RADIOBUTTON` has no text color, so with the default
        // drawing the label comes out black and sinks into the background (#202020). It is actually
        // drawn and looked at by pixels — if the judgment were substituted by how `SetWindowTheme`
        // is called or the return value of `GetThemeColor`, then when the OS side changes it would
        // "sink while staying green".
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, GetDC, ReleaseDC, SelectObject,
        };
        use windows::Win32::UI::WindowsAndMessaging::{
            BS_AUTORADIOBUTTON, DestroyWindow, SendMessageW, WM_PRINTCLIENT,
        };

        const WIDTH: i32 = 400;
        const HEIGHT: i32 = 28;
        /// `PRF_CLIENT`.
        const PRF_CLIENT: isize = 0x0000_0004;

        let host = dark_host();
        let radio = button(host, BS_AUTORADIOBUTTON as u32, w!("MMMMMMMM"), 0);
        theme_children(host, &palette_of(true));

        let p = palette_of(true);
        let expected = p.text.0 & 0x00FF_FFFF;
        let expected_ground = p.window_bg.0 & 0x00FF_FFFF;
        // The glyph is not looked at. The selected circle is the accent color and the unselected
        // ring is a light gray, and both can contain pixels close to the text color, so mixing them
        // in makes it "green even with a black label" (actually hit in mutation verification).
        let label_left = radio_glyph_width(radio);

        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: WIDTH,
                    // A top-down DIB (so that it can be indexed without caring about the scan line
                    // direction).
                    biHeight: -HEIGHT,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dib = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .expect("cannot create the DIB");
            let old = SelectObject(mem, dib.into());

            SendMessageW(
                radio,
                WM_PRINTCLIENT,
                Some(WPARAM(mem.0 as usize)),
                Some(LPARAM(PRF_CLIENT)),
            );

            let pixels = std::slice::from_raw_parts(bits as *const u32, (WIDTH * HEIGHT) as usize);
            let mut hits = 0usize;
            let mut histogram: std::collections::HashMap<u32, u32> = Default::default();
            for y in 0..HEIGHT {
                for x in label_left..WIDTH {
                    let color = pixels[(y * WIDTH + x) as usize] & 0x00FF_FFFF;
                    *histogram.entry(color).or_insert(0) += 1;
                    if color == expected {
                        hits += 1;
                    }
                }
            }
            let ground = histogram
                .iter()
                .max_by_key(|(_, count)| **count)
                .map(|(color, _)| *color)
                .unwrap_or_default();

            SelectObject(mem, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            let _ = DestroyWindow(host);

            // Both the background and the text are looked at. With only one of them, "white
            // background with black text" (= the state returned to the default drawing) would get
            // through — actually hit in mutation verification.
            assert_eq!(
                ground, expected_ground,
                "the background of the label is not the dialog background (it is back to the \
                 default drawing)"
            );
            assert!(
                hits > 0,
                "the label of the dark radio is not drawn in the palette's text color \
                 #{expected:06X} (it sinks into the background)"
            );
        }
    }
}
