//! Fluent color tokens.
//!
//! Gathers the actual values (AARRGGBB) of the WinUI / WPF Fluent theme into a single struct,
//! [`ColorTokens`]. GDI is expensive at translucent compositing, so translucent tokens are
//! pre-composited onto an opaque base at creation and held as a [`COLORREF`].
//!
//! The accent color is obtained from WinRT's `UISettings::GetColorValue` ([`system_accent`]).
//! `DwmGetColorizationColor` does not match the accent, so it is not used.
//!
//! # High contrast (#905)
//!
//! When high contrast is on, neither the Fluent actual values nor compositing are used at all;
//! [`ColorTokens::high_contrast`] builds the tokens from [`SystemColors`] (a copy of
//! `GetSysColor`) alone. A translucent overlay is a tool for making a "pale surface", so the
//! whole route is skipped in high contrast, where the contrast must be guaranteed.

use windows::Win32::Foundation::COLORREF;

// ============================================================
// Compositing helpers
// ============================================================

/// Alpha compositing of one channel. `alpha` is 0..=255.
const fn blend_channel(fg: u32, alpha: u32, bg: u32) -> u32 {
    (fg * alpha + bg * (255 - alpha) + 127) / 255
}

/// Composites `argb` (0xAARRGGBB) onto the opaque `base_rgb` (0xRRGGBB) and returns 0xRRGGBB.
const fn composite_rgb(argb: u32, base_rgb: u32) -> u32 {
    let a = (argb >> 24) & 0xFF;
    let r = blend_channel((argb >> 16) & 0xFF, a, (base_rgb >> 16) & 0xFF);
    let g = blend_channel((argb >> 8) & 0xFF, a, (base_rgb >> 8) & 0xFF);
    let b = blend_channel(argb & 0xFF, a, base_rgb & 0xFF);
    (r << 16) | (g << 8) | b
}

/// Parses a `"#RRGGBB"` / `"RRGGBB"` written in the config file into 0xRRGGBB. `None` if it cannot
/// be read.
///
/// **The entry point that receives config-derived colors is this one place.** From the user's
/// point of view it is only natural that the per-extension coloring (#865) and the alternating
/// row color (#1430) accept the same spelling, but if parsers were placed in several spots the
/// accepted forms would drift apart little by little (the same reason the spelling of
/// `effect_allowed` is closed in one place).
///
/// The color is held as a string rather than a `u32`, and only the one unreadable line is
/// dropped, because holding it as a type would make one wrong value fail the deserialization of
/// the whole `AppConfig` and **revert the settings entirely to the defaults**.
pub fn parse_hex_rgb(text: &str) -> Option<u32> {
    let body = text.trim().trim_start_matches('#');
    if body.len() != 6 || !body.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(body, 16).ok()
}

/// Converts 0xRRGGBB into a `COLORREF` (0x00BBGGRR).
pub const fn to_colorref(rgb: u32) -> COLORREF {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    COLORREF((b << 16) | (g << 8) | r)
}

/// Composites `argb` onto `base_rgb` and returns a `COLORREF`.
const fn composite(argb: u32, base_rgb: u32) -> COLORREF {
    to_colorref(composite_rgb(argb, base_rgb))
}

/// Normalizes the accent to maximum brightness (V=100% in HSV) and returns the "pale tint of the
/// accent", thinned toward a white base by `alpha` (0..=255). The list selection #CCE8FF / hover
/// #E5F3FF of Explorer's light theme match this formula (alpha 20% / 10%) within ±1/255 for the
/// default accent #0078D4 (measured in #731).
///
/// The power to tint a white base lightly is decided by "how much can be subtracted from white"
/// = the **depth of the darkest channel** after normalization. An accent of low saturation moves
/// toward white on normalization, and an achromatic color (gray, white) becomes exactly #FFFFFF,
/// so even if it is thinned as it is, it stays white — **neither the selection nor the hover
/// leaves any trace of paint**. The part of the hue that is missing to tint is shifted over to
/// brightness by [`WASH_DARKEST_CHANNEL_CAP`].
const fn accent_wash(accent_rgb: u32, alpha: u32) -> u32 {
    let r = (accent_rgb >> 16) & 0xFF;
    let g = (accent_rgb >> 8) & 0xFF;
    let b = accent_rgb & 0xFF;
    let max = if r > g { r } else { g };
    let max = if max > b { max } else { b };
    // A black accent (which cannot actually be set) has no denominator for normalization. It is
    // the same as an achromatic color in the sense of zero hue, so it is read as white and left
    // to the floor's shifting (the result is the same pale tint as a gray accent).
    let (r, g, b, max) = if max == 0 {
        (0xFF, 0xFF, 0xFF, 0xFF)
    } else {
        (r, g, b, max)
    };
    let (r, g, b) = (r * 255 / max, g * 255 / max, b * 255 / max);
    let min = if r < g { r } else { g };
    let min = if min < b { min } else { b };
    // It is subtracted uniformly from all channels, so the differences between channels = the hue
    // remain as they are.
    let dim = min.saturating_sub(WASH_DARKEST_CHANNEL_CAP);
    let scaled = ((r - dim) << 16) | ((g - dim) << 8) | (b - dim);
    composite_rgb((alpha << 24) | scaled, 0xFFFFFF)
}

/// The upper limit (40%) allowed for the darkest channel after the normalization of
/// [`accent_wash`]. The excess is subtracted uniformly from all channels, and the hue lost by
/// collapsing to white is made up for with brightness.
///
/// **What moves is an accent whose darkest channel after normalization (the original color's
/// `min / max` × 255) exceeds this limit** = the side where the HSV saturation `S = 1 - min /
/// max` is **below 60%**, and an achromatic color (S = 0%) is the extreme of it. **It is not
/// "a matter of achromatic colors only"** — once S falls below 60%, an accent with a hue moves
/// too (for #8080FF at S = 50% the light hover goes #F2F2FF → #EFEFFC, and for #69797E at S = 17%
/// #FBFEFF → #EFF3F4). If S is 60% or more, not a single bit moves (the default #0078D4 is S =
/// 100% with a darkest channel of 0 after normalization, red #D13438 is S = 75% with 63,
/// #C30052 is S = 100% with 0, and #6666FF exactly on the boundary is S = 60% with 102 = the same
/// as the limit, so nothing is subtracted).
///
/// The value was taken from the point that "the light hover of an achromatic accent is as far
/// from the background #F9F9F9 as that of a saturated accent (30 in |ΔR|+|ΔG|+|ΔB|; the default
/// is 31 / red is 33), and the selection (#E0E0E0) does not collapse into the inactive fill
/// [`LIST_SELECTION_INACTIVE_LIGHT`]".
///
/// **For an achromatic color, "selection + hover" #D8D8D8 lands next to (distance 3) the inactive
/// fill #D9D9D9.** The limit cannot solve this. If it is raised, the selection moves toward the
/// background and becomes invisible (at 0x80 the selection's distance is 57; at 0x50 the
/// selection itself is at distance 9 from the inactive one), and if it is lowered until it
/// reliably gets **below** the inactive fill (at 0x20 the distance of "selection + hover" is 42),
/// then hover becomes 51 / selection 117, and the strength no longer matches that of a saturated
/// accent (31 / 67). #D9D9D9 is an accent-independent value measured in Explorer (#731), so for
/// an achromatic color there is no choice but to line up hover, selection and selection + hover
/// in the narrow band "background 249 to inactive 217". As something that cannot be squeezed
/// fully, [`tests::an_achromatic_accent_still_paints_a_visible_hover_and_selection`] pins it down
/// by value.
const WASH_DARKEST_CHANNEL_CAP: u32 = 0x66;

// ============================================================
// Accent colors
// ============================================================

/// The system accent color and its 6 derived light/dark shades (all 0xRRGGBB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccentColors {
    pub dark3: u32,
    pub dark2: u32,
    pub dark1: u32,
    pub accent: u32,
    pub light1: u32,
    pub light2: u32,
    pub light3: u32,
}

impl AccentColors {
    /// The default accent of Windows 11 (#0078D4). The fallback when obtaining it from WinRT
    /// fails.
    pub const DEFAULT: Self = Self {
        dark3: 0x001A68,
        dark2: 0x003E92,
        dark1: 0x0067C0,
        accent: 0x0078D4,
        light1: 0x0091F8,
        light2: 0x4CC2FF,
        light3: 0x99EBFF,
    };
}

impl Default for AccentColors {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Obtains the system accent color. [`AccentColors::DEFAULT`] if it cannot be obtained.
///
/// WinRT's `UISettings` is usable even from a Win32 process. Callable from any thread: every COM
/// object it touches lives only for the duration of the call, inside the apartment of the calling
/// thread.
pub fn system_accent() -> AccentColors {
    query_system_accent().unwrap_or(AccentColors::DEFAULT)
}

fn query_system_accent() -> windows::core::Result<AccentColors> {
    use windows::UI::ViewManagement::{UIColorType, UISettings};

    // **`UISettings::new()` is not used** (#3135). It goes through the factory that `windows-core`
    // caches process-wide on the first activation. When that first activation ran inside an
    // apartment that later disappeared — a `ComScope` STA ending with its thread, or the STA the OS
    // sets up on a thread that shows a visible top-level window and tears down when the window is
    // destroyed — and the process was then left with no apartment, COM shut down and freed the
    // cached factory; the next activation on any thread crashed with ACCESS_VIOLATION (measured 10
    // of 10). So the factory is loaded fresh each time (`factory` does not cache) and released at
    // the end of this call.
    //
    // The scope makes sure the thread has an apartment for that load. Without it, a thread with no
    // COM would make `windows-core` call `CoIncrementMTAUsage`, which pins the MTA for the rest of
    // the process: every uninitialized thread would then run COM calls in the implicit MTA instead
    // of failing with `CO_E_NOTINITIALIZED`, which the forgotten-`ComScope` checks rely on. On a
    // thread that already has an apartment (the UI thread's `OleInitialize`, or an MTA) the scope
    // does nothing. It is declared first so that it is dropped last, after `settings`.
    //
    // `IGenericFactory` is the `IActivationFactory` view that the generated `UISettings::new`
    // itself uses; it is public but hidden in `windows-core`, so a version bump can move it.
    let _com = crate::infrastructure::com_scope::ComScope::new();
    let settings: UISettings =
        windows::core::factory::<UISettings, windows::core::imp::IGenericFactory>()?
            .ActivateInstance()?;
    let get = |kind| -> windows::core::Result<u32> {
        let c = settings.GetColorValue(kind)?;
        Ok(((c.R as u32) << 16) | ((c.G as u32) << 8) | c.B as u32)
    };

    Ok(AccentColors {
        dark3: get(UIColorType::AccentDark3)?,
        dark2: get(UIColorType::AccentDark2)?,
        dark1: get(UIColorType::AccentDark1)?,
        accent: get(UIColorType::Accent)?,
        light1: get(UIColorType::AccentLight1)?,
        light2: get(UIColorType::AccentLight2)?,
        light3: get(UIColorType::AccentLight3)?,
    })
}

// ============================================================
// System colors (for high contrast)
// ============================================================

/// The set of system colors that is the source of the high-contrast palette (#905).
///
/// The input that keeps [`ColorTokens::high_contrast`] a **pure function**, cut off from
/// `GetSysColor`. This lets a development machine / CI without high contrast verify the
/// derivation rules by giving it an arbitrary color scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemColors {
    /// `COLOR_WINDOW` — the background of the window / content.
    pub window: COLORREF,
    /// `COLOR_WINDOWTEXT` — text and lines on the background.
    pub window_text: COLORREF,
    /// `COLOR_HIGHLIGHT` — the selection surface.
    pub highlight: COLORREF,
    /// `COLOR_HIGHLIGHTTEXT` — text on the selection surface.
    pub highlight_text: COLORREF,
    /// `COLOR_GRAYTEXT` — text of a disabled element.
    pub gray_text: COLORREF,
    /// `COLOR_HOTLIGHT` — the emphasis of hover (hot).
    pub hotlight: COLORREF,
}

impl SystemColors {
    /// Reads the current system colors.
    pub fn query() -> Self {
        use windows::Win32::Graphics::Gdi::{
            COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW,
            COLOR_WINDOWTEXT, GetSysColor,
        };
        // SAFETY: `GetSysColor` takes a valid system color index and does not fail.
        let sys = |i| COLORREF(unsafe { GetSysColor(i) });
        Self {
            window: sys(COLOR_WINDOW),
            window_text: sys(COLOR_WINDOWTEXT),
            highlight: sys(COLOR_HIGHLIGHT),
            highlight_text: sys(COLOR_HIGHLIGHTTEXT),
            gray_text: sys(COLOR_GRAYTEXT),
            hotlight: sys(COLOR_HOTLIGHT),
        }
    }
}

// ============================================================
// Token actual values (AARRGGBB)
// ============================================================

/// `SolidBackgroundFillColorBase` — the bottom layer of the window. The compositing base of the
/// translucent tokens.
const BASE_LIGHT: u32 = 0xF3F3F3;
const BASE_DARK: u32 = 0x202020;

/// `LayerFillColorDefault` — the content layer. Text sits on top of this.
const LAYER_FILL_LIGHT: u32 = 0x80FFFFFF;
const LAYER_FILL_DARK: u32 = 0x4C3A3A3A;

/// `CardBackgroundFillColorDefault` — the surface of a card (#681). The actual WinUI value.
/// It is composited onto **the window's background** (`SolidBackgroundFillColorBase`), not the
/// layer (a card is not floating above the content layer but a surface placed on the page's
/// background).
const CARD_FILL_LIGHT: u32 = 0xB3FFFFFF;
const CARD_FILL_DARK: u32 = 0x0DFFFFFF;
/// `CardBackgroundFillColorSecondary` — the hover surface of a card (#681).
const CARD_FILL_SECONDARY_LIGHT: u32 = 0x80F6F6F6;
const CARD_FILL_SECONDARY_DARK: u32 = 0x08FFFFFF;

const TEXT_PRIMARY_LIGHT: u32 = 0xE4000000;
const TEXT_PRIMARY_DARK: u32 = 0xFFFFFFFF;
const TEXT_SECONDARY_LIGHT: u32 = 0x9E000000;
const TEXT_SECONDARY_DARK: u32 = 0xC5FFFFFF;
/// `TextFillColorDisabled` — the glyph / text of a command that cannot be run (#677).
const TEXT_DISABLED_LIGHT: u32 = 0x5C000000;
const TEXT_DISABLED_DARK: u32 = 0x5DFFFFFF;

/// `SubtleFillColorSecondary` — the hover background.
const SUBTLE_SECONDARY_LIGHT: u32 = 0x09000000;
const SUBTLE_SECONDARY_DARK: u32 = 0x0FFFFFFF;
/// `SubtleFillColorTertiary` — the pressed background.
const SUBTLE_TERTIARY_LIGHT: u32 = 0x06000000;
const SUBTLE_TERTIARY_DARK: u32 = 0x0AFFFFFF;

const CONTROL_STROKE_LIGHT: u32 = 0x0F000000;
const CONTROL_STROKE_DARK: u32 = 0x12FFFFFF;
const DIVIDER_STROKE_LIGHT: u32 = 0x0F000000;
const DIVIDER_STROKE_DARK: u32 = 0x15FFFFFF;

// ---- `SystemFillColor*` — 4 colors that show a state by color (the same use as WinUI's InfoBar /
// InfoBadge) ----
//
// The toast kind accent (#1108) is taken from these 4 colors. The point is that each has a dark
// counterpart as well as the light one; a deep color meant for light sinks if placed as is on a
// dark background.

/// `SystemFillColorCritical` — emphasis of discard / failure (the tab's close button hover, the
/// Error toast).
const SYSTEM_FILL_CRITICAL_LIGHT: u32 = 0xC42B1C;
const SYSTEM_FILL_CRITICAL_DARK: u32 = 0xFF99A4;
/// `SystemFillColorSuccess` — emphasis of success (the Success toast).
const SYSTEM_FILL_SUCCESS_LIGHT: u32 = 0x0F7B0F;
const SYSTEM_FILL_SUCCESS_DARK: u32 = 0x6CCB5F;
/// `SystemFillColorCaution` — emphasis of caution (the Warning toast).
const SYSTEM_FILL_CAUTION_LIGHT: u32 = 0x9D5D00;
const SYSTEM_FILL_CAUTION_DARK: u32 = 0xFCE100;
/// `SystemFillColorAttention` — emphasis of information (the Info toast).
const SYSTEM_FILL_ATTENTION_LIGHT: u32 = 0x005FB8;
const SYSTEM_FILL_ATTENTION_DARK: u32 = 0x60CDFF;

// ---- Explorer measured values (Issue #731, the Details view of Win11 build 26200 measured in
// pixels) ----
//
// Explorer's list selection is **asymmetric between themes**: light is a pale tint of the accent,
// dark is achromatic gray. The light selection/hover is derived from the accent by
// [`accent_wash`] (matching the measured values within ±1/255 for the default accent). The dark
// fills are fixed values that do not depend on the accent.
// Only the selection border comes from the accent in both themes (light = accent / dark = light2).

/// Compositing ratio of the light fill of the list selection (active) (20% ≒ Explorer's measured
/// #CCE8FF).
const LIST_SELECTION_WASH_ALPHA: u32 = 51;
/// Compositing ratio of the light fill of the list hover (10% ≒ Explorer's measured #E5F3FF).
const LIST_HOVER_WASH_ALPHA: u32 = 26;
/// Dark fill of the list selection (active).
const LIST_SELECTION_FILL_DARK: u32 = 0x505050;
/// List selection (inactive pane).
const LIST_SELECTION_INACTIVE_LIGHT: u32 = 0xD9D9D9;
const LIST_SELECTION_INACTIVE_DARK: u32 = 0x333333;
/// Dark fill of the list hover.
const LIST_HOVER_FILL_DARK: u32 = 0x4D4D4D;
/// 1px solid border of the keyboard focus row.
const FOCUS_STROKE_LIGHT: u32 = 0x000000;
const FOCUS_STROKE_DARK: u32 = 0xC3C3C3;
/// The surface of the header's input fields (address bar, DriveBar, #2609). Matched to the
/// surface drawn by the theme of the system COMBOBOX that comes to the front in edit mode
/// (measured by a screen BitBlt at 144dpi): light is `#FFFFFF` of the default theme, dark is
/// `#383838` of the `DarkMode_CFD` theme. If the custom-drawn island is not aligned with this,
/// the surface color jumps when switching between breadcrumb ⇄ editing (the 2px around the
/// COMBOBOX's EDIT is painted by the theme and cannot be changed by `WM_CTLCOLOR*`).
const INPUT_FIELD_FILL_LIGHT: u32 = 0xFFFFFF;
const INPUT_FIELD_FILL_DARK: u32 = 0x383838;

/// Opaque marker color that paints the matched range of the incremental search (#1469). The text
/// color is not changed, and the text is drawn on top of this as usual. Light is a pale yellow,
/// dark is a dark amber that is readable even with white text.
const SEARCH_MATCH_FILL_LIGHT: u32 = 0xFFE27A;
const SEARCH_MATCH_FILL_DARK: u32 = 0x6E5600;

/// Marker color for the matched positions of the incremental search (#2294). It is only drawn as
/// dots on the thin band at the right edge of the list, so it is made a deeper color than
/// [`SEARCH_MATCH_FILL_LIGHT`] / [`SEARCH_MATCH_FILL_DARK`] (which have a wide area painting the
/// back of a row) so that it is visible even though it is thin.
const SEARCH_MARKER_FILL_LIGHT: u32 = 0xC98A00;
const SEARCH_MARKER_FILL_DARK: u32 = 0xE0A800;

// ============================================================
// ColorTokens
// ============================================================

/// A complete set of pre-composited color tokens for either light or dark.
///
/// Every drawing color in the app is derived from here. The color structs held by each component
/// (`Palette` / `TabColors`) are merely thin derived views of these tokens.
#[derive(Debug, Clone, Copy)]
pub struct ColorTokens {
    /// Whether this is the high-contrast palette (#905). When true, the drawing side drops
    /// decorations such as rounded corners, Mica and the pale hover backplate (see
    /// [`ColorTokens::high_contrast`]).
    pub high_contrast: bool,
    /// Background of the bottom layer of the window.
    pub solid_background_base: COLORREF,
    /// Background of the content layer (the list body, the selected tab, etc.).
    pub layer_fill_default: COLORREF,
    /// The surface of a card (`CardBackgroundFillColorDefault`, #681). The fill of the home
    /// screen's drive / pinned / recent cards. In high contrast no surface is made and it has the
    /// same color as the background (shown with a border only).
    pub card_fill_default: COLORREF,
    /// The surface when a card is hovered (`CardBackgroundFillColorSecondary`, #681).
    pub card_fill_secondary: COLORREF,
    /// Primary text.
    pub text_primary: COLORREF,
    /// Secondary text.
    pub text_secondary: COLORREF,
    /// Text / glyph of an element that cannot be run (#677, the command bar's disabled button).
    pub text_disabled: COLORREF,
    /// Hover background.
    pub subtle_fill_secondary: COLORREF,
    /// Pressed background.
    pub subtle_fill_tertiary: COLORREF,
    /// Border of a control.
    pub control_stroke_default: COLORREF,
    /// Border of a control placed on the content layer
    /// ([`layer_fill_default`](Self::layer_fill_default)). When outlining a surface painted with
    /// the layer color, such as an input field,
    /// [`control_stroke_default`](Self::control_stroke_default) composited onto the background
    /// (base) would sink into the surface, so this one, which composites the same translucent
    /// token onto the layer color, is used (#903).
    pub control_stroke_on_layer: COLORREF,
    /// Divider line (the header's bottom edge, column boundaries, the tab's bottom edge).
    pub divider_stroke_default: COLORREF,
    /// The surface of the header's input fields (the address bar's breadcrumb, the EDIT while
    /// editing, and the DriveBar, #2609). The same value as the surface of the system COMBOBOX in
    /// edit mode, and the 3 places share this one.
    pub input_field_fill: COLORREF,
    /// Hover on an input field (the breadcrumb's segment, the DriveBar's island). The same
    /// translucent value as [`subtle_fill_secondary`], composited onto [`input_field_fill`]
    /// rather than onto the background (base). If the value already composited onto the
    /// background were laid on the island as is, it would be a hole darker than the island
    /// (#383838) in dark and the direction of hover would be reversed.
    ///
    /// [`subtle_fill_secondary`]: Self::subtle_fill_secondary
    /// [`input_field_fill`]: Self::input_field_fill
    pub input_field_hover_fill: COLORREF,
    /// Press on an input field (the breadcrumb's segment). `SubtleFillColorTertiary` composited
    /// onto [`input_field_fill`](Self::input_field_fill).
    pub input_field_pressed_fill: COLORREF,
    /// Emphasis color of discard / failure (`SystemFillColorCritical`).
    pub system_fill_critical: COLORREF,
    /// Emphasis color of success (`SystemFillColorSuccess`).
    pub system_fill_success: COLORREF,
    /// Emphasis color of caution (`SystemFillColorCaution`).
    pub system_fill_caution: COLORREF,
    /// Emphasis color of information (`SystemFillColorAttention`).
    pub system_fill_attention: COLORREF,
    /// Accent fill (`AccentFillColorDefault`). In WinUI it is used for the fill of an accent
    /// button and for the **selection indicator** of a list item. It is not used for the fill of
    /// a whole row. Light is `AccentDark1`, dark is `AccentLight2`.
    pub accent_fill_default: COLORREF,
    /// Background of the list selection row (active pane). Measured in Explorer (#731): light is a
    /// pale tint of the accent (≈#CCE8FF for the default accent, following accent changes), dark
    /// is achromatic #505050. The text color stays [`text_primary`](Self::text_primary) unchanged.
    pub selection_fill: COLORREF,
    /// The **text color** of a selected row (shared by the list and the tree).
    ///
    /// In light/dark the text color does not change on selection (measured in Explorer, #731), so
    /// it has the same value as [`text_primary`](Self::text_primary). In high contrast the
    /// selection surface is `COLOR_HIGHLIGHT`, so `COLOR_HIGHLIGHTTEXT`, which is readable on it,
    /// goes here.
    pub selection_text: COLORREF,
    /// List background when a selected row is hovered (#675). The color of
    /// `SubtleFillColorSecondary` laid over [`selection_fill`](Self::selection_fill). Explorer
    /// does not distinguish selection from selected+hover (measured on a real machine), so this is
    /// a derived value following WinUI's way of layering, not a measured value.
    pub selection_hover_fill: COLORREF,
    /// Background of the list selection row (inactive pane). Light #D9D9D9 / dark #333333
    /// (measured in Explorer).
    pub selection_fill_inactive: COLORREF,
    /// Background when a selected row of the inactive pane is hovered (#675).
    /// The color of the hover veil laid over
    /// [`selection_fill_inactive`](Self::selection_fill_inactive).
    pub selection_hover_fill_inactive: COLORREF,
    /// 1px border of the list selection row (active pane). Measured in Explorer: light = accent /
    /// dark = light2.
    pub selection_stroke: COLORREF,
    /// Background of the list hover row. Light is a pale tint of the accent (≈#E5F3FF) / dark is
    /// #4D4D4D (measured in Explorer).
    pub list_hover_fill: COLORREF,
    /// The color of the band laid on every other row by the alternating row color (#1430). Used
    /// only by the opt-in setting of the Details view.
    ///
    /// The color of one layer of `SubtleFillColorSecondary` laid over the content layer
    /// ([`layer_fill_default`](Self::layer_fill_default)); **light becomes slightly darker and
    /// dark becomes slightly lighter** (the same token is a thin film of black in light and of
    /// white in dark, so the direction reverses automatically). The base is the layer color for
    /// the same reason as [`control_stroke_on_layer`](Self::control_stroke_on_layer) —
    /// [`subtle_fill_secondary`](Self::subtle_fill_secondary) composited onto the background
    /// (base) does not match in color on the list's surface.
    ///
    /// It is always weaker than hover ([`list_hover_fill`](Self::list_hover_fill)). The band is
    /// an "auxiliary line for following the row position", and hover and selection are state
    /// indications that sit on top of it, so if this were reversed the state could no longer be
    /// read.
    pub list_alternating_fill: COLORREF,
    /// 1px solid border of the keyboard focus row (the current row). Light black / dark #C3C3C3
    /// (measured in Explorer).
    pub focus_stroke: COLORREF,
    /// Line color when hover is shown by a **border** (#905). In high contrast a pale hover
    /// backplate cannot be laid (painting a surface breaks the contrast where the foreground
    /// color cannot be swapped), so a 1px border of this color is drawn instead of a fill. Not
    /// used in color schemes other than high contrast.
    pub hover_stroke: COLORREF,
    /// Selection / hover background of the tree (equivalent to navigation). A restrained gray
    /// made by compositing `SubtleFillColorSecondary`, per WinUI NavigationView, onto the content
    /// layer. Explorer's navigation pane also uses the same kind of subtle expression plus an
    /// accent indicator, so the current one is kept.
    pub tree_selection_fill: COLORREF,
    /// Tree background when a selected row is hovered (#675).
    /// [`tree_selection_fill`](Self::tree_selection_fill) with one more layer of
    /// `SubtleFillColorSecondary`.
    pub tree_selection_hover_fill: COLORREF,
    /// Background of the tree selection row without focus (inactive pane). Equivalent to
    /// `SubtleFillColorTertiary`.
    pub tree_selection_fill_inactive: COLORREF,
    /// Background when a tree selection row of the inactive pane is hovered (#675).
    pub tree_selection_hover_fill_inactive: COLORREF,
    /// The 7 system accent colors obtained. For later components that need derived colors.
    pub accent: AccentColors,
    /// Marker color that paints the matched range of the incremental search (#1469). The text
    /// color is not changed, and the text is drawn on top of this as usual. Not used in high
    /// contrast; the matched range is shown with an underline instead.
    pub search_match_fill: COLORREF,
    /// Marker for the matched positions of the incremental search (#2294). The color of the thin
    /// mark that shows the positions of matched rows on the band at the right edge of the list.
    /// Deeper than [`search_match_fill`](Self::search_match_fill).
    pub search_marker_fill: COLORREF,
}

impl Default for ColorTokens {
    fn default() -> Self {
        Self::new(false, AccentColors::DEFAULT)
    }
}

impl ColorTokens {
    /// Builds the tokens from the mode and the accent. Translucent values are fully composited
    /// here.
    pub fn new(is_dark: bool, accent: AccentColors) -> Self {
        let base = if is_dark { BASE_DARK } else { BASE_LIGHT };

        // Text sits on the content layer, so the color after compositing the layer is the base.
        let layer_rgb = composite_rgb(
            if is_dark {
                LAYER_FILL_DARK
            } else {
                LAYER_FILL_LIGHT
            },
            base,
        );

        let accent_fill_rgb = if is_dark { accent.light2 } else { accent.dark1 };

        let subtle_secondary = if is_dark {
            SUBTLE_SECONDARY_DARK
        } else {
            SUBTLE_SECONDARY_LIGHT
        };

        // selected+hover (#675) is derived by laying the same hover veil as a normal row
        // (`SubtleFillColorSecondary`) over the selection's surface. Explorer has nothing to
        // measure (a real machine gives selection and selected+hover the same color), so it is
        // decided by a compositing that follows WinUI's way of layering.
        let selection_rgb = if is_dark {
            LIST_SELECTION_FILL_DARK
        } else {
            accent_wash(accent.accent, LIST_SELECTION_WASH_ALPHA)
        };
        let selection_inactive_rgb = if is_dark {
            LIST_SELECTION_INACTIVE_DARK
        } else {
            LIST_SELECTION_INACTIVE_LIGHT
        };
        let tree_selection_rgb = composite_rgb(subtle_secondary, layer_rgb);
        let input_field_rgb = if is_dark {
            INPUT_FIELD_FILL_DARK
        } else {
            INPUT_FIELD_FILL_LIGHT
        };
        let tree_selection_inactive_rgb = composite_rgb(
            if is_dark {
                SUBTLE_TERTIARY_DARK
            } else {
                SUBTLE_TERTIARY_LIGHT
            },
            layer_rgb,
        );

        // The selection's text color and the focus border are used once more below, so they are
        // decided first.
        let text_primary = composite(
            if is_dark {
                TEXT_PRIMARY_DARK
            } else {
                TEXT_PRIMARY_LIGHT
            },
            layer_rgb,
        );
        let focus_stroke = to_colorref(if is_dark {
            FOCUS_STROKE_DARK
        } else {
            FOCUS_STROKE_LIGHT
        });

        Self {
            high_contrast: false,
            solid_background_base: to_colorref(base),
            layer_fill_default: to_colorref(layer_rgb),
            card_fill_default: composite(
                if is_dark {
                    CARD_FILL_DARK
                } else {
                    CARD_FILL_LIGHT
                },
                base,
            ),
            card_fill_secondary: composite(
                if is_dark {
                    CARD_FILL_SECONDARY_DARK
                } else {
                    CARD_FILL_SECONDARY_LIGHT
                },
                base,
            ),
            text_primary,
            text_secondary: composite(
                if is_dark {
                    TEXT_SECONDARY_DARK
                } else {
                    TEXT_SECONDARY_LIGHT
                },
                layer_rgb,
            ),
            text_disabled: composite(
                if is_dark {
                    TEXT_DISABLED_DARK
                } else {
                    TEXT_DISABLED_LIGHT
                },
                layer_rgb,
            ),
            subtle_fill_secondary: composite(
                if is_dark {
                    SUBTLE_SECONDARY_DARK
                } else {
                    SUBTLE_SECONDARY_LIGHT
                },
                base,
            ),
            subtle_fill_tertiary: composite(
                if is_dark {
                    SUBTLE_TERTIARY_DARK
                } else {
                    SUBTLE_TERTIARY_LIGHT
                },
                base,
            ),
            control_stroke_default: composite(
                if is_dark {
                    CONTROL_STROKE_DARK
                } else {
                    CONTROL_STROKE_LIGHT
                },
                base,
            ),
            control_stroke_on_layer: composite(
                if is_dark {
                    CONTROL_STROKE_DARK
                } else {
                    CONTROL_STROKE_LIGHT
                },
                layer_rgb,
            ),
            divider_stroke_default: composite(
                if is_dark {
                    DIVIDER_STROKE_DARK
                } else {
                    DIVIDER_STROKE_LIGHT
                },
                base,
            ),
            system_fill_critical: to_colorref(if is_dark {
                SYSTEM_FILL_CRITICAL_DARK
            } else {
                SYSTEM_FILL_CRITICAL_LIGHT
            }),
            system_fill_success: to_colorref(if is_dark {
                SYSTEM_FILL_SUCCESS_DARK
            } else {
                SYSTEM_FILL_SUCCESS_LIGHT
            }),
            system_fill_caution: to_colorref(if is_dark {
                SYSTEM_FILL_CAUTION_DARK
            } else {
                SYSTEM_FILL_CAUTION_LIGHT
            }),
            system_fill_attention: to_colorref(if is_dark {
                SYSTEM_FILL_ATTENTION_DARK
            } else {
                SYSTEM_FILL_ATTENTION_LIGHT
            }),
            accent_fill_default: to_colorref(accent_fill_rgb),
            // List selection and hover are measured in Explorer (#731): light is a pale tint of
            // the accent, dark is achromatic.
            selection_fill: to_colorref(selection_rgb),
            // Light/dark do not change the text color on selection (measured in Explorer, #731).
            selection_text: text_primary,
            selection_hover_fill: composite(subtle_secondary, selection_rgb),
            selection_fill_inactive: to_colorref(selection_inactive_rgb),
            selection_hover_fill_inactive: composite(subtle_secondary, selection_inactive_rgb),
            selection_stroke: to_colorref(if is_dark {
                accent.light2
            } else {
                accent.accent
            }),
            list_hover_fill: to_colorref(if is_dark {
                LIST_HOVER_FILL_DARK
            } else {
                accent_wash(accent.accent, LIST_HOVER_WASH_ALPHA)
            }),
            // The alternating row color (#1430). Like the tree selection it sits on the list's
            // surface, so the base is the layer color.
            list_alternating_fill: composite(subtle_secondary, layer_rgb),
            focus_stroke,
            input_field_fill: to_colorref(input_field_rgb),
            input_field_hover_fill: composite(subtle_secondary, input_field_rgb),
            input_field_pressed_fill: composite(
                if is_dark {
                    SUBTLE_TERTIARY_DARK
                } else {
                    SUBTLE_TERTIARY_LIGHT
                },
                input_field_rgb,
            ),
            // Hover is shown by a pale backplate, so the border is not used. This token only
            // gains meaning in high contrast, so a harmless value equal to the focus border is put
            // here.
            hover_stroke: focus_stroke,
            // The tree selection sits on the content layer, so the base of the subtle fill is also
            // the layer color.
            tree_selection_fill: to_colorref(tree_selection_rgb),
            tree_selection_hover_fill: composite(subtle_secondary, tree_selection_rgb),
            tree_selection_fill_inactive: to_colorref(tree_selection_inactive_rgb),
            tree_selection_hover_fill_inactive: composite(
                subtle_secondary,
                tree_selection_inactive_rgb,
            ),
            accent,
            search_match_fill: to_colorref(if is_dark {
                SEARCH_MATCH_FILL_DARK
            } else {
                SEARCH_MATCH_FILL_LIGHT
            }),
            search_marker_fill: to_colorref(if is_dark {
                SEARCH_MARKER_FILL_DARK
            } else {
                SEARCH_MARKER_FILL_LIGHT
            }),
        }
    }

    /// Builds the tokens for high contrast from [`SystemColors`] alone (#905).
    ///
    /// There is one rule: **no compositing**. Pale tints, veils and the pale tint of the accent
    /// are all tools that lower the contrast, so here surfaces are the system colors as they
    /// are, lines are `COLOR_WINDOWTEXT`, and the selection is fixed to `COLOR_HIGHLIGHT` +
    /// `COLOR_HIGHLIGHTTEXT`.
    ///
    /// The hover surface is collapsed to **the same color as the background**. This Issue's policy
    /// is not to show hover by a surface in high contrast but to draw it with the border of
    /// [`hover_stroke`](Self::hover_stroke); it is also insurance so that, even if a drawing site
    /// that uses this value for a fill remains, it falls to the side where "no decoration
    /// appears".
    ///
    /// The selection does not distinguish the active / inactive pane. The high-contrast color
    /// scheme is built from two values, "visible / invisible", and cannot make a thinned
    /// intermediate color.
    pub fn high_contrast(sys: SystemColors) -> Self {
        Self {
            high_contrast: true,
            solid_background_base: sys.window,
            layer_fill_default: sys.window,
            // The card's surface is also collapsed to the same color as the background (#681). In
            // high contrast a card is not shown by the shading of a surface but only by its border
            // (`control_stroke_default` = `COLOR_WINDOWTEXT`). Hover follows the same rule and is
            // drawn with the border of `hover_stroke`, not with a surface.
            card_fill_default: sys.window,
            card_fill_secondary: sys.window,
            text_primary: sys.window_text,
            // Secondary text is not weakened either (the moment it is weakened, the point of high
            // contrast is lost).
            text_secondary: sys.window_text,
            text_disabled: sys.gray_text,
            subtle_fill_secondary: sys.window,
            subtle_fill_tertiary: sys.window,
            control_stroke_default: sys.window_text,
            control_stroke_on_layer: sys.window_text,
            divider_stroke_default: sys.window_text,
            // The 4 colors that show a state can no longer be told apart. The high-contrast color
            // scheme is built from two values, "visible / invisible", and has no intermediate
            // colors to paint the 4 kinds differently. The user side (the toast kind accent,
            // #1108) gives up color in high contrast and distinguishes by the **shape** of the
            // kind glyph. Here all 4 are collapsed to `COLOR_HOTLIGHT`, falling to the side where
            // trying to separate them by color does not separate them.
            system_fill_critical: sys.hotlight,
            system_fill_success: sys.hotlight,
            system_fill_caution: sys.hotlight,
            system_fill_attention: sys.hotlight,
            accent_fill_default: sys.highlight,
            selection_fill: sys.highlight,
            selection_text: sys.highlight_text,
            selection_hover_fill: sys.highlight,
            selection_fill_inactive: sys.highlight,
            selection_hover_fill_inactive: sys.highlight,
            // This is a border drawn on the selection surface, so take a color that can be told
            // apart from the surface's text color rather than from the surface.
            selection_stroke: sys.highlight_text,
            list_hover_fill: sys.window,
            // The alternating row color (#1430) is not drawn in high contrast
            // (`Theme::alternating_row_fill` returns `None`). Like the hover surface, a value with
            // the same color as the background is placed here = nothing shows even if it is
            // painted.
            list_alternating_fill: sys.window,
            focus_stroke: sys.window_text,
            // The COMBOBOX while editing is drawn with the system color `COLOR_WINDOW` in high
            // contrast.
            input_field_fill: sys.window,
            // Hover / press are shown by a border, not a surface (#905), so the surface stays the
            // background.
            input_field_hover_fill: sys.window,
            input_field_pressed_fill: sys.window,
            hover_stroke: sys.hotlight,
            tree_selection_fill: sys.highlight,
            tree_selection_hover_fill: sys.highlight,
            tree_selection_fill_inactive: sys.highlight,
            tree_selection_hover_fill_inactive: sys.highlight,
            // The accent is not referenced in high contrast. A default value is placed to satisfy
            // the type.
            accent: AccentColors::DEFAULT,
            // In high contrast it is not painted, and an underline is drawn under the matched range
            // in the current text color (the same "shape, not color" distinction as #905). This
            // value is not used, but it is taken from the system colors to satisfy the type.
            search_match_fill: sys.highlight,
            // The matched-position marker (#2294) is painted even in high contrast. The drawing
            // side paints the band's background with the background color before drawing, so it
            // uses a text color that is always visible on top of that (with an emphasis color, it
            // would melt in when the row under the band is the selection surface, and the shape
            // would vanish too).
            search_marker_fill: sys.window_text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composite_matches_reference_values() {
        // The effective colors given in Issue #671. Light hover ≈ #EAEAEA / dark hover ≈ #2D2D2D.
        assert_eq!(
            composite(SUBTLE_SECONDARY_LIGHT, BASE_LIGHT),
            to_colorref(0xEAEAEA)
        );
        assert_eq!(
            composite(SUBTLE_SECONDARY_DARK, BASE_DARK),
            to_colorref(0x2D2D2D)
        );
    }

    #[test]
    fn opaque_token_passes_through_unchanged() {
        assert_eq!(composite_rgb(0xFF123456, 0xFFFFFF), 0x123456);
    }

    #[test]
    fn fully_transparent_token_yields_base() {
        assert_eq!(composite_rgb(0x00FFFFFF, 0x123456), 0x123456);
    }

    #[test]
    fn colorref_is_bgr_ordered() {
        // COLORREF is 0x00BBGGRR.
        assert_eq!(to_colorref(0x112233), COLORREF(0x00_33_22_11));
    }

    #[test]
    fn control_stroke_reads_against_the_surface_it_sits_on() {
        // Even for the same translucent border token, a different base to composite onto gives a
        // different effective color. This pins down that substituting a border on the background
        // for a border on the layer (the dialog input field of #903) sinks into the surface.
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_ne!(t.control_stroke_on_layer, t.control_stroke_default);
            // A border is meaningless unless it can be told apart from the surface it outlines
            // (the layer).
            assert_ne!(t.control_stroke_on_layer, t.layer_fill_default);
        }
    }

    #[test]
    fn accent_fill_follows_mode() {
        let accent = AccentColors::DEFAULT;
        assert_eq!(
            ColorTokens::new(false, accent).accent_fill_default,
            to_colorref(accent.dark1)
        );
        assert_eq!(
            ColorTokens::new(true, accent).accent_fill_default,
            to_colorref(accent.light2)
        );
    }

    #[test]
    fn system_fill_family_distinguishes_four_states_on_its_surface() {
        // The 4 colors that show a state (the toast kind accent of #1108) are useless unless they
        // can be told apart from each other and stand out from the surface they sit on.
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let fills = [
                ("critical", t.system_fill_critical),
                ("success", t.system_fill_success),
                ("caution", t.system_fill_caution),
                ("attention", t.system_fill_attention),
            ];
            for (i, (name_a, a)) in fills.iter().enumerate() {
                assert_ne!(
                    *a, t.solid_background_base,
                    "{name_a} sinks into the background"
                );
                assert_ne!(*a, t.layer_fill_default, "{name_a} sinks into the layer");
                for (name_b, b) in &fills[i + 1..] {
                    assert_ne!(
                        a, b,
                        "{name_a} and {name_b} have the same color and cannot separate the states"
                    );
                }
            }
        }
    }

    #[test]
    fn system_fill_family_lightens_for_the_dark_surface() {
        // A deep color meant for light sinks if placed as is on a dark background. This pins down
        // that the dark counterpart is on the lighter side.
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        for (name, l, d) in [
            (
                "critical",
                light.system_fill_critical,
                dark.system_fill_critical,
            ),
            (
                "success",
                light.system_fill_success,
                dark.system_fill_success,
            ),
            (
                "caution",
                light.system_fill_caution,
                dark.system_fill_caution,
            ),
            (
                "attention",
                light.system_fill_attention,
                dark.system_fill_attention,
            ),
        ] {
            assert!(
                brightness(d) > brightness(l),
                "the dark counterpart of {name} is not lighter than the light one"
            );
        }
    }

    #[test]
    fn list_selection_matches_explorer_measurements() {
        // Measured in Explorer (#731, build 26200, default accent #0078D4):
        // selection #CCE8FF / hover #E5F3FF / inactive #D9D9D9 / border #0078D4.
        // The derived value of the pale accent tint matches the measurement within ±1/255 (the G
        // channel only).
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        assert_eq!(light.selection_fill, to_colorref(0xCCE9FF));
        assert_eq!(light.list_hover_fill, to_colorref(0xE5F4FF));
        assert_eq!(light.selection_fill_inactive, to_colorref(0xD9D9D9));
        assert_eq!(
            light.selection_stroke,
            to_colorref(AccentColors::DEFAULT.accent)
        );
        assert_eq!(light.focus_stroke, to_colorref(0x000000));

        // The dark fills are fixed achromatic; only the border comes from the accent (light2).
        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        assert_eq!(dark.selection_fill, to_colorref(0x505050));
        assert_eq!(dark.list_hover_fill, to_colorref(0x4D4D4D));
        assert_eq!(dark.selection_fill_inactive, to_colorref(0x333333));
        assert_eq!(
            dark.selection_stroke,
            to_colorref(AccentColors::DEFAULT.light2)
        );
        assert_eq!(dark.focus_stroke, to_colorref(0xC3C3C3));
    }

    #[test]
    fn light_selection_follows_accent_but_dark_fill_stays_neutral() {
        let custom = AccentColors {
            accent: 0xC30052,
            light2: 0xFF6FB6,
            ..AccentColors::DEFAULT
        };
        let light = ColorTokens::new(false, custom);
        let light_default = ColorTokens::new(false, AccentColors::DEFAULT);
        assert_ne!(light.selection_fill, light_default.selection_fill);
        assert_ne!(light.list_hover_fill, light_default.list_hover_fill);
        assert_eq!(light.selection_stroke, to_colorref(0xC30052));

        let dark = ColorTokens::new(true, custom);
        assert_eq!(dark.selection_fill, to_colorref(0x505050));
        assert_eq!(dark.selection_stroke, to_colorref(0xFF6FB6));
    }

    /// Even with an achromatic accent, the light selection and hover stand away from the
    /// background.
    ///
    /// The normalization of `accent_wash` (V=100%) turns an achromatic color into #FFFFFF, so
    /// without a floor **both the selection and the hover stay white**, the two become the same
    /// color, and the selection can no longer be shown by a surface (measured on a real machine:
    /// with accent #767676, background #F9F9F9, selection #FFFFFF, hover #FFFFFF. All that was
    /// visible was the focus border, and an unfocused row of a multiple selection is left with no
    /// cue). Black cannot be set, but this also pins down that the side without a normalization
    /// denominator lands on the same pale tint.
    #[test]
    fn an_achromatic_accent_still_paints_a_visible_hover_and_selection() {
        for (name, accent) in [
            ("gray", 0x808080),
            ("white", 0xFFFFFF),
            ("Win11 gray", 0x767676),
            ("black", 0x000000),
        ] {
            let t = ColorTokens::new(
                false,
                AccentColors {
                    accent,
                    ..AccentColors::DEFAULT
                },
            );
            assert_eq!(t.list_hover_fill, to_colorref(0xEFEFEF), "{name}: hover");
            assert_eq!(t.selection_fill, to_colorref(0xE0E0E0), "{name}: selection");
            // It does not collapse into the background, the inactive fill, or each other. The
            // distance from the background is taken to be about the same as that of a saturated
            // accent (31 for the default #0078D4 / 33 for red #D13438).
            assert!(
                channel_distance(t.list_hover_fill, t.layer_fill_default) >= 30,
                "{name}: hover sinks into the background"
            );
            assert_ne!(
                t.selection_fill, t.list_hover_fill,
                "{name}: selection and hover have the same color"
            );
            assert_ne!(
                t.selection_fill, t.selection_fill_inactive,
                "{name}: active and inactive selection have the same color"
            );
            // Only "selection + hover" lands next to the inactive fill (distance 3). It is a
            // compromise the limit cannot solve, so it is pinned down by value so that it is
            // noticed when moved (see the doc of [`WASH_DARKEST_CHANNEL_CAP`] for the reason).
            assert_eq!(
                t.selection_hover_fill,
                to_colorref(0xD8D8D8),
                "{name}: selection + hover"
            );
            assert_eq!(
                channel_distance(t.selection_hover_fill, t.selection_fill_inactive),
                3,
                "{name}: distance between selection + hover and the inactive fill"
            );
        }
    }

    /// The floor affects only "the part that collapses to white" — an accent whose HSV saturation
    /// (`S = 1 - min / max`) is 60% or more does not move by a single bit. **It is decided by
    /// saturation, not by whether there is a hue**, so an accent with a hue also moves once it
    /// falls below the boundary (#8080FF at S = 50%).
    #[test]
    fn the_tint_floor_spares_saturated_accents_and_keeps_a_faint_hue() {
        // The accents that pin down the Explorer measurements (#731) are unchanged before and
        // after the floor. The darkest channel after normalization is 0 for the default #0078D4,
        // 63 for red #D13438 and 0 for #C30052.
        assert_eq!(accent_wash(0x0078D4, LIST_HOVER_WASH_ALPHA), 0xE5F4FF);
        assert_eq!(accent_wash(0x0078D4, LIST_SELECTION_WASH_ALPHA), 0xCCE9FF);
        assert_eq!(accent_wash(0xD13438, LIST_HOVER_WASH_ALPHA), 0xFFEBEC);
        assert_eq!(accent_wash(0xC30052, LIST_HOVER_WASH_ALPHA), 0xFFE5F0);

        // The boundary is HSV saturation 60% (darkest channel after normalization = limit 0x66).
        // #6666FF at exactly 60% is not subtracted, and #8080FF at 50% is — **there is a side that
        // moves even though it has a hue**.
        assert_eq!(
            accent_wash(0x6666FF, LIST_HOVER_WASH_ALPHA),
            0xEFEFFF,
            "S=60% (boundary)"
        );
        assert_eq!(
            accent_wash(0x8080FF, LIST_HOVER_WASH_ALPHA),
            0xEFEFFC,
            "S=50%"
        );

        // An accent that merely has low saturation hits the floor just before collapsing fully to
        // white. What is subtracted is uniform over all channels, so the differences between
        // channels = the order of the hue remain as they are.
        let hover = accent_wash(0x69797E, LIST_HOVER_WASH_ALPHA);
        assert_eq!(hover, 0xEFF3F4);
        let (r, g, b) = ((hover >> 16) & 0xFF, (hover >> 8) & 0xFF, hover & 0xFF);
        assert!(r < g && g < b, "the order of the hue is lost: {hover:#08X}");
    }

    /// Derives a brightness estimate (R+G+B) from a 0x00BBGGRR COLORREF. Used only for order
    /// comparison.
    fn brightness(c: COLORREF) -> u32 {
        (c.0 & 0xFF) + ((c.0 >> 8) & 0xFF) + ((c.0 >> 16) & 0xFF)
    }

    /// The sum of the channel differences of 2 colors (|ΔR|+|ΔG|+|ΔB|). Used as an estimate of
    /// "whether it stands away from the background".
    fn channel_distance(a: COLORREF, b: COLORREF) -> u32 {
        (0..3)
            .map(|i| ((a.0 >> (i * 8)) & 0xFF).abs_diff((b.0 >> (i * 8)) & 0xFF))
            .sum()
    }

    #[test]
    fn selected_hover_is_a_distinct_third_state() {
        // The acceptance condition of #675: hover / selected / selected+hover can be told apart.
        // Explorer does not distinguish selected from selected+hover (measured on a real machine),
        // so this is a derived value following WinUI, not a measured value.
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_ne!(t.selection_hover_fill, t.selection_fill);
            assert_ne!(t.selection_hover_fill, t.list_hover_fill);
            assert_ne!(t.tree_selection_hover_fill, t.tree_selection_fill);
            // Hover works in the inactive pane too. Selected rows alone are not made a blind spot
            // of hover.
            assert_ne!(t.selection_hover_fill_inactive, t.selection_fill_inactive);
            assert_ne!(
                t.tree_selection_hover_fill_inactive,
                t.tree_selection_fill_inactive
            );
        }
    }

    #[test]
    fn selected_hover_stays_distinct_from_the_other_pane_state() {
        // The distinction between active / inactive is kept during hover too (hover does not make
        // it unclear which one it is).
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_ne!(t.selection_hover_fill, t.selection_hover_fill_inactive);
            assert_ne!(
                t.tree_selection_hover_fill,
                t.tree_selection_hover_fill_inactive
            );
        }
    }

    #[test]
    fn selected_hover_deepens_away_from_the_background() {
        // The hover veil is black in light and white in dark. This pins down that both move in the
        // direction of "one step stronger than the selection" (darker in light, lighter in dark).
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        assert!(brightness(light.selection_hover_fill) < brightness(light.selection_fill));

        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        assert!(brightness(dark.selection_hover_fill) > brightness(dark.selection_fill));
    }

    #[test]
    fn selected_hover_composites_subtle_fill_over_the_selection() {
        // Pins down the actual value of the derivation: the color of one layer of
        // SubtleFillColorSecondary laid over the selection.
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        assert_eq!(
            light.selection_hover_fill,
            composite(SUBTLE_SECONDARY_LIGHT, 0xCCE9FF)
        );

        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        assert_eq!(
            dark.selection_hover_fill,
            composite(SUBTLE_SECONDARY_DARK, LIST_SELECTION_FILL_DARK)
        );
    }

    // ------------------------------------------------------------
    // High contrast (#905)
    // ------------------------------------------------------------

    /// A synthetic system color scheme close to high-contrast black. It does not depend on
    /// `GetSysColor` and looks only at the derivation rules.
    fn hc_black() -> SystemColors {
        SystemColors {
            window: to_colorref(0x000000),
            window_text: to_colorref(0xFFFFFF),
            highlight: to_colorref(0x1AEBFF),
            highlight_text: to_colorref(0x000000),
            gray_text: to_colorref(0x3FF23F),
            hotlight: to_colorref(0xFFFF00),
        }
    }

    #[test]
    fn high_contrast_uses_only_the_given_system_colors() {
        // If compositing (translucent overlay) is passed through even in one place, an
        // intermediate color not in the system color scheme is born and the contrast guarantee
        // breaks. This pins down that every token matches one of the inputs.
        let sys = hc_black();
        let t = ColorTokens::high_contrast(sys);
        let allowed = [
            sys.window,
            sys.window_text,
            sys.highlight,
            sys.highlight_text,
            sys.gray_text,
            sys.hotlight,
        ];
        let tokens: [(&str, COLORREF); 29] = [
            ("solid_background_base", t.solid_background_base),
            ("layer_fill_default", t.layer_fill_default),
            ("text_primary", t.text_primary),
            ("text_secondary", t.text_secondary),
            ("text_disabled", t.text_disabled),
            ("subtle_fill_secondary", t.subtle_fill_secondary),
            ("subtle_fill_tertiary", t.subtle_fill_tertiary),
            ("control_stroke_default", t.control_stroke_default),
            ("control_stroke_on_layer", t.control_stroke_on_layer),
            ("divider_stroke_default", t.divider_stroke_default),
            ("system_fill_critical", t.system_fill_critical),
            ("system_fill_success", t.system_fill_success),
            ("system_fill_caution", t.system_fill_caution),
            ("system_fill_attention", t.system_fill_attention),
            ("accent_fill_default", t.accent_fill_default),
            ("selection_fill", t.selection_fill),
            ("selection_text", t.selection_text),
            ("selection_hover_fill", t.selection_hover_fill),
            ("selection_fill_inactive", t.selection_fill_inactive),
            (
                "selection_hover_fill_inactive",
                t.selection_hover_fill_inactive,
            ),
            ("selection_stroke", t.selection_stroke),
            ("list_hover_fill", t.list_hover_fill),
            ("list_alternating_fill", t.list_alternating_fill),
            ("focus_stroke", t.focus_stroke),
            ("hover_stroke", t.hover_stroke),
            ("tree_selection_fill", t.tree_selection_fill),
            ("input_field_fill", t.input_field_fill),
            ("input_field_hover_fill", t.input_field_hover_fill),
            ("input_field_pressed_fill", t.input_field_pressed_fill),
        ];
        for (name, value) in tokens {
            assert!(
                allowed.contains(&value),
                "{name} has {:#08x}, which is not a system color (compositing is suspected)",
                value.0
            );
        }
    }

    #[test]
    fn high_contrast_keeps_every_foreground_readable_on_its_own_surface() {
        // The core of the acceptance condition. A surface and the text on that surface do not have
        // the same color.
        let t = ColorTokens::high_contrast(hc_black());
        assert_ne!(t.text_primary, t.layer_fill_default);
        assert_ne!(t.text_secondary, t.layer_fill_default);
        assert_ne!(t.text_primary, t.solid_background_base);
        // On the selection surface, draw with the text color for selection (reusing the
        // background's text color would be unreadable).
        assert_ne!(t.selection_text, t.selection_fill);
        assert_ne!(t.selection_text, t.text_primary);
        // A line can be told apart from the surface it sits on.
        assert_ne!(t.divider_stroke_default, t.layer_fill_default);
        assert_ne!(t.focus_stroke, t.layer_fill_default);
        assert_ne!(t.hover_stroke, t.layer_fill_default);
        assert_ne!(t.selection_stroke, t.selection_fill);
    }

    /// #1430: The actual values of the alternating row color's band. **They are also the colors
    /// that `config.toml.example` gives as examples of an override**, so when the derivation is
    /// changed, fix the comment there too (the same way of binding as the default colors of
    /// `[file_colors]`).
    ///
    /// They do not depend on the accent (the band is an achromatic thin film, a different system
    /// from the selection and hover, which use a pale tint of the accent).
    #[test]
    fn the_alternating_fill_stays_at_its_documented_values() {
        assert_eq!(
            ColorTokens::new(false, AccentColors::DEFAULT).list_alternating_fill,
            to_colorref(0xF0F0F0),
            "light: slightly darker than the background #F9F9F9"
        );
        assert_eq!(
            ColorTokens::new(true, AccentColors::DEFAULT).list_alternating_fill,
            to_colorref(0x353535),
            "dark: slightly lighter than the background #282828"
        );
        // The band does not move even if the accent is changed.
        let other = AccentColors {
            accent: 0xD13438,
            ..AccentColors::DEFAULT
        };
        for is_dark in [false, true] {
            assert_eq!(
                ColorTokens::new(is_dark, other).list_alternating_fill,
                ColorTokens::new(is_dark, AccentColors::DEFAULT).list_alternating_fill,
                "is_dark={is_dark}: the band follows the accent"
            );
        }
    }

    /// #1430: The band is weaker than hover.
    ///
    /// The band is "a background for following the row position", so if it is stronger than
    /// hover, which is a state indication, the state can no longer be read. The measured
    /// distance from the background (|ΔR|+|ΔG|+|ΔB|):
    ///
    /// | Accent | Light hover | Light band | Dark hover | Dark band |
    /// | --- | ---: | ---: | ---: | ---: |
    /// | Default `#0078D4` | 31 | 27 | 111 | 39 |
    /// | Red `#D13438` | 33 | 27 | 111 | 39 |
    /// | Gray `#808080` | 30 | 27 | 111 | 39 |
    ///
    /// The gray side was **18** at the time of #1430 and reversed with the band's 27 (a hole that
    /// existed from before #1430, where the normalization of `accent_wash` (V=100%) collapsed an
    /// achromatic color to white; resolved in #1937 by putting a floor on the hue,
    /// [`WASH_DARKEST_CHANNEL_CAP`], into the normalization). **However, the difference is only
    /// 3** — for an achromatic color the band `#F0F0F0` and the hover `#EFEFEF` differ by 1/255
    /// per channel, so even though the order is right, in practice they are the same value. If
    /// the hover on top of the band is to be readable too, the band must be weakened one step or
    /// the floor lowered (which in turn brings the selection closer to the inactive fill
    /// `#D9D9D9`). An accent with a hue is separated by hue, so this tightness is limited to
    /// achromatic colors.
    #[test]
    fn the_stripe_stays_weaker_than_the_hover_fill() {
        let measure = |accent_rgb: u32, is_dark: bool| {
            let accent = AccentColors {
                accent: accent_rgb,
                ..AccentColors::DEFAULT
            };
            let t = ColorTokens::new(is_dark, accent);
            (
                channel_distance(t.list_hover_fill, t.layer_fill_default),
                channel_distance(t.list_alternating_fill, t.layer_fill_default),
            )
        };

        for (name, accent) in [
            ("default", 0x0078D4),
            ("red", 0xD13438),
            ("gray", 0x808080),
            ("white", 0xFFFFFF),
        ] {
            for is_dark in [false, true] {
                let (hover, stripe) = measure(accent, is_dark);
                assert!(
                    stripe < hover,
                    "{name} / is_dark={is_dark}: band {stripe} is stronger than hover {hover}"
                );
            }
        }

        // For an achromatic accent in light the difference is only 3. It is pinned down by value
        // so that the tightness becomes visible when the floor (#1937) or the band's derivation
        // is moved.
        assert_eq!(measure(0x808080, false), (30, 27), "gray accent / light");
        assert_eq!(measure(0xFFFFFF, false), (30, 27), "white accent / light");
        // The dark hover is a fixed value that does not depend on the accent, so it never reverses
        // with any accent.
        assert_eq!(measure(0x808080, true), (111, 39), "gray accent / dark");
    }

    /// How the spelling is accepted by the entry point that receives colors from the settings
    /// (shared by `[file_colors]` of #865 and the alternating row color of #1430). **The premise
    /// is that an unreadable value returns `None` and the caller drops only that key**; if this
    /// becomes lax, a wrong color replaces the default.
    #[test]
    fn hex_parsing_accepts_both_spellings_and_rejects_garbage() {
        assert_eq!(parse_hex_rgb("#A1B2C3"), Some(0xA1B2C3));
        assert_eq!(parse_hex_rgb("a1b2c3"), Some(0xA1B2C3));
        assert_eq!(parse_hex_rgb("  #A1B2C3 "), Some(0xA1B2C3));
        assert_eq!(parse_hex_rgb("#ABC"), None);
        assert_eq!(parse_hex_rgb("#A1B2C3D4"), None);
        assert_eq!(parse_hex_rgb("#GGHHII"), None);
        assert_eq!(parse_hex_rgb(""), None);
        // COLORREF is 0x00BBGGRR. Mixing up R and B swaps red and blue.
        assert_eq!(to_colorref(0xFF0000), COLORREF(0x0000_00FF));
        assert_eq!(to_colorref(0x0000FF), COLORREF(0x00FF_0000));
    }

    #[test]
    fn high_contrast_flattens_the_hover_backplate_into_the_ground() {
        // Hover is shown by a border, so the surface is collapsed into the background (even if a
        // drawing site that paints it remains, it falls to the side where "no decoration
        // appears").
        let t = ColorTokens::high_contrast(hc_black());
        assert_eq!(t.list_hover_fill, t.layer_fill_default);
        // The alternating row color (#1430) is treated the same. `Theme::alternating_row_fill`
        // returns `None`, so it is not drawn in the first place, but even if a route that paints
        // it remains, it falls to the side where "nothing shows" with the same color as the
        // background.
        assert_eq!(t.list_alternating_fill, t.layer_fill_default);
        assert_eq!(t.subtle_fill_secondary, t.solid_background_base);
        assert_eq!(t.subtle_fill_tertiary, t.solid_background_base);
    }

    #[test]
    fn high_contrast_collapses_the_system_fill_family() {
        // Painting the 4 colors differently does not hold in high contrast (there are no
        // intermediate colors). This pins down that trying to separate them by color does not
        // separate them, forcing the user side to distinguish by shape (glyph) (#1108).
        let sys = hc_black();
        let t = ColorTokens::high_contrast(sys);
        assert_eq!(t.system_fill_critical, sys.hotlight);
        assert_eq!(t.system_fill_success, sys.hotlight);
        assert_eq!(t.system_fill_caution, sys.hotlight);
        assert_eq!(t.system_fill_attention, sys.hotlight);
    }

    #[test]
    fn high_contrast_flag_separates_the_two_palettes() {
        assert!(ColorTokens::high_contrast(hc_black()).high_contrast);
        for is_dark in [false, true] {
            assert!(!ColorTokens::new(is_dark, AccentColors::DEFAULT).high_contrast);
        }
    }

    #[test]
    fn non_high_contrast_selection_does_not_recolor_text() {
        // Pins down that the look of light/dark has not changed with the addition of
        // `selection_text`.
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_eq!(t.selection_text, t.text_primary);
        }
    }

    #[test]
    fn tree_selection_stays_close_to_the_layer_it_sits_on() {
        // The tree selection is a "restrained gray surface", not an accent fill. This pins down
        // that it is only slightly lifted from the layer background and has nothing to do with the
        // accent.
        for is_dark in [false, true] {
            let t = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            assert_ne!(t.tree_selection_fill, t.accent_fill_default);
            assert_ne!(t.tree_selection_fill, t.layer_fill_default);
            assert_ne!(t.tree_selection_fill, t.tree_selection_fill_inactive);
        }
    }
}
