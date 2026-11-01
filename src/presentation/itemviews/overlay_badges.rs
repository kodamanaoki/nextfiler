//! Color resolution for the item state overlays (#479) and how they are applied to rows.
//!
//! Holds the per-directory states collected by
//! [`OverlayProvider`](crate::application::overlay_provider::OverlayProvider), and
//! [`OverlayDecorator`] puts them into
//! [`ItemRoles::overlays`](crate::application::item_model::ItemRoles::overlays).
//! The drawing itself is done by the renderer's `draw_overlays`, shared by List / Grid (#887).
//!
//! # Why the storage is per directory
//!
//! A scan covers "one directory at a time", and all a decorator receives is a `&FileItem`. So the
//! table is two-level — **scanned directory → the results for that directory** — and a decorator
//! looks up only the directory it was built for. With a single flat table keyed by path, the
//! results of old folders would stay behind every time a tab is opened and grow without bound
//! ([`OverlayBadgeState::retain_dirs`] can keep just the directories that some tab is currently
//! showing precisely because of this two-level structure).
//!
//! # High contrast
//!
//! In high contrast the color table is emptied and no badge is drawn at all (the same decision as
//! #905 / #865: do not mix colors the system did not expect into a color scheme whose contrast is
//! meant to be guaranteed).
//!
//! # Performance
//!
//! [`RowDecorator::decorate`] runs **for every visible row, on every repaint**. All it does here
//! is one read lock and two hash lookups, and a directory with no scan results (i.e. the great
//! majority of folders, which are not under Git) drops out at the first lookup and returns at
//! once.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use windows::Win32::Foundation::COLORREF;

use crate::application::item_model::{ItemRoles, OverlayKind, RowDecorator, RowOverlay};
use crate::application::overlay_provider::OverlayStates;
use crate::domain::config::AppConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::overlay_state::OverlayState;
use crate::presentation::theme::color_tokens::ColorTokens;

/// Default color per state (`0xRRGGBB`). The light and dark faces sit side by side on one line,
/// which prevents the accident of adding only one of them (the same form as `DEFAULT_COLORS` in
/// #865).
///
/// Each value meets the 3:1 or more that WCAG 2.1 requires for **non-text contrast** (1.4.11)
/// against the ground (`layer_fill_default`) (`default_colors_are_visible_on_both_themes`
/// verifies it). The hue differs per state, so they can be told apart when shown side by side.
const DEFAULT_COLORS: &[(OverlayState, u32, u32)] = &[
    // (state, light, dark)
    (OverlayState::Modified, 0x8A4B00, 0xF0B06A),
    (OverlayState::Added, 0x136F2E, 0x6FD98A),
    (OverlayState::Removed, 0xB3261E, 0xFF8A80),
    (OverlayState::Conflict, 0x7A3E9D, 0xD9A6F2),
    (OverlayState::Untracked, 0x1A5FB4, 0x8AB8F0),
];

/// The resolved color table and the scan results per directory.
#[derive(Debug, Default)]
struct OverlayBadgeTable {
    /// State → badge color. **Empty = draw no badge** (high contrast, or disabled by a setting).
    colors: HashMap<OverlayState, COLORREF>,
    /// Scanned directory (the string of [`dir_key`]) → its results.
    by_dir: HashMap<String, OverlayStates>,
}

/// The string that makes a directory a key of the table. `VirtualPath` has no `Hash`, so lookups
/// go by its string form.
pub fn dir_key(dir: &crate::domain::virtual_path::VirtualPath) -> String {
    dir.to_string_lossy()
}

/// Shared handle to the scan results and the color table. `WindowState` owns one, and the
/// [`OverlayDecorator`] plugged into each model, theme re-application and the receipt of scan
/// results all see the same instance.
#[derive(Clone, Default)]
pub struct OverlayBadgeState {
    table: Arc<RwLock<OverlayBadgeTable>>,
}

impl OverlayBadgeState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuilds the color table from the current theme and settings (called on theme
    /// re-application and on a settings change).
    ///
    /// Leaves the scan results ([`OverlayBadgeTable::by_dir`]) alone. A color change does not
    /// change a state, so there is no need to scan again (the next repaint uses the new colors).
    pub fn refresh_colors(&self, tokens: &ColorTokens, config: &AppConfig) {
        let colors = build_colors(tokens, config);
        if let Ok(mut guard) = self.table.write() {
            guard.colors = colors;
        }
    }

    /// Replaces the scan results of one directory. **Always store** them, even when empty (unless
    /// "scanned but no badge" is told apart from "not scanned yet", the results of the previous
    /// folder remain every time the user moves to a folder that is not under Git).
    pub fn set_states(&self, dir_key: String, states: OverlayStates) {
        if let Ok(mut guard) = self.table.write() {
            guard.by_dir.insert(dir_key, states);
        }
    }

    /// Discards the results of directories not in `keep`. Meant for keeping only the directories
    /// that tabs are showing.
    pub fn retain_dirs(&self, keep: &std::collections::HashSet<String>) {
        if let Ok(mut guard) = self.table.write() {
            guard.by_dir.retain(|k, _| keep.contains(k));
        }
    }

    /// Whether badges are shown (i.e. the color table is not empty). False both when the setting
    /// is off and in high contrast.
    ///
    /// **Whether to start a scan is decided by this too** (`OverlayController::refresh_for_pane`).
    /// If a scan ran although nothing is drawn, external processes and network I/O would run for
    /// values that are never shown. Because the decision is pulled into the one color table, the
    /// mismatches "draws but does not scan" and "scans but does not draw" cannot happen.
    pub fn is_active(&self) -> bool {
        self.table
            .read()
            .map(|g| !g.colors.is_empty())
            .unwrap_or(false)
    }

    /// Returns the decorator to plug in when a model is built (`build_list_model`). `dir_key` is
    /// the directory that model shows.
    pub fn decorator(&self, dir_key: String) -> OverlayDecorator {
        OverlayDecorator {
            table: self.table.clone(),
            dir_key,
        }
    }
}

/// A [`RowDecorator`] that puts scanned states on as badges at the corner of the icon frame
/// (#479).
#[derive(Clone)]
pub struct OverlayDecorator {
    table: Arc<RwLock<OverlayBadgeTable>>,
    /// The directory shown by the model this decorator is attached to.
    dir_key: String,
}

impl RowDecorator for OverlayDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        // `..` is the entry point to the neighboring folder, not an item of this folder (the same
        // decision as #865). The scan side excludes it too, but the decoration side drops it as
        // well (so that a change to only one of them does not let it leak).
        if item.file_type == FileType::ParentDir {
            return;
        }
        let Ok(table) = self.table.read() else {
            return;
        };
        if table.colors.is_empty() {
            return; // High contrast, or disabled by a setting.
        }
        let Some(states) = table.by_dir.get(self.dir_key.as_str()) else {
            return; // Not scanned yet, or a directory out of scope.
        };
        for badge in states.badges(&item.path) {
            if let Some(color) = table.colors.get(&badge.state) {
                roles.overlays.push(RowOverlay {
                    kind: OverlayKind::Dot { color: color.0 },
                    corner: badge.corner,
                    label_key: Some(badge.state.label_key()),
                });
            }
        }
    }
}

/// Builds the "state → color" table from the current theme tokens and settings.
///
/// Always empty in high contrast (regardless of the setting passed in). Also empty when disabled
/// by a setting.
fn build_colors(tokens: &ColorTokens, config: &AppConfig) -> HashMap<OverlayState, COLORREF> {
    if tokens.high_contrast || !config.overlays_enabled() {
        return HashMap::new();
    }
    let dark = is_dark_surface(tokens.layer_fill_default);
    DEFAULT_COLORS
        .iter()
        .map(|(state, light, dk)| (*state, to_colorref(if dark { *dk } else { *light })))
        .collect()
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

/// Whether the ground is dark (the same decision as the same-named function in #865: decided by
/// the brightness of the actual ground, not by the theme's `mode`).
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
    use crate::application::item_model::OverlayCorner;
    use crate::application::overlay_provider::{
        OverlayProvider, OverlayProviderRegistry, OverlaySession,
    };
    use crate::domain::config::OverlayConfig;
    use crate::domain::error::AppError;
    use crate::domain::virtual_path::VirtualPath;
    use crate::presentation::theme::color_tokens::{AccentColors, SystemColors};
    use std::collections::HashSet;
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

    fn item(name: &str) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\repo\\{name}")),
            FileType::File,
            0,
            None,
            0,
        )
    }

    fn dir() -> VirtualPath {
        VirtualPath::from_physical(PathBuf::from("C:\\repo"))
    }

    /// A provider that just returns the given state for the given name.
    struct Fixed(Vec<(&'static str, OverlayState)>, OverlayCorner);
    struct FixedSession(Vec<(&'static str, OverlayState)>);

    impl OverlaySession for FixedSession {
        fn state(&self, item: &FileItem) -> Option<OverlayState> {
            self.0
                .iter()
                .find(|(n, _)| *n == item.name)
                .map(|(_, s)| *s)
        }
    }

    impl OverlayProvider for Fixed {
        fn id(&self) -> &'static str {
            "fixed"
        }
        fn corner(&self) -> OverlayCorner {
            self.1
        }
        fn begin(&self, _dir: &VirtualPath) -> Result<Option<Box<dyn OverlaySession>>, AppError> {
            Ok(Some(Box::new(FixedSession(self.0.clone()))))
        }
    }

    /// Makes one scan result (goes through the registry, like the real route).
    fn scan(states: &[(&'static str, OverlayState)], items: &[FileItem]) -> OverlayStates {
        let mut registry = OverlayProviderRegistry::new();
        registry.register(Arc::new(Fixed(states.to_vec(), OverlayCorner::BottomRight)));
        registry.scan(&dir(), items)
    }

    fn enabled_config() -> AppConfig {
        AppConfig::default()
    }

    fn decorate(state: &OverlayBadgeState, item: &FileItem) -> ItemRoles {
        let mut roles = ItemRoles::default();
        state.decorator(dir_key(&dir())).decorate(item, &mut roles);
        roles
    }

    #[test]
    fn default_colors_are_visible_on_both_themes() {
        // Pins the acceptance criterion "distinguishable in both the light and dark themes" by a
        // check rather than by eye.
        for dark in [false, true] {
            let bg = colorref_to_rgb(tokens(dark).layer_fill_default);
            for (state, light, dk) in DEFAULT_COLORS {
                let fg = if dark { *dk } else { *light };
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= MIN_CONTRAST_RATIO,
                    "{state:?}: the {} color #{fg:06X} is {ratio:.2}:1 against the ground #{bg:06X}, below {MIN_CONTRAST_RATIO}:1",
                    if dark { "dark" } else { "light" },
                );
            }
        }
    }

    #[test]
    fn every_state_has_a_color_and_they_are_distinct() {
        // If a state is added and its color is forgotten, only that state **silently stops
        // showing a badge** (`decorate` skips a state whose color cannot be looked up).
        for state in OverlayState::ALL {
            assert!(
                DEFAULT_COLORS.iter().any(|(s, _, _)| s == state),
                "{state:?} has no color"
            );
        }
        assert_eq!(DEFAULT_COLORS.len(), OverlayState::ALL.len());
        for dark in [false, true] {
            let used: HashSet<u32> = DEFAULT_COLORS
                .iter()
                .map(|(_, l, d)| if dark { *d } else { *l })
                .collect();
            assert_eq!(
                used.len(),
                DEFAULT_COLORS.len(),
                "two states use the same color"
            );
        }
    }

    #[test]
    fn scanned_states_reach_the_row_as_overlays() {
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let items = vec![item("a.txt"), item("b.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        let a = decorate(&state, &items[0]);
        assert_eq!(a.overlays.len(), 1);
        assert_eq!(a.overlays[0].corner, OverlayCorner::BottomRight);
        assert_eq!(
            a.overlays[0].kind,
            OverlayKind::Dot {
                color: to_colorref(DEFAULT_COLORS[0].1).0
            }
        );
        // Meaning must not be conveyed by color alone. The info chip (#896) reads this and turns it
        // into text.
        assert_eq!(
            a.overlays[0].label_key,
            Some(OverlayState::Modified.label_key())
        );
        // An item with no state stays undecorated.
        assert!(decorate(&state, &items[1]).overlays.is_empty());
    }

    #[test]
    fn a_model_only_sees_its_own_directory() {
        // The scan results of another folder must not leak into the rows of the current folder.
        // With a single-level table keyed by path, merely having a same-named file in another
        // folder would mix them up.
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let items = vec![item("a.txt")];
        state.set_states(
            "C:\\other".to_string(),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        assert!(decorate(&state, &items[0]).overlays.is_empty());
    }

    #[test]
    fn an_empty_scan_result_replaces_the_previous_one() {
        // Unless "scanned but no badge" is stored, the previous results remain in a folder that is
        // not under Git.
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let items = vec![item("a.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );
        assert_eq!(decorate(&state, &items[0]).overlays.len(), 1);

        state.set_states(dir_key(&dir()), OverlayStates::default());
        assert!(decorate(&state, &items[0]).overlays.is_empty());
    }

    #[test]
    fn parent_dir_never_gets_a_badge() {
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let parent = FileItem::new(
            "..".to_string(),
            PathBuf::from("C:\\repo\\a.txt"), // Deliberately given a path that has a state.
            FileType::ParentDir,
            0,
            None,
            0,
        );
        let items = vec![item("a.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        assert!(decorate(&state, &parent).overlays.is_empty());
    }

    #[test]
    fn high_contrast_draws_no_badges() {
        // #905: do not mix in custom colors in high contrast. Keep the states and drop only the
        // colors.
        let state = OverlayBadgeState::new();
        let items = vec![item("a.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        state.refresh_colors(&hc_tokens(), &enabled_config());
        assert!(decorate(&state, &items[0]).overlays.is_empty());

        // Once high contrast is left, the badges show again without scanning again.
        state.refresh_colors(&tokens(false), &enabled_config());
        assert_eq!(decorate(&state, &items[0]).overlays.len(), 1);
    }

    #[test]
    fn the_config_switch_turns_the_badges_off() {
        let state = OverlayBadgeState::new();
        let items = vec![item("a.txt")];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &items),
        );

        let off = AppConfig {
            overlays: Some(OverlayConfig {
                enabled: Some(false),
            }),
            ..AppConfig::default()
        };
        state.refresh_colors(&tokens(false), &off);
        assert!(decorate(&state, &items[0]).overlays.is_empty());
    }

    #[test]
    fn light_and_dark_resolve_to_different_colors() {
        let light = build_colors(&tokens(false), &enabled_config());
        let dark = build_colors(&tokens(true), &enabled_config());
        assert_ne!(
            light.get(&OverlayState::Modified),
            dark.get(&OverlayState::Modified)
        );
    }

    #[test]
    fn retain_keeps_only_the_directories_still_shown() {
        // If scan results pile up every time a tab is opened, the table grows the longer the app is
        // used. Conversely, if even a directory that should be kept is dropped, the badges of a tab
        // that stays open silently disappear.
        let state = OverlayBadgeState::new();
        state.refresh_colors(&tokens(false), &enabled_config());
        let here = vec![item("a.txt")];
        let gone = vec![FileItem::new(
            "a.txt".to_string(),
            PathBuf::from("C:\\gone\\a.txt"),
            FileType::File,
            0,
            None,
            0,
        )];
        state.set_states(
            dir_key(&dir()),
            scan(&[("a.txt", OverlayState::Modified)], &here),
        );
        let mut gone_registry = OverlayProviderRegistry::new();
        gone_registry.register(Arc::new(Fixed(
            vec![("a.txt", OverlayState::Conflict)],
            OverlayCorner::BottomRight,
        )));
        state.set_states(
            "C:\\gone".to_string(),
            gone_registry.scan(
                &VirtualPath::from_physical(PathBuf::from("C:\\gone")),
                &gone,
            ),
        );

        let decorate_in = |dir: &str, item: &FileItem| {
            let mut roles = ItemRoles::default();
            state.decorator(dir.to_string()).decorate(item, &mut roles);
            roles
        };
        assert_eq!(decorate_in("C:\\gone", &gone[0]).overlays.len(), 1);

        let keep: HashSet<String> = [dir_key(&dir())].into_iter().collect();
        state.retain_dirs(&keep);

        assert!(decorate_in("C:\\gone", &gone[0]).overlays.is_empty());
        assert_eq!(decorate(&state, &here[0]).overlays.len(), 1);
    }

    #[test]
    fn colorref_conversion_round_trips() {
        // COLORREF is 0x00BBGGRR. Mixing up R and B swaps red and blue.
        assert_eq!(to_colorref(0xFF0000), COLORREF(0x0000_00FF));
        for rgb in [0x000000, 0xFFFFFF, 0x8A4B00] {
            assert_eq!(colorref_to_rgb(to_colorref(rgb)), rgb);
        }
    }
}
