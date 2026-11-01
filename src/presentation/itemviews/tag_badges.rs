//! Color resolution for file tags (#641 / #1317) and how they are applied to rows.
//!
//! [`TagDecorator`] puts the assignments held by
//! [`TagManager`](crate::application::tag_manager::TagManager) into [`ItemRoles`] — two things:
//! the corner badge of the icon frame (`overlays`) and the text of the "Tags" column
//! (`tags_text`). The drawing itself is done by the renderer's `draw_overlays`, shared by List /
//! Grid (#887). It has the same form as `overlay_badges` for the state overlays (#479); the only
//! difference is how the table is looked up.
//!
//! One more thing comes out of the same color table: **the icon color of the row / node that
//! represents a tag itself** ([`TagState::icon_tint_for_location`], #1771). Unlike the two above,
//! which show the tags attached to an item at its corner, this is the appearance of **the tag
//! itself**, `tag://{id}`, and it is looked up by the children of the "Tags" section of the tree
//! and by the `tag://` listing. Since the table is shared, the color never drifts between the dot
//! on a row and the icon in a listing.
//!
//! # Why it is not per directory
//!
//! The state overlay of #479 was "the result of scanning one folder once", so it was two-level,
//! `dir → path → state`. Tags are not obtained by scanning but are **the very table the app
//! holds**, and they do not grow even as the user moves across tabs (there are only as many as
//! are attached). So a flat, single-level "canonical URL → tags" is enough.
//!
//! # The corner is top right (do not collide with #479)
//!
//! The state overlay uses the bottom right. If tags were put in the same corner, the badges would
//! overlap in a folder under Git and neither could be read.
//!
//! # Performance
//!
//! [`RowDecorator::decorate`] runs **for every visible row, on every repaint**. While there is
//! not a single tag, it returns at once with one read lock (most users and most folders take this
//! route). Only when there are assignments does it build one canonical URL for the row and do one
//! hash lookup.
//!
//! The canonical URL is derived inside the decorator so that it passes through **the same
//! function as the assigning side**
//! ([`item_identity_key`](crate::application::navigator::item_identity_key)). If a precomputed
//! table were handed in, whoever builds that table would hold the derivation in one more place,
//! and an exception such as clouds with flat IDs (#774) would be missed by only one of them.
//!
//! # What high contrast stops is only the "color"
//!
//! In high contrast the color table is emptied and **only the badge (the colored dot)** is not
//! drawn (the same decision as #905 / #865 / #479: do not mix colors the system did not expect
//! into a color scheme whose contrast is meant to be guaranteed).
//!
//! **The tag name, the "Tags" column, the info chip and the assign / unassign menu stay.** What
//! should be stopped is the expression in custom colors, not the feature itself — if these were
//! folded into one flag, only high-contrast users would lose even the non-color cue (the tag
//! name) and could neither assign nor manage. So "whether the feature can be used"
//! ([`TagState::is_active`], decided by the setting alone) and "whether colors can be drawn"
//! (whether the color table is not empty) are held as separate axes.
//!
//! The setting `[tags] enabled = false` is the user's own explicit opt-out, so that one stops
//! everything.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use windows::Win32::Foundation::COLORREF;

use crate::application::item_model::{
    ItemRoles, OverlayCorner, OverlayKind, RowDecorator, RowOverlay,
};
use crate::application::navigator::{item_identity_key, scope_witness};
use crate::application::tag_manager::TagManager;
use crate::domain::config::AppConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::item_metadata::MetadataSortValues;
use crate::domain::tag::{TagColor, TagId, TagStore};
use crate::domain::virtual_path::VirtualPath;
use crate::presentation::theme::color_tokens::ColorTokens;

/// The corner where the tag badge is placed. Kept from overlapping the bottom right of the state
/// overlay (#479).
const TAG_CORNER: OverlayCorner = OverlayCorner::TopRight;

/// Default color per color (`0xRRGGBB`). The light and dark faces sit side by side on one line,
/// which prevents the accident of adding only one of them (the same form as `DEFAULT_COLORS` in
/// #865 / #479).
///
/// Each value meets the 3:1 or more that WCAG 2.1 requires for **non-text contrast** (1.4.11)
/// against the ground (`layer_fill_default`) (`default_colors_are_visible_on_both_themes`
/// verifies it). That the user cannot pick an arbitrary hex ([`TagColor`] is a fixed palette) is
/// also so that this verification can hold.
const DEFAULT_COLORS: &[(TagColor, u32, u32)] = &[
    // (color, light, dark)
    (TagColor::Red, 0xB3261E, 0xFF8A80),
    (TagColor::Orange, 0x8A4B00, 0xF0B06A),
    (TagColor::Yellow, 0x6B5A00, 0xE8D264),
    (TagColor::Green, 0x136F2E, 0x6FD98A),
    (TagColor::Blue, 0x1A5FB4, 0x8AB8F0),
    (TagColor::Purple, 0x7A3E9D, 0xD9A6F2),
    (TagColor::Gray, 0x5A5A5A, 0xBDBDBD),
];

/// The resolved color table, and whether the tag feature itself is available.
///
/// Holding the two separately is the point (the module doc, "What high contrast stops is only the
/// 'color'").
#[derive(Debug, Default)]
struct TagPalette {
    /// Tag color → drawing color. **Empty = draw no colored dot** (high contrast, or disabled by a
    /// setting).
    colors: HashMap<TagColor, COLORREF>,
    /// Whether the tag feature is used (the setting `[tags] enabled`). **Not cleared** in high
    /// contrast.
    enabled: bool,
}

/// Shared handle to the color table and the tag store. `WindowState` owns one, and the
/// [`TagDecorator`] plugged into each model and theme re-application see the same instance.
#[derive(Clone, Default)]
pub struct TagState {
    palette: Arc<RwLock<TagPalette>>,
    /// The actual assignments. `None` means "the tag feature itself is not wired up" (tests,
    /// etc.).
    store: Option<Arc<TagManager>>,
}

impl TagState {
    pub fn new(store: Arc<TagManager>) -> Self {
        Self {
            palette: Arc::new(RwLock::new(TagPalette::default())),
            store: Some(store),
        }
    }

    /// Rebuilds the color table from the current theme and settings (called on theme
    /// re-application and on a settings change).
    ///
    /// Leaves the assignments themselves alone. A color change does not change which tags are
    /// attached, so the next repaint uses the new colors.
    pub fn refresh_colors(&self, tokens: &ColorTokens, config: &AppConfig) {
        let colors = build_colors(tokens, config);
        let enabled = config.tags_enabled();
        if let Ok(mut guard) = self.palette.write() {
            guard.colors = colors;
            guard.enabled = enabled;
        }
    }

    /// Whether the tag feature can be used (the setting `[tags] enabled`, and whether the store is
    /// wired up).
    ///
    /// **Not cleared in high contrast.** Only the colored dot is stopped; showing tag names,
    /// assigning / unassigning and management stay (see the module doc). Whether to show the
    /// "Tags" submenu of the context menu is decided by this.
    pub fn is_active(&self) -> bool {
        self.store.is_some() && self.palette.read().map(|g| g.enabled).unwrap_or(false)
    }

    /// Whether any of the metadata-condition rules (#2578) can apply to `item` (`scope` is the
    /// `scope_witness`). False if the tag feature is disabled (`[tags] enabled`) or there is no
    /// store — the decorator puts nothing in, so it is not made a demand for scanning. Used to
    /// narrow the full scan of a listing to "only the files whose tags can change by value".
    pub fn metadata_rules_apply_to(&self, scope: Option<&str>, item: &FileItem) -> bool {
        self.is_active()
            && self
                .store
                .as_ref()
                .is_some_and(|s| s.metadata_rules_apply_to(scope, item))
    }

    /// Whether even one metadata-condition rule (#2578) is active. False if the tag feature is
    /// disabled or there is no store.
    pub fn has_metadata_rules(&self) -> bool {
        self.is_active() && self.store.as_ref().is_some_and(|s| s.has_metadata_rules())
    }

    /// The effective drawing color of a tag color (the same table as the badge). `None` when no
    /// color is shown (high contrast, or disabled by a setting). Looked up by the dot of the chip
    /// in the Details tab (#1507).
    pub fn color_for(&self, color: TagColor) -> Option<COLORREF> {
        self.palette.read().ok()?.colors.get(&color).copied()
    }

    /// The store that reads and writes assignments. `None` if the tag feature is not wired up.
    pub fn store(&self) -> Option<&Arc<TagManager>> {
        self.store.as_ref()
    }

    /// The color baked into the icon of the row / node that represents the aggregated tag location
    /// (`tag://{id}`) (`0xRRGGBB`, #1771). `None` when no color is shown.
    ///
    /// **The one place that makes the children of the "Tags" section of the tree and the rows of
    /// the `tag://` listing show the same color.** Only
    /// [`section_listing_icon`](crate::presentation::utils::section_listing_icon) looks it up, and
    /// the tree and the listing both pass through it. If the color decision were held in two
    /// places, the day only one of them applied the dark effective color, the tree and the
    /// listing would show different colors.
    ///
    /// The color is looked up from exactly the same table as the badge (#1317)
    /// ([`DEFAULT_COLORS`]). If held separately, the dot at the top right of a row and the icon in
    /// a listing would drift in color.
    ///
    /// It is `None` in four cases — not a tag location, an ID missing from the definitions
    /// (deleted while it was still open), high contrast, and disabled by a setting. In every case
    /// the caller falls back to the **plain price-tag icon**. That high contrast stops only the
    /// color is the same decision as for the badge, and neither the tag name nor the node is
    /// removed (see the module doc).
    ///
    /// # Scan volume
    ///
    /// Walks the definition table once (the same form as
    /// [`tag_display_name`](crate::infrastructure::tag_aggregate_filesystem::tag_display_name)).
    /// It is called only for the listing of a section heading — for `tag://` the row count is the
    /// tag count itself — and for the children of the "Tags" section of the tree; an ordinary
    /// folder that may have 100,000 items never reaches here (`is_section_listing` drops it
    /// before looking at the rows, #1266).
    pub fn icon_tint_for_location(&self, path: &str) -> Option<u32> {
        let VirtualPath::TagQuery { id } = VirtualPath::from_string(path) else {
            return None;
        };
        let store = self.store.as_ref()?;
        let id = TagId::new(id);
        let color = store.tags().into_iter().find(|t| t.id == id)?.color;
        let palette = self.palette.read().ok()?;
        palette.colors.get(&color).map(|c| colorref_to_rgb(*c))
    }

    /// Returns the decorator to plug in when a model is built (`build_list_model`). `dir` is the
    /// location that model shows, and is needed to build the canonical URL of a row.
    pub fn decorator(&self, dir: VirtualPath) -> TagDecorator {
        TagDecorator {
            palette: self.palette.clone(),
            store: self.store.clone(),
            dir,
        }
    }
}

/// A [`RowDecorator`] that puts assigned tags into the corner badge and the "Tags" column
/// (#1317).
#[derive(Clone)]
pub struct TagDecorator {
    palette: Arc<RwLock<TagPalette>>,
    store: Option<Arc<TagManager>>,
    /// The location shown by the model this decorator is attached to.
    dir: VirtualPath,
}

impl RowDecorator for TagDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        self.decorate_with_metadata(item, None, roles);
    }

    /// A metadata-condition rule (#2578) is evaluated with the values the listing model put in by
    /// scanning. With `None` (not scanned, or no value), that rule does not match.
    fn decorate_with_metadata(
        &self,
        item: &FileItem,
        metadata: Option<&MetadataSortValues>,
        roles: &mut ItemRoles,
    ) {
        // `..` is the entry point to the neighboring folder, not an item of this folder (the same
        // decision as #865 / #479). It carries the parent's path, so decorating it would show the
        // parent's tags on the child's row.
        if item.file_type == FileType::ParentDir {
            return;
        }
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let Ok(palette) = self.palette.read() else {
            return;
        };
        if !palette.enabled {
            return; // Disabled by a setting (the user's own opt-out).
        }
        // From here on one canonical URL is built. Drop out early with a cheap check, so that we
        // do not get here while there is not a single assignment.
        if store.is_empty() {
            return;
        }
        let Some(key) = item_identity_key(&self.dir, item) else {
            return; // A place that cannot be remembered, such as under a section heading.
        };
        // The restriction of an auto-assignment rule's "location" is judged by the **ancestor
        // witness** (#1455). The identity key cannot stand in for it because that of Google Drive /
        // Box is an opaque ID with no ancestors. On a FS with hierarchical paths it is the same
        // value as the location, so the two derivations run only for the sake of clouds.
        let scope = scope_witness(&self.dir, item);
        // Look up including those that come from rules (#1455). If manual assignments and rules
        // went through separate routes, a mismatch would arise, such as one appearing as a badge
        // and the other only in the "Tags" column.
        let tags = store.tags_for_item(&key, scope.as_deref(), item, &|| metadata.cloned());
        if tags.is_empty() {
            return;
        }
        // The colored dot only when there is a color table. In high contrast it is empty so nothing
        // is drawn, but the `tags_text` below is **always** filled — the tag name is a non-color
        // cue, and it is needed all the more when colors cannot be shown (the "Tags" column and
        // the info chip read it here).
        for tag in &tags {
            if let Some(color) = palette.colors.get(&tag.color) {
                roles.overlays.push(RowOverlay {
                    kind: OverlayKind::Dot { color: color.0 },
                    corner: TAG_CORNER,
                    // The inlet for not conveying meaning by color alone (#479). The user names
                    // tags, so they cannot be expressed by a static message ID — the info chip
                    // (#896) reads `tags_text`.
                    label_key: None,
                });
            }
        }
        roles.tags_text = tags
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
    }
}

/// Builds the "tag color → drawing color" table from the current theme tokens and settings.
///
/// Always empty in high contrast (regardless of the setting passed in). Also empty when disabled
/// by a setting.
fn build_colors(tokens: &ColorTokens, config: &AppConfig) -> HashMap<TagColor, COLORREF> {
    if !config.tags_enabled() {
        return HashMap::new();
    }
    DEFAULT_COLORS
        .iter()
        .filter_map(|(color, _, _)| palette_colorref(*color, tokens).map(|c| (*color, c)))
        .collect()
}

/// Looks up the effective drawing color of `color` from [`DEFAULT_COLORS`]. Always `None` in high
/// contrast (whether the tag feature is enabled does not matter — callers also use it for
/// purposes other than tags (the color band of a tab, #1437), so `tags_enabled` is not looked at
/// here).
pub fn palette_colorref(color: TagColor, tokens: &ColorTokens) -> Option<COLORREF> {
    if tokens.high_contrast {
        return None;
    }
    let dark = is_dark_surface(tokens.layer_fill_default);
    DEFAULT_COLORS
        .iter()
        .find(|(c, _, _)| *c == color)
        .map(|(_, light, dk)| to_colorref(if dark { *dk } else { *light }))
}

/// Converts `0xRRGGBB` to a `COLORREF` (`0x00BBGGRR`).
fn to_colorref(rgb: u32) -> COLORREF {
    let (r, g, b) = ((rgb >> 16) & 0xFF, (rgb >> 8) & 0xFF, rgb & 0xFF);
    COLORREF((b << 16) | (g << 8) | r)
}

/// Converts a `COLORREF` (`0x00BBGGRR`) to `0xRRGGBB`.
fn colorref_to_rgb(color: COLORREF) -> u32 {
    let (b, g, r) = (
        (color.0 >> 16) & 0xFF,
        (color.0 >> 8) & 0xFF,
        color.0 & 0xFF,
    );
    (r << 16) | (g << 8) | b
}

/// Whether the ground is dark (the same decision as the same-named function in #865 / #479:
/// decided by the brightness of the actual ground, not by the theme's `mode`).
fn is_dark_surface(bg: COLORREF) -> bool {
    relative_luminance(colorref_to_rgb(bg)) < 0.5
}

/// The WCAG 2.1 relative luminance (0.0..=1.0).
fn relative_luminance(rgb: u32) -> f64 {
    let channel = |shift: u32| {
        let c = ((rgb >> shift) & 0xFF) as f64 / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::config::TagConfig;
    use crate::domain::tag::TagId;
    use crate::presentation::theme::color_tokens::{AccentColors, SystemColors};
    use std::path::PathBuf;

    /// The contrast ratio required of a badge (the WCAG 2.1 non-text criterion, 1.4.11).
    const MIN_CONTRAST_RATIO: f64 = 3.0;

    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn tokens(dark: bool) -> ColorTokens {
        ColorTokens::new(dark, AccentColors::DEFAULT)
    }

    fn hc_tokens() -> ColorTokens {
        ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        })
    }

    fn dir() -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from(r"C:\work"))
    }

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!(r"C:\work\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    /// Defines two tags and builds the state with both attached to `a.txt`.
    fn state_with_tags() -> (TagState, Arc<TagManager>, TagId, TagId) {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        let blue = store.create("あとで読む", TagColor::Blue).id;
        let key = item_identity_key(&dir(), &item("a.txt")).expect("can be derived");
        store.assign(&key, &red);
        store.assign(&key, &blue);
        let state = TagState::new(store.clone());
        state.refresh_colors(&tokens(false), &AppConfig::default());
        (state, store, red, blue)
    }

    fn decorate(state: &TagState, item: &FileItem) -> ItemRoles {
        let mut roles = ItemRoles::default();
        state.decorator(dir()).decorate(item, &mut roles);
        roles
    }

    #[test]
    fn default_colors_are_visible_on_both_themes() {
        for dark in [false, true] {
            let bg = colorref_to_rgb(tokens(dark).layer_fill_default);
            for (color, light, dk) in DEFAULT_COLORS {
                let fg = if dark { *dk } else { *light };
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= MIN_CONTRAST_RATIO,
                    "{color:?}: the {} color #{fg:06X} is {ratio:.2}:1 against the ground #{bg:06X}, below {MIN_CONTRAST_RATIO}:1",
                    if dark { "dark" } else { "light" },
                );
            }
        }
    }

    /// If a color is added and its drawing color is forgotten, only tags of that color **silently
    /// stop showing a badge** (`decorate` skips a tag whose color cannot be looked up).
    #[test]
    fn every_palette_color_has_a_drawing_color_and_they_are_distinct() {
        for color in TagColor::ALL {
            assert!(
                DEFAULT_COLORS.iter().any(|(c, _, _)| c == color),
                "{color:?} has no drawing color"
            );
        }
        assert_eq!(DEFAULT_COLORS.len(), TagColor::ALL.len());
        for dark in [false, true] {
            let used: std::collections::HashSet<u32> = DEFAULT_COLORS
                .iter()
                .map(|(_, l, d)| if dark { *d } else { *l })
                .collect();
            assert_eq!(
                used.len(),
                DEFAULT_COLORS.len(),
                "two colors use the same color"
            );
        }
    }

    #[test]
    fn assigned_tags_reach_the_row_as_badges_and_column_text() {
        let (state, _, _, _) = state_with_tags();
        let roles = decorate(&state, &item("a.txt"));

        assert_eq!(roles.overlays.len(), 2);
        assert!(roles.overlays.iter().all(|o| o.corner == TAG_CORNER));
        assert_eq!(
            roles.overlays[0].kind,
            OverlayKind::Dot {
                color: to_colorref(DEFAULT_COLORS[0].1).0
            },
            "the first in definition order (red) is the first badge"
        );
        // The column holds all the attached tags (a badge is drawn only as far as it fits in the
        // frame).
        assert_eq!(roles.tags_text, "作業中, あとで読む");

        // An item with no tag stays undecorated.
        let untagged = decorate(&state, &item("b.txt"));
        assert!(untagged.overlays.is_empty());
        assert!(untagged.tags_text.is_empty());
    }

    /// The badge's corner is separate from the state overlay's (#479). In the same corner, they
    /// would overlap in a folder under Git and neither could be read.
    #[test]
    fn tag_badges_avoid_the_overlay_status_corner() {
        assert_ne!(TAG_CORNER, OverlayCorner::BottomRight);
    }

    #[test]
    fn parent_dir_never_gets_a_badge() {
        let (state, store, red, _) = state_with_tags();
        // Attach a tag to the parent folder itself, then check that it does not show on the `..`
        // row.
        let parent_key = VirtualPath::from_physical(PathBuf::from(r"C:\work")).to_canonical_url();
        store.assign(&parent_key, &red);

        let parent = FileItem::new(
            "..".to_string(),
            PathBuf::from(r"C:\work"),
            FileType::ParentDir,
            0,
            None,
            0,
        );
        let roles = decorate(&state, &parent);
        assert!(roles.overlays.is_empty());
        assert!(roles.tags_text.is_empty());
    }

    /// #905: do not mix in custom colors in high contrast. **Only the colored dot is stopped**;
    /// the tag name, the "Tags" column, the info chip and the assign menu stay.
    ///
    /// If these were folded into one flag, only high-contrast users would lose even the non-color
    /// cue and could neither assign nor manage (a PR#1322 review finding).
    #[test]
    fn high_contrast_drops_the_colored_dots_but_keeps_the_names() {
        let (state, _, _, _) = state_with_tags();
        state.refresh_colors(&hc_tokens(), &AppConfig::default());

        let roles = decorate(&state, &item("a.txt"));
        assert!(roles.overlays.is_empty(), "no colored dot is drawn");
        assert_eq!(
            roles.tags_text, "作業中, あとで読む",
            "the tag names stay (the column and the info chip read them)"
        );
        assert!(
            state.is_active(),
            "the assign / unassign menu is shown even in high contrast"
        );

        // Once high contrast is left, the dots show again without reattaching.
        state.refresh_colors(&tokens(false), &AppConfig::default());
        assert_eq!(decorate(&state, &item("a.txt")).overlays.len(), 2);
    }

    /// The icon color of the tag itself (#1771) **differs per tag**. If this started returning the
    /// same value, different tags would get the same picture even after the cache key is fixed —
    /// so it is pinned at the stage of the decision point.
    #[test]
    fn icon_tint_differs_per_tag_color() {
        let (state, _store, red, blue) = state_with_tags();
        let r = state.icon_tint_for_location(&format!("tag://{red}"));
        let b = state.icon_tint_for_location(&format!("tag://{blue}"));
        assert_eq!(r, Some(0x00B3_261E), "red tag");
        assert_eq!(b, Some(0x001A_5FB4), "blue tag");
        assert_ne!(r, b);
    }

    /// The effective color swaps with the theme. It looks up the same table as the badge, so if it
    /// were baked in as light only, the colors of the dot and the icon would disagree in dark.
    #[test]
    fn icon_tint_follows_theme() {
        let (state, _store, red, _blue) = state_with_tags();
        let loc = format!("tag://{red}");
        assert_eq!(state.icon_tint_for_location(&loc), Some(0x00B3_261E));
        state.refresh_colors(&tokens(true), &AppConfig::default());
        assert_eq!(state.icon_tint_for_location(&loc), Some(0x00FF_8A80));
    }

    /// In high contrast no color is shown, i.e. the plain price-tag icon stays (the same decision
    /// as #1317: only the custom color is stopped, and the node itself is not removed).
    #[test]
    fn icon_tint_is_none_on_high_contrast() {
        let (state, _store, red, _blue) = state_with_tags();
        state.refresh_colors(&hc_tokens(), &AppConfig::default());
        assert_eq!(state.icon_tint_for_location(&format!("tag://{red}")), None);
    }

    /// No color is shown when tags are turned off by a setting either.
    #[test]
    fn icon_tint_is_none_when_tags_disabled() {
        let (state, _store, red, _blue) = state_with_tags();
        let off = AppConfig {
            tags: Some(TagConfig {
                enabled: Some(false),
            }),
            ..AppConfig::default()
        };
        state.refresh_colors(&tokens(false), &off);
        assert_eq!(state.icon_tint_for_location(&format!("tag://{red}")), None);
    }

    /// A row that is not a tag location, and an ID missing from the definitions, have no color.
    /// It is also the gate that **keeps the brand logos of clouds from being flattened to a single
    /// color** (the listing of a section heading passes through the same decision point).
    #[test]
    fn icon_tint_is_none_for_unknown_or_non_tag_path() {
        let (state, _store, _red, _blue) = state_with_tags();
        for path in [
            "tag://nosuchtag",
            "tag://",
            r"C:\work\a.txt",
            "cloud://",
            "gdrive://root",
        ] {
            assert_eq!(state.icon_tint_for_location(path), None, "{path}");
        }
    }

    /// The setting `[tags] enabled = false` is the user's own opt-out, so that one stops
    /// everything.
    #[test]
    fn the_config_switch_turns_tags_off_entirely() {
        let (state, _, _, _) = state_with_tags();
        let off = AppConfig {
            tags: Some(TagConfig {
                enabled: Some(false),
            }),
            ..AppConfig::default()
        };
        state.refresh_colors(&tokens(false), &off);

        let roles = decorate(&state, &item("a.txt"));
        assert!(roles.overlays.is_empty());
        assert!(roles.tags_text.is_empty(), "the names are not shown either");
        assert!(!state.is_active(), "the menu is not shown either");
    }

    /// The setting being off is stronger than high contrast (if the setting is turned off during
    /// high contrast, everything stops).
    #[test]
    fn the_config_switch_wins_over_high_contrast() {
        let (state, _, _, _) = state_with_tags();
        let off = AppConfig {
            tags: Some(TagConfig {
                enabled: Some(false),
            }),
            ..AppConfig::default()
        };
        state.refresh_colors(&hc_tokens(), &off);

        assert!(decorate(&state, &item("a.txt")).tags_text.is_empty());
        assert!(!state.is_active());
    }

    #[test]
    fn light_and_dark_resolve_to_different_colors() {
        let light = build_colors(&tokens(false), &AppConfig::default());
        let dark = build_colors(&tokens(true), &AppConfig::default());
        assert_ne!(light.get(&TagColor::Red), dark.get(&TagColor::Red));
    }

    /// The key the decorator builds passes through **the same function as the assigning side**. If
    /// derived separately, a cloud with flat IDs (#774) would get "attached but not shown".
    #[test]
    fn the_lookup_key_matches_the_one_used_when_assigning() {
        let store = Arc::new(TagManager::new());
        let tag = store.create("作業中", TagColor::Red).id;
        let gdrive = VirtualPath::GoogleDrive {
            segments: vec![("root".into(), "Google Drive".into())],
        };
        let item = FileItem::new(
            "報告書.docx".to_string(),
            PathBuf::from("gdrive://abc123"),
            FileType::File,
            0,
            None,
            0,
        );
        // The same derivation as the assigning side.
        let key = item_identity_key(&gdrive, &item).expect("a Google Drive item");
        store.assign(&key, &tag);

        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());
        let mut roles = ItemRoles::default();
        state.decorator(gdrive).decorate(&item, &mut roles);
        assert_eq!(roles.overlays.len(), 1);
        assert_eq!(roles.tags_text, "作業中");
    }

    #[test]
    fn colorref_conversion_round_trips() {
        assert_eq!(to_colorref(0xFF0000), COLORREF(0x0000_00FF));
        for rgb in [0x000000, 0xFFFFFF, 0x8A4B00] {
            assert_eq!(colorref_to_rgb(to_colorref(rgb)), rgb);
        }
    }

    // ---- Auto-assignment rules (#1455) ----

    /// The tag of a metadata-condition rule shows only on a row that is given the scanned values
    /// (#2578). Fails if it shows with `decorate` that is given no values (not scanned), or does
    /// not show even when values are given.
    #[test]
    fn rule_badge_appears_with_scanned_metadata() {
        let store = Arc::new(TagManager::new());
        let red = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red,
            "*.jpg width:>1000",
            "",
            true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());
        assert!(state.has_metadata_rules());

        let values =
            MetadataSortValues::from(Arc::new(crate::domain::item_metadata::ItemMetadata {
                width: Some(2000),
                ..Default::default()
            }));
        let it = item("a.jpg");
        let mut with = ItemRoles::default();
        state
            .decorator(dir())
            .decorate_with_metadata(&it, Some(&values), &mut with);
        assert_eq!(with.tags_text, "大きい");
        assert_eq!(with.overlays.len(), 1);

        let mut without = ItemRoles::default();
        state
            .decorator(dir())
            .decorate_with_metadata(&it, None, &mut without);
        assert!(without.tags_text.is_empty(), "not scanned means no match");
        assert!(decorate(&state, &it).tags_text.is_empty());
    }

    /// When the tag feature is disabled (opt-out), metadata-condition rules are not made a demand
    /// for scanning even if they exist.
    #[test]
    fn metadata_rules_are_not_demanded_when_tags_are_off() {
        let store = Arc::new(TagManager::new());
        let red = store.create("大きい", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "width:>1", "", true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());
        assert!(state.metadata_rules_apply_to(None, &item("a.jpg")));

        let mut config = AppConfig::default();
        config.tags = Some(crate::domain::config::TagConfig {
            enabled: Some(false),
        });
        state.refresh_colors(&tokens(false), &config);
        assert!(!state.has_metadata_rules());
        assert!(!state.metadata_rules_apply_to(None, &item("a.jpg")));
        assert!(!TagState::default().has_metadata_rules());
    }

    /// A tag attached by a rule shows in the badge and the "Tags" column just like one attached by
    /// hand. If the decorator looked up only manual assignments, this would be empty.
    #[test]
    fn a_rule_tag_reaches_the_badge_and_the_column() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "*.bak", "", true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());

        let roles = decorate(&state, &item("report.bak"));
        assert_eq!(roles.tags_text, "作業中");
        assert_eq!(roles.overlays.len(), 1);

        // A row that does not meet the condition stays undecorated.
        assert!(decorate(&state, &item("report.txt")).tags_text.is_empty());
    }

    /// Rules take effect even with not a single assignment. If the decorator's early cut-off looked
    /// only at assignments, it would silently drop out here and no rule would show at all.
    #[test]
    fn rules_work_even_with_an_empty_assignment_table() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "*.bak", "", true,
        )]);
        assert!(
            store.assigned_keys().is_empty(),
            "the assignment table is empty"
        );

        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());
        assert_eq!(decorate(&state, &item("a.bak")).tags_text, "作業中");
    }

    /// `[tags] enabled = false` is the user's own opt-out, so those that come from rules stop too.
    #[test]
    fn the_opt_out_also_hides_rule_tags() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "*.bak", "", true,
        )]);
        let mut config = AppConfig::default();
        config.tags = Some(crate::domain::config::TagConfig {
            enabled: Some(false),
        });
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &config);

        let roles = decorate(&state, &item("a.bak"));
        assert!(roles.overlays.is_empty());
        assert!(roles.tags_text.is_empty());
    }

    /// How it falls in high contrast is the same as for manual assignment — only the colored dot
    /// drops, and the tag name stays.
    #[test]
    fn high_contrast_keeps_the_name_of_a_rule_tag() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red, "*.bak", "", true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&hc_tokens(), &AppConfig::default());

        let roles = decorate(&state, &item("a.bak"));
        assert!(roles.overlays.is_empty(), "no colored dot is drawn");
        assert_eq!(roles.tags_text, "作業中", "the name stays");
    }

    /// `..` is not decorated by rules either. It carries the parent's path, so if it hit a
    /// condition the parent's tags would show on the child's row (the same hole that was closed
    /// for manual assignment).
    #[test]
    fn parent_dir_never_gets_a_rule_tag() {
        let store = Arc::new(TagManager::new());
        let red = store.create("作業中", TagColor::Red).id;
        // Deliberately place a condition that hits the name of `..` itself.
        store.set_rules(vec![crate::application::tag_rule::TagRule::new(
            red,
            "type:folder",
            "",
            true,
        )]);
        let state = TagState::new(store);
        state.refresh_colors(&tokens(false), &AppConfig::default());

        let parent = FileItem::new(
            "..".to_string(),
            PathBuf::from(r"C:\work"),
            FileType::ParentDir,
            0,
            None,
            0,
        );
        let roles = decorate(&state, &parent);
        assert!(roles.overlays.is_empty());
        assert!(roles.tags_text.is_empty());
    }
}
