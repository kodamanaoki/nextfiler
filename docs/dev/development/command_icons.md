# In-House Icons for Commands

The icons of the command bar (#677) are, in principle, drawn with Segoe Fluent Icons font glyphs.
For commands that cannot be expressed with a Fluent glyph, or whose picture would overlap an existing one (the inventory of #2606),
we attach icons we drew ourselves (#2607). This document summarizes their originals, how to draw them, their provenance and license,
and how to add one.

---

## The originals and the drawing route

| Item | Location |
| --- | --- |
| The original (SVG, one file per command) | `assets/icons/commands/<command name>.svg` |
| The constants of the tags (code points) | The end of the `glyph` module in `src/presentation/glyph_icon.rs`, "Custom icons (#2607)" |
| The correspondence table of tags and originals | `glyph_icon::CUSTOM_ICONS` (embedded in the exe with `include_bytes!`) |
| Assignment to commands | The `glyph` of each command in `command_registry.rs` |

**A custom icon flows as the same `u16` as a font glyph.** U+E500 to E57F, for which neither Segoe Fluent Icons nor Segoe MDL2 Assets
has a glyph, is made a reserved band (`glyph_icon::CUSTOM_RANGE`), and those numbers are used as
tags. Only `draw_glyph_dib`, which produces the glyph's drawing result (coverage = grayscale), looks at the tag and
dispatches to the SVG (`resvg`), so the coloring after that, the color when disabled, the high-contrast color, and the DPI-dependent
canvas dimensions all ride on exactly the same formulas as font glyphs.

- The command bar (`render_hicon`) and menus with icons (`render_menu_bitmap`) go through
  `draw_glyph_dib`, so they can draw custom icons as they are.
- The owner-drawn popup menu (#853) draws the glyph directly with `DrawTextW`, so it dispatches with `glyph_icon::is_custom`
  and places an `HICON` (`draw_glyph` in `popup_menu/render.rs`). **When you flow a command's glyph into a place that draws
  glyphs directly with `icon_font`, the same dispatch is needed** (drawn with the font, it would be blank).
- As with font glyphs, an SVG is drawn at the recommended sizes (16 / 20 / 24 / 32px, `round_size`) and
  placed at the center of the canvas. The drawn coverage is cached per `(tag, px)`.

The free space in the reserved band was measured in 2026-10 on both fonts of the development machine (Windows 11). Drawing looks up the correspondence table first, so
even if a future font adds a glyph to this band, the picture does not change.

---

## Conventions for drawing

- `viewBox="0 0 16 16"`, stroke width `1`, `stroke-linecap` / `stroke-linejoin` set to `round`, no fill.
  Put vertical and horizontal lines at `.5` coordinates so they land on pixels at 16px (at 20 / 24px they are non-integer multiples,
  so they blur slightly more than font glyphs).
- **Do not use color.** Drawing takes only the coverage (alpha), and the color is applied from the theme. The original's
  `stroke="#000"` is only for visual checking.
- Make them monochrome line drawings that look natural lined up next to Segoe Fluent Icons. Share parts where possible
  (checkbox, left and right panels, drive, tag, Recycle Bin, tab).
- **Draw pairs as pairs** (left and right rotation, single pane / dual pane display, the direction of pane sync,
  the direction of copying marks, split / join, mount / unmount).
- It must be distinguishable from pictures already in use. The ⓘ is used by "Change Attributes" in the right-click menu, DockLeft by
  "Open in Other Pane", the Recycle Bin picture by "Delete" and "Empty Recycle Bin", and the folder picture by
  "New Folder".

---

## List

The "meaning to express" is the description in the inventory of #2606 (the comment on #2607), and corresponds to the prompt used when drawing.

| Command | Constant (`glyph::`) | Tag | Picture |
| --- | --- | --- | --- |
| `split` | `SPLIT` | U+E500 | One document is cut apart into 3 pieces (the pair of join) |
| `information` | `INFORMATION` | U+E501 | A sheet with tabs (shell properties. The ⓘ is used by changing attributes) |
| `sync-to-other` | `SYNC_TO_OTHER` | U+E502 | Two panels + a right-pointing arrow |
| `sync-from-other` | `SYNC_FROM_OTHER` | U+E503 | Two panels + a left-pointing arrow |
| `mark-invert` | `MARK_INVERT` | U+E504 | A checked and an empty checkbox + a swapping arrow |
| `mark-restore` | `MARK_RESTORE` | U+E505 | A checkbox + a return arrow |
| `mark-same-extension` | `MARK_SAME_EXTENSION` | U+E506 | A checkbox + a wildcard (*) |
| `mark-same-basename` | `MARK_SAME_BASENAME` | U+E507 | A checkbox + the "A" of a name |
| `mark-copy-to-other` | `MARK_COPY_TO_OTHER` | U+E508 | A checkbox + a right-pointing arrow |
| `mark-copy-from-other` | `MARK_COPY_FROM_OTHER` | U+E509 | A checkbox + a left-pointing arrow |
| `compare-mark` | `COMPARE_MARK` | U+E50A | A check in each of the left and right panels |
| `find-empty-folders` | `FIND_EMPTY_FOLDERS` | U+E50B | An empty folder + a magnifying glass |
| `rotate-image-left` | `ROTATE_IMAGE_LEFT` | U+E50C | An image + a counterclockwise arrow (the mirror image of rotate right) |
| `rotate-image-right` | `ROTATE_IMAGE_RIGHT` | U+E50D | An image + a clockwise arrow (the mirror image of rotate left) |
| `sort-similar` | `SORT_SIMILAR` | U+E50E | One line branching into two folders |
| `compare-files` | `COMPARE_FILES` | U+E50F | Two documents side by side |
| `find-duplicates` | `FIND_DUPLICATES` | U+E510 | Two overlapping documents + a magnifying glass |
| `open-terminal-admin` | `OPEN_TERMINAL_ADMIN` | U+E511 | A terminal + a shield |
| `mount-as-drive` | `MOUNT_AS_DRIVE` | U+E512 | A folder + a downward arrow + a drive |
| `unmount-drive` | `UNMOUNT_DRIVE` | U+E513 | A folder + an × + a drive (the pair of mount) |
| `clear-tags` | `CLEAR_TAGS` | U+E514 | A tag + an × |
| `new-temporary-tag` | `NEW_TEMPORARY_TAG` | U+E515 | A tag + a plus sign |
| `recycle-bin` | `RECYCLE_BIN` | U+E516 | A box + a circulating arrow (to tell it apart from the delete Recycle Bin) |
| `open-virtual-trash` | `OPEN_VIRTUAL_TRASH` | U+E517 | A box + a cloud |
| `undo-history` | `UNDO_HISTORY` | U+E518 | A return arrow + a list |
| `join` | `JOIN` | U+E519 | One document with a remaining seam (the pair of split) |
| `single-pane` | `SINGLE_PANE_VIEW` | U+E51A | One panel with no divider (the pair of dual pane) |
| `dual-pane` | `DUAL_PANE_VIEW` | U+E51B | Two separated left and right panels (the pair of single pane. `DUAL_PANE` is "Open in Other Pane") |
| `open-in-new-tab` | `OPEN_IN_NEW_TAB` | U+E51C | Two tabs side by side + a plus inside the body |
| `reopen-closed-tab` | `REOPEN_CLOSED_TAB` | U+E51D | Two tabs side by side + a return arrow inside the body |
| `toggle-nav-sync` | `TOGGLE_NAV_SYNC` | U+E51E | Two panels + a chain |
| `toggle-tree` | `TOGGLE_TREE` | U+E51F | Hierarchy branch lines and nodes |
| `toggle-subfolders` | `TOGGLE_SUBFOLDERS` | U+E520 | Staggered rows → one aligned column |
| `toggle-global-hide` | `TOGGLE_GLOBAL_HIDE` | U+E521 | An eye + a pause |
| `toggle-held-filter` | `TOGGLE_HELD_FILTER` | U+E522 | A funnel + a pin |
| `toggle-info-pane` | `TOGGLE_INFO_PANE` | U+E523 | A panel divided on the right + an i |
| `toggle-preview-window` | `TOGGLE_PREVIEW_WINDOW` | U+E524 | A window + an eye |

---

## Provenance and license

- **Means of generation:** on 2026-10-27, Claude Opus 5.5 (`claude-opus-5-5`) on Claude Code wrote the SVG path data directly from the instructions in the
  "Picture" column of the table above. No raster image generation model was used.
  We also did not trace or import the outlines of existing fonts or icon sets such as Segoe Fluent Icons
  (the shapes of all parts are straight lines, arcs and Bézier curves newly drawn on a 16 grid).
- **Prompt:** the "Picture" column of the table above (originally the "meaning to express with the icon" in the comment on #2607), and
  the section "Conventions for drawing".
- **Post-processing:** we compared the images drawn at 16 / 20 / 24 / 32px with the same `resvg` as the app in both light and dark, and
  redrew by hand the pictures that were prone to being misread (a tab looking like a folder → two tabs side by side,
  widening the gap between the two panes, raising the panels so the sync arrows do not touch them, narrowing the box so the Virtual Trash cloud does not overlap
  the box, and so on). Vertical and horizontal lines of length 1 or more that were on integer coordinates (which blur lightly across
  2 pixels at 16px) were all moved to `.5` coordinates. All the results of redrawing are reflected in the original SVG, and
  there is no distinction between generated output and original (when fixing, edit the SVG directly).
- **License:** the same MIT License as the repository (`LICENSE`). It contains no third-party material.

---

## How to add one

1. Draw `assets/icons/commands/<command name>.svg` according to the conventions above.
2. Add a constant to the end of the `glyph` module in `glyph_icon.rs`, with the next number in the reserved band (name it by
   meaning, and do not overlap existing Fluent constants).
3. Add a row `(constant, include_bytes!(..))` to `CUSTOM_ICONS`.
4. Write the constant in the command's `glyph` in `command_registry.rs`.
5. Add a row to the list in this document.

What the tests watch:

- `custom_icons_are_in_reserved_range_and_unique` — the tags are within the reserved band and do not duplicate.
- `custom_icon_codepoints_are_absent_from_icon_fonts` — neither of the installed fonts has the tag's number as a glyph (a regression check on the premise that the reserved band is free).
- `custom_icons_render_nonempty_at_crisp_sizes` — the original can be read, and is not empty at any of the recommended sizes.
- `custom_icons_are_each_used_once` — exactly one command uses each picture (both sharing and forgetting to delete fail).
- `registry_glyphs_in_custom_range_are_custom_icons` — a number in the reserved band is not used without being in the table.
