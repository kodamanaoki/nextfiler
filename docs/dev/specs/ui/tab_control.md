# Tab Control Specification (TabControl)

## 1. Overview

`TabControl` is a tab bar implemented from scratch as a Win32 custom control.
It does not use the OS standard `SysTabControl32`, and draws everything with GDI.

- **Window class name:** `NextFilerTabBar`
- **Window style:** `WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN`
- **Implementation files:** `src/presentation/components/tab_control.rs` and the subdirectory of the same name
  - `tab_control.rs` … window creation, the dispatch of `wnd_proc`, and the `TabControlOperation` implementation
  - `tab_control/state.rs` … `TabItem` / `TabLayout` / `TabDrag` / `TabState`, the hover target `TabHoverTarget`, the cross-pane drag `CrossDrag` (#1417), and the drop target `TabDropTarget` (`Slot` / `NewTab`)
  - `tab_control/layout.rs` … the calculation of tab rectangles and tab width compression (#1255). How the width is decided is a pure function
  - `tab_control/renderer.rs` … `WM_PAINT` processing and all drawing
  - `tab_control/event_handler.rs` … handlers of the mouse messages
  - `tab_control/drag.rs` … the geometry of drag reordering (#901) and index following (pure functions)
  - `tab_control/scroll.rs` … the geometry and the scroll amount of horizontal scrolling (#1257) (pure functions + `set_scroll`)
  - `tab_control/new_tab_button.rs` … the placement of the new tab (+) button (#679) (pure function)
  - `tab_control/spinner.rs` … the geometry of the loading spinner (#679) and whether it may animate
  - `tab_control/accessible.rs` … exposing the items to assistive technology (#1222)
- **Public interface:** the `TabControlOperation` trait (`src/presentation/components/specs.rs`)
- **The band does not hold the `IDropTarget` for file drags (8.8).** The "band surface" is handed to `itemviews/external_drop_target.rs`, the same one as the list and tree, and registered there

---

## 2. Layout constants

All are logical pixel values relative to 96dpi. They are scaled according to the DPI when actually drawn.

| Constant name | Value (px) | Description |
| --- | --- | --- |
| `TAB_CONTROL_HEIGHT` | 32 | Height of the whole tab bar |
| `TAB_MIN_WIDTH` | 60 | Minimum width of one tab |
| `TAB_LEFT_PADDING` | 8 | Margin from the left edge of the tab to the left edge of the icon |
| `TAB_RIGHT_PADDING` | 4 | Margin from the right edge of the close button to the right edge of the tab |
| `TAB_ICON_SIZE` | 16 | Width and height of the icon |
| `TAB_ICON_GAP` | 4 | Gap from the right edge of the icon to the left edge of the text |
| `TAB_CLOSE_BUTTON_SIZE` | 16 | Width and height of the close button (×) |
| `TAB_CLOSE_GAP` | 4 | Gap from the right edge of the text to the left edge of the close button |
| `TAB_CORNER_RADIUS` | 4 | Corner radius of the selected and hovered tab |
| `TAB_NEW_BUTTON_SIZE` | 24 | One side of the new tab (+) button (a square) |
| `TAB_NEW_BUTTON_GAP` | 2 | Gap from the right edge of the last tab to the left edge of the + button |
| `TAB_NEW_BUTTON_MARGIN` | 4 | Margin from the right edge of the + button to the right edge of the band (the clamp position) |
| `TAB_NEW_BUTTON_GLYPH_SIZE` | 16 | Glyph canvas size inside the + button |
| `TAB_SCROLL_BUTTON_SIZE` | 24 | One side of one chevron of horizontal scrolling (#1257) |
| `TAB_SCROLL_BUTTON_GAP` | 2 | Gap between a chevron and the tab row (window) |
| `TAB_SCROLL_BUTTON_MARGIN` | 4 | Margin from the left edge of the left chevron to the left edge of the band |
| `TAB_SCROLL_GLYPH_SIZE` | 12 | Glyph canvas size inside a chevron |
| `TAB_SCROLL_WHEEL_STEP` | 60 | Width scrolled per notch of the wheel (one tab of the minimum width) |
| `TAB_DRAG_SCROLL_STEP` | 12 | Width of one step scrolled at the edge of the band during a drag |
| `TAB_DRAG_SCROLL_INTERVAL_MS` | 30 | Interval of continued scrolling at the edge (milliseconds) |
| `TAB_SPINNER_THICKNESS` | 2 | Line width of the loading spinner (progress ring) |
| `TAB_SPINNER_INSET` | 1 | Inset from the icon rectangle to the outer circumference of the ring |
| `TAB_SPINNER_INTERVAL_MS` | 100 | Interval of one frame of the spinner (milliseconds) |

Where the constants are defined: the `layout` module of `src/presentation/constants.rs`.

---

## 3. Structure of a tab item

Each tab is managed as the internal `TabItem` struct.

| Field | Type | Description |
| --- | --- | --- |
| `caption` | `String` | The text shown on the tab |
| `icon` | `Option<HICON>` | The tab icon (optional) |
| `loading` | `bool` | Whether the directory is being enumerated (#679). While set, a spinner is drawn in place of the icon |
| `locked` | `bool` | Whether the tab is locked (#1395). A lock is drawn in place of the ×, and the hit test of the × is not set |
| `color` | `Option<TagColor>` | The color coding of the tab (#1437). A color band is drawn on the lower edge (6.3.1) |

Ownership of the icon is held by `TabControl`. `DestroyIcon` is called when a tab is deleted, when the icon is swapped, and on `Drop`.

`caption` holds the custom name (#1437) if there is one. The routes that write a name to the band (`Pane::sync_tabs` / `refresh_tab_label` / `relabel_tab_for_locale` / `add_tab_at` / `apply_decoration`) and the tab list (#1392) all go through `Pane::tab_caption`. The color and the name are held by `TabDecorationManager` **per path** (an exact match of `VirtualPath::to_canonical_url()`, in the same style as `folder_views`), and attach to every tab that has opened the same place. If a tab navigates, it switches to the decoration of the destination. There are 2 write entries, `tab_ops::set_tab_color` and `tab_ops::rename_tab`, and both immediately save to `tab_decorations` in `config.toml` and rebuild only the tabs whose key matches with `Pane::apply_decoration` (the display names of unrelated tabs are not queried from the FS again). Decorations are shared by all windows, so `AppMessage::TabDecorationsChanged { keys, text_changed }` is posted to the other windows to make them do the same rebuild (`tab_ops::propagate_decorations`). When decorations change through a settings import as well, the changed places are delivered to all windows by the same route.

`loading`, `locked` and `color` are held by the **item** rather than by the index. Because `items` moves as a whole when tabs are added, removed or reordered (#901), no separate rule for following needs to be written.

---

## 4. State management

`TabState` is stored as a raw pointer in `GWLP_USERDATA` and referenced from `wnd_proc`.

| Field | Type | Description |
| --- | --- | --- |
| `items` | `Vec<TabItem>` | The list of tab items |
| `layouts` | `Vec<TabLayout>` | The rectangle of each tab (recomputed by `layout::recompute`) |
| `selected_index` | `Option<usize>` | The index of the selected tab |
| `hover` | `WindowHoverFade<TabHoverTarget>` | The hovered target (tab body / + button / chevron) and its fade (#682). The 3 are geometrically exclusive, so there is one |
| `close_hover` | `WindowHoverFade<usize>` | The tab index of the hovered close button and its fade (#682). The × is hovered **at the same time** as the tab body, so it is kept separately |
| `pressed_tab_index` | `Option<usize>` | The index of the tab the mouse is pressed on |
| `press_origin` | `Option<POINT>` | The position where the left button was pressed (#901). Used only for the threshold decision of starting a drag |
| `drag` | `Option<TabDrag>` | The drag reordering in progress (#901) |
| `client_width` | `i32` | The width of the band (#679). Updated by `WM_SIZE`, and used for tab width compression (#1255) and the position of the + button |
| `scroll_x` | `i32` | The amount the tab row has been scrolled to the left (#1257). 0 is the head. Already baked into `layouts` |
| `geometry` | `StripGeometry` | The range in which tabs are shown, whether they overflow, and the upper limit of the scroll amount (#1257) |
| `pressed_scroll` | `Option<ScrollDir>` | The chevron being pressed (#1257) |
| `wheel_accum` | `i32` | Accumulates rotation of a high-resolution wheel smaller than `WHEEL_DELTA` (#1257) |
| `drag_scroll_timer` | `bool` | Whether the `SetTimer` for edge scrolling during a drag is set (#1257) |
| `drag_hover_tab` | `Option<usize>` | The tab on which a file drag is dwelling (#1498). The switch timer is set again only when it changes |
| `drag_switch_timer` | `bool` | Whether the `SetTimer` for auto-switching is set (#1498) |
| `drag_hover_pt` | `POINT` | The position where it is dwelling (#1498). Redrawn at firing to check for a shift in the placement |
| `pressed_new_tab` | `bool` | Whether the + button is being pressed (#679) |
| `spinner_phase` | `u32` | The frame number of the spinner (#679). Increases by 1 with each `WM_TIMER` |
| `spinner_timer` | `bool` | Whether the `SetTimer` for the spinner is set (#679) |
| `font` | `HFONT` | The font for drawing text |
| `dpi` | `u32` | The current DPI (default 96) |
| `colors` | `TabColors` | The drawing color set |
| `tracking_mouse` | `bool` | Flag for `TrackMouseEvent` having been registered |
| `menu_target` | `Option<usize>` | The tab that the open right-click menu targets (#1734). Held as a display index, and while set that tab is drawn in the hover look even if the pointer has left (8.9) |
| `cross_drop_hint` | `Option<TabDropTarget>` | The marker of the drop target for a tab carried from the opposite pane (#1417). Set by `NFTB_TAB_DRAG_OVER` and cleared by `NFTB_TAB_DRAG_LEAVE`. For a slot, a vertical line at the insertion position; for the + button, its hover |
| `last_a11y` | `BarSignature` | The state when a WinEvent was last sent to assistive technology (#1222) |
| `locale_epoch` | `Cell<u32>` | The version number of the language switch (#1667) (#1437). The assistive-technology name of a tab translates the color name in the current locale, but the digest for change detection folds only the material before translation, so `apply_accessible_name` advances this and mixes it into the digest |

The initial values are given by `TabState::default()` (`dpi = 96`, `client_width = TAB_MIN_WIDTH` = the placeholder width at creation, everything else zero values).

`pressed_tab_index` / `press_origin` / `drag` are **display-order indices and in-progress press states**, so they must always be discarded before and after tabs are added, removed or reordered (`forget_press`). If carried over, a different tab would be moved at the moment of release (#901).

---

## 5. Tab layout calculation

`layout::recompute(state, hwnd)` calculates the rectangle of each tab in order from the left. **It must always be called when the count, the captions, the DPI or the width of the band changes** (because it is also called from `WM_SIZE`, it is a free function that takes `TabState`, not a method of `TabControl`. All `wnd_proc` can fetch from `GWLP_USERDATA` is the state).

```text
[left_pad][icon(16px)][icon_gap][  text  ][close_gap][×(16px)][right_pad]
 ←————————————————— tab_w (≥ TAB_MIN_WIDTH) —————————————————→
```

- Natural width `= left_pad + icon_size + icon_gap + text_w + close_gap + close_size + right_pad`
- The natural width does not fall below `TAB_MIN_WIDTH`
- The text width is measured with `GetTextExtentPoint32W` (when no font is set, `number of characters × 8px`)
- The icon and the close button are vertically centered

The rectangles that `TabLayout` holds:

| Field | Description |
| --- | --- |
| `tab_rect` | The rectangle of the whole tab |
| `icon_rect` | The icon drawing area |
| `text_rect` | The text drawing area |
| `close_btn_rect` | The hit-test and drawing area of the close button (×) |

### 5.1 Tab width compression (#1255)

When tabs increase and no longer fit at their natural widths, **the upper limit of the width is lowered** to fit all the tabs into the band (the same behavior as Explorer / Files).

- The width usable by tabs = `client_width - new_tab_button::reserved_width(dpi)` (the place for the + button is always left)
- Binary-search the **largest `cap`** that satisfies `Σ min(natural widthᵢ, cap) ≤ usable width`, and lay out each tab at `min(natural width, cap)`
- Therefore **short tabs stay at their natural width, and only long tabs are squeezed down to `cap`**. A uniform proportional shrink would needlessly shrink even short tabs that already fit, and their captions would disappear
- The lower limit of `cap` is `TAB_MIN_WIDTH`. It is decided so as to exceed the width occupied by everything other than the caption (`chrome_width`), so even when squeezed to the minimum width the icon and × are not crushed and the text rectangle is not inverted. An overflowing caption is abbreviated with `DT_END_ELLIPSIS`
- At **a count that does not fit even at the minimum width** (about 13 or more tabs at 96dpi with an 800px band, 8 or more at 144dpi with a 749px band), `cap` stops at the lower limit and the tab row exceeds the band. Beyond that point, tabs are reached by horizontal scrolling (5.3)

The amount of compression is not held as state and is derived every time, so widening the band returns to the natural width.

### 5.2 Placement of the new tab (+) button (#679)

The + button is not put into `layouts`, and `new_tab_button::rect_for(layouts, geometry, client_width, dpi)` derives it at the time of use.

```text
[ Tab 1 ][ Tab 2 ][ Tab 3 ] gap [ + ] … margin … │ right edge of the band
```

- The default position is the right edge of the last tab + `TAB_NEW_BUTTON_GAP`
- If it protrudes from the band, it is **clamped to the right edge (`client_width - TAB_NEW_BUTTON_MARGIN`)**
- `reserved_width(dpi) = GAP + SIZE + MARGIN` (the sum after DPI scaling) is the width the button occupies, and tab width compression (5.1) fits the tabs into the remainder after subtracting it. It is exactly the boundary at which the clamp starts to take effect, so **derive them from the same constants in the same order** (if assembled separately, the fractions of the DPI scaling would make them drift, and the clamp would occur even though compression was done)

During horizontal scrolling (5.3), it is **always fixed to the right edge** without looking at the last tab. The scroll amount moves the right edge of the last tab, so if it followed, scrolling to the end would return the button on top of the right chevron. The outside of the window is reserved for the button from the beginning, so it never overlaps the tabs (the rule that, in case of overlap, **the + takes priority in both drawing and hit testing** remains as insurance. The drawing order too is after the tabs).

### 5.3 Horizontal scrolling (#1257)

At a count where tab width compression (5.1) stops at the lower limit, the tab row exceeds the range shown (the window). The means of reaching there is horizontal scrolling, and the scroll amount is consolidated into the single `TabState::scroll_x`.

```text
Not overflowing: │[ Tab 1 ][ Tab 2 ] gap [ + ] … margin … │
Overflowing    : │[◀]  [ window onto the tab row ]  [▶] [+] │
```

- **The scroll amount is baked into the placement.** The origin of `layout::place` is "the left edge of the window − `scroll_x`", so `layouts` is **always in client coordinates**. Hit testing, drag reordering (#901), exposure to assistive technology (#1222) and the + button (#679) all just read `layouts`, and there is no need to add the scroll amount again in each route (forgetting to add it would recur as many times as there are routes, so the conversion is confined to one place)
- The only entry that rewrites `scroll_x` is `scroll::set_scroll`. The placement is not rebuilt but is handled by a parallel translation (scrolling does not change the widths, so the captions need not be measured again)
- The **window** narrows only while overflowing. `scroll::viewport` decides it by subtracting `reserved_left = MARGIN + SIZE + GAP` and `reserved_right = GAP + SIZE`, and the + button's `reserved_width`, and the chevron rectangles (`scroll::button_rect`) are also assembled **from the same values**
- There are 3 means of scrolling. A **chevron** scrolls, per click, to "the position where the next cut-off tab just fits" (scrolling by a fixed width would always leave one tab cut off partway at the edge when the widths vary). The **wheel** scrolls `TAB_SCROLL_WHEEL_STEP` per notch (rolling toward you scrolls right. The fractions of a high-resolution wheel accumulate in `wheel_accum`). For **edge scrolling during a drag**, see 8.6
- A chevron that has reached the end does not move when pressed, is drawn faintly in `tab_disabled_text_color`, and shows no hover either. It is exposed to assistive technology as `UNAVAILABLE` (13)
- The routes where the selection changes (`set_current_sel` / `select_tab`) scroll with `scroll_into_view` until that tab enters the window. **`layout::recompute`, which rebuilds the placement, does not chase** — otherwise the position scrolled by hand would be rewound every time a background enumeration rewrites a caption. When the band widens and the overflow is resolved, `scroll_x` is rounded back to 0

---

## 6. Drawing specification

### 6.1 Flicker prevention

- Suppress `WM_ERASEBKGND` (return `LRESULT(1)`)
- In `WM_PAINT`, draw everything to an off-screen compatible DC and then transfer with `BitBlt` (double buffering)

### 6.2 Tab background

The background color is switched according to the selected and hover states.

| State | Color used |
| --- | --- |
| Selected | `tab_selected_bg` |
| Hovered (not selected) | `tab_hover_bg` (enters and leaves by interpolation from `tab_normal_bg`, #682) |
| Normal | `tab_normal_bg` |

A selected or hovered tab is drawn with **only the top edge rounded**.
Implementation: combine `CreateRoundRectRgn` and `CreateRectRgn` with `RGN_OR` and fill with `FillRgn`.

In high contrast (#905), the rounded corners are dropped and it is filled with right angles, and hover is shown not by a surface but by a 1px border of `hover_stroke`. Only the selected tab keeps its surface (`COLOR_HIGHLIGHT`) — because the background and the content layer become the same color, without a surface it would be impossible to tell which tab is selected.

### 6.3 Lower-edge separator

A 1px separator is drawn on the lower edge of a non-selected tab with `tab_separator_color`.
It is not drawn on the selected tab.

### 6.3.1 Color band (#1437)

A tab with `TabItem::color` set has a color band of height `3 * dpi / 96` (at least 1px) painted on its lower edge **after** the separator (covering the separator). It is drawn on the selected tab too. The color is the same fixed palette as tags (`TagColor`, with the effective color picked for light/dark by `tag_badges::palette_colorref`), and `TabColors::tab_accent` holds the resolved value. In high contrast the color band is not drawn (the name remains. The same handling as the color dot of a tag). So that color is not the only clue, the name for assistive technology is `"{caption}, {color name}"` (section 13).

### 6.4 Icon

Only when an `HICON` is set is it drawn with `DrawIconEx` (`DI_NORMAL`).

For a tab with `loading` set, the loading spinner (6.7) is drawn in the same `icon_rect` in place of the icon. The `HICON` is kept, so when the enumeration ends it returns to the original picture.

### 6.5 Text

- Font: the `HFONT` set by `apply_theme`
- Background mode: `TRANSPARENT`
- Drawing goes through `presentation::text_draw::draw_text` (not a direct call of `DrawTextW`)
- Drawing flags: `DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX`
- If the text is too long, the end is abbreviated with `…`

The text color is switched by the selection state.

| State | Color used |
| --- | --- |
| Selected | `tab_selected_text_color` |
| Normal | `tab_text_color` |

In light/dark the two have the same value, so a difference actually appears only in high contrast (#905).

### 6.6 Close button (×)

Two diagonal lines are drawn with `BeginPath / StrokePath`.

| State | Color used |
| --- | --- |
| Hovered | `tab_close_hover_color` |
| On the selected tab (high contrast only) | `tab_selected_text_color` |
| Normal | `tab_close_normal_color` |

They are evaluated from the top. To prevent the × of the selected tab from sinking into the selection surface in high contrast,
it is matched to the same color as the text on the selected tab (#905). In light/dark it stays the auxiliary color.

Pen width: `(dpi × 2 / 96).max(2)` px (2px at 96dpi)

**A locked tab (`TabItem::locked`, #1395) does not draw the ×, and draws a lock glyph in the same rectangle**
(Segoe Fluent Icons `U+E72E`, `glyph_icon::icon_font`) in the normal color (`tab_close_normal_color`).
The hover surface and the shift toward the warning color are not shown — pressing it does not close, so it is not made to look pressable.
The hit test follows the same rule, and `event_handler::hits_close_button` always returns false for a locked tab
(both the hover tracking and `WM_LBUTTONUP` pass through here). A left click on the lock selects the tab.
The source of the value is `Tab::attrs.locked`, pushed in by `Pane::sync_tab_locks` / `TabControlOperation::set_tab_locked`.

### 6.6.1 Drawing during a drag (#901)

While a drag reordering is in progress, `layouts` is not rebuilt, and the tabs are shown translated at drawing time.

- Tabs that are not grabbed are drawn at the positions repacked into "the order after the drop" (`drag::slide_offsets`)
- The grabbed tab is drawn with the movement amount that follows the pointer (`drag::clamp_offset`), **last** (on top of the other tabs)
- While grabbed, it is drawn as hover to lift it off the background. The hover of the × button is not shown

No indicator is drawn at the drop destination. The **gap** made by the repacking serves as that signal (even if a line were drawn, the floating tab following the pointer would overlap exactly on it and it would not be seen).

### 6.7 Loading spinner (#679)

For a tab whose directory is being enumerated (`Tab::in_flight_listing`, #533), an arc in the style of the Win11 ProgressRing is drawn in the icon area.

| Item | Value |
| --- | --- |
| Drawing area | The rectangle of `icon_rect` pulled inward by `TAB_SPINNER_INSET` |
| Line width | `TAB_SPINNER_THICKNESS × dpi / 96` (at least 1px) |
| Angle of the arc | 90° (`SWEEP_DEGREES`) |
| Rotation per frame | 24° (15 frames per rotation = 1.5 seconds) |
| Color | `tab_spinner_color` |

- Drawing is anti-aliased with GDI+ (`AaCanvas::draw_arc`). In environments where GDI+ cannot be used, it falls back to GDI's `AngleArc` (the direction of rotation may not match GDI+)
- Frame advance is by `SetTimer` (`TAB_SPINNER_INTERVAL_MS` = 100ms). When no loading tab remains, `KillTimer` is called and the frame number is returned to 0
- **When animation is disabled** (`SPI_GETCLIENTAREAANIMATION` is false), the timer is not set, and it is drawn as a still image of frame 0. If the acquisition fails, it falls to the enabled side (= the default)
- It also follows **changes** of the setting. `WM_SETTINGCHANGE` does not reach child windows, so the main window receives `SPI_SETCLIENTAREAANIMATION` and calls the `refresh_animation_setting()` of each tab bar from `LayoutController::refresh_animation_setting` (the loading state is not changed; only the timer is set again)

### 6.8 New tab (+) button (#679)

Modeled on the command bar's `AppBarButton` (#677), in the normal state it draws neither a border nor a fill, and is integrated with the band.

| State | Representation |
| --- | --- |
| Hovered | A rounded back plate of `tab_hover_bg` (`AaCanvas::fill_round_rect`, radius `TAB_CORNER_RADIUS`) |
| Hovered (high contrast) | A 1px border of `hover_stroke` (`FrameRect`) |
| Normal | No back plate |

The glyph is Fluent's `Add` (`E710`), drawn in `tab_text_color`. No `HICON` is made; the icon font (`glyph_icon::icon_font`) is placed in the center with `DrawTextW` as it is (the same as the breadcrumb chevron #676).

### 6.9 Chevrons for horizontal scrolling (#1257)

Only while overflowing, `ChevronLeft` (`E76B`) / `ChevronRight` (`E76C`) are drawn outside the window. The construction is shared with the + button (6.8) (`draw_bar_button`), and the hover back plate is also the same.

| State | Glyph color | Hover |
| --- | --- | --- |
| Can scroll | `tab_text_color` | With a back plate |
| Reached the end | `tab_disabled_text_color` | Not shown |

**The tabs are clipped to the window before being drawn** (`SaveDC` → `IntersectClipRect` → drawing → `RestoreDC`). The tab row continues beyond the window, so drawing without clipping would overlap the chevrons and the +. The GDI+ drawing surface (`AaCanvas`) inherits the clip of the HDC at the time of creation, so **set the clip before creating it** (setting it afterwards has no effect on the spinner's arc). The accessories of the band are drawn after removing the clip.

---

## 7. Color specification

It is managed by the `TabColors` struct and set from the theme via `apply_theme`. The actual values are not hard-coded;
`TabColors::from_tokens(&ColorTokens)` derives them from the color tokens (#671).

| Field | Originating token | Description |
| --- | --- | --- |
| `tab_selected_bg` | `layer_fill_default` (HC: `selection_fill`) | Background color of the selected tab |
| `tab_normal_bg` | `solid_background_base` | Background color of a non-selected tab |
| `tab_hover_bg` | `subtle_fill_secondary` | Background color of the hovered tab |
| `tab_text_color` | `text_primary` | Tab text color |
| `tab_selected_text_color` | `text_primary` (HC: `selection_text`) | Text color of the selected tab. Except in HC, the same value as `tab_text_color` |
| `tab_close_normal_color` | `text_secondary` | Normal color of the close button |
| `tab_close_hover_color` | `system_fill_critical` | Hover color of the close button |
| `tab_separator_color` | `divider_stroke_default` | Color of the lower-edge separator |
| `hover_stroke` | `hover_stroke` | Color of the 1px border that indicates hover in HC |
| `tab_spinner_color` | `accent_fill_default` (HC: `text_primary`) | Color of the loading spinner |
| `tab_disabled_text_color` | `text_disabled` | Color of a horizontal-scroll chevron that has reached the end (#1257) |
| `high_contrast` | `high_contrast` | Whether it is the HC color scheme (drops the rounded corners and the hover fill) |
| `tab_accent` | The tag palette (`tag_badges::palette_colorref`. HC: all `None`) | Color of the color band (#1437). In the order of `TagColor::ALL`. Looked up with `accent_for(color)` |

Where it is defined: `src/presentation/theme.rs` (the actual values of the tokens are in the [Theme specification](theme.md))

---

## 8. Mouse operations and events

### 8.0 The hit test of a tab is the single `tab_at` (#1257)

Hover, press, release, middle click, and `TabControlOperation::hit_test` (the "Close Tab" of the context menu) **all go through `event_handler::tab_at`**. There are 2 rules:

- On the accessories of the band (the + button #679 / chevrons #1257) is "not a tab"
- **Outside the window is also "not a tab"** — the placement continues beyond the window, so with a plain rectangle scan, tabs cut off by horizontal scrolling could be grabbed through the gaps of the accessories, and an invisible tab would be selected or closed

If the decision were written in each handler, omissions would recur as many times as there are entry points.

### 8.1 Tab selection (left click)

`WM_LBUTTONDOWN` records the pressed tab, and `WM_LBUTTONUP` confirms the selection when released on the same tab.

- If not on the close button → tab selection (send `AppMessage::TabSelected` to the parent)
- If on the close button → close the tab (send `AppMessage::CloseTab` to the parent)

`SetCapture` / `ReleaseCapture` prevents a missed release when dragging out.

The press and drag state are collected **before** `ReleaseCapture`. Releasing calls `WM_CAPTURECHANGED` synchronously, and its handler discards the press altogether as an abort (because it cannot tell it apart from the capture having been taken away).

### 8.2 Closing a tab (middle click)

`WM_MBUTTONUP` sends `AppMessage::CloseTab` to the tab under the cursor. The decision is the `tab_at` of 8.0, so nothing is closed on the accessories of the band or outside the window.

Even for a locked tab (#1395), the band sends `CloseTab`. The refusal and the warning toast are the job of the receiving side (`PaneLifecycleController::close_tab`),
so that `Ctrl+F4` and the right-click menu follow the same rule ([command specification](../operations/commands.md) (the "Lock tab" section)).

### 8.3 Hover

`WM_MOUSEMOVE` identifies the hovered tab, close button, + button and chevron, and redraws if there is a change.
To detect movement out of the window, `TrackMouseEvent(TME_LEAVE)` is registered, and `WM_MOUSELEAVE` resets the hover state.

The entering and leaving of hover are connected with a short fade rather than instantly (#682. Enter 167ms / leave 83ms). The redraw and the frame-advance timers (ID 3 = body, 4 = ×) are held by `WindowHoverFade`, so here the target is merely handed over. On reordering (`move_tab`) the fade is discarded along with it — the key is the display index, so if left, a different tab would vanish while glowing. For details see [Theme 5.5](theme.md).

The accessories of the band are decided **first**, and the hover of a tab is not raised on top of them (to prevent glowing twice at an overlapping position). A chevron that has reached the end does not move when pressed, so hover is not raised either.

### 8.4 Drag reordering of tabs (#901)

Holding the left button on a tab and moving beyond `SM_CXDRAG` / `SM_CYDRAG` starts a drag (`DragDetect` is not used. Internally it runs a message loop of its own, which would interrupt this bar's capture and drawing).

- The drop target is `drag::drop_index` (the one with the smallest distance to each slot's center). With "swap when you pass the other's center", the slots at the ends could not be reached when the widths differ
- The movement amount is rounded to **the intersection of the actual size of the tab row and the window** (`drag::clamp_offset`) = **the drop target is always visible**. Slots outside the window are reached by the edge scrolling of 8.6
- The bar **does not do the reordering itself**, and hands the drop target to the parent with `AppMessage::TabReordered`. The substance of the order is in `Pane::tabs`, and the parent swaps both the model and the bar at once with `move_tab`
- On `WM_CAPTURECHANGED` (the capture was taken away), **the press altogether** is aborted, not only the drag. If only the drag were discarded and the press left, it could resume when the pointer returned, and a `WM_LBUTTONUP` arriving as is would select / close the tab that was supposed to have been aborted

### 8.4.1 Drag to the opposite pane (#1417)

If the grabbed tab is carried over **the opposite pane's tab bar** and released, it is moved / duplicated across panes. The drop target is decided by the hit test of the other's band.

- On the **+ button** of the other's band → **duplicate** (the original tab remains. The insertion position is the same setting as for a new tab, `window.new_tab_position`)
- On anywhere else on the other's band → **move**. The insertion position is "in front of the tab whose center is to the right of the pointer" (`drag::cross_drop_slot`), and both ends can be reached even when the widths differ
- The substance is `tab_ops::transfer_tab`. It is the same merge point as the command and the right-click menu, and what is carried over (history, cursor, marks, scroll), the handling of locks, and the refusal for the last tab are as in the [command specification](../operations/commands.md) (the "Move / duplicate tab to the opposite pane" section)

The exchange between bands does not go through the parent; the grabbing side's band directly `SendMessage`s a private message to the other's band (the same division as the file drag's `NFTB_DRAG_OVER` (8.8): the other's rectangle and order are known only to the other's band).

- `NFTB_TAB_DRAG_OVER`: `lparam` is **the other's** client coordinates. The return value is the drop target (`0` = cannot drop / `1` = + / `i + 2` = slot `i`). As a side effect the other shows a marker — for a slot, a vertical line at the insertion position; for +, the hover look
- `NFTB_TAB_DRAG_LEAVE`: collapse the marker

The other's band is found with `WindowFromPoint` and is limited to one with **the same class (`NextFilerTabBar`) and the same parent**. Deciding by class alone would also pick up the band of another process's NextFiler (`new-window`), but notifications do not reach that pane.

While over the opposite pane's band, the grabbing side **stops the edge scrolling (8.6) and draws the grabbed tab back at its original position**. This is so that the band does not flow while carrying the tab out of its own band, and so that its own band does not appear to have a drop target. The reason no indicator is drawn for reordering (8.4) is that the grabbed tab overlaps the line; between panes the grabbed tab is not on the other's band, so the vertical line is seen as it is.

On release, **the other is queried again at the released point**, its marker is made to collapse, and then `AppMessage::TabDroppedOnPane` is sent to the parent. On the other routes by which a drag ends too (the capture was taken away, the button had been released, the press was discarded by tabs being added or removed), `NFTB_TAB_DRAG_LEAVE` is always sent to the other (`event_handler::abandon_cross_drag`). If even one is missed, the vertical line sits on the other's band for good.

### 8.4.2 Drag to the right edge of the list to make 2 panes (#1497)

In single-pane mode, if the grabbed tab is carried to **the right 1/4 of the list** (the list surface below the tab band, excluding the tree and preview) and released, it becomes 2 panes and that tab moves to the right pane.

- If the left pane has 2 or more, **move**; if it is the last one, **duplicate** (`tab_ops::split_transfer_mode`). Moving would leave the left pane empty, so the last one falls to "make 2 panes and open the same place"
- The substance is `tab_ops::split_tab_to_new_pane`. After making 2 panes with `LayoutController::set_pane_mode`, it carries with the same `transfer_tab` as 8.4.1, and closes the provisional tab that `set_dual_mode` made (the left's current location) without recording it (`close_tabs_unrecorded`. It is not pushed onto the closed tab history). What is carried over and the handling of locks are the same as 8.4.1
- It accepts only the right edge. The left and right of the panes are fixed by ID (`TAB_CONTROL_1` / `LIST_VIEW_2` …), and a new pane always appears on the right. The width is not halved so that a drag that merely slid down from the band with the intent of reordering is not taken as making 2 panes
- It does nothing in the 2-pane state (between panes it is 8.4.1, band to band)
- The provisional tab is closed right after it is made, so its enumeration (and the re-enumeration of all panes and the re-attachment of watches that `set_dual_mode` runs) is discarded. On a NAS or the cloud the round trip is wasted, but the result is discarded by `view_id`, so correctness is unaffected. To avoid it, an entry that passes the initial tab to `set_dual_mode` would be needed

The rectangle of the list surface exists only outside the band (the layout of the main window), so unlike 8.4.1 **the parent holds the decision**.

- On every `WM_MOUSEMOVE` during a drag (except while over the opposite pane's band), the band synchronously sends `AppMessage::TabSplitHover { screen_pt }` to the parent. It is also sent over the band or in the 2-pane state, but the parent's decision narrows to the single-pane state and the list surface (below the tab band), so there it is not a drop target. If it is a drop target, the parent shows a translucent marker over the range that the new pane's list would occupy (by the same expression as the right pane: from the pane boundary + margin to the right edge, below the tab band) and returns `LRESULT(1)`; otherwise it removes the marker and returns `0`, and the band keeps the answer in `TabDrag::split`
- On release, after the decision of 8.4.1, **the parent is asked again at the released point** before `AppMessage::TabDroppedToSplit` is sent (looked at before reordering. A point outside the band is rounded to an end slot in reordering). The parent passes through the same decision (`tab_ops::split_drop_preview`) once more before executing. The decision for the display (marker) and for the execution is this single function
- While over a drop target, as over the opposite pane's band, edge scrolling is stopped and the grabbed tab is drawn back at its original position (`TabDrag::is_carried_out`)
- The zone and the range are `MainWindowLayout::split_drop_zone` / `split_preview_rect`. The list surface is a value kept in `LayoutState::pane_content_rect` at every layout, and is subtracted from the same numbers as the pane layout (calculating it separately would make the marker and the actual pane drift apart)

The marker (`components/split_drop_overlay.rs`) makes an owned `WS_POPUP` translucent with `WS_EX_LAYERED`, and does not take the mouse thanks to `WS_EX_TRANSPARENT` and `HTTRANSPARENT`. It is laid over the list's child window, so it cannot be drawn by the parent's `WM_PAINT`. In high contrast it is not filled and only a border is drawn (the inside is cut out with a color key).

**The marker is removed on every route by which the drag ends** (`event_handler::abandon_cross_drag`). This is also called while the parent holds `&mut WindowState` (`TabControl::forget_press`), so the marker's window is held only one per thread, and is removed directly with the free function `split_drop_overlay::hide`, which does not look at `WindowState`. Sending to the parent would overlap the exclusive references.

### 8.5 New tab (+ button, #679)

If `WM_LBUTTONDOWN` is on the + button, `pressed_new_tab` is set, and **no tab is grabbed** (it is not made the starting point of a drag). If `WM_LBUTTONUP` is on the same button, `AppMessage::NewTab` is sent to the parent. If released at a position off the button, or if the capture was taken away, the press is folded and nothing fires. The chevrons (#1257) are treated the same way, and it is sent only when released on the chevron that was pressed (there is no notification to the parent, and it completes within the band).

### 8.5.1 New tab in the background (#1418)

**Middle-clicking** a folder in the list or tree opens that folder as a new tab in the background. The right-click menu "Open in New Tab" (list, tree, and breadcrumb segments (#1714)) and the command `open-in-new-tab` take the same route (`tab_ops::open_path_in_background_tab`). For details, see the [command specification](../operations/commands.md) (the "Open in new tab" section).

There are 2 differences from the point of view of the tab bar.

- **It does not move the selected tab (`set_current_sel`).** The band merely gains one tab at the end, and the emphasis stays on the current tab
- **It does not submit an enumeration at the moment of creation.** The spinner (§6.7) does not turn until switching to that tab. Because the 3 switching routes (`Ctrl+PageUp`/`PageDown`, a click on the band, and closing a tab) all call `refresh_pane` after the switch, loading first runs there

When the setting `window.new_tab_find_existing = "pane"` (#1712) is enabled, **if that pane already has a tab at the same place, no new tab is made and it switches to that tab**. From the band, not a single tab is added, and only the selection (`set_current_sel`) moves. The switch itself passes through `tab_ops::activate_tab`, shared with `Ctrl+PageUp`/`PageDown`, so the swapping of visibility, re-enumeration, re-attachment of watches and Panel notification follow exactly the same procedure as a real tab switch. Only the handling of focus differs, and **only when the list hidden by the switch had the focus** is it placed again (a middle click can be pressed with the hand left on the tree or address field, so unlike a switch by keys it does not pull focus to the list).

Where a new tab enters the band follows the setting `window.new_tab_position` (#1994). The default is the end, and
they accumulate at the right edge of the band. When `"adjacent"` is chosen, it is inserted to the right of the active tab, and
**the ones opened in succession from the same tab line up to the right in the order opened** (inserting next to it every time would reverse the order, so
a chain is kept that inserts successively next to the tab inserted just before). The chain is not divided by entry point, so even if a middle click,
`Ctrl+Insert` and duplication are mixed, the order opened is preserved. The band's selection (`selected_index`) and
the right-click menu's target (`menu_target`) shift back by 1 to follow if the insertion position is at or below that index
— `TabControlOperation::insert_tab` shifts them according to the insertion position, so even when inserting somewhere other than the end,
the selection and the menu target never move to a different tab.

### 8.6 Edge scrolling during a drag (#1257 × #901)

If the grabbed tab is carried outside the window, the band keeps scrolling by `WM_TIMER` (`TAB_DRAG_SCROLL_INTERVAL_MS`). It progresses even while the pointer is still, so `TabDrag::pointer_x` holds the most recent cursor position.

- `TabDrag::origin_x` is in **tab-row coordinates** (client coordinates + the `scroll_x` at that time). With client coordinates as they are, only the grabbed tab would flow away together with the band, by the amount the placement shifted left due to the scrolling. With tab-row coordinates the scrolling is added directly to the movement amount, cancels out the shift of the placement, and the tab stays under the pointer
- The timer is matched to the situation by `sync_drag_scroll_timer`. **It is called on every route that changes the drag state or the pointer position** (release, loss of capture, `forget_press`). If left set, the band would keep moving even though nothing is grabbed
- When the end is reached (it cannot scroll any further), the timer is folded. Carrying toward the opposite side sets it again

### 8.7 Wheel (#1257)

`WM_MOUSEWHEEL` is specified to reach the window with the focus, but **the tab bar has no route by which `set_focus` is called and does not hold focus**. A handler written on the bar side would never be reached, so the message loop (`run_message_loop` of `ui_thread.rs`. #798) redirects the destination with `tab_control::retarget_wheel`.

- It redirects **only when under the cursor is the tab bar (the result of `WindowFromPoint` is the class `NextFilerTabBar`)**. Making all controls hover-first would change the meaning of the existing routes, including edit fields and combos (that is a separate decision)
- The bar side's `handle_mouse_wheel` derives the scroll amount and the fraction (`wheel_accum`) with `scroll::wheel_delta`

### 8.8 File drag and tabs (auto-switch #1498 / direct drop #1730)

If you stay **700ms** over a tab while dragging a file, it switches to that tab (#1498), and if you release over a tab, the transfer goes to the folder that tab has open (#1730). The length is `constants::drag::SPRING_DELAY_MS`, shared with the list's spring-loading (#590 / #902). **Having both causes no trouble** — switching by dwelling is for "selecting a row at the destination and dropping", and the direct drop is for "handing over the whole folder", and Explorer / Files likewise have both.

The roles are divided into 2 tiers.

- **The COM side (`itemviews/external_drop_target.rs`)** … The **same implementation** as the list and tree, with "the band surface" (`DropSurface::TabBar`) handed to it. It checks "whether it is a file drag" (`CF_HDROP`, or a virtual drag originating from its own instance #597. So that a text drag from a browser does not make the tab jump), and passes the passing position to the band by the private messages `NFTB_DRAG_OVER` / `NFTB_DRAG_LEAVE` (`WM_USER + 0x100 / 0x101`, `lparam` is the band's client coordinates)
- **The band side (`event_handler.rs`)** … the hit test, the measurement of dwelling, and the notification to the parent

By this division, both the internal drag (#589 / #597) and the drag from Explorer (#588) ride **the same single route via OLE**, and also **in in-app verification where an OLE drag cannot be synthesized, `NFTB_DRAG_OVER` can be driven by Sending it from outside** (the same construction as the list merging external D&D into `ILVM_DRAG_OVER`).

**The hit test is not taken out of the band.** `NFTB_DRAG_OVER` returns "the tab under that point" as its return value, and the COM side merely translates it into the destination (`DropDestination::Tab`). The encoding is `None` = `0` / tab `i` = `i + 1` — `LRESULT(0)` is also a value that can be read as "not handled", so if the index were returned plainly, **only a drop onto the first tab would stop working**.

The decision of whether it is allowed and the submission pass through exactly the same gatekeeper as the list and tree (`evaluate_drop` → `submit_transfer`). The right-drag menu (#590), the virtual drag (#597), and the suppression of double deletion by returning `COPY` to the source even on a move are also held by one implementation rather than written in again for each surface. For how places that cannot be a destination (archives, pseudo roots, search result tabs) are sorted out, see [listview.md](listview.md) ("How the destination is pointed at").

**The target of dwelling and the destination of a direct drop are different things.** The former excludes the selected tab (see below), and the latter includes it — dropping onto a visible place is a meaningful operation, and if meaningless, the gatekeeper forbids it with `Redundant` and shows the forbidden cursor.

The rules of auto-switching are 4.

- The target decision is the band's only hit test `tab_at` (8.0). It does not switch on the + button or the chevrons or outside the window
- **The selected tab is not a target.** Besides there being nowhere to switch to, this serves as the stop that "once switched, it never fires again there" (because switching makes that tab the selected one)
- The timer is set again **only when the dwelling target changes**. `SetTimer` with the same ID restarts the count, so setting it again at every `DragOver` would never fire as long as the pointer jitters. The firing side is one-shot (it is a periodic timer, so it is folded once taken out)
- Hover is shown during dwelling. During an OLE drag neither `WM_MOUSEMOVE` nor `WM_MOUSELEAVE` reaches this band, so the entering and leaving of hover move only by `NFTB_DRAG_OVER` / `NFTB_DRAG_LEAVE`
- The dwelling target is a display-order index, so **it is discarded before and after tabs are added, removed or reordered** (`forget_press`). If carried over, 700ms later a different tab not under the cursor would come to the front. It is the same rule as the press (8.4), but this one occurs even when a background job merely closes one tab, without waiting for the release
- **At firing, the point that was being dwelled on is redrawn and checked.** Caption updates (`set_item_text`), resizing and DPI changes do not involve tabs being added or removed, so they do not pass through `forget_press` and only the placement moves, and if the pointer is still the next `DragOver` does not come either. Trusting only the index would lead to the same accident. If it has drifted, it is counted afresh as dwelling at that point, and **the emphasis is also redrawn at the same point** (the premise for reaching this branch is that the pointer is still, so the self-repair by the next `NFTB_DRAG_OVER` cannot be counted on). It is the same form as the list's spring (`on_spring_tick` checks "whether the target is still a folder row" before navigating)

The substance of the switch is on the parent side (`tab_ops::switch_tab_for_drag_hover`), and it keeps the same 2 things as the list's spring navigation (#902). It **does not switch the active pane** (a drag with a selection-derived source reads the active pane's selection at the time of the drop, so switching would transfer another pane's selection), and **it freezes the source with `FileOperationController::freeze_drag_source` before switching** (the switch hides that list, so without freezing the selection-derived source would be lost). Therefore the merge point is not a click on the band (`AppMessage::TabSelected` → `on_tab_selected`. That one also switches the active pane) but `tab_ops::activate_tab`. Focus is "placed again only when the list hidden by the switch had it" (`TabFocus::KeepUnlessHidden`) — because during a drag the pointer is the main thing in the operation.

The manual internal D&D (the fallback when neither OLE `IDataObject` could be made) is driven by mouse capture and does not go through OLE, so it rides neither on auto-switching nor on the direct drop.

**Drop description (#2745).** While pointing at a tab that is allowed, "Move to / Copy to / Create shortcut in (tab heading)" is shown beside the cursor (`CFSTR_DROPDESCRIPTION`. For the mechanism and the conditions under which it appears, see the item of the same name in [folder_bar.md](folder_bar.md)). This is because the short band is covered by the shell's drag image and hover cannot be seen. The destination name is **the heading the band is currently displaying** (`TabControlOperation::caption`. The custom name, #1437, if there is one), and `Tab::get_name` is not called — that one queries the shell for the display name, so calling it at every `DragOver` would freeze on a tab that opened an unreachable NAS. It is the same receiving port as the list and tree, so the rules (not shown when forbidden, not shown during a right drag, remove only the description it wrote itself) are also common.

### 8.9 Right-click menu (#1734)

Right-clicking a tab shows a menu that targets **the tab that was pressed**. Its contents are "New Tab / Duplicate Tab / Move Tab to Other Pane / Copy Tab to Other Pane (#1417. Dimmed for a single pane and for moving the last tab) / Lock Tab (#1395. The lock of the pressed tab is shown by a check) / Rename Tab… / Tab Color ▸ (#1437. "None" and 7 colors, with the current color of the pressed tab's place shown by a check. Neither appears on the margin) / Close Tab / Close Other Tabs / Close Tabs to the Left / Close Tabs to the Right / Reopen Closed Tab (#1343) / Save Tab Set… / Open Tab Set… (#1396. Neither depends on the pressed tab, and they also appear on the margin)", and at the end are lined up user commands (#1440) with `context_menus = ["tab"]` written. "Reopen Closed Tab" is dimmed if the record of closed tabs (`PaneManager::closed_tabs`) is empty, and when pressed it opens into **the pane of the pressed bar** ([command specification](../operations/commands.md) (the "Reopen closed tab" section)).

**This band handles neither `WM_RBUTTONDOWN` nor `WM_CONTEXTMENU` itself.** The default processing (`DefWindowProc`) generates `WM_CONTEXTMENU` from `WM_RBUTTONUP` and forwards it to the parent. The band is a direct child of the main window (`main_window_initializer`), so it arrives with `hwnd_target` = the band at **the same entry** as the list, tree and column header (`MainWindowActions::handle_wm_context_menu`). The assembly is `main_window_actions::show_tab_context_menu`.

There are 4 conventions:

- **The target is the pressed tab, and the active tab is not substituted.** The hit test is `TabControlOperation::hit_test` (= `tab_at`. It passes the gate of 8.0, so a tab scrolled out of the window does not become a target). How it is decided itself is `context_menu_target`, shared with the list and tree
- **It activates neither the pane nor the tab.** The menu carries the target (pane number and display index) explicitly, so there is no reason to move the visible state in order to open it. The reason a right click on the list activates the pane is that the items there act by looking at the "active pane"
- **The drop destination is not routed through `WM_COMMAND`.** `WM_COMMAND` can carry only an id, and every existing entry of `tab_ops` takes the active tab as its basis. The order, the dimming and the destination are all drawn from the single table `main_window_actions::TAB_MENU_ITEMS`, and when pressed they are handed to the parent together with the pressed tab via `AppMessage`
- **The pressed tab is carried by identity (`Tab::view_id`), and the display index is looked up again after closing** (`tab_index_of`). While the menu is open, the modal loop dispatches `AppMessage`, so if the order moves in the meantime, the index at the time of opening points to a different tab — the auto-close of #1991 (`DirWatcherController::apply_fallback` → `close_gone_tab`) starts from the **asynchronous result** of a watch event and an existence check, and does not wait for user input. If the pressed tab has been closed, **nothing is done** (aborting is more correct than targeting a different tab)
- **The dimming and the "target actually closed" are drawn from the same function** (`tab_ops::close_range_targets`). This menu does not pass through `WM_INITMENUPOPUP`, so there is no room for the enabled / disabled state to be corrected after pressing
- **A marker is shown on the target tab** (`TabControlOperation::set_menu_target`). It is a round trip of setting it just before the menu opens and clearing it just after it closes, and while set, that tab is drawn **in the hover look even if the pointer has left** (`renderer::tab_hover_alpha`). The marker is held as a display index, as is the selection (`selected_index`), so `insert_tab` / `delete_tab` / `move_tab` make it follow alongside the selection — the auto-close of #1991 reduces tabs while the menu is open, so if left in place the marker would move to a different tab, and the only target display of a destructive item would differ from the actual target. **Only when the target itself disappears is it dropped without shifting to a neighbor** (the command side looks it up again by `view_id` and "does nothing if gone", so shifting would make an unrelated tab glow as the target of an operation in which nothing happens). The design neither selects nor activates, so without this, at the moment of choosing "Close other / left / right tabs" there would be nothing at all on the screen showing which tab is the basis — because the pointer's hover is erased by the `WM_MOUSELEAVE` that arrives when the popup takes the capture. It is cleared in the same way when closed without a choice (the `act` of `popup_host::with_state` is called even without a selection). When the selected tab is pressed the look does not change, but there the emphasis of the selection itself serves as the marker

On the margin with no tab (including beside the + button and the scroll buttons), it becomes a separate menu of only the 4 of "New Tab", "Reopen Closed Tab", "Save Tab Set…" and "Open Tab Set…" (those for which `TabMenuEffect::needs_tab` is false). Not a single item that takes the pressed tab appears, and the user-command band is not lined up either (there is no tab to be the target, and substituting the active tab would run an external process at a place that was not pressed). The narrowing of what is listed is done by `TabMenuEffect::needs_tab` itself, so there is no room for "whether to show it on the margin" to be held in a separate flag and drift. It is the same line as the tree margin (#1752).

From the keyboard (`Shift+F10`) it is **not reachable for now**. The band has an implementation of `TabControlOperation::set_focus`, but it has not a single caller (the redirecting of the wheel by `retarget_wheel` is for the same reason, 8.7), and a window that cannot hold focus is not the destination of a keyboard-originated `WM_CONTEXTMENU`. So that it does not break silently when focus is given in the future, only the form of passing the active tab to the shared `context_menu_target` has been aligned.

---

## 9. Notification messages to the parent window

The parent window (the main window) is notified **synchronously** by `send_app_message` (`SendMessageW`).
The transport is the single `WM_APP_DISPATCH`, and the value is contained in a variant of `AppMessage` (`WPARAM` is unused).

| Message | Payload | Timing |
| --- | --- | --- |
| `AppMessage::TabSelected` | `{ pane_index, tab_index }` | A tab was selected by a click |
| `AppMessage::CloseTab` | `{ pane_index, tab_index }` | Closed by a × click or a middle click |
| `AppMessage::TabReordered` | `{ pane_index, from_index, to_index }` | A tab was reordered by a drag (#901) |
| `AppMessage::TabDroppedOnPane` | `{ from_pane, tab_index, to_pane, target }` | A tab was released on the opposite pane's band (#1417. `target` is a duplicate for +, and a move there for a slot) |
| `AppMessage::NewTab` | `{ pane_index }` | The + button was pressed (#679) |
| `AppMessage::TabDragHoverSwitch` | `{ pane_index, tab_index }` | A file drag stayed over a tab for 700ms (#1498) |
| `AppMessage::TabSplitHover` | `{ screen_pt }` | During a tab drag, being carried outside the band (over the list) (#1497). **Sent synchronously**; if it is a drop target for making 2 panes the parent shows a marker and returns `1`, otherwise it removes the marker and returns `0` (8.4.2) |
| `AppMessage::TabDroppedToSplit` | `{ from_pane, tab_index, screen_pt }` | A tab was released at the right edge of the list (the drop target for making 2 panes) (#1497. 8.4.2) |
| `AppMessage::TabMenuCommand` | `{ pane_index, tab_index, action }` | In the right-click menu, duplicate / range close / lock / move or duplicate to the opposite pane (#1417) / tab rename or color (#1437) was chosen (#1734) |
| `AppMessage::ReopenClosedTab` | `{ pane_index }` | "Reopen Closed Tab" was chosen in the right-click menu (#1343) |

- `pane_index`: the index of the pane (0 = left/single, 1 = right)
- `tab_index`: the index of the tab
- `to_index`: the insertion position relative to **the row after removing `from_index`** (the same convention as `Vec::remove` → `Vec::insert`)

The sender of `TabMenuCommand` and `ReopenClosedTab` alone is not the band but `main_window_actions::show_tab_context_menu` (after the menu is closed). `ReopenClosedTab`, like `NewTab`, carries only the pane without depending on the pressed tab, and the receiving side flows it into `tab_ops::reopen_closed_tab`. `tab_index` is **the pressed tab**, not the active tab. The menu's "New Tab" and "Close Tab" merge into `NewTab` / `CloseTab`, which already carry the same target (8.9).

`NewTab` specifies the pane of the bar that was pressed (not the active pane). The receiving side flows it into `tab_ops::open_new_tab_in_pane` and opens a new tab — the same route as `Ctrl+Insert`. The place to open follows the setting `window.new_tab_location` (#1261. Settings dialog "Navigation › Tabs"), and by default is the pane's current path, or `home://` if the setting is "Home".

The notification is sent after dropping the borrow of the state. This is because the parent reads and writes the bar inside this synchronous notification (swapping the tab contents, reordering).

`pane_index` is calculated from the control ID with `ctrl_id_to_pane_idx` (`TAB_CONTROL_1` → 0, `TAB_CONTROL_2` → 1).

---

## 10. DPI scaling

All dimension constants are defined in logical pixels relative to 96dpi.
At drawing and layout calculation time they are converted with `scale(px) = px * dpi / 96`.

For updating the DPI, calling `set_dpi(dpi)` performs `layout::recompute` + a redraw. The placement is rebuilt by the same function when the band's width changes (`WM_SIZE`) — because the width affects the amount of tab compression (5.1).

The + button (#679) is not included in `layouts`, so apart from the recalculation of `set_dpi`, the derivation at the time of use (`new_tab_button::rect_for`) receives `dpi` and follows.

---

## 11. The `TabControlOperation` trait (public API)

| Method | Description |
| --- | --- |
| `get_handle()` | Returns the window handle (`HWND`). The position and size are given by `windows/pane_layout/{dual,single}.rs` passing this handle to `DeferWindowPos` (one-batch placement. The control-side `resize()` was abolished in #1194) |
| `set_focus()` | Moves the focus |
| `invalidate()` | Schedules a redraw |
| `insert_tab(index, text, icon)` | Inserts a tab at the specified position. Transfers ownership of the icon |
| `delete_tab(index)` | Deletes the specified tab. Releases the icon with `DestroyIcon` |
| `move_tab(from, to)` | Moves a tab (#901). `to` is the insertion position relative to the row excluding `from`. The selected tab follows by identity, not by index |
| `set_item_text(index, text)` | Changes the caption of a tab |
| `set_tab_icon(tab_index, icon)` | Swaps the icon of a tab. Releases the old icon |
| `set_tab_loading(tab_index, loading)` | Sets the tab's "loading" (#679). Redraws and sets the timer again only when the value changes |
| `set_tab_locked(tab_index, locked)` | Sets the display state of the tab lock (#1395). A tab with it set draws a lock in place of the × and does not set the × hit test |
| `set_tab_color(tab_index, color)` | Sets the color band of a tab (#1437). Redraws only when the value changes |
| `refresh_animation_setting()` | Rereads the animation setting and re-adjusts the spinner's rotation (#679). Does not change the loading state |
| `get_current_sel()` | Returns the index of the selected tab (`None` if none) |
| `set_current_sel(index)` | Changes the selected tab programmatically |
| `apply_theme(theme, font)` | Applies the theme and font and recalculates the layout |
| `set_dpi(dpi)` | Updates the DPI and recalculates the layout |
| `hit_test(pt)` | Returns the tab index from client coordinates. The decision goes through the same `tab_at` (8.0) as inside the bar, so on the accessories of the band and outside the window it is `None` |
| `set_menu_target(index)` | Sets / clears the tab that the right-click menu targets (#1734, 8.9). Only `show_tab_context_menu` calls it, a round trip passing `Some` just before opening and `None` just after closing. It is cleared even when closed without a choice |
| `apply_accessible_name()` | Reapplies the name for assistive technology in the current locale (#1667). The default is a no-op |

---

## 12. Resource management

- The tab's `HICON` is owned by `TabControl`, and `DestroyIcon` is called when it is no longer needed
- The `Drop` implementation zero-clears `GWLP_USERDATA`, stops the timers of the spinner (#679), the hover fade (#682. 2 of them, the tab body and the ×, timer IDs 3 / 4), the drag edge scrolling (#1257) and the auto-switching (#1498), removes the `IDropTarget` with `RevokeDragDrop`, releases all icons, and then calls `DestroyWindow`
- GDI objects (brushes, pens, regions, bitmaps) are created inside the drawing function and released after use with `DeleteObject` / `DeleteDC`
- The spinner's timer is dropped "when no loading tab remains at all". This includes the case where closing a tab makes the last one disappear

---

## 13. Exposure to assistive technology (#1222)

It responds to `WM_GETOBJECT` (`OBJID_CLIENT`) and exposes items via the common provider of `accessibility::bar`. The bar's own role is `ROLE_SYSTEM_PAGETABLIST`.

| child id | Item | Role | Default action |
| --- | --- | --- | --- |
| 1..=N | The tabs in display order | `ROLE_SYSTEM_PAGETAB` | `acc-action-switch` (Switch) |
| N+1 | The new tab (+) button (#679) | `ROLE_SYSTEM_PUSHBUTTON` | `acc-action-press` (Press) |
| N+2 / N+3 | The horizontal scroll ◀ / ▶ (#1257, only while overflowing) | `ROLE_SYSTEM_PUSHBUTTON` | `acc-action-press` (Press) |

- **The order is built in one place, `accessible::item_actions`.** If the enumeration (`snapshot`), the default action and the count (`BarSignature::item_count`) were written separately, a drift of the form "meant to select the last tab but the + is pressed" would occur
- A tab protruding from the window is reported as `STATE_SYSTEM_OFFSCREEN`. **The visibility of a tab is decided not by the client rectangle but by "client rectangle ∩ window"** (`visible_band`) — a tab scrolled left and gone behind a chevron is within the client rectangle, but drawing is clipped by the window so it is not visible. While tab width compression (5.1) is in effect there is no protrusion, so what is actually reported is only when it has switched to horizontal scrolling (5.3), and it **comes and goes with each scroll**. The + button and the chevrons are outside the window, so their visibility is judged by the client rectangle
- A chevron that has reached the end is `STATE_SYSTEM_UNAVAILABLE`. It conveys to assistive technology, to the same extent as the look (dimmed), that it does not move when pressed
- The name of a color-coded tab (#1437) is `"{caption}, {color name}"` (`accessible::tab_display_name`). The change-detection digest folds the caption and the color (`tab_digest_key`), so even a change of only the color emits `EVENT_OBJECT_REORDER` and assistive technology rereads the name
- A tab does not hold per-item keyboard focus, so **the selected tab = the focus position** is assumed (the same as Explorer's tabs)
- Change notification derives the current value after every message, compares it with the previous value, and sends `NotifyWinEvent`. `BarSignature::states` folds **the reported values themselves** (the visibility of each tab and whether the chevrons can scroll, `item_states`), so a plain resize or width compression does not stream out, and a notification is emitted only when the look has actually changed
