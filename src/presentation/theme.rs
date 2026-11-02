pub mod color_tokens;
pub mod typography;

pub use color_tokens::{AccentColors, ColorTokens, SystemColors};
pub use typography::TextStyle;

use crate::infrastructure::registry::RegKey;
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Gdi::CreateFontIndirectW;
use windows::Win32::System::Registry::HKEY_CURRENT_USER;
use windows::Win32::UI::WindowsAndMessaging::{
    NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SystemParametersInfoW,
};
use windows::core::{PCWSTR, w};

/// Color set for drawing the tab bar
#[derive(Debug, Clone, Copy)]
pub struct TabColors {
    /// Background color of the selected tab
    pub tab_selected_bg: COLORREF,
    /// Background color of an unselected tab
    pub tab_normal_bg: COLORREF,
    /// Background color of the hovered tab
    pub tab_hover_bg: COLORREF,
    /// Tab text color
    pub tab_text_color: COLORREF,
    /// Normal color of the close button
    pub tab_close_normal_color: COLORREF,
    /// Hover color of the close button
    pub tab_close_hover_color: COLORREF,
    /// Color of the divider line along the bottom edge of an unselected tab
    pub tab_separator_color: COLORREF,
    /// Text color of the selected tab. In high contrast the background of the selected tab is
    /// `COLOR_HIGHLIGHT`, so its text color differs from that of a normal tab. In light/dark it has
    /// the same value as [`tab_text_color`](Self::tab_text_color).
    pub tab_selected_text_color: COLORREF,
    /// Color of the 1px border that shows hover in high contrast (#905).
    pub hover_stroke: COLORREF,
    /// Color of the loading spinner (progress ring) (#679).
    pub tab_spinner_color: COLORREF,
    /// Color of the horizontal-scroll chevron that can no longer advance (#1257). Shows visually
    /// that pressing it does nothing.
    pub tab_disabled_text_color: COLORREF,
    /// Whether this is the high-contrast color scheme (drops the rounded corners and the hover
    /// fill, #905).
    pub high_contrast: bool,
    /// Effective colors used for the band of the tab color coding (#1437). The order is the same
    /// as [`TagColor::ALL`](crate::domain::tag::TagColor::ALL). In high contrast all of them are
    /// `None` (the same decision as the badges and the tag color band; see the `tag_badges`
    /// module documentation).
    pub tab_accent: [Option<COLORREF>; crate::domain::tag::TagColor::ALL.len()],
}

impl Default for TabColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

impl TabColors {
    /// Effective color when `color` is drawn as a band in the tab color coding (#1437). `None` in
    /// high contrast.
    pub fn accent_for(&self, color: crate::domain::tag::TagColor) -> Option<COLORREF> {
        let index = crate::domain::tag::TagColor::ALL
            .iter()
            .position(|c| *c == color)?;
        self.tab_accent[index]
    }

    /// Derives the tab colors from the color tokens.
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        let tab_accent = {
            // The length is taken from `TagColor::ALL`. Hard-coding it would overflow the index
            // when a color is added and crash at startup.
            let mut accents = [None; crate::domain::tag::TagColor::ALL.len()];
            for (i, color) in crate::domain::tag::TagColor::ALL.iter().enumerate() {
                accents[i] =
                    crate::presentation::itemviews::tag_badges::palette_colorref(*color, tokens);
            }
            accents
        };
        Self {
            // In high contrast the background and the layer have the same color, so the selected
            // tab is painted with the selection surface (`COLOR_HIGHLIGHT`) to tell it from a
            // normal tab. Light/dark use the layer color as before.
            tab_selected_bg: if tokens.high_contrast {
                tokens.selection_fill
            } else {
                tokens.layer_fill_default
            },
            tab_normal_bg: tokens.solid_background_base,
            tab_hover_bg: tokens.subtle_fill_secondary,
            tab_text_color: tokens.text_primary,
            tab_close_normal_color: tokens.text_secondary,
            tab_close_hover_color: tokens.system_fill_critical,
            tab_separator_color: tokens.divider_stroke_default,
            tab_selected_text_color: if tokens.high_contrast {
                tokens.selection_text
            } else {
                tokens.text_primary
            },
            hover_stroke: tokens.hover_stroke,
            // The progress ring uses the accent color, following the Win11 ProgressRing. In high
            // contrast the accent is not used; it falls to the text color, which is always
            // readable on the background (the same treatment as #905).
            tab_spinner_color: if tokens.high_contrast {
                tokens.text_primary
            } else {
                tokens.accent_fill_default
            },
            tab_disabled_text_color: tokens.text_disabled,
            high_contrast: tokens.high_contrast,
            tab_accent,
        }
    }
}

/// Color set for drawing the command bar (#677).
///
/// Following WinUI's `AppBarButton`, it is one with the background (no border, no fill) at
/// normal times, and lays a subtle backplate only on hover / pressed. In the light theme
/// `SubtleFillColorTertiary` (pressed) is **lighter** than `SubtleFillColorSecondary` (hover);
/// this is as WinUI specifies, and the feel of a press is expressed by "pulling one step back
/// from hover".
#[derive(Debug, Clone, Copy)]
pub struct CommandBarColors {
    /// Background of the bar. Lays the same color as the parent window's `WM_PAINT` so that it
    /// blends in as a band.
    pub bar_bg: COLORREF,
    /// Backplate of a hovered button.
    pub button_hover_bg: COLORREF,
    /// Backplate of a pressed button.
    pub button_pressed_bg: COLORREF,
    /// Glyph color of an enabled button.
    pub icon: COLORREF,
    /// Glyph color of a disabled button.
    pub icon_disabled: COLORREF,
    /// Divider line between the button group and "…".
    pub separator: COLORREF,
    /// Border of the button with keyboard focus.
    pub focus_stroke: COLORREF,
    /// Color of the 1px border that shows hover / pressed in high contrast (#905).
    pub hover_stroke: COLORREF,
    /// Whether this is the high-contrast color scheme. When true, the rounded corners are dropped
    /// and hover / pressed are drawn with a border instead of a fill.
    pub high_contrast: bool,
}

impl Default for CommandBarColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

/// Color set for drawing the breadcrumb bar (#676).
#[derive(Debug, Clone, Copy)]
pub struct BreadcrumbColors {
    /// Background color of the band
    pub bg: COLORREF,
    /// Label color of a segment
    pub text_color: COLORREF,
    /// Backplate color of the hovered segment
    pub hover_bg: COLORREF,
    /// Backplate color of the pressed segment
    pub pressed_bg: COLORREF,
    /// Color of the chevron between segments (one step weaker than the label)
    pub chevron_color: COLORREF,
    /// Color of the 1px border that shows hover / pressed in high contrast (#905).
    pub hover_stroke: COLORREF,
    /// Whether this is the high-contrast color scheme. When true, the rounded corners are dropped
    /// and hover / pressed are drawn with a border instead of a fill.
    pub high_contrast: bool,
    /// Opaque background of the input field's island (#2609). The same `input_field_fill` as the
    /// COMBOBOX while editing and the DriveBar's island.
    pub field_bg: COLORREF,
    /// Background of the island when the whole band is hovered. In high contrast the surface does
    /// not change and has the same value as [`field_bg`](Self::field_bg).
    pub field_hover_bg: COLORREF,
    /// 1px border of the input field's island.
    pub field_border: COLORREF,
}

impl Default for BreadcrumbColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

/// Color set for drawing the DriveBar (#832).
///
/// Because it is drawn as an "opaque island" on the Mica band, the field is painted with an
/// input-field surface (`input_field_fill`, shared with the address bar's island and the
/// COMBOBOX while editing, #2609) that can be told apart from the band (`solid_background_base`),
/// and is outlined with a 1px border of `control_stroke`. The text is the combo's selected value,
/// so it is the primary text; the chevron is a secondary color one step weaker.
#[derive(Debug, Clone, Copy)]
pub struct DriveBarColors {
    /// Background of the band (the area around the island). Used only without Mica. With Mica it
    /// is not painted so that the glass remains, so the area outside the island is transparent.
    pub band_bg: COLORREF,
    /// Opaque background of the island (the field).
    pub field_bg: COLORREF,
    /// Background of the island on hover.
    pub field_hover_bg: COLORREF,
    /// 1px border of the island.
    pub field_border: COLORREF,
    /// Text color of the drive name.
    pub text_color: COLORREF,
    /// Color of the dropdown chevron (one step weaker than the text).
    pub chevron_color: COLORREF,
    /// Border color on keyboard focus.
    pub focus_stroke: COLORREF,
    /// Color of the 1px border that shows hover in high contrast (#905).
    pub hover_stroke: COLORREF,
    /// Whether this is the high-contrast color scheme. When true, the rounded corners are dropped
    /// and hover is drawn with a border instead of a fill.
    pub high_contrast: bool,
}

impl Default for DriveBarColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

impl DriveBarColors {
    /// Derives the DriveBar colors from the color tokens.
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            band_bg: tokens.solid_background_base,
            // The same surface as the address bar's island and the COMBOBOX while editing (#2609).
            field_bg: tokens.input_field_fill,
            // Hover on the island is the same subtle expression as the command bar's hover,
            // composited onto the island's surface (a value already composited onto the
            // background would be darker than the island in dark, #2609).
            field_hover_bg: tokens.input_field_hover_fill,
            field_border: tokens.control_stroke_default,
            text_color: tokens.text_primary,
            chevron_color: tokens.text_secondary,
            focus_stroke: tokens.focus_stroke,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
        }
    }
}

impl CommandBarColors {
    /// Derives the command bar colors from the color tokens.
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            bar_bg: tokens.solid_background_base,
            button_hover_bg: tokens.subtle_fill_secondary,
            button_pressed_bg: tokens.subtle_fill_tertiary,
            icon: tokens.text_primary,
            icon_disabled: tokens.text_disabled,
            separator: tokens.divider_stroke_default,
            focus_stroke: tokens.focus_stroke,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
        }
    }
}

impl BreadcrumbColors {
    /// Derives the breadcrumb colors from the color tokens.
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            // The band swaps places with the address bar (COMBOBOX), so it sits on the same surface
            // color
            bg: tokens.solid_background_base,
            text_color: tokens.text_primary,
            // The segment backplate sits on the island (#2609), so use the value composited onto
            // the island's surface.
            hover_bg: tokens.input_field_hover_fill,
            pressed_bg: tokens.input_field_pressed_fill,
            chevron_color: tokens.text_secondary,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
            field_bg: tokens.input_field_fill,
            // HC does not repaint the surface but shows it with a border (no intermediate surface
            // color can be made).
            field_hover_bg: if tokens.high_contrast {
                tokens.input_field_fill
            } else {
                crate::presentation::motion::lerp_color(
                    tokens.input_field_fill,
                    tokens.input_field_hover_fill,
                    0.5,
                )
            },
            field_border: tokens.control_stroke_default,
        }
    }
}

/// Color set for drawing the cards of the home screen (#681).
///
/// A card is a **surface floating above the page's background**, so its surface color uses
/// `CardBackgroundFillColor*` (`ColorTokens::card_fill_*`) rather than the content layer. The
/// page's own background is `layer_fill_default`, the same as the list body, so that as the
/// contents of the pane it looks continuous with the list view.
#[derive(Debug, Clone, Copy)]
pub struct HomeColors {
    /// Background of the page.
    pub page_bg: COLORREF,
    /// Surface of a card.
    pub card_bg: COLORREF,
    /// Surface of a card on hover.
    pub card_hover_bg: COLORREF,
    /// 1px border of a card.
    pub card_border: COLORREF,
    /// Text color of card headings and section headings.
    pub text_color: COLORREF,
    /// Text color of the subtitle (the capacity text and the file location).
    pub subtext_color: COLORREF,
    /// Groove of the capacity bar (the unused area).
    pub bar_track: COLORREF,
    /// Used area of the capacity bar.
    pub bar_fill: COLORREF,
    /// Used area of a drive with little free space (the same "almost full" warning color as
    /// Explorer).
    pub bar_fill_low: COLORREF,
    /// Border color on keyboard focus.
    pub focus_stroke: COLORREF,
    /// Color of the 1px border that shows hover in high contrast (#905).
    pub hover_stroke: COLORREF,
    /// Whether this is the high-contrast color scheme. When true, the rounded corners are dropped
    /// and hover is drawn with a border instead of a fill.
    pub high_contrast: bool,
}

impl Default for HomeColors {
    fn default() -> Self {
        Self::from_tokens(&ColorTokens::default())
    }
}

impl HomeColors {
    /// Derives the home screen colors from the color tokens.
    pub fn from_tokens(tokens: &ColorTokens) -> Self {
        Self {
            page_bg: tokens.layer_fill_default,
            card_bg: tokens.card_fill_default,
            card_hover_bg: tokens.card_fill_secondary,
            card_border: tokens.control_stroke_on_layer,
            text_color: tokens.text_primary,
            subtext_color: tokens.text_secondary,
            // The groove needs to look one step sunken below the card's surface. The same token as
            // the subtle expression on a card would be too close to the card's surface, so use a
            // surface as dark as the border.
            bar_track: tokens.subtle_fill_tertiary,
            bar_fill: tokens.accent_fill_default,
            bar_fill_low: tokens.system_fill_critical,
            focus_stroke: tokens.focus_stroke,
            hover_stroke: tokens.hover_stroke,
            high_contrast: tokens.high_contrast,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    System,
    Light,
    Dark,
}

impl From<&str> for ThemeMode {
    fn from(s: &str) -> Self {
        match s.to_lowercase().as_str() {
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            _ => ThemeMode::System,
        }
    }
}

pub struct Theme {
    pub mode: ThemeMode,
    pub font_family: Option<String>,
    pub font_size: Option<i32>,
    pub dpi: u32,
    /// The color tokens assembled from the current mode and the system accent.
    /// A change in the system settings (dark/light, accent) is reflected by
    /// [`refresh_colors`](Self::refresh_colors), which receives `WM_SETTINGCHANGE
    /// "ImmersiveColorSet"`.
    colors: ColorTokens,
    /// Whether high contrast is on (#905). Re-read by [`refresh_colors`](Self::refresh_colors).
    ///
    /// It is held rather than querying `SPI_GETHIGHCONTRAST` every time because
    /// [`get_current_mode`](Self::get_current_mode) is called for each control.
    high_contrast: bool,
    /// Whether the user allows a translucent backdrop with `[theme] backdrop` (#1421).
    /// A **manual** switch independent of the automatic checks (high contrast, whether the OS
    /// supports it); the conclusion that combines the two is held by
    /// [`backdrop_requested`](Self::backdrop_requested).
    backdrop_allowed: bool,
    /// Whether the user allows in-app animations with `[theme] animations` (#1421).
    /// Whether they actually run also depends on the system settings and high contrast, so it is
    /// decided by combining this with the copy on the [`motion`](crate::presentation::motion)
    /// side.
    animations_allowed: bool,
    /// Whether the user asks for alternating row colors with `[theme] alternating_rows` (#1430).
    /// The combination with high contrast is held by
    /// [`alternating_row_fill`](Self::alternating_row_fill).
    alternating_rows: bool,
    /// The parsed colors of `[theme] alternating_row_light` / `_dark` (#1430). A spelling that
    /// cannot be read is **dropped at construction** and becomes `None` — parsing again on every
    /// paint would put string processing on a path that runs for each visible row.
    alternating_light: Option<COLORREF>,
    alternating_dark: Option<COLORREF>,
}

impl Theme {
    pub fn new(config: &Option<crate::domain::config::ThemeConfig>) -> Self {
        // `None` (no `[theme]` section at all) means the same as the default `ThemeConfig`.
        // An empty `mode` falls to `System` and an empty `backdrop` / `animations` falls to
        // `"auto"`, so no branch is needed.
        let config = config.clone().unwrap_or_default();
        let (backdrop_allowed, animations_allowed) =
            (config.backdrop_allowed(), config.animations_allowed());
        // The override of the alternating row colors (#1430) is parsed only once, here. A spelling
        // that cannot be read drops only that key and falls to the derived color (the same
        // convention as `[file_colors]`).
        let parse = |text: &Option<String>| {
            text.as_deref()
                .and_then(color_tokens::parse_hex_rgb)
                .map(color_tokens::to_colorref)
        };
        let (alternating_light, alternating_dark) = (
            parse(&config.alternating_row_light),
            parse(&config.alternating_row_dark),
        );
        let mut theme = Self {
            mode: ThemeMode::from(config.mode.as_str()),
            font_family: config.font_family,
            font_size: config.font_size,
            dpi: 96, // Default DPI
            colors: ColorTokens::default(),
            high_contrast: false,
            backdrop_allowed,
            animations_allowed,
            alternating_rows: config.alternating_rows,
            alternating_light,
            alternating_dark,
        };
        theme.refresh_colors();
        theme
    }

    /// Reassembles the color tokens from the current mode and the system accent.
    ///
    /// When high contrast is on, the system colors are adopted regardless of the configured mode
    /// (light/dark), so that the colors the user chose for accessibility are not overridden by
    /// the app's preference.
    pub fn refresh_colors(&mut self) {
        self.high_contrast = is_high_contrast();
        if self.high_contrast {
            self.colors = ColorTokens::high_contrast(SystemColors::query());
            return;
        }
        let is_dark = self.get_current_mode() == ThemeMode::Dark;
        self.colors = ColorTokens::new(is_dark, color_tokens::system_accent());
    }

    /// Whether high contrast is on (as of the last [`refresh_colors`](Self::refresh_colors)).
    pub fn is_high_contrast(&self) -> bool {
        self.high_contrast
    }

    /// Whether a translucent system backdrop **may be requested** (#1421).
    ///
    /// The combination of the manual setting (`[theme] backdrop`) and high contrast; the main
    /// window's Mica ([`apply_window_frame_attributes`](Self::apply_window_frame_attributes)) and
    /// the pop-up menu's Acrylic
    /// ([`MenuPopupStyle`](crate::presentation::components::popup_menu::MenuPopupStyle))
    /// look at **this one decision**. Even when true, the OS does not necessarily accept it (on an
    /// unsupported OS, setting the attribute itself fails), so it means "may be requested", not
    /// "is in effect".
    pub fn backdrop_requested(&self) -> bool {
        self.backdrop_allowed && !self.high_contrast
    }

    /// Whether the user allows in-app animations (#1421, `[theme] animations`).
    ///
    /// Whether they actually run also depends on the system settings. The conclusion that
    /// combines them is held by
    /// [`motion::animations_enabled`](crate::presentation::motion::animations_enabled); this is
    /// the value handed to that copy (`LayoutController::apply_theme_all` publishes it).
    pub fn animations_allowed(&self) -> bool {
        self.animations_allowed
    }

    /// Color of the band laid on every other row in the Details (List) view (#1430). `None` means
    /// **no band is drawn**.
    ///
    /// # Why `Theme` carries the value
    ///
    /// [`ItemListView::new`], which creates the view, and `ItemListView::apply_theme`, which
    /// re-applies the theme, **both receive a `&Theme`**. Putting it here automatically covers
    /// all of view creation, theme re-application and a settings change
    /// (`AppMessage::SettingsChanged` rebuilds `Theme::new`). If the value were handed out by
    /// another route, only the newly created tabs would be left without the setting taking effect
    /// (the same hole that `PaneManager::apply_inactive_dim` of #1429 notes with "a newly created
    /// view starts at 0"; that one needs a separate entry point to hand the value out again).
    ///
    /// **Always `None` in high contrast.** Adding a pale band to a color scheme built from two
    /// values, "visible / invisible", does not add a cue for following the row and only lowers the
    /// contrast (the same decision as #905 / #865 / #1429; `docs/dev/specs/ui/theme.md` §2.5.1).
    ///
    /// [`ItemListView::new`]: crate::presentation::itemviews::item_list_view::ItemListView::new
    pub fn alternating_row_fill(&self) -> Option<COLORREF> {
        if !self.alternating_rows || self.high_contrast {
            return None;
        }
        let overridden = if self.get_current_mode() == ThemeMode::Dark {
            self.alternating_dark
        } else {
            self.alternating_light
        };
        Some(overridden.unwrap_or(self.colors.list_alternating_fill))
    }

    /// The current color tokens. Every drawing color in the app is derived from here.
    pub fn colors(&self) -> &ColorTokens {
        &self.colors
    }

    /// Computes a scaled value
    pub fn scale(&self, value: i32) -> i32 {
        (value * self.dpi as i32) / 96
    }

    /// The current DPI (used for the inverse of `scale` and the like).
    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    /// Creates the body (Body) font. For the main UI (list, tree, address bar, etc.).
    pub fn create_font(
        &self,
    ) -> Result<windows::Win32::Graphics::Gdi::HFONT, windows::core::Error> {
        let font = self.create_text_font(TextStyle::Body);
        if font.is_invalid() {
            Err(windows::core::Error::from_thread())
        } else {
            Ok(font)
        }
    }

    /// Creates a font that follows the type ramp's `style`.
    /// If the user settings `font_family` / `font_size` are specified, they are respected.
    ///
    /// The caller is responsible for releasing a font that is no longer needed with
    /// `DeleteObject`.
    pub fn create_text_font(&self, style: TextStyle) -> windows::Win32::Graphics::Gdi::HFONT {
        typography::create_font(style, self.dpi, self.font_family.as_deref(), self.font_size)
    }

    /// Creates the system menu font (for the AddressBar, Toolbar, etc.)
    pub fn create_system_menu_font(
        &self,
    ) -> Result<windows::Win32::Graphics::Gdi::HFONT, windows::core::Error> {
        create_menu_font(self.dpi)
    }

    /// Returns the tab colors for the current theme mode
    pub fn tab_colors(&self) -> TabColors {
        TabColors::from_tokens(&self.colors)
    }

    /// Returns the command bar colors for the current theme mode (#677).
    pub fn command_bar_colors(&self) -> CommandBarColors {
        CommandBarColors::from_tokens(&self.colors)
    }

    pub fn breadcrumb_colors(&self) -> BreadcrumbColors {
        BreadcrumbColors::from_tokens(&self.colors)
    }

    /// Returns the DriveBar colors for the current theme mode (#832).
    pub fn drive_bar_colors(&self) -> DriveBarColors {
        DriveBarColors::from_tokens(&self.colors)
    }

    /// Returns the home screen (#681) colors for the current theme mode.
    pub fn home_colors(&self) -> HomeColors {
        HomeColors::from_tokens(&self.colors)
    }

    pub fn apply_dark_mode_to_window(&self, hwnd: HWND) {
        let mode = self.get_current_mode();
        let is_dark = mode == ThemeMode::Dark;
        crate::presentation::dark_mode::allow_dark_mode_for_window(hwnd, is_dark);
        if is_dark {
            unsafe {
                let _ = windows::Win32::UI::Controls::SetWindowTheme(
                    hwnd,
                    w!("DarkMode_ItemsView"),
                    PCWSTR::null(),
                );
            }
        } else {
            unsafe {
                let _ = windows::Win32::UI::Controls::SetWindowTheme(
                    hwnd,
                    PCWSTR::null(),
                    PCWSTR::null(),
                );
            }
        }
    }

    /// Applies the DWM attributes to the main window's frame.
    ///
    /// - `DWMWA_USE_IMMERSIVE_DARK_MODE`: aligns the light/dark of the title bar with the theme.
    /// - `DWMWA_SYSTEMBACKDROP_TYPE` = `DWMSBT_MAINWINDOW`: makes the title bar / frame Mica.
    ///   It follows the wallpaper and the theme, and when inactive it sinks to a neutral color by
    ///   DWM's standard behavior.
    ///
    /// Mica is effective only on Windows 11 build 22621+. Before that, the attribute is unknown
    /// and `DwmSetWindowAttribute` merely returns a failure, so no explicit build check is placed
    /// and it falls back to the conventional opaque title bar as is.
    ///
    /// In the current layout, which does not put tabs on the title bar, normal Mica is used
    /// instead of Mica Alt (`DWMSBT_TABBEDWINDOW`).
    ///
    /// Note that Mica appears only in the frame area. To let it show through into the client
    /// area, extending the frame with `DwmExtendFrameIntoClientArea` (by `header_height`) and
    /// support on the drawing side, which does not paint that area with GDI, are needed (#822).
    /// The children of the header band (breadcrumb / command bar) moved to custom drawing in
    /// #676 / #677, so they can be redrawn with alpha onto the glass surface of the extended area
    /// (the background is alpha 0 = Mica, the text and icons are alpha 255).
    ///
    /// The return value is whether Mica (the system backdrop) was accepted (i.e. whether the OS
    /// supports band extension). The caller holds it and uses it for the parent WM_PAINT's band
    /// clear and for switching the child renderers' glass drawing. On an unsupported OS (the
    /// attribute is unknown and `DwmSetWindowAttribute` fails) it does not extend and falls back
    /// to the conventional opaque band.
    ///
    /// `extend` is whether to actually extend the band. While the Omnibar is in edit mode (#833)
    /// the COMBOBOX fades on the extended frame, so `false` is passed to fold the extension to 0
    /// and make the band temporarily opaque (whether Mica was accepted is still returned as is).
    ///
    /// With `[theme] backdrop = "off"` (#1421) it falls onto the same route as high contrast, and
    /// the return value is also `false` (= the band is drawn opaque as before). The decision is
    /// held by [`backdrop_requested`](Self::backdrop_requested).
    pub fn apply_window_frame_attributes(
        &self,
        hwnd: HWND,
        header_height: i32,
        extend: bool,
    ) -> bool {
        use windows::Win32::Graphics::Dwm::{
            DWMSBT_MAINWINDOW, DWMSBT_NONE, DWMWA_SYSTEMBACKDROP_TYPE,
            DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
        };
        use windows::Win32::UI::Controls::MARGINS;

        let is_dark = self.get_current_mode() == ThemeMode::Dark;
        let dark: u32 = if is_dark { 1 } else { 0 };
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const u32 as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );

            // Mica is not applied in high contrast (#905). A translucent background that lets the
            // wallpaper show through directly breaks the contrast the system colors try to
            // guarantee. The same goes when it is turned off in the settings (#1421); the band
            // extension is also folded to 0, falling to the same "opaque band" as an unsupported
            // OS.
            //
            // The point is to put `DWMSBT_NONE` **explicitly**. The attribute stays on the window,
            // so if the system switches to high contrast while running with Mica applied (or it is
            // turned off in the settings dialog), the previous `DWMSBT_MAINWINDOW` stays alive
            // unless it is set again. DWM itself also disables the backdrop in high contrast, but
            // we do not depend on that implicit behavior.
            if !self.backdrop_requested() {
                let backdrop = DWMSBT_NONE;
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_SYSTEMBACKDROP_TYPE,
                    &backdrop as *const _ as *const std::ffi::c_void,
                    std::mem::size_of_val(&backdrop) as u32,
                );
                let margins = MARGINS {
                    cxLeftWidth: 0,
                    cxRightWidth: 0,
                    cyTopHeight: 0,
                    cyBottomHeight: 0,
                };
                let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
                return false;
            }

            let backdrop = DWMSBT_MAINWINDOW;
            // Whether Mica was accepted is used as is as whether the band can be extended.
            // DWMWA_SYSTEMBACKDROP_TYPE is an attribute known only on Windows 11 22000+, and
            // returns E_INVALIDARG before that.
            let backdrop_ok = DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &backdrop as *const _ as *const std::ffi::c_void,
                std::mem::size_of_val(&backdrop) as u32,
            )
            .is_ok();

            // Extend the frame upward by the band height only when Mica is enabled and an extension
            // is requested. When disabled / editing (#833), return to an extension of 0 (= the
            // whole client area is drawn normally) and keep the conventional opaque band.
            let top = if backdrop_ok && extend {
                header_height.max(0)
            } else {
                0
            };
            let margins = MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: top,
                cyBottomHeight: 0,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            backdrop_ok
        }
    }

    /// Resets only the frame extension amount (#833). A light entry point that does not touch the
    /// dark / backdrop attributes and only switches `cyTopHeight` of `DwmExtendFrameIntoClientArea`
    /// between 0 and the band height. Used to effectively switch the band's Mica when entering and
    /// leaving the Omnibar edit mode (it avoids re-querying whether Mica was accepted and reduces
    /// a cause of flicker).
    pub fn set_header_frame_extension(&self, hwnd: HWND, top: i32) {
        use windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
        use windows::Win32::UI::Controls::MARGINS;
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: top.max(0),
            cyBottomHeight: 0,
        };
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        }
    }

    /// The effective theme mode. `System` is resolved from the registry.
    ///
    /// In high contrast it **returns `Light` regardless of the setting** (#905). With this one
    /// point, the title bar's dark attribute, `SetWindowTheme(DarkMode_*)` and the darkening of
    /// the address bar / status bar are all suppressed, and system controls are drawn with the
    /// OS's high-contrast theme. The actual colors are carried by the high-contrast tokens that
    /// [`colors`](Self::colors) returns, so even though this is `Light`, the custom-drawn
    /// surfaces do not turn white.
    pub fn get_current_mode(&self) -> ThemeMode {
        // The registry read needed to resolve `System` is not run at all when its result would
        // be discarded in high contrast.
        if self.high_contrast {
            return effective_mode(self.mode, true, false);
        }
        effective_mode(self.mode, false, is_system_dark_mode())
    }

    /// Whether the effective mode is dark.
    ///
    /// Used to decide whether to hand out `SetWindowTheme(DarkMode_*)`.
    /// [`get_current_mode`](Self::get_current_mode) returns `Light` in high contrast, so this too
    /// automatically becomes "no darkening in high contrast" (#905).
    pub fn is_dark(&self) -> bool {
        self.get_current_mode() == ThemeMode::Dark
    }
}

/// Creates the system menu font (`lfMenuFont`) to match `dpi`.
///
/// It is also used by the custom pop-up menu (#853), which has no `Theme`, so it is a free
/// function rather than a `Theme` method ([`Theme::create_system_menu_font`] delegates to it).
/// It refers only to the DPI and **does not pass** the user's font settings (`font_family` /
/// `font_size`) — the standard menu it replaces is drawn with `lfMenuFont`, so it aligns with
/// that.
///
/// The caller is responsible for releasing a font that is no longer needed with `DeleteObject`.
pub fn create_menu_font(
    dpi: u32,
) -> Result<windows::Win32::Graphics::Gdi::HFONT, windows::core::Error> {
    unsafe {
        let mut ncm = NONCLIENTMETRICSW {
            cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };

        SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some(&mut ncm as *mut _ as *mut std::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )?;

        // Use lfMenuFont
        let mut logfont = ncm.lfMenuFont;

        // SystemParametersInfo returns metrics for 96 DPI usually.
        // We need to rescale the height manually based on the theme's current DPI.
        logfont.lfHeight = (logfont.lfHeight * dpi as i32) / 96;

        // Cap the height to avoid overflow in small bars (around 11pt equivalent)
        let max_scaled_height = -((11 * dpi as i32) / 72);
        if logfont.lfHeight < max_scaled_height {
            logfont.lfHeight = max_scaled_height;
        }

        Ok(CreateFontIndirectW(&logfont))
    }
}

/// Decides the effective mode from the configured mode, high contrast and the system's dark
/// setting (#905).
///
/// A pure function cut out of `Theme`. The high-contrast state is an OS setting, so a test cannot
/// produce it, but the decision rule itself can be pinned down here.
fn effective_mode(mode: ThemeMode, high_contrast: bool, system_dark: bool) -> ThemeMode {
    if high_contrast {
        return ThemeMode::Light;
    }
    match mode {
        ThemeMode::System => {
            if system_dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            }
        }
        m => m,
    }
}

/// Determines whether the system is in dark mode
///
/// `AppsUseLightTheme` is "1 for light", so only 0 means dark. When it cannot be read — no value,
/// a wrong type, or the key cannot be opened — it falls to **treated as light** (`false`). This
/// default matches Windows' own default (value unset = light), and breaking it would make a
/// machine in its initial state suddenly dark.
pub fn is_system_dark_mode() -> bool {
    RegKey::open(
        HKEY_CURRENT_USER,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
    )
    .and_then(|k| k.read_dword("AppsUseLightTheme"))
    .is_some_and(|v| v == 0)
}

/// Determines whether high contrast is on (#905).
///
/// Looks only at `HCF_HIGHCONTRASTON` (= currently on), not `HCF_AVAILABLE` (= can be switched).
/// If the query fails it falls to **treated as off**. This is because wrongly falling to the
/// system colors on a machine without high contrast has a wider impact than staying Fluent on a
/// machine with high contrast.
pub fn is_high_contrast() -> bool {
    use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};

    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: `SPI_GETHIGHCONTRAST` writes into a `HIGHCONTRASTW` whose `cbSize` is filled in.
    //         The buffer is a value on this stack, and its size matches the struct itself.
    let ok = unsafe {
        SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some(&mut hc as *mut _ as *mut std::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    ok && hc.dwFlags.contains(HCF_HIGHCONTRASTON)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::ThemeConfig;
    use crate::domain::tag::TagColor;

    /// The tab color band (#1437) is `None` for every color in high contrast (the same decision
    /// as the badges and the tag color band).
    #[test]
    fn tab_accent_hidden_in_high_contrast() {
        let tokens = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let colors = TabColors::from_tokens(&tokens);
        for color in TagColor::ALL {
            assert_eq!(
                colors.accent_for(*color),
                None,
                "{color:?} returns a color in high contrast"
            );
        }
    }

    /// Hover / press on an input field moves from the island's surface toward "the near side of
    /// light and dark" (#2609). Light is darker than the surface and dark is lighter than the
    /// surface. Laying the `subtle_fill_*` already composited onto the background over the island
    /// makes a hole darker than the island in dark and reverses the direction (pointed out in the
    /// self-review). The DriveBar shares this value as well.
    #[test]
    fn hover_on_input_fields_moves_away_from_the_field_in_the_right_direction() {
        fn luma(c: COLORREF) -> u32 {
            let v = c.0;
            (v & 0xFF) + ((v >> 8) & 0xFF) + ((v >> 16) & 0xFF)
        }
        for is_dark in [false, true] {
            let tokens = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let crumb = BreadcrumbColors::from_tokens(&tokens);
            let drive = DriveBarColors::from_tokens(&tokens);
            let field = luma(tokens.input_field_fill);
            for (name, c) in [
                ("crumb.hover_bg", crumb.hover_bg),
                ("crumb.pressed_bg", crumb.pressed_bg),
                ("crumb.field_hover_bg", crumb.field_hover_bg),
                ("drive.field_hover_bg", drive.field_hover_bg),
            ] {
                let v = luma(c);
                if is_dark {
                    assert!(
                        v > field,
                        "dark {name} is darker than the island: {:#08x}",
                        c.0
                    );
                } else {
                    assert!(
                        v < field,
                        "light {name} is lighter than the island: {:#08x}",
                        c.0
                    );
                }
            }
        }
    }

    /// The three input fields of the header (the breadcrumb's island, the EDIT while editing, and
    /// the DriveBar) share the same surface (#2609). If only one is put back to a different token,
    /// the surface color disagrees when switching between breadcrumb ⇄ editing and in the
    /// alignment with the neighboring island.
    #[test]
    fn header_input_fields_share_one_fill() {
        for is_dark in [false, true] {
            let tokens = ColorTokens::new(is_dark, AccentColors::DEFAULT);
            let crumb = BreadcrumbColors::from_tokens(&tokens);
            let drive = DriveBarColors::from_tokens(&tokens);
            assert_eq!(crumb.field_bg, tokens.input_field_fill, "is_dark={is_dark}");
            assert_eq!(drive.field_bg, tokens.input_field_fill, "is_dark={is_dark}");
        }
        // The measured COMBOBOX surface (light #FFFFFF / dark #383838).
        let light = ColorTokens::new(false, AccentColors::DEFAULT);
        let dark = ColorTokens::new(true, AccentColors::DEFAULT);
        assert_eq!(light.input_field_fill, COLORREF(0x00FF_FFFF));
        assert_eq!(dark.input_field_fill, COLORREF(0x0038_3838));
    }

    /// The breadcrumb's input-field island (#2609) can be told apart from the band and the hover
    /// surface, and its border can be told apart from the surface.
    #[test]
    fn breadcrumb_colors_field_differs_from_band() {
        for is_dark in [false, true] {
            let c =
                BreadcrumbColors::from_tokens(&ColorTokens::new(is_dark, AccentColors::DEFAULT));
            assert_ne!(
                c.field_bg, c.bg,
                "is_dark={is_dark}: the island blends into the band"
            );
            assert_ne!(
                c.field_border, c.field_bg,
                "is_dark={is_dark}: the border sinks into the surface"
            );
            assert_ne!(
                c.field_hover_bg, c.field_bg,
                "is_dark={is_dark}: the surface does not change on hover"
            );
            assert_ne!(
                c.field_hover_bg, c.hover_bg,
                "is_dark={is_dark}: hover has the same value as the band's hover"
            );
        }
    }

    /// The high-contrast island is the system colors themselves (border = WindowText, surface =
    /// Window). `Theme::new` reads the real machine's HC, so the tokens are built directly.
    #[test]
    fn breadcrumb_colors_high_contrast_field_uses_system_colors() {
        let sys = SystemColors {
            window: COLORREF(0x00_10_20_30),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        };
        let c = BreadcrumbColors::from_tokens(&ColorTokens::high_contrast(sys));
        assert!(c.high_contrast);
        assert_eq!(c.field_border, sys.window_text);
        assert_eq!(c.field_bg, sys.window);
        assert_eq!(
            c.field_hover_bg, c.field_bg,
            "HC does not repaint the surface"
        );
    }

    /// The tab color band (#1437) has a different effective color in light and dark.
    #[test]
    fn tab_accent_differs_between_light_and_dark() {
        let light = TabColors::from_tokens(&ColorTokens::new(false, AccentColors::DEFAULT));
        let dark = TabColors::from_tokens(&ColorTokens::new(true, AccentColors::DEFAULT));
        for color in TagColor::ALL {
            let l = light.accent_for(*color).expect("a color appears in light");
            let d = dark.accent_for(*color).expect("a color appears in dark");
            assert_ne!(l.0, d.0, "{color:?} has the same color in light and dark");
        }
    }

    #[test]
    fn system_mode_resolves_from_the_os_setting() {
        assert_eq!(
            effective_mode(ThemeMode::System, false, true),
            ThemeMode::Dark
        );
        assert_eq!(
            effective_mode(ThemeMode::System, false, false),
            ThemeMode::Light
        );
    }

    #[test]
    fn explicit_modes_ignore_the_os_setting() {
        for system_dark in [false, true] {
            assert_eq!(
                effective_mode(ThemeMode::Dark, false, system_dark),
                ThemeMode::Dark
            );
            assert_eq!(
                effective_mode(ThemeMode::Light, false, system_dark),
                ThemeMode::Light
            );
        }
    }

    #[test]
    fn high_contrast_forces_light_regardless_of_setting_or_os() {
        // The effective mode falling to `Light` is itself the mechanism that suppresses, in one
        // stroke, the title bar's dark attribute, `SetWindowTheme(DarkMode_*)` and the darkening
        // of the address bar / status bar (#905). It does not break even if the setting is Dark
        // or the OS is dark.
        for mode in [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark] {
            for system_dark in [false, true] {
                assert_eq!(
                    effective_mode(mode, true, system_dark),
                    ThemeMode::Light,
                    "mode={mode:?} system_dark={system_dark} did not fall to light"
                );
            }
        }
    }

    /// In high contrast, [`Theme::is_dark`] returns false even when the setting is `Dark` (#905 /
    /// #1362).
    ///
    /// With this one point, every handing out of `SetWindowTheme(DarkMode_*)` stops. The
    /// preview's child controls (the body EDIT and the search input field) also decide the
    /// scrollbar's light/dark by this value, so if it flips to true, a dark thumb lands on top of
    /// the OS's high-contrast theme.
    #[test]
    fn high_contrast_never_reports_dark() {
        for is_dark in [false, true] {
            let hc = alternating_theme(ThemeConfig::default(), is_dark, true);
            assert!(
                !hc.is_dark(),
                "is_dark={is_dark}: darkening is not handed out in high contrast"
            );
            // Control: with the same setting but without high contrast, it returns as configured.
            let plain = alternating_theme(ThemeConfig::default(), is_dark, false);
            assert_eq!(
                plain.is_dark(),
                is_dark,
                "is_dark={is_dark}: as configured in normal times"
            );
        }
    }

    /// Builds a `Theme` that does not depend on the OS state, for the tests of #1430.
    ///
    /// `Theme::new` reads the system's high-contrast setting and dark mode with
    /// `refresh_colors()`. Since we want to measure the decision itself, the values just read are
    /// replaced here with fixed ones.
    fn alternating_theme(config: ThemeConfig, is_dark: bool, high_contrast: bool) -> Theme {
        let mut theme = Theme::new(&Some(config));
        theme.mode = if is_dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        theme.high_contrast = high_contrast;
        theme.colors = if high_contrast {
            ColorTokens::high_contrast(SystemColors {
                window: COLORREF(0x0000_0000),
                window_text: COLORREF(0x00FF_FFFF),
                highlight: COLORREF(0x00FF_FF00),
                highlight_text: COLORREF(0x0000_0000),
                gray_text: COLORREF(0x0080_8080),
                hotlight: COLORREF(0x0000_FFFF),
            })
        } else {
            ColorTokens::new(is_dark, AccentColors::DEFAULT)
        };
        theme
    }

    fn alternating_on() -> ThemeConfig {
        ThemeConfig {
            alternating_rows: true,
            ..Default::default()
        }
    }

    /// #1430: The default is off. Even a config with no `[theme]` section at all lays no band.
    #[test]
    fn alternating_rows_are_off_until_asked_for() {
        assert_eq!(Theme::new(&None).alternating_row_fill(), None);
        assert_eq!(
            alternating_theme(ThemeConfig::default(), false, false).alternating_row_fill(),
            None
        );
    }

    /// #1430: When on, the color is derived from the tokens. **Light is darker than the
    /// background and dark is lighter than the background.**
    ///
    /// The direction is measured too because, if the base were mistaken for the background
    /// (`base`) instead of the layer color, a color on the "slightly lighter" side would come out
    /// in light, and the band would vanish or point the opposite way.
    #[test]
    fn the_derived_stripe_moves_away_from_the_list_background() {
        for is_dark in [false, true] {
            let theme = alternating_theme(alternating_on(), is_dark, false);
            let fill = theme
                .alternating_row_fill()
                .expect("a color appears when on");
            assert_eq!(
                fill,
                theme.colors().list_alternating_fill,
                "is_dark={is_dark}: the derived color is not used"
            );

            let luminance = |c: COLORREF| {
                let (b, g, r) = ((c.0 >> 16) & 0xFF, (c.0 >> 8) & 0xFF, c.0 & 0xFF);
                r + g + b
            };
            let ground = luminance(theme.colors().layer_fill_default);
            let stripe = luminance(fill);
            assert_ne!(
                stripe, ground,
                "is_dark={is_dark}: same color as the background, so the band is invisible"
            );
            if is_dark {
                assert!(
                    stripe > ground,
                    "dark is slightly lighter than the background: {fill:?}"
                );
            } else {
                assert!(
                    stripe < ground,
                    "light is slightly darker than the background: {fill:?}"
                );
            }
        }
    }

    /// #1430: In high contrast no band is laid regardless of the setting (the same decision as
    /// #905 / #865 / #1429). The same goes even when an override color is written — colors the
    /// system does not expect are not mixed in.
    #[test]
    fn high_contrast_never_stripes_even_when_a_color_is_pinned() {
        let config = ThemeConfig {
            alternating_rows: true,
            alternating_row_light: Some("#123456".into()),
            alternating_row_dark: Some("#654321".into()),
            ..Default::default()
        };
        for is_dark in [false, true] {
            assert_eq!(
                alternating_theme(config.clone(), is_dark, true).alternating_row_fill(),
                None,
                "is_dark={is_dark}"
            );
        }
    }

    /// #1430: An override takes effect per theme, and the side not written stays the derived
    /// color.
    #[test]
    fn the_override_applies_to_the_theme_it_was_written_for() {
        let config = ThemeConfig {
            alternating_rows: true,
            alternating_row_light: Some("#123456".into()),
            ..Default::default()
        };
        let light = alternating_theme(config.clone(), false, false);
        assert_eq!(
            light.alternating_row_fill(),
            Some(color_tokens::to_colorref(0x123456))
        );
        let dark = alternating_theme(config, true, false);
        assert_eq!(
            dark.alternating_row_fill(),
            Some(dark.colors().list_alternating_fill),
            "the dark side is not written, so it stays the derived color"
        );
    }

    /// #1430: An unreadable spelling drops **only that key** and falls to the derived color.
    ///
    /// If the color were held as a type, one misspelling would fail the deserialization of the
    /// whole `AppConfig` and the settings would all revert to the defaults (the same reason as
    /// `[file_colors]`). The way it falls must be "the default band appears", not "no band
    /// appears".
    #[test]
    fn an_unreadable_color_falls_back_to_the_derived_stripe() {
        for spelling in ["", "#ABC", "#GGHHII", "123456789", "rebeccapurple"] {
            let theme = alternating_theme(
                ThemeConfig {
                    alternating_rows: true,
                    alternating_row_light: Some(spelling.into()),
                    ..Default::default()
                },
                false,
                false,
            );
            assert_eq!(
                theme.alternating_row_fill(),
                Some(theme.colors().list_alternating_fill),
                "{spelling:?} did not fall to the derived color"
            );
        }
    }

    /// #1430: Writing only a color does not switch it on (the switch is the single
    /// `alternating_rows`).
    #[test]
    fn pinning_a_color_does_not_switch_the_feature_on() {
        let theme = alternating_theme(
            ThemeConfig {
                alternating_row_light: Some("#123456".into()),
                alternating_row_dark: Some("#654321".into()),
                ..Default::default()
            },
            false,
            false,
        );
        assert_eq!(theme.alternating_row_fill(), None);
    }

    #[test]
    fn high_contrast_tab_colors_separate_the_selected_tab_from_the_rest() {
        // In high contrast the background and the content layer have the same color, so if the
        // selected tab cannot be told apart by its surface, it becomes unclear which tab is
        // selected (#905). The text color must also differ to match the surface.
        let sys = SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        };
        let hc = TabColors::from_tokens(&ColorTokens::high_contrast(sys));
        assert_ne!(hc.tab_selected_bg, hc.tab_normal_bg);
        assert_ne!(hc.tab_selected_text_color, hc.tab_selected_bg);
        assert!(hc.high_contrast);

        // In light/dark the selected tab's text color is the same as a normal tab's (the look does
        // not change).
        for is_dark in [false, true] {
            let t = TabColors::from_tokens(&ColorTokens::new(is_dark, AccentColors::DEFAULT));
            assert_eq!(t.tab_selected_text_color, t.tab_text_color);
            assert!(!t.high_contrast);
        }
    }

    /// Reads the drawing-effect settings (#1421) from `[theme]`. `None` (no section at all) is the
    /// same as the default `ThemeConfig`, and both are on the allowing side.
    #[test]
    fn theme_reads_the_effect_settings_from_the_config() {
        use crate::domain::config::ThemeConfig;

        let auto = Theme::new(&None);
        assert!(auto.backdrop_allowed);
        assert!(auto.animations_allowed());

        let off = Theme::new(&Some(ThemeConfig {
            backdrop: "off".to_string(),
            animations: "off".to_string(),
            ..Default::default()
        }));
        assert!(!off.backdrop_allowed);
        assert!(!off.animations_allowed());
    }

    /// Whether the backdrop may be requested is turned off by **both the manual setting and high
    /// contrast**.
    ///
    /// The real `apply_window_frame_attributes` and the pop-up menu's Acrylic both look at this
    /// one predicate (the decision is not split, so that fixing only one does not turn the other
    /// green).
    #[test]
    fn either_the_setting_or_high_contrast_forbids_the_backdrop() {
        let mut theme = Theme::new(&None);

        for (allowed, high_contrast, expected) in [
            (true, false, true),
            (true, true, false),
            (false, false, false),
            (false, true, false),
        ] {
            theme.backdrop_allowed = allowed;
            theme.high_contrast = high_contrast;
            assert_eq!(
                theme.backdrop_requested(),
                expected,
                "setting={allowed} high_contrast={high_contrast}"
            );
        }
    }
}
