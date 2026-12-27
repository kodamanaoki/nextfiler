# Theme / Dark Mode Detailed Specification

The specification of NextFiler's appearance themes (light / dark / follow the system), fonts, and the application of dark mode to Win32.

---

## 1. Data model

### 1.1 ThemeMode

The theme kind defined in `src/presentation/theme.rs`:

```rust
pub enum ThemeMode {
    System,  // Follows the OS light/dark setting (default)
    Light,
    Dark,
}
```

The strings `"light"` / `"dark"` / anything else → `System` are converted by `From<&str>`.

### 1.2 ThemeConfig (persisted)

Held in `AppConfig::theme: Option<ThemeConfig>` of `src/domain/config.rs`:

```rust
pub struct ThemeConfig {
    pub mode: String,                // "system" | "light" | "dark"
    pub font_family: Option<String>, // If None, the type ramp's default face
    pub font_size: Option<i32>,      // Specified in pt. If None, the type ramp's default px size
    pub backdrop: String,            // "auto" | "off" (#1421, §2.7)
    pub animations: String,          // "auto" | "off" (#1421, §5.5.5)
    pub alternating_rows: bool,      // Alternating row colors in the details view (#1430). Default false
    pub alternating_row_light: Option<String>, // Light override of the band color "#RRGGBB"
    pub alternating_row_dark: Option<String>,  // Dark override of the band color "#RRGGBB"
}
```

A TOML example:

```toml
[theme]
mode = "dark"
font_family = "Consolas"
font_size = 12
backdrop = "auto"
animations = "auto"
alternating_rows = false
# alternating_row_light = "#F0F0F0"   # If omitted, the color derived from the tokens
# alternating_row_dark = "#2A2A2A"
```

When `theme` is `None`, it works with the defaults (`mode="system"`, no font specified, drawing effects
`"auto"`). For `backdrop` / `animations`, **only `"off"` (case is ignored) disables**; the empty string,
`"auto"` and unknown spellings all fall back to automatic detection (the same convention by which an
unknown `mode` string falls back to `System`. The resolution is held only by the two functions
`ThemeConfig::backdrop_allowed` / `animations_allowed`).

`alternating_rows` (#1430) is whether to lay a band on every other row in the details (List) view. **The default is off**, and as a plain `bool`
it is always written out to `[theme]` (it is not an `Option<bool>` so that the type prevents the accident in which, when it is turned from on back to off, the key disappears
altogether and the old `true` survives). `alternating_row_light` / `alternating_row_dark`
override the band color with `"#RRGGBB"`, and `None` means the token `list_alternating_fill`. An unreadable value discards only that key
and falls back to the derived color. The color actually laid is decided by `Theme::alternating_row_fill` (§2), and
in high contrast it is never laid (§2.5.1 / §2.5.2). For the details of the keys, see
[settings 1.24](../operations/configuration.md#124-alternating-row-color-alternating_rows).

When `font_family` / `font_size` are unspecified, the Windows 11 type ramp defaults are used
(`presentation/theme/typography.rs`). The face depends on the purpose: `Segoe UI Variable Text` (body, list,
tree) / `Segoe UI Variable Small` (auxiliary information, status bar), and in environments where these are not installed
(Windows 10, etc.) it falls back to `Segoe UI`. The sizes are specified in px relative to 96 DPI:
body 14px / auxiliary 12px. Only when the user specifies `font_size` is it interpreted as **pt**
(the conversion formula differs between the px default and the pt specification).

### 1.3 Runtime Theme / ColorTokens

| Type | Role |
| --- | --- |
| `Theme` | The runtime theme information (`mode`, `font_family`, `font_size`, `dpi`) and the current `ColorTokens`. Built from `ThemeConfig` by `Theme::new()` |
| `ColorTokens` | **The single source of the drawing colors in the app** (`theme/color_tokens.rs`). Light/dark are made by pre-compositing the Fluent actual values onto an opaque base, and high contrast is made from `SystemColors` (§2.5) |
| `TabColors` / `CommandBarColors` / `BreadcrumbColors` / `DriveBarColors` / `HomeColors` | The color schemes of the individual components. All are thin derived views through `from_tokens(&ColorTokens)`. Only these 5 live together in `theme.rs`, and are taken from the accessors of `Theme` (`tab_colors()` / `home_colors()`, etc.). `HomeColors` is for the cards of the Home screen (#681); the surface is `card_fill_*`, and the page background is `layer_fill_default`, the same as the list body |
| `Palette` | The row and header colors of the list view (`itemviews/item_list_view.rs`). One type serves both the list and tree modes (it also has `tree_sel_*`). Because it is used only inside the view, both the type and `from_tokens` are private |
| `TipPalette` / `ToastColors` / `PreviewColors` | Likewise derived views of `from_tokens(&ColorTokens)`. The self-drawn popups and panes (InfoTip #896 / toast #1108 / preview #1109) have their color types on the side of each component rather than in `theme.rs`, and `apply_theme_all` distributes them to each `HWND` (§5.2) |
| `MenuIconStyle` | The glyph colors (`text_primary`, and `text_disabled` for disabled items, #3001) and canvas dimensions of the menu item icons (#678) (`components/menu_builder.rs`). **The only derivation whose `from_tokens` returns an `Option`**, and in high contrast it is `None` = no icon is attached (#1110, §2.5.5). Dedicated to the route that falls down to `TrackPopupMenu` (since #853) |
| `MenuPopupStyle` / `MenuColors` | The theme of the self-drawn popup menu (#853) (`components/popup_menu.rs`). The former is a `Copy` value carrying `ColorTokens` + DPI, and is passed to `MenuBuilder::with_style`. The latter holds the derivation rules for the background, border, hover and separator, and is **the only color type that chooses the foreground color by the state of the item (enabled/selected)** ([popup_menu.md](popup_menu.md)) |

---

## 2. Structure and responsibilities of the theme module

It gathers the color schemes, font generation and the application of dark mode. It is not a single file, but is split into `theme.rs` and
the `theme/` submodules.

| File | Contents |
| --- | --- |
| `theme.rs` | `ThemeMode` / `Theme` (runtime state and application to Win32), the 5 color views that live together in `theme.rs` (`TabColors` / `CommandBarColors` / `BreadcrumbColors` / `DriveBarColors` / `HomeColors`), and the system-state decisions (`is_system_dark_mode()` / `is_high_contrast()` / `effective_mode()`) |
| `theme/color_tokens.rs` | `ColorTokens` (the single source of the drawing colors), `AccentColors` / `SystemColors` / `system_accent()`, and the compositing helpers (#671) |
| `theme/typography.rs` | `TextStyle` (the Windows 11 type ramp) and `create_font()`. The face-installed check and the fallback are also here (#673) |

`AccentColors` / `ColorTokens` / `SystemColors` / `TextStyle` are re-exported by `theme.rs` with `pub use`,
so users can use them directly from `presentation::theme::`.

The methods of `Theme`:

| Method | Role |
| --- | --- |
| `Theme::new(config)` | Builds the runtime `Theme` from `ThemeConfig`. Calls `refresh_colors()` at the end |
| `scale(v)` | Scales a value relative to 96 DPI to the current DPI |
| `dpi()` | The current DPI (used for the inverse calculation of `scale`, etc.) |
| `create_font()` | Creates the `HFONT` of the body (`TextStyle::Body`). For the main UI (list, tree, address bar, etc.) |
| `create_text_font(style)` | Creates an `HFONT` following the type ramp's `TextStyle` |
| `create_system_menu_font()` | Rescales the system menu font (`NONCLIENTMETRICSW::lfMenuFont`) to the current DPI and creates it |
| `colors()` | The current `ColorTokens`. All drawing colors in the app are derived from here |
| `refresh_colors()` | Rereads the mode, accent and high contrast and rebuilds the tokens |
| `tab_colors()` / `command_bar_colors()` / `breadcrumb_colors()` / `drive_bar_colors()` / `home_colors()` | Derive the color scheme of each component from the tokens |
| `backdrop_requested()` | Whether a translucent system backdrop **may be requested** (#1421). `backdrop_allowed && !high_contrast`. The main window's Mica and the popup menu's Acrylic (`MenuPopupStyle::backdrop`) look at the same single decision. Even when true, it is not certain that the OS accepts it (§2.7) |
| `animations_allowed()` | Whether the user allows the in-app animations (`[theme] animations`, #1421). Whether they actually move also depends on the system setting, and the combined conclusion is held by `motion::animations_enabled` (§5.5.5) |
| `alternating_row_fill()` | The band color of the alternating rows of the details view (#1430). `None` means the band is not drawn (setting off, high contrast). Chooses the dark/light override color, and if there is none, `list_alternating_fill` |
| `is_dark()` | Whether the effective mode is dark. Because `get_current_mode()` returns `Light` during high contrast, it is not darkened in high contrast |
| `apply_dark_mode_to_window(hwnd)` | Applies dark mode to a control with `SetWindowTheme` |
| `apply_window_frame_attributes(hwnd, header_height, extend)` | The title bar's light/dark (`DWMWA_USE_IMMERSIVE_DARK_MODE`) and Mica (`DWMWA_SYSTEMBACKDROP_TYPE`) + the frame extension of the header band. The return value is whether Mica was accepted |
| `set_header_frame_extension(hwnd, top)` | A light entry point that switches only the frame extension amount between 0 and the band height (#833). It does not touch the DWM attributes, and does not requery whether Mica is accepted |
| `get_current_mode()` | The effective mode. `System` is resolved from the registry, and during high contrast it is always `Light` |
| `is_high_contrast()` | Whether it was high contrast as of the last `refresh_colors()` |

The three font generators all leave **the responsibility of releasing with `DeleteObject` to the caller**
(`apply_theme_all` destroys the old handle before swapping. §5.2).

`is_system_dark_mode()` reads
`AppsUseLightTheme` (0=dark, 1=light) of `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
to judge the OS dark mode state. The read goes through `infrastructure::registry::RegKey` (#1071), and when the key cannot be opened, the value is missing or the type is wrong, it falls to
**treating as light** (to match the Windows default = an unset value is light). In `System` mode,
this value is **read dynamically every time**.

The rule itself that decides the effective mode from the configured mode, high contrast and the OS dark setting
is placed in the pure function `effective_mode(mode, high_contrast, system_dark)` cut out of `Theme`.
High contrast is an OS setting and cannot be produced from a test, but the decision rule can be pinned with this function (#905).

---

## 2.5 High contrast (#905)

When `is_high_contrast()` (`HCF_HIGHCONTRASTON` of `SPI_GETHIGHCONTRAST`) is true, the app discards
the Fluent palette of its own and switches to the system colors. `HCF_AVAILABLE` (= switchable) is not used
for the decision. If the query fails, it falls to **treating as disabled**.

### 2.5.1 Palette

`ColorTokens::high_contrast(SystemColors)` builds the tokens from nothing but a copy of `GetSysColor`.
There is one rule: **do not pass through compositing (translucent overlay)**. Tints, veils and accent tints are
all tools that lower the contrast, so the routes are not used at all.

| Token group | Value in high contrast |
| --- | --- |
| Surfaces (`solid_background_base` / `layer_fill_default`) | `COLOR_WINDOW` |
| Text (`text_primary` / `text_secondary`) | `COLOR_WINDOWTEXT` (secondary text is not weakened either) |
| Disabled text (`text_disabled`) | `COLOR_GRAYTEXT` |
| Lines (`divider_stroke_default` / `control_stroke_*` / `focus_stroke`) | `COLOR_WINDOWTEXT` |
| Selection surfaces (the `selection_fill` family, `tree_selection_*`, `accent_fill_default`) | `COLOR_HIGHLIGHT` |
| Foreground on the selection surface (`selection_text` / `selection_stroke`) | `COLOR_HIGHLIGHTTEXT` (the border too is taken not from the surface it sits on but from the text color of that surface) |
| Hover border (`hover_stroke`) | `COLOR_HOTLIGHT` |
| Hover surface (`list_hover_fill` / `subtle_fill_*`) | The same color as the background (= painting it shows nothing) |
| Alternating row color band (`list_alternating_fill`, #1430) | The same color as the background. To begin with, `Theme::alternating_row_fill` returns `None` and does not draw it, but even if a route that paints it remains, it falls to the side of "showing nothing" |
| The 4 colors that indicate state (`system_fill_critical` / `success` / `caution` / `attention`) | All 4 are `COLOR_HOTLIGHT` (= they cannot be told apart by color) |
| Surfaces of the input field island (`input_field_fill` / `input_field_hover_fill` / `input_field_pressed_fill`, #2609) | All 3 are `COLOR_WINDOW` (the color in which the COMBOBOX during editing is drawn in high contrast. Hover / pressed are shown by the border, not the surface, so the surface stays the background) |
| Surfaces of the Home screen cards (`card_fill_default` / `card_fill_secondary`, #681) | `COLOR_WINDOW` (not shown by the shade of the surface, but only by the border of `control_stroke_default`) |
| Emphasis of the search match range (`search_match_fill`, #1469) | Not painted. An underline in the current text color is drawn under the match range (distinguished by shape, not color) |
| Match position marker (`search_marker_fill`, #2294) | `COLOR_WINDOWTEXT`. Painted even in high contrast (the drawing side paints the band's background with the background color before drawing, so it is made a text color that is always visible on top of it) |

The 4 `SystemFillColor*` (the same use as WinUI's InfoBar / InfoBadge. Light / dark have pairs of actual values) are collapsed to the same value in high contrast. This is because a color scheme built from the two values "visible / invisible" has no intermediate colors to paint the 4 kinds differently. An expression that relies on these 4 colors needs to create the distinction on **an axis other than color**, and the toast (#1108) distinguishes them by the shape of the kind glyph.

The 7 accent colors (`accent`) are not referenced in high contrast. The default (`AccentColors::DEFAULT`) is put in
merely to satisfy the type, and no color is born from this color scheme.

`SystemColors` is cut out as an argument so as to keep `ColorTokens::high_contrast` a pure function
and to be able to verify the derivation rules even on development machines / CI that are not in high contrast.

Selection does not distinguish the active / inactive pane. This is because the high contrast color scheme is built from the two values of
"visible / invisible" and cannot make a lightened intermediate color.

For the same reason, **the dimming of the inactive pane (#1429) does not take effect in high contrast either**. Even when the setting
(`[panes] dim_inactive`) is on, `apply_theme_all` sets the dimming amount to 0 and distributes it to each view.
It is a decoration that overlays the background color translucently, so in this color scheme it only cuts the contrast without adding to the clues for telling things apart.
In light/dark it is an opt-in that is off by default, and adds a clue to which pane is the operation target to
the focus border and selection color (for details see [settings 1.11](../operations/configuration.md#111-how-panes-are-shown-panes)).

`selection_text` becomes the same value as `text_primary` in light/dark (the text color is not changed by selection,
as measured in Explorer, #731). Therefore adding this token does not change the look of light/dark.

### 2.5.2 Disabling decorations

| Decoration | Handling in high contrast |
| --- | --- |
| Mica (`DWMWA_SYSTEMBACKDROP_TYPE` + frame extension) | Not applied. `apply_window_frame_attributes` returns `false` with an extension of 0, and it falls to the same opaque band as on an unsupported OS (the setting `backdrop = "off"` takes the same route. §2.7) |
| The popup menu's Acrylic (#853) | Not applied. `MenuPopupStyle::backdrop` becomes false, and the background is painted opaque (same as above) |
| Rounded corners (back plates, tab top edge, DriveBar islands, breadcrumb islands) | Radius 0 |
| Breadcrumb island (#2609) | The surface is `COLOR_WINDOW`. Hover does not change the surface; only while the whole band is hovered, the border becomes `hover_stroke` (the same rule as DriveBar. ID 2 of §5.5.4) |
| Emphasis of the search match range (#1469) | Not painted; an underline in the current text color is drawn under the match range |
| Hover / pressed back plates (toolbar, breadcrumb, tab, DriveBar, unselected rows of the list) | Not painted; shown by a 1px border of `hover_stroke` |
| Selected row / selected tab | The surface is kept (`COLOR_HIGHLIGHT`). The foreground is switched to `selection_text` / `tab_selected_text_color` |
| Alternating row colors (#1430, opt-in) | Not laid. The same whether it is turned on in the settings or a color is written explicitly (`Theme::alternating_row_fill` is `None`). A pale band only cuts the contrast without adding to the clues for following a row |
| Focus border | A solid line of `COLOR_WINDOWTEXT`, radius 0 |
| The toast's kind accent bar (#1108) | Not drawn. A kind glyph is drawn in the same position in `COLOR_WINDOWTEXT`, distinguishing by shape rather than color |
| Menu item icons (#678) | Not attached. `MenuIconStyle::from_tokens` returns `None`, and the item becomes a plain item with its wording, ID and behavior unchanged (#1110. The reason is in 2.5.5) |

The reason hover is made a border is that **there are places where the foreground color cannot be swapped**. The toolbar icons are
`HICON`s with the color baked in at the time of `apply_theme`, and if the surface is painted with `COLOR_HIGHLIGHT`, only the glyph is
left behind and the contrast collapses. As for the row text of the list, as long as the decorator (#887) can overwrite the color, there is
no guarantee that the foreground can be reselected to match the surface. Only selection is made an exception, because "which one is selected" can be expressed only by the surface, and it
is made to hold by switching the foreground to the color for selection.

### 2.5.3 System controls

Because `get_current_mode()` returns `Light` during high contrast, the following are suppressed all at once.
As a result, the address bar (COMBOBOX), the status bar and the menus are drawn in **the OS's high contrast theme**.

- `DWMWA_USE_IMMERSIVE_DARK_MODE` of the title bar
- `SetWindowTheme(DarkMode_*)` (`apply_dark_mode_to_window` / `AddressBarOperation::apply_field_theme`)
- `SetPreferredAppMode` (`LayoutController` passes `FORCE_LIGHT` during high contrast)

The self-drawing of the menu bar and the status bar (§5.3) is suppressed in the same way: it runs only
while `Theme::is_dark()` is true.

The dialogs (#903) have no branch dedicated to high contrast. The light branch of `DialogPalette` is
a copy of `GetSysColor` itself, and in high contrast its return value is the correct color scheme.
All that `dialog_theme` needs is 2 points:

1. `resolve_is_dark(mode, high_contrast)` returns `false` during high contrast even if the setting is `Dark`
2. `publish()` recreates the `Surface` on entering and leaving high contrast (because the value of `GetSysColor` is
   baked into the brushes, the old color scheme would remain if it were not recreated)

### 2.5.4 Dynamic switching

For switching the color scheme, the following 3 routes of `main_window/layout.rs` call `LayoutController::apply_theme_all`
(the same file also has the route of `WM_DPICHANGED` besides these). `apply_theme_all` is idempotent,
so it does not matter if several arrive for the same switch.

| Message | Trigger |
| --- | --- |
| `WM_SETTINGCHANGE` + `wparam == SPI_SETHIGHCONTRAST` | Switching high contrast (no string is attached to lparam) |
| `WM_THEMECHANGED` | Theme replacement (accompanying entering and leaving high contrast) |
| `WM_SETTINGCHANGE` + lparam `"ImmersiveColorSet"` | A change of light/dark or accent |

### 2.5.5 Menu item icons and highlight (#1110)

The menu item icons (#678) pass a bitmap with the color baked in to `MENUITEMINFO::hbmpItem`.
The standard `TrackPopupMenu` **cannot obtain the drawing state of the item**, so
the color cannot be chosen to match the background the OS lays on the selected item. Whether it holds is decided by how far apart the "unselected background" and the "selected background" are.

| Theme | Unselected background | Selected background | Contrast of `text_primary` |
| --- | --- | --- | --- |
| Light | `#F9F9F9` | `#F0F0F0` | 15.27:1 with `#1A1A1A` |
| Dark | `#2C2C2C` | `#353535` | about 12:1 with `#FFFFFF` |
| High contrast (Desert) | `COLOR_MENU` | `COLOR_HIGHLIGHT` = `#903909` | indistinguishable with `#3D3D3D` |

In light/dark, the Win11 immersive menu theme lays only a **pale gray** on the hot state (not the accent
color), so the two backgrounds are almost the same color and it holds with a single color. Only high contrast has the two
farthest apart, and **a static single color cannot satisfy either state**. Therefore `MenuIconStyle::from_tokens` returns
`None` in high contrast and attaches no icon (better than having an invisible icon). The item's
wording, ID and behavior do not change.

The idea of taking over only the drawing with `hbmpItem = HBMMENU_CALLBACK` would, as is, have the drawing of its own items taken away, because the forwarding to the shell context menu (#797)
swallows `WM_DRAWITEM` (`wParam == 0`) first.

**With #853 the move to the self-drawn popup ([popup_menu.md](popup_menu.md)) dissolved this constraint.** Because it holds the drawing
itself, it knows the state of the item, and in high contrast it can switch the foreground of only the selected one to `selection_text`
(`COLOR_HIGHLIGHTTEXT`) and show the icon (`MenuColors::foreground`). The above
`MenuIconStyle` remains for the route that falls to `TrackPopupMenu` when no style is specified or window creation fails
— **that one can still place only one color, so the rule of returning `None` is also kept as is**.

### 2.5.6 Known limits

- The colors of the real preview content (PDF, etc.) that `IPreviewHandler` (#849) hosts in the preview pane are
  the handler's domain. The placeholder the host draws follows (#1109).

---

## 2.7 Manual control of drawing effects (#1421)

The disabling in 2.5.2 and 5.5.5 was **automatic detection** (high contrast, whether the OS supports it, the system's animation
setting), and there was no way for the user to turn it off by hand. `[theme] backdrop` / `[theme] animations` (1.2)
add "do not apply even though it could be applied" to that. It is an escape hatch for environments where drawing is disturbed, low-spec machines and remote desktop,
and **the default `"auto"` is the current behavior as is**.

| Setting | What stops with `"off"` | Where the decision is held |
| --- | --- | --- |
| `backdrop` | The main window's Mica (#822) + the frame extension of the header band, the popup menu's Acrylic (#853) | `Theme::backdrop_requested()` |
| `animations` | The hover fade (#682), the rotation of the tab loading spinner (#679) | `motion::animations_enabled()` |

**Only one decision is placed for each.**

- `Theme::backdrop_requested()` holds "manual setting ∧ not high contrast" folded together, and
  both `apply_window_frame_attributes` and `MenuPopupStyle::from_theme` look there.
  If the consumers looked at high contrast twice, the conditions would split when only one was fixed
  (we do not create a state in which Mica is off but only the menu is see-through).
- For animations, `motion` holds the system setting and the app setting as **separate copies**, and
  `animations_enabled()` returns their logical AND. If they were folded into one, `refresh_from_system` of `WM_SETTINGCHANGE`
  would overwrite the app setting, and a single OS accent change
  would "revive the animation that was supposed to be off".

The reflection needs no restart (it rides directly on the route of 5.2). `backdrop` switches at the time `apply_theme_all` calls
`apply_window_frame_attributes` again (it explicitly puts in `DWMSBT_NONE`, so even if switched off while running,
the previous `DWMSBT_MAINWINDOW` does not remain), and `animations` is poured by the same function into
`motion::set_app_animations`. The fade subscribers look at the value directly, so no wiring is needed, but
**only the spinner, which needs its timer set again,** is distributed with
`LayoutController::refresh_animation_setting` when the value changes.

---

## 3. Responsibilities of dark_mode.rs

`src/presentation/dark_mode.rs`. It wraps the **non-public (ordinal) APIs** of `uxtheme.dll`.

| Ordinal | Function | Purpose |
| --- | --- | --- |
| 104 | `RefreshImmersiveColorPolicyState` | Resets the color policy state |
| 133 | `AllowDarkModeForWindow` | Allows dark mode for a window/control |
| 135 | `SetPreferredAppMode` | Sets the app-wide dark mode following policy |
| 136 | `FlushMenuThemes` | Flushes the menu themes |

The mode values of `SetPreferredAppMode`:

```rust
pub mod app_mode {
    pub const DEFAULT: i32 = 0;     // Treated as light
    pub const ALLOW_DARK: i32 = 1;  // Follows the system setting (recommended)
    pub const FORCE_DARK: i32 = 2;  // Always dark
    pub const FORCE_LIGHT: i32 = 3; // Always light
}
```

The handle of `uxtheme.dll` and the function pointers are cached with `OnceLock`. There are 3 public functions:

| Function | Where it is called |
| --- | --- |
| `set_preferred_app_mode(mode)` | The startup processing of `main.rs` (before window creation), and after that `apply_theme_all` **every time** (2 of §5.2). Internally it also calls `RefreshImmersiveColorPolicyState` (ordinal 104) right after, so 104 has no wrapper of its own |
| `allow_dark_mode_for_window(hwnd, allow)` | Before `SetWindowTheme`. The main callers are inside `Theme::apply_dark_mode_to_window`, `AddressBar` (`apply_field_theme`), `ItemListView`, `dialog_theme`, and the `find_bar` / `text_body` of `preview_host` (a grep of the call sites is the authority for completeness) |
| `flush_menu_themes()` | After a mode change (`apply_theme_all`) |

---

## 4. Holding the theme state (theme_state.rs)

`src/presentation/windows/window_state/theme_state.rs`:

```rust
pub struct ThemeState {
    pub theme: Theme,                 // Runtime theme
    pub language: Option<String>,     // Current language setting
    pub h_font: Option<HFONT>,        // Body (Body 14px). List, tree, etc.
    pub ui_font: Option<HFONT>,       // System menu (address bar, toolbar, breadcrumb, tab)
    pub caption_font: Option<HFONT>,  // Auxiliary information (Caption 12px). Status bar (#673)
}
```

`update_dpi(dpi)` updates `theme.dpi` to prepare for regenerating the fonts. All 3 fonts are
destroyed → regenerated by `apply_theme_all` (5 of §5.2).

---

## 4.5 Dialog color scheme (dialog_theme.rs, #903)

The dialogs of `src/presentation/dialogs/` are not true Win32 dialogs but popup windows
of a class of their own. Therefore `WM_CTLCOLORDLG` is not sent, and the background ends up painted with `WNDCLASS.hbrBackground`
(fixed at `COLOR_WINDOW+1`). Dark mode is realized by the common wnd_proc with 3 points:
(1) painting `WM_ERASEBKGND` itself, (2) returning a dark brush to `WM_CTLCOLOR*`,
(3) distributing `SetWindowTheme` to the child controls after `WM_CREATE`.
`dialog_theme.rs` centrally manages that color scheme (`DialogPalette`) and the brushes.

The dialog side does not hold the main window's `Theme`, so the values are poured into a module-internal `static` cache with `publish(mode, accent)`
(3 of `apply_theme_all`). `accent` is passed as an argument so that the tokens can be rebuilt
without hitting WinRT's `UISettings` at every query.

| Surface | Origin |
| --- | --- |
| Dark | Derived from `ColorTokens::new(true, accent)` (the same tokens as the main UI) |
| Light | A copy of the `GetSysColor` that the current drawing uses, as is. Because the layout of the existing dialogs is built on the premise of a white background (`COLOR_WINDOW`), the look is not changed |

The color scheme is uniform per dialog, but there is **one opening for overriding the text color of an individual STATIC alone**
(`DialogHandler::ctl_text_color`, #801). It is used by the overwrite conflict dialog to draw the row on the "newer" and "larger" side with
`DialogPalette::emphasis` (`COLOR_HOTLIGHT` for light / high contrast, and
`system_fill_attention` for dark). The common wnd_proc looks at this hook **before `on_ctl_color`**
in `WM_CTLCOLORSTATIC` (if placed after, in dark it is eaten by the uniform color scheme,
and the emphasis works only in light). The background color cannot be overridden — repainting surfaces differently would require rebuilding both light/dark
and high contrast — so what can be overridden is narrowed to the text color only.

**The color scheme is passed as an argument of the hook** (the implementation side is not made to call `palette_for` again). The mode is baked in
only on the side that received the message (the dialog itself or the container), and not on a plain STATIC.
Resolving from the child's HWND ignores the freeze and reads the current system settings, so if the
theme or high contrast is switched while it is open, the background and normal text stay as at creation and only the emphasized text moves to the new
color scheme, producing an unreadable combination.
Note that the meaning of the emphasis itself is carried by the **wording** of the label, and color is only an aid to it (as in §2.5.3, in
high contrast things are not distinguished by color).

What decides the effective mode (the resolution of `ThemeMode::System`) is `apply_to_dialog`, that is, **the single point
at the moment the dialog is created**. The decided value is baked into a window property and does not change until that window is closed
(afterwards, drawing reads the frozen value via `palette_for(hwnd)`).
If it were resolved again at every query, in a window left open only the background and `WM_CTLCOLOR*` would move to the new mode, and the children for which
`SetWindowTheme` was applied only at creation would be left behind in the old mode, producing a mixture. With freezing, the
open windows stay consistent to the end, and **from the window opened next** it becomes the new mode. For the behavior in high contrast,
see §2.5.3.

### 4.5.1 Only the label of a radio button is drawn by ourselves (#1671)

A themed `BUTTON` draws its label itself, and takes its text color from
`GetThemeColor(part, state, TMT_TEXTCOLOR)`. However, **the `BP_RADIOBUTTON` part does not
have this attribute**. Measured (144dpi / OS light / default accent):

| Opened theme | `TMT_TEXTCOLOR` of `BP_CHECKBOX` | The same of `BP_RADIOBUTTON` |
| --- | --- | --- |
| `DarkMode_Explorer` | `#FFFFFF` | `E_ELEMENTNOTFOUND (0x80070490)` |
| `DarkMode_CFD` / `DarkMode_ItemsView` / `DarkMode` / `Explorer` / default | — | `E_ELEMENTNOTFOUND` |

Without the attribute, it falls to the default black. In light that is correct, so it does not surface, but in dark the label sinks into
the background (`#202020`) and becomes unreadable. **It is not a dark-specific omission, but a form in which a permanent structure first
bared its teeth in dark**, and the checkboxes and STATICs of the same dialog stay white — which becomes the symptom
"only the radio is black".

The alternatives have all been ruled out by measurement:

| Approach | Glyph | Label |
| --- | --- | --- |
| Pass the text color with `WM_CTLCOLORSTATIC` | ✅ | ❌ Stays black (a themed button does not look at the DC's color) |
| `SetTextColor` at `CDDS_PREPAINT` of `NM_CUSTOMDRAW` → `CDRF_DODEFAULT` | ✅ | ❌ Stays black |
| Swap `pszSubIdList` / remove the theme | ❌ White circle of classic drawing | ✅ |
| **Glyph by the theme, label by ourselves** | ✅ | ✅ |

Therefore `darken_control` overlays a label-drawing subclass (`install_radio_label_subclass`)
on radios only. The key point is to draw the same picture on **both `WM_PAINT` and `WM_PRINTCLIENT`**; if the latter is dropped, only the verification images taken with `PrintWindow`
get the default drawing (black text).
The glyph is drawn by `DrawThemeBackground(BP_RADIOBUTTON, state)`, so the look is unchanged
(it matched down to the pixel in measurement too). The left edge of the label is the position with 1/4 of the glyph width added, which was decided by
measuring the OS's drawing (at 144dpi with a glyph width of 20px, the label's left edge is at +5px).

A `BS_PUSHLIKE` radio is out of scope — it is drawn as a push button with the `BP_PUSHBUTTON` part, and for that
the theme holds the text color. It is also out of scope in an environment where the theme itself cannot be opened, and returns to the default drawing
(in that case the text color of `WM_CTLCOLORSTATIC` takes effect, so the color is correct). Light and high contrast
do not pass through `darken_control`, so the route is irrelevant altogether.

---

## 5. Setting changes and the immediate reflection flow

### 5.1 Theme panel

`src/presentation/dialogs/settings_dialog/category/panel_theme.rs`. It consists of the System / Light / Dark radio buttons and
2 checkboxes for the drawing effects (2.7). In the initial state it reads `config.theme` and
checks the corresponding button. Nothing is reflected in the settings until OK.

**Checked = `"auto"`** (leave it to automatic detection), and `"off"` is written only when it is unchecked. `"on"` is not written because
this setting means not "always show" but "do not kill the automatic detection". For the initial state decision too,
`ThemeConfig::backdrop_allowed` / `animations_allowed` are used as they are, so that the interpretation of the spelling of
`"off"` does not split between the panel and the resolving side.

The fonts (`font_family` / `font_size`) are in the same `[theme]` section but are held by a **separate panel**
(`FontPanel` of `panel_font.rs`). Both panels write in the manner of clone → modify → store `config.theme`, and since the settings dialog processes the panels in order (theme → font),
they do not break each other's writes.

### 5.2 Flow of the reflection

```text
1. Settings dialog OK
     Calls each panel's SettingsPanel::write_to_config(&mut config) in index order
       ThemePanel → config.theme.mode / .backdrop / .animations
       FontPanel  → config.theme.font_family, font_size
     Saves the TOML with config_store.save(&config) (if saving fails, does not proceed to 2)
2. window_registry::broadcast(|| AppMessage::SettingsChanged)   // Posts to all windows (#798. Carried by WM_APP_DISPATCH)
3. Each main window (main_window/app_messages.rs) receives it
     Reloads with config_repository.load() → rebuilds with Theme::new(&config.theme)
     Reflects it in ThemeState.theme (the DPI carries over the current value)
     LayoutController::apply_theme_all(state, hwnd)
```

The main stages that `apply_theme_all` (`window_state/layout_controller.rs`) performs (the body of `apply_theme_all` is the authority for completeness):

1. Rebuild the color tokens with `theme.refresh_colors()` (dark/light, accent and
   high contrast are reread here)
2. Update the app-wide policy and the menus with `dark_mode::set_preferred_app_mode()` / `flush_menu_themes()`
   (during high contrast, `FORCE_LIGHT` is passed even if the setting is `Dark`. §2.5.3)
3. Pour `[theme] animations` (§2.7) into `motion::set_app_animations()`, and **only when it has changed**
   set the spinner's timer again with `refresh_animation_setting`
4. Pour the configured mode and accent into the dialog side (#903, §4.5) with `dialog_theme::publish()`
5. Switch the title bar's light/dark and Mica (the frame extension of the header band) with `theme.apply_window_frame_attributes()`.
   Hold the return value (whether Mica was accepted) in `header_mica_active`, and `InvalidateRect` the parent client area
   (the gaps of the band not covered by children leave the old color unless explicitly invalidated). With `backdrop = "off"`
   it falls to the same route as high contrast and becomes `false`
6. Destroy the 3 existing fonts and regenerate them with `create_font()` (body) / `create_system_menu_font()` (menu) /
   `create_text_font(TextStyle::Caption)` (auxiliary information)
7. Apply the colors and fonts to each control (ListView / TabControl / TreeView / StatusBar / AddressBar / Breadcrumb /
   Toolbar / DriveBar) and to the menu bar (§5.3). To the self-drawn ones (tab, breadcrumb, command bar + DriveBar) the DPI is also passed together, and to the breadcrumb and command bar placed on the header band the effective value of Mica
   (`header_mica_effective()`. `false` while the Omnibar is being edited, #833) is distributed
8. To the self-drawn ones that hold a separate `HWND` (toast #1108 / preview host #1109), distribute the colors.
   The invalidation of the parent client area does not propagate to child windows, so the receiving side invalidates itself.
   The DPI is also passed to the preview host at the same single point (the margins and the height of the details strip are also derived from the DPI, #1126)

Besides these, the same function also does the following (following the order in the body rather than the numbering).

- Rebuild the color tables of the extension colors (#865), state overlays (#479) and tag colors (#1317) from the settled tokens and the current
  settings (both theme changes and settings changes pass through here, so only one of them is not left with stale colors)
- Look up the dimming amount of the inactive pane (#1429) from `config` and distribute it. In high contrast it is 0 (§2.5.1)
- Rebake the icons with the tag colors baked in (tree, list) (`refresh_tag_section` /
  `refresh_section_listing_icons`). Also wake the scan of the tag rules with metadata conditions (`ensure_tag_rule_scans`)
- The tag chips of the details tab (#1507) are passed with the color baked in, so rebuild them (`PreviewController::refresh_info`)
- Distribute the colors, DPI, font and card dimensions to `HomeView` (#681) all at once (`apply_theme`)
- The height of the visible part of the COMBOBOX changes, so readjust the height of the breadcrumb island (`sync_breadcrumb_height`, #2609)

With this, the theme of the whole app switches without a restart. **Startup, applying the settings, system setting changes
(light/dark, accent, high contrast) and DPI changes all pass through this single point.**

### 5.3 Menu bar and status bar (#3504)

`SetPreferredAppMode(FORCE_DARK)` darkens the drop-down menus, but **not the menu bar**, and the common control of the
status bar has no dark theme. Left to the OS, both stay light under `mode = "dark"` (measured on Windows 11 build 26300 with
Windows in light mode: `#FFFFFF` and `#F0F0F0`). So in the dark theme the app draws both, with the tokens the other bars use.
In light and in high contrast the OS draws them.

| Bar | How | Colors |
| --- | --- | --- |
| Menu bar (`main_window/menu_bar.rs`) | Answers the undocumented `WM_UAHDRAWMENU` (0x91) / `WM_UAHDRAWMENUITEM` (0x92), and paints over the 1px line below the bar after `WM_NCPAINT` / `WM_NCACTIVATE` | Surface `solid_background_base`, hot `subtle_fill_secondary`, open `subtle_fill_tertiary`, text `text_primary` (inactive window `text_secondary`, disabled `text_disabled`) |
| Status bar (`components/status_bar.rs`) | A subclass handles `WM_PAINT` / `WM_ERASEBKGND` / `WM_PRINTCLIENT` | Surface `solid_background_base`, text `text_primary`, top edge and part divider `divider_stroke_default` |

- The menu bar lies on the frame, so it is drawn through `GlassBuffer` with alpha 255. With a plain `FillRect` the Mica is
  added to the color (`#202020` came out as `#404040`).
- The size grip of the status bar is not drawn in the dark theme. Resizing by the corner still works.

---

## 5.5 Motion (#682)

The entering and leaving of hover are connected with a short fade instead of switching instantly. The calculation is split into `src/presentation/motion.rs`
(the pure part that does not touch Win32) and `motion/window_fade.rs` (the wiring of the timer and the redraw).

### 5.5.1 Time and easing

The Fluent reference values are used as they are.

| Name | Time | Use |
| --- | --- | --- |
| `CONTROL_FASTER_MS` | 83ms | The hover **exit** (`HOVER_OUT_MS`) |
| `CONTROL_FAST_MS` | 167ms | The hover **entry** (`HOVER_IN_MS`) |
| `CONTROL_NORMAL_MS` | 250ms | Panel open/close and entry (no current subscribers) |

For easing, entry is the decelerate `cubic-bezier(0,0,0,1)`, and exit is the accelerate `cubic-bezier(1,0,1,1)`.
`CubicBezier::eval` solves `x(t) = p` by bisection and then returns `y(t)` (Newton's method breaks down because the derivative is 0 at
`t = 0` of decelerate).

**Exit is made shorter than entry.** When the list is crossed quickly, the rows passed leave one after another, so with the same
167ms a trailing tail of leftover fade follows behind the cursor.

### 5.5.2 How the intensity is expressed

In keeping with the design in which `ColorTokens` "pre-composites translucent tokens onto an opaque base at generation time and holds them" (chapter 2),
the fade too is expressed by **interpolating the color itself rather than alpha compositing** (`motion::lerp_color`).
This suffices for surfaces with an opaque background, and `alpha == 0` / `1` exactly match the color schemes decided by #675 / #731.

The exception is **surfaces that do not paint a background**: the command bar and breadcrumb on the Mica band (#822) do not paint a background and let the glass
show through, so there is no background color to serve as the starting point of the interpolation. Only here do they overlay with `AaCanvas::fill_round_rect_alpha`
(an ARGB fill of GDI+). In environments where GDI+ cannot be obtained, it falls to interpolation with the band's background, and at `alpha == 1` it matches
the conventional opaque fill.

### 5.5.3 At most 2 move at the same time

`HoverFade<K>` holds only one entry and one exit. When a third target comes, the one exiting is discarded
(that key immediately returns to no hover). Even if the list is crossed at high speed, the animation targets do not increase, so
the redraw is always capped at 2 items' worth.

On an interruption (leaving in the middle of an entry / returning in the middle of an exit), **the direction alone is
changed, with the intensity currently shown as the starting point**. In a design that carries around only the linear progress and applies the easing at drawing time, at the moment the curve is swapped between
decelerate ⇄ accelerate the same progress maps to a different intensity and **the density jumps**.
The duration is proportional to the distance moved (returning a row that came out to an intensity of 0.9 does not take the full duration).

### 5.5.4 Timer

Only while a fade is in progress is `SetTimer(16ms)` set, and `KillTimer` is called once it converges. The progress amount is derived from the
**actual elapsed time** measured by `FadeClock` (`WM_TIMER` is coalesced, so counting with a fixed 16ms would
stretch the duration). The record of whether the timer is set is the single timing state of `FadeClock`, and no separate flag is
held.

The timer ID is local to the HWND, so no coordination across controls is needed.

| Control | Timer ID |
| --- | --- |
| List view (`ItemListView`) | 6 (1 to 5 are existing) |
| Tab bar | 3 (body / + / chevron), 4 (× button) |
| Command bar / DriveBar / Home screen | 1 |
| Breadcrumb | 1 (hover per segment), 2 (the island surface of the whole band, `FIELD_HOVER_FADE_TIMER_ID`, #2609) |

Only the list view does not use the common wiring (`WindowHoverFade`). It holds a large number of rows, so redrawing
the whole window is expensive, and only the 2 items of entry and exit are partially redrawn.

### 5.5.5 Disabling

In any of the following, the fade is omitted altogether and it returns to instant switching (`motion::fade_enabled`). Not a single frame of
timer is run, so no CPU is used either.

- **`SPI_GETCLIENTAREAANIMATION` is false** ("Show animations in Windows" off,
  or "reduce visual effects"). The value is held in only one place, `motion::animations_enabled`, and
  updated by `WM_SETTINGCHANGE(SPI_SETCLIENTAREAANIMATION)` (separate from the theme route of chapter 5).
  There is no wiring that distributes a bool to each control — it works with the new value from the next hover. Only the spinner (#679), which needs
  its timer set again, is distributed by `refresh_animation_setting` as before.
- **High contrast** (2.5.2). The hover in this color scheme is not a surface but a 1px border, so even if the color is interpolated,
  instead of appearing faintly a border of a different color simply appears, and it does not become a fade.
- **The app setting `[theme] animations = "off"`** (2.7). An escape hatch for when you want to stop only the app without changing the OS setting,
  poured into its copy by `motion::set_app_animations`. It is held as a copy separate from the system setting,
  and `animations_enabled` returns their logical AND, so it does not revive on `WM_SETTINGCHANGE`.

### 5.5.6 Out of scope

Highlighting of the items of the self-drawn popup menu (#853) is not included. That is a "selection" that also
moves with the arrow keys and mnemonics and is not hover-only, and fading it would make key operation sluggish. The processing that makes the selection surface
an opaque island on Acrylic also presupposes the two values of selection. The slide-in of flyouts / menus
(`CONTROL_NORMAL_MS`) is also out of the scope of #682.

---

## 6. Related documents

- [UI specification (layout)](layout.md) — overview of the appearance, theme and fonts
- [Settings / configuration](../operations/configuration.md) — the `[theme]` section and the list of categories of the settings dialog
- [Toast notification](toast_notification.md) — `ToastColors` and the kind glyph (#1108)
- [Properties dialog](dialogs/properties.md) — `DateTimeField` (#996). An example of a self-drawn control that uses the `dialog_theme` color scheme
