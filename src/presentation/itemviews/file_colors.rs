//! Color coding by extension and grayed-out display of hidden files (#865), the warning color for
//! disguised names (#1372), color coding by the elapsed time of the modified time (#1416), and
//! color coding by attribute and by the elapsed time of the created time (#1438).
//!
//! Changes the text color of the **name** in the list per extension group (executable / archive /
//! image / video / audio / document). (How far the color reaches is the renderer's responsibility;
//! the Size, Type and Modified columns keep the default color.) The correspondence between groups
//! and extensions is held as the single definition by [`FileTypeGroup`], and this module decides
//! only "group → color per theme".
//!
//! # How it works
//!
//! The resolved colors are pre-expanded into [`FileColorTable`] (a flat map from extension to
//! `COLORREF`), and [`FileColorDecorator`] reads it through an `Arc<RwLock<_>>`.
//! `RowDecorator::decorate` runs **for every visible row, on every repaint**, so it is not
//! implemented in a way that goes through the groups one by one and does a linear search of the
//! extension lists (the trait's doc forbids that).
//!
//! The recomputation of the table rides on theme re-application
//! (`LayoutController::apply_theme_all`). A settings change (`AppMessage::SettingsChanged`) goes
//! through the same function, so one hook in this place is enough. The models merely share an
//! `Arc`, so there is no need to rebuild a model when a color changes (the next repaint shows the
//! new color).
//!
//! # Warning for disguised names (#1372)
//!
//! A name put together with the aim of disguise (judged by [`domain::suspicious_name`]) is drawn
//! in the warning color, **overriding** the extension group's color. The priority is resolved
//! inside one [`RowDecorator`] rather than expressed by the order of decorators because the two
//! fight over the same `ItemRoles::text_color` — with separate decorators, the invariant "the
//! warning comes after the extension color" would be buried in the order of
//! `RowDecorators::into_vec`, and the moment that order is changed the warning silently
//! disappears.
//!
//! The warning is **independent** of the `enabled` of extension color coding (the same as the
//! graying out of hidden files). A display meant to prevent mistaken execution must not be
//! silenced as collateral of turning off a decoration preference.
//!
//! [`domain::suspicious_name`]: crate::domain::suspicious_name
//!
//! # Color coding by elapsed time (#1416)
//!
//! Divides the time elapsed since the last modification into 4 bands ([`AgeBand`]), and changes
//! the text color of the **Modified column** per band. Whereas the two above are on the Name
//! column ([`ItemRoles::text_color`]), this uses [`ItemRoles::modified_color`], so both appear at
//! the same time on the same row — hence, unlike the two above, there is no need to decide a
//! priority, and it does not depend on the order of [`RowDecorator`]s either.
//!
//! Only this one is **disabled by default** (opt-in). The extension color is applied only to the
//! kinds that match and the warning only to rare names, but the elapsed time always matches
//! exactly one band on every row, so turning it on by default would change the look of every row
//! of the list.
//!
//! The band is judged from the current time at every draw (the color table holds only the
//! **colors** of the bands). If "now" were folded into the table side, the time would freeze in a
//! window left open without changing the theme or the settings.
//!
//! [`ItemRoles::text_color`]: crate::application::item_model::ItemRoles::text_color
//! [`ItemRoles::modified_color`]: crate::application::item_model::ItemRoles::modified_color
//!
//! # Color coding by attribute (#1438)
//!
//! Draws the **name** of an item that has an attribute ([`FileAttrKind`]) such as read-only or
//! system in a dedicated color. The column it rides on is the Name column, so it fights over the
//! same [`ItemRoles::text_color`] as the extension group color and the disguised-name warning. The
//! priority is **disguised name > attribute > extension**, and, for the same reason as the
//! warning, it is resolved inside one [`RowDecorator`]. The attribute ranks above the extension
//! because an attribute expresses **the state of this one item** whereas an extension expresses
//! **a set called a kind**, and it was the user who turned this default-off one on — what the
//! person who switched it on expects is that "the attribute shows".
//!
//! The rules are an **ordered table**, and the color of the first rule that hits is taken. The
//! reason it is not a form with a fixed color per attribute is so that, when the evaluation
//! expression foundation of #1474 arrives in the future, it can be extended just by replacing
//! `attr = "readonly"` with `when = "<expression>"`.
//!
//! **The 2 default rules (read-only and system) use the same single color.** The Name column
//! already carries 7 hues, the 6 groups + the warning, and when measured **only one hue remains
//! that can be kept 40° away from every existing color** (the largest gap is 105°, between
//! `Video` at 32.6° and `Image` at 137.6°). If a hue were assigned per attribute, that 40° — the
//! same gate that `MIN_WARNING_HUE_DISTANCE` imposes on the warning color — could not be kept. A
//! user who wants to tell them apart can write a color per rule.
//!
//! The hidden attribute is left out of the default rules because there is already another way of
//! expressing it, the grayed-out display (`dim_hidden`) (it can be written in a rule).
//! Directories are not excluded wholesale, which differs from extension color coding, because
//! **attributes have meaning for folders too** (system folders, hidden folders, NTFS
//! compression/encryption). But **`READONLY` alone means something different on a folder** — see
//! [`FileAttrKind::applies_to_dir`] for details.
//!
//! # Color coding by the elapsed time of the created time (#1438)
//!
//! Shares the bands and the color table of [`AgeBand`] **as they are** with the Modified column,
//! and puts them on the Created column (#1500) as [`ItemRoles::created_color`]. The color table
//! is not split because the color of a band expresses one meaning, "new = warm color, old = cool
//! color" — if each column had different colors, the same "within 24 hours" would be a different
//! color depending on the column and the meaning would collapse. Splitting the role is, on the
//! contrary, a must, because it is normal for the modified and created bands to differ on the same
//! row (a file that was edited many times after it was created).
//!
//! This one is also **disabled by default**. The Created column itself is hidden by default (some
//! FSes do not supply it; #1748), so even if it is enabled, nothing changes until the column is
//! shown.
//!
//! [`ItemRoles::created_color`]: crate::application::item_model::ItemRoles::created_color
//!
//! # High contrast
//!
//! In high contrast the table is emptied and no color coding is done at all (the same reason as
//! #905: do not mix colors the system did not expect into a color scheme whose contrast is meant
//! to be guaranteed). The graying out of hidden files, the warning color for disguised names, the
//! color coding by elapsed time and the color coding by attribute are all stopped likewise (this
//! does not remove the warning itself but **stops conveying it by color** — high contrast is a
//! color scheme that distinguishes by shape rather than color, so adding color would not get
//! through).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::COLORREF;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_ENCRYPTED,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM,
};

use crate::application::item_model::{ItemRoles, RowDecorator};
use crate::domain::config::AppConfig;
use crate::domain::file_system::{FileItem, FileType};
use crate::domain::file_type_group::FileTypeGroup;
use crate::domain::suspicious_name::suspicion;
use crate::presentation::theme::color_tokens::{ColorTokens, parse_hex_rgb, to_colorref};

/// Default color per group (`0xRRGGBB`). The light and dark faces sit side by side on one line,
/// which prevents the accident of adding only one of them.
///
/// The values are chosen to meet the WCAG 2.1 body-text criterion of a 4.5:1 or higher contrast
/// ratio against the theme's default ground (`layer_fill_default`)
/// (`default_colors_are_readable_on_both_themes` verifies it).
const DEFAULT_COLORS: &[(FileTypeGroup, u32, u32)] = &[
    // (group, light, dark)
    (FileTypeGroup::Executable, 0xB3261E, 0xFF8A80),
    (FileTypeGroup::Archive, 0x7A3E9D, 0xD9A6F2),
    (FileTypeGroup::Image, 0x136F2E, 0x6FD98A),
    (FileTypeGroup::Video, 0x8A4B00, 0xF0B06A),
    (FileTypeGroup::Audio, 0x00696B, 0x5FD6D9),
    (FileTypeGroup::Document, 0x1A5FB4, 0x8AB8F0),
];

/// The warning color for disguised names (`0xRRGGBB`; light, dark). #1372.
///
/// # Why it is not orange
///
/// The As/R that this came from uses orange, and the Issue also made the default orange-ish. But
/// in this app orange is already taken — the default color of `Video` has a hue of ≈32° and
/// `Executable` ≈3°, and if a warning orange were placed between them it would be only about 10°
/// away from **the color of executables, the most likely target of a warning**. A "top-priority
/// warning" that cannot be told apart from an existing group is pointless, so a magenta-ish color
/// is taken.
///
/// The most crowded part of the hue circle is between `Executable` (≈3°) and `Archive` (≈278°),
/// and the position that bisects it gives the largest margin that can be had (about 42°). Both
/// light and dark **aim at that bisecting point**, and
/// `warning_color_is_distinct_from_every_group_color` guards it with `MIN_WARNING_HUE_DISTANCE`
/// (40°) as the gate. If the dark side were simply made "the light color brightened", its R and G
/// would equal those of the dark color of `Executable` (`#FF8A80`), and **the combination where
/// discrimination is most needed** (a disguised name vs. a plain executable) would become the
/// closest, so blue is added to move it away.
const SUSPICIOUS_COLOR: (u32, u32) = (0xA3006E, 0xFF82D1);

/// The attribute that color coding by attribute (#1438) looks at. In one-to-one correspondence
/// with the spelling written in `attr` of the config.
///
/// The enum is put in between, rather than having users write `FILE_ATTRIBUTE_*` directly, in
/// order to let through **only the bits that make sense as material for color coding** among the
/// bits that can appear in `attributes`. `DIRECTORY` can be expressed by `is_dir`, and
/// `REPARSE_POINT` is an internal matter used by the guard of recursive scanning (#1402); neither
/// is in the vocabulary of a user who "wants to make this item stand out".
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum FileAttrKind {
    /// Read-only (`FILE_ATTRIBUTE_READONLY`).
    ReadOnly,
    /// Hidden (`FILE_ATTRIBUTE_HIDDEN`). Not in the default rules (there is the grayed-out display
    /// `dim_hidden`).
    Hidden,
    /// System (`FILE_ATTRIBUTE_SYSTEM`).
    System,
    /// Archive (`FILE_ATTRIBUTE_ARCHIVE`). **A different thing from the archive group
    /// (`FileTypeGroup::Archive`)**; it is set on almost every file, so it is not in the default
    /// rules.
    Archive,
    /// NTFS compression (`FILE_ATTRIBUTE_COMPRESSED`).
    Compressed,
    /// NTFS encryption (`FILE_ATTRIBUTE_ENCRYPTED`).
    Encrypted,
}

impl FileAttrKind {
    /// All attributes. Used by the scan that checks the config spellings.
    pub const ALL: [FileAttrKind; 6] = [
        FileAttrKind::ReadOnly,
        FileAttrKind::Hidden,
        FileAttrKind::System,
        FileAttrKind::Archive,
        FileAttrKind::Compressed,
        FileAttrKind::Encrypted,
    ];

    /// The stable string for the config key.
    pub fn as_str(self) -> &'static str {
        match self {
            FileAttrKind::ReadOnly => "readonly",
            FileAttrKind::Hidden => "hidden",
            FileAttrKind::System => "system",
            FileAttrKind::Archive => "archive",
            FileAttrKind::Compressed => "compressed",
            FileAttrKind::Encrypted => "encrypted",
        }
    }

    /// Restores from a config string (the inverse of [`as_str`](Self::as_str)). `None` for an
    /// unknown spelling.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// The corresponding `FILE_ATTRIBUTE_*` bit.
    ///
    /// The value is not written out but taken from the constants of the `windows` crate. A mix-up
    /// such as a hand-written `0x800` turning out to be a different attribute cannot be noticed
    /// even by rereading (the same form as #1946).
    fn bit(self) -> u32 {
        match self {
            FileAttrKind::ReadOnly => FILE_ATTRIBUTE_READONLY.0,
            FileAttrKind::Hidden => FILE_ATTRIBUTE_HIDDEN.0,
            FileAttrKind::System => FILE_ATTRIBUTE_SYSTEM.0,
            FileAttrKind::Archive => FILE_ATTRIBUTE_ARCHIVE.0,
            FileAttrKind::Compressed => FILE_ATTRIBUTE_COMPRESSED.0,
            FileAttrKind::Encrypted => FILE_ATTRIBUTE_ENCRYPTED.0,
        }
    }

    /// Whether **the attribute has its literal meaning** for a directory.
    ///
    /// Only `READONLY` is `false`. **On a folder this bit is not "read-only" but the mark of "has a
    /// custom view (has a `desktop.ini`)"**, and Microsoft's documentation also states that it is
    /// not honored on directories. In a measurement too (the dev machine, 2026-09-05), **13 of the
    /// 62 folders** directly under the user profile are `READONLY` — Desktop / Documents /
    /// Downloads / Pictures / OneDrive line up. If it were applied, **the most frequently opened
    /// folders would all get the attribute color** and the color would convey nothing (a mix-up of
    /// the same form as #1571 not mapping `SFGAO_READONLY` onto the real attributes).
    ///
    /// The other attributes keep their meaning on folders (system folders, hidden folders and NTFS
    /// compression/encryption are set per directory).
    ///
    /// **This is the only exception in the rule table** — even a user who wrote `attr =
    /// "readonly"` gets no color on folders (otherwise "only lines that cannot be interpreted are
    /// dropped", and a line that was written always takes effect). Once `when = "<expression>"`
    /// can be written with the evaluation expression foundation of #1474, this exception becomes
    /// a form where users can write `readonly && !is_dir` themselves, and can be removed.
    fn applies_to_dir(self) -> bool {
        !matches!(self, FileAttrKind::ReadOnly)
    }
}

/// The default rules used when color coding by attribute is enabled (#1438). **The order is the
/// evaluation order.**
///
/// Both rules get the same color ([`DEFAULT_ATTRIBUTE_COLOR`]). The reason is in the module doc,
/// "Color coding by attribute" — only one gap of hue remains on the Name column.
const DEFAULT_ATTRIBUTE_RULES: &[FileAttrKind] = &[FileAttrKind::ReadOnly, FileAttrKind::System];

/// The attribute color (`0xRRGGBB`; light, dark). #1438.
///
/// The hue ≈85° (yellow-green) is the middle of **the only gap where a margin of 40° or more
/// remained** when the hues of the 7 existing colors (the 6 groups + the disguised-name warning)
/// were measured (between `Video` at 32.6° and `Image` at 137.6°).
/// `attribute_color_is_distinct_from_every_group_color` guards it as the gate.
///
/// Both light and dark are placed at the same hue and fitted to the ground by brightness alone —
/// if the hue moved here, "the attribute color would look like a different meaning after
/// switching the theme".
const DEFAULT_ATTRIBUTE_COLOR: (u32, u32) = (0x467800, 0xA5D364);

/// The bands of elapsed time since the modified time (#1416). The order is newest first, and it
/// is the index of the color table that `FileColorTable` holds as it is.
///
/// The boundaries are fixed (24 hours / 7 days / 30 days) and not made a setting. If the number
/// of bands and the boundaries were variable, the premise "the default colors and the bands
/// correspond one to one" would collapse and the convention for overrides could not be written.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AgeBand {
    /// Within 24 hours.
    Day,
    /// Within 7 days.
    Week,
    /// Within 30 days.
    Month,
    /// Older than that.
    Older,
}

impl AgeBand {
    /// All bands, newest first. Doubles as the scan for config overrides and the index of the
    /// default colors.
    pub const ALL: [AgeBand; 4] = [AgeBand::Day, AgeBand::Week, AgeBand::Month, AgeBand::Older];

    /// The stable string for the config key.
    pub fn as_str(self) -> &'static str {
        match self {
            AgeBand::Day => "day",
            AgeBand::Week => "week",
            AgeBand::Month => "month",
            AgeBand::Older => "older",
        }
    }

    /// Restores a band from a config string (the inverse of [`as_str`](Self::as_str)). `None` for
    /// an unknown spelling.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.as_str() == s)
    }

    /// The position within [`ALL`](Self::ALL) (= the index of the color table).
    fn index(self) -> usize {
        match self {
            AgeBand::Day => 0,
            AgeBand::Week => 1,
            AgeBand::Month => 2,
            AgeBand::Older => 3,
        }
    }

    /// The band that an elapsed time belongs to. Exactly on a boundary goes to **the newer side**
    /// ("within 24 hours" includes 24 hours).
    fn of(elapsed: Duration) -> Self {
        const DAY: Duration = Duration::from_secs(24 * 60 * 60);
        const WEEK: Duration = Duration::from_secs(7 * 24 * 60 * 60);
        const MONTH: Duration = Duration::from_secs(30 * 24 * 60 * 60);
        if elapsed <= DAY {
            AgeBand::Day
        } else if elapsed <= WEEK {
            AgeBand::Week
        } else if elapsed <= MONTH {
            AgeBand::Month
        } else {
            AgeBand::Older
        }
    }
}

/// Default color per band (`0xRRGGBB`; light, dark). The same order as [`AgeBand::ALL`].
///
/// Laid out as a "heat" ordering: the newer, the warmer, and the older, the cooler (the hot/cold of
/// One Commander). That adjacent bands have close hues is right for a ramp, so the gate for
/// discrimination is not the hue distance but **the ΔE of CIELAB**
/// (`age_bands_are_mutually_distinguishable` verifies it). With hue distance as the gate, the 4
/// bands would be forced to scatter across the rainbow, and "which is newer" could no longer be
/// read.
///
/// Some combinations have hues close to the color of an extension group ([`DEFAULT_COLORS`]), but
/// the two appear in **separate columns**, so they cannot be mixed up (Name column = extension,
/// Modified column = elapsed time).
const DEFAULT_AGE_COLORS: &[(AgeBand, u32, u32)] = &[
    // (band, light, dark)
    (AgeBand::Day, 0xC43E00, 0xFF9E6B),
    (AgeBand::Week, 0x8A6A00, 0xE0C060),
    (AgeBand::Month, 0x1A6E5E, 0x66D6BC),
    (AgeBand::Older, 0x5B6270, 0xA8B0BE),
];

/// The resolved "extension → row text color" table.
///
/// An empty table = no color coding (disabled by a setting, or high contrast). The key is a
/// `&'static str` so as to borrow the static table of [`FileTypeGroup::extensions`] as it is (no
/// string allocation per row).
#[derive(Debug, Default)]
pub struct FileColorTable {
    by_extension: HashMap<&'static str, COLORREF>,
    /// Whether to gray out items with the hidden attribute.
    dim_hidden: bool,
    /// The warning color painted on disguised names (#1372). `None` means no warning (disabled by
    /// a setting, or high contrast). It is also the gate for whether the judgment itself runs, so
    /// when disabled the scan of names does not happen either.
    suspicious: Option<COLORREF>,
    /// The elapsed-time colors painted on the Modified column (#1416). The same order as
    /// [`AgeBand::ALL`]. `None` means no color coding (**the default**, disabled by a setting, or
    /// high contrast). It is also the gate for the judgment, so when disabled even fetching the
    /// current time does not happen.
    age: Option<[COLORREF; AgeBand::ALL.len()]>,
    /// The elapsed-time colors painted on the Created column (#1438). The content is **the same
    /// color table** as [`age`](Self::age), held as a gate independent per column (only one of
    /// them can be enabled). `None` means no color coding (**the default**).
    created_age: Option<[COLORREF; AgeBand::ALL.len()]>,
    /// The name color by attribute (#1438). `(attribute, color)` pairs lined up in **evaluation
    /// order**, and the color of the first rule that hits is used. Empty = no color coding (**the
    /// default**, disabled by a setting, high contrast, or not a single rule could be
    /// interpreted). It is also the gate for the judgment, so when empty even the matching of
    /// attributes does not happen.
    ///
    /// It holds [`FileAttrKind`] rather than bits because whether a hit happens is not decided by
    /// the bits alone ([`FileAttrKind::applies_to_dir`]).
    attributes: Vec<(FileAttrKind, COLORREF)>,
}

impl FileColorTable {
    /// Builds the table from the current theme tokens and settings.
    ///
    /// In high contrast it is always empty with no graying out (regardless of the setting passed
    /// in).
    pub fn build(tokens: &ColorTokens, config: &AppConfig) -> Self {
        if tokens.high_contrast {
            return Self::default();
        }
        // Every color uses whether the ground is dark, so decide it before the early return on
        // `enabled`.
        let dark = is_dark_surface(tokens.layer_fill_default);
        // The color table of the elapsed-time bands is shared by the Modified and Created
        // columns. **Build it once** — calling `resolve_age_colors` per column would log the
        // warning for a broken override twice.
        let (age_modified, age_created) = (
            config.modified_age_colors_enabled(),
            config.created_age_colors_enabled(),
        );
        let bands = (age_modified || age_created).then(|| resolve_age_colors(config, dark));
        let mut table = Self {
            by_extension: HashMap::new(),
            dim_hidden: config.dim_hidden_files(),
            // The warning color (#1372) is resolved before `enabled`. Even if color coding by
            // extension is turned off, the warning remains (the same independence as
            // `dim_hidden`).
            suspicious: config
                .warn_suspicious_names()
                .then(|| to_colorref(resolve_suspicious_rgb(config, dark))),
            // The elapsed-time colors (#1416 / #1438) are also before `enabled`. The columns they
            // ride on are separate (Name column / Modified column / Created column), and there is
            // no relation where turning one off turns the other off too.
            age: if age_modified { bands } else { None },
            created_age: if age_created { bands } else { None },
            // The attribute color (#1438) is also before `enabled`, but this one rides on **the
            // same Name column**. It is still made independent because extension color coding is
            // a decoration preference that "expresses a kind by color", whereas the attribute
            // color is a display of the state "this item needs care in handling" (the same as
            // `dim_hidden`).
            attributes: if config.attribute_colors_enabled() {
                resolve_attribute_rules(config, dark)
            } else {
                Vec::new()
            },
        };
        if !config.file_colors_enabled() {
            return table;
        }
        let overrides = config.file_color_overrides(dark);
        for (group, light_rgb, dark_rgb) in DEFAULT_COLORS {
            // Settings overrides are interpreted entry by entry. An unreadable color or an unknown
            // group name drops only that entry, and the colors of the other groups stay at their
            // defaults.
            let rgb = match overrides.get(group.as_str()) {
                Some(text) => match parse_hex_rgb(text) {
                    Some(rgb) => rgb,
                    None => {
                        log::warn!(
                            "[file_colors] cannot interpret the color {text:?} of group {}; using the default",
                            group.as_str()
                        );
                        if dark { *dark_rgb } else { *light_rgb }
                    }
                },
                None => {
                    if dark {
                        *dark_rgb
                    } else {
                        *light_rgb
                    }
                }
            };
            let color = to_colorref(rgb);
            for ext in group.extensions() {
                table.by_extension.insert(ext, color);
            }
        }
        for key in overrides.keys() {
            if FileTypeGroup::parse(key).is_none() {
                log::warn!("[file_colors] ignoring the unknown group name {key:?}");
            }
        }
        table
    }

    /// The color for an extension (without the dot). `None` if unregistered.
    ///
    /// The static table is ASCII lowercase, so the input is first looked up as it is, and only on
    /// a miss lowercased and looked up again. Most extensions are already lowercase, which avoids
    /// an allocation per row.
    fn color_for_extension(&self, ext: &str) -> Option<COLORREF> {
        if let Some(color) = self.by_extension.get(ext) {
            return Some(*color);
        }
        if ext.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = ext.to_ascii_lowercase();
            return self.by_extension.get(lower.as_str()).copied();
        }
        None
    }

    /// The color of the rule that **first hits** a set of attribute bits (#1438). `None` if none
    /// hits.
    ///
    /// The scan is the order of the rules itself. There are at most 6 rules (the count of
    /// [`FileAttrKind::ALL`]) and each is only a bit test, so it is no problem even if `decorate`
    /// calls it for every visible row.
    ///
    /// `is_dir` is taken because some attributes change meaning on directories
    /// ([`FileAttrKind::applies_to_dir`]). A rule that does not hit is **skipped and the next one
    /// is looked at** — if the scan were cut off there, from the second rule on, the rules of a
    /// user who wrote `readonly` first would stop working only for folders.
    fn attribute_color(&self, attributes: u32, is_dir: bool) -> Option<COLORREF> {
        self.attributes
            .iter()
            .find(|(kind, _)| (!is_dir || kind.applies_to_dir()) && attributes & kind.bit() != 0)
            .map(|(_, color)| *color)
    }
}

/// Decides the warning color (`0xRRGGBB`) from the settings and whether the ground is dark. An
/// unreadable override falls to the default.
///
/// As with the group color overrides, "a single broken line does not take down the whole feature"
/// — to stop showing the warning just because its color cannot be read would let a slip in the
/// settings silence a safety feature.
fn resolve_suspicious_rgb(config: &AppConfig, dark: bool) -> u32 {
    let (light_rgb, dark_rgb) = SUSPICIOUS_COLOR;
    let fallback = if dark { dark_rgb } else { light_rgb };
    match config.suspicious_name_color(dark) {
        Some(text) => parse_hex_rgb(text).unwrap_or_else(|| {
            log::warn!(
                "[file_colors] cannot interpret the disguised-name warning color {text:?}; using the default"
            );
            fallback
        }),
        None => fallback,
    }
}

/// Decides the color of each elapsed-time band (#1416) from the settings and whether the ground is
/// dark.
///
/// As with the group color overrides, "a single broken line does not take down the whole feature"
/// — an unreadable color or an unknown band name drops only that entry, and the other bands stay
/// at their defaults.
fn resolve_age_colors(config: &AppConfig, dark: bool) -> [COLORREF; AgeBand::ALL.len()] {
    let overrides = config.modified_age_color_overrides(dark);
    let mut colors = [COLORREF(0); AgeBand::ALL.len()];
    for (band, light_rgb, dark_rgb) in DEFAULT_AGE_COLORS {
        let fallback = if dark { *dark_rgb } else { *light_rgb };
        let rgb = match overrides.get(band.as_str()) {
            Some(text) => parse_hex_rgb(text).unwrap_or_else(|| {
                log::warn!(
                    "[file_colors] cannot interpret the color {text:?} of elapsed-time band {}; using the default",
                    band.as_str()
                );
                fallback
            }),
            None => fallback,
        };
        colors[band.index()] = to_colorref(rgb);
    }
    for key in overrides.keys() {
        if AgeBand::parse(key).is_none() {
            log::warn!("[file_colors] ignoring the unknown elapsed-time band {key:?}");
        }
    }
    colors
}

/// Builds the attribute color coding rules (#1438) in evaluation order from the settings and
/// whether the ground is dark.
///
/// If rules were **not written** (`None`), the built-in defaults ([`DEFAULT_ATTRIBUTE_RULES`]) are
/// used, and if an **empty table was written** (`Some(&[])`), there are no rules. If the two were
/// collapsed together, the default rules would come back to a user who wrote an empty table.
///
/// As with the group color overrides, "a single broken line does not take down the whole feature"
/// — a line with no attribute name or with an unknown attribute name drops only that line, and an
/// unreadable color falls to the default color while the rule itself is kept. **If every line is
/// dropped there are no rules**, and it does not go back to the built-in defaults there (rules
/// that the user replaced silently coming back would be harder to explain).
fn resolve_attribute_rules(config: &AppConfig, dark: bool) -> Vec<(FileAttrKind, COLORREF)> {
    let (light_rgb, dark_rgb) = DEFAULT_ATTRIBUTE_COLOR;
    let fallback = if dark { dark_rgb } else { light_rgb };
    let Some(configured) = config.attribute_color_rules() else {
        return DEFAULT_ATTRIBUTE_RULES
            .iter()
            .map(|kind| (*kind, to_colorref(fallback)))
            .collect();
    };
    let mut rules = Vec::with_capacity(configured.len());
    for rule in configured {
        let Some(name) = rule.attr.as_deref() else {
            log::warn!("[file_colors] ignoring a color coding rule with no attribute name");
            continue;
        };
        let Some(kind) = FileAttrKind::parse(name) else {
            log::warn!(
                "[file_colors] ignoring the color coding rule of the unknown attribute name {name:?}"
            );
            continue;
        };
        let text = if dark {
            rule.dark.as_deref()
        } else {
            rule.light.as_deref()
        };
        let rgb = match text {
            Some(text) => parse_hex_rgb(text).unwrap_or_else(|| {
                log::warn!("[file_colors] cannot interpret the color {text:?} of attribute {name}; using the default");
                fallback
            }),
            None => fallback,
        };
        rules.push((kind, to_colorref(rgb)));
    }
    rules
}

/// The time elapsed from `time` until now.
///
/// For a future date (a clock skew, or a value reported by an archive or a cloud),
/// `duration_since` returns `Err`. It falls to elapsed 0, i.e. the newest band (safer than wrongly
/// conveying "old").
fn elapsed_since(time: SystemTime) -> Duration {
    SystemTime::now()
        .duration_since(time)
        .unwrap_or(Duration::ZERO)
}

/// Shared handle to the color table. `WindowState` owns one, and the [`FileColorDecorator`] of each
/// model and theme re-application see the same instance.
#[derive(Clone, Default)]
pub struct FileColorState {
    table: Arc<RwLock<FileColorTable>>,
}

impl FileColorState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuilds the color table from the current theme and settings (called on theme
    /// re-application and on a settings change). The existing models see the same instance through
    /// the `Arc`, so the next repaint uses the new colors.
    pub fn refresh(&self, tokens: &ColorTokens, config: &AppConfig) {
        let table = FileColorTable::build(tokens, config);
        if let Ok(mut guard) = self.table.write() {
            *guard = table;
        }
    }

    /// Returns the decorator to plug in when a model is built (`build_list_model`).
    pub fn decorator(&self) -> FileColorDecorator {
        FileColorDecorator {
            table: self.table.clone(),
        }
    }
}

/// A [`RowDecorator`] that applies the extension group colors, the grayed-out display of hidden
/// files (#865) and the warning color for disguised names (#1372).
#[derive(Clone)]
pub struct FileColorDecorator {
    table: Arc<RwLock<FileColorTable>>,
}

impl RowDecorator for FileColorDecorator {
    fn decorate(&self, item: &FileItem, roles: &mut ItemRoles) {
        // `..` is the entry point to the adjacent folder, not an item of that folder. Both its
        // attributes and its name may be the parent's, so it is made a target of neither color
        // coding nor graying out (the same shape as #1274 / #1103).
        if item.file_type == FileType::ParentDir {
            return;
        }
        let Ok(table) = self.table.read() else {
            return;
        };
        // The disguised-name warning (#1372) **takes priority over** the extension group color.
        // `invoice.pdf.exe` is also an executable, but showing the executable color here would
        // mean "it is displayed in a form that reveals it is an executable", and the meaning of
        // the warning would vanish.
        //
        // When the table has no warning color (disabled by a setting, or high contrast), short-
        // circuit so that the scan of the name (`suspicion`) itself does not happen — `decorate`
        // runs for every visible row and every repaint.
        if let Some(color) = table.suspicious
            && suspicion(&item.name, item.is_dir()).is_some()
        {
            roles.text_color = Some(color.0);
        }
        // The attribute color (#1438) **takes priority over** the extension group color. An
        // attribute expresses the state of this one item, whereas an extension is about its kind,
        // i.e. a set, and it was the user who turned this default-off one on — what the person who
        // switched it on expects is that "the attribute shows".
        //
        // **Directories are not excluded.** Extension color coding expresses the kind of the
        // content and so is not applied to folders, but for read-only folders and system folders
        // the attribute itself has meaning.
        //
        // When the table has no rules (the default, disabled by a setting, or high contrast),
        // short-circuit so that even the matching of attributes does not happen — `decorate` runs
        // for every visible row and every repaint.
        else if let Some(color) = table.attribute_color(item.attributes, item.is_dir()) {
            roles.text_color = Some(color.0);
        }
        // A directory can have an extension (`foo.bak\`), but the grouping expresses the kind of
        // the content, so it is not applied. The same decision as the `type=` filter of search
        // imposing `!item.is_dir()`.
        //
        // The extension is taken from the real name, not from `path`
        // ([`FileItem::extension_str`]). On Google Drive / Box, `path` is an opaque ID such as
        // `gdrive://{id}` / `box://{id}` with no extension, and looking at `path` would leave the
        // files of those FSes **entirely uncolored**.
        else if !item.is_dir()
            && let Some(ext) = item.extension_str()
            && let Some(color) = table.color_for_extension(ext)
        {
            roles.text_color = Some(color.0);
        }
        if table.dim_hidden && item.is_hidden() {
            roles.dimmed = true;
        }
        // The elapsed-time color of the Modified column (#1416). It is a role separate from the
        // Name column, so it does not fight over it with the extension color and warning color
        // above (both appear on the same row).
        //
        // When the table has no colors (the default, disabled by a setting, or high contrast),
        // short-circuit so that even fetching the current time does not happen — `decorate` runs
        // for every visible row and every repaint, and moreover the candidate collection of column
        // width autofit (#1829) calls `data()` over **the whole model**. For an item of a FS that
        // has no date (`last_modified: None`), the Modified column is `----` too, so no color is
        // applied.
        if let Some(age) = table.age
            && let Some(modified) = item.last_modified
        {
            roles.modified_color = Some(age[AgeBand::of(elapsed_since(modified)).index()].0);
        }
        // The elapsed-time color of the Created column (#1438). The color table is the same as
        // above, but the gate is separate, so either the Modified column only or the Created
        // column only can be enabled. For an item of a FS that has no created time (S3, SFTP/FTP,
        // archives, Dropbox; #1748), the column is `----` too, so no color is applied.
        if let Some(age) = table.created_age
            && let Some(created) = item.created
        {
            roles.created_color = Some(age[AgeBand::of(elapsed_since(created)).index()].0);
        }
    }
}

// The interpretation of spellings (`parse_hex_rgb`) and the conversion to `COLORREF`
// (`to_colorref`) are borrowed from `presentation::theme::color_tokens`. The alternating row color
// (#1430) also receives its color from the settings, so there is a single interpreter to keep the
// accepted spellings from drifting apart slightly in two places.

/// Whether the ground is dark. Used to decide whether to take the dark or the light default
/// colors.
///
/// It is decided by **the brightness of the actual ground** rather than the theme's `mode` so as
/// not to reproduce the resolution result of `ThemeMode::System` here. The tokens are already
/// resolved colors, so looking at them always agrees.
fn is_dark_surface(bg: COLORREF) -> bool {
    relative_luminance(colorref_to_rgb(bg)) < 0.5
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
    use crate::domain::config::{AttributeRuleConfig, FileColorConfig};
    use crate::presentation::theme::color_tokens::{AccentColors, SystemColors};
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    /// The contrast ratio required of the default colors (the WCAG 2.1 body-text criterion).
    const MIN_CONTRAST_RATIO: f64 = 4.5;

    /// The WCAG 2.1 contrast ratio (1.0..=21.0).
    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let (la, lb) = (relative_luminance(a), relative_luminance(b));
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn tokens(dark: bool) -> ColorTokens {
        ColorTokens::new(dark, AccentColors::DEFAULT)
    }

    /// An item of the local FS (the end of `path` matches `name`).
    fn item(name: &str, file_type: FileType, attributes: u32) -> FileItem {
        item_at(name, &format!("C:\\dir\\{name}"), file_type, attributes)
    }

    /// Gives `name` and `path` independently. This is to build an item whose real name cannot be
    /// restored from the path, like a FS with flat IDs (`gdrive://` / `box://`).
    fn item_at(name: &str, path: &str, file_type: FileType, attributes: u32) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(path),
            file_type,
            0,
            None,
            attributes,
        )
    }

    fn decorate(state: &FileColorState, item: &FileItem) -> ItemRoles {
        let mut roles = ItemRoles::default();
        state.decorator().decorate(item, &mut roles);
        roles
    }

    /// A configuration that simply uses the defaults (the same state as an old config that lacks
    /// the whole section).
    fn default_config() -> AppConfig {
        AppConfig::default()
    }

    #[test]
    fn default_colors_are_readable_on_both_themes() {
        // Pins the acceptance criterion "legibility is kept in both the light and dark themes" by
        // a check rather than by eye. When a color is added or changed, this is the gate. The
        // disguised-name warning color (#1372) also goes through the same gate — a color that
        // should catch the eye first would defeat its purpose if it sank into the ground.
        for dark in [false, true] {
            let bg = colorref_to_rgb(tokens(dark).layer_fill_default);
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let attribute = if dark {
                DEFAULT_ATTRIBUTE_COLOR.1
            } else {
                DEFAULT_ATTRIBUTE_COLOR.0
            };
            let subjects = DEFAULT_COLORS
                .iter()
                .map(|(group, light_rgb, dark_rgb)| {
                    (group.as_str(), if dark { *dark_rgb } else { *light_rgb })
                })
                .chain([("disguised name", warning), ("attribute", attribute)]);
            for (label, fg) in subjects {
                let ratio = contrast_ratio(fg, bg);
                assert!(
                    ratio >= MIN_CONTRAST_RATIO,
                    "{label}: the {} color #{fg:06X} is {ratio:.2}:1 against the ground #{bg:06X}, below {MIN_CONTRAST_RATIO}:1",
                    if dark { "dark" } else { "light" },
                );
            }
        }
    }

    /// The hue difference (in degrees) required of the warning color from every group color.
    ///
    /// A "top-priority warning" is pointless unless it looks different from the others at a
    /// glance. The orange the Issue named was sandwiched between `Video` (≈32°) and `Executable`
    /// (≈3°) and could not keep this distance; the very reason the default was made magenta-ish
    /// is written here.
    ///
    /// The value is placed **just below the maximum that can be had (about 42°, bisecting the gap
    /// between `Executable` and `Archive`)**. If loosened, a color that "passes the gate but is
    /// actually close" would be missed — in fact the first dark default `#FF8AC8` was only 36.5°
    /// from the dark color of `Executable`, and slipped through because the gate was 25° (a
    /// self-review medium).
    const MIN_WARNING_HUE_DISTANCE: f64 = 40.0;

    /// The hue of `0xRRGGBB` (0..360 degrees). `None` for an achromatic color (R=G=B).
    fn hue_degrees(rgb: u32) -> Option<f64> {
        let (r, g, b) = (
            ((rgb >> 16) & 0xFF) as f64 / 255.0,
            ((rgb >> 8) & 0xFF) as f64 / 255.0,
            (rgb & 0xFF) as f64 / 255.0,
        );
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let chroma = max - min;
        if chroma <= f64::EPSILON {
            return None;
        }
        let h = if max == r {
            ((g - b) / chroma).rem_euclid(6.0)
        } else if max == g {
            (b - r) / chroma + 2.0
        } else {
            (r - g) / chroma + 4.0
        };
        Some((h * 60.0).rem_euclid(360.0))
    }

    /// The shortest distance on the hue circle (0..=180 degrees).
    fn hue_distance(a: f64, b: f64) -> f64 {
        let d = (a - b).abs().rem_euclid(360.0);
        d.min(360.0 - d)
    }

    #[test]
    fn warning_color_is_distinct_from_every_group_color() {
        // If the warning color were made the same family as any of the extension groups, the
        // "top-priority warning" would just look like another group. When the default colors are
        // changed, this is the gate (choosing orange fails on the distance to `executable` /
        // `video`).
        for dark in [false, true] {
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let warning_hue = hue_degrees(warning)
                .unwrap_or_else(|| panic!("warning color #{warning:06X} is achromatic, no hue"));
            for (group, light_rgb, dark_rgb) in DEFAULT_COLORS {
                let fg = if dark { *dark_rgb } else { *light_rgb };
                let Some(group_hue) = hue_degrees(fg) else {
                    continue;
                };
                let distance = hue_distance(warning_hue, group_hue);
                assert!(
                    distance >= MIN_WARNING_HUE_DISTANCE,
                    "warning color #{warning:06X} (hue {warning_hue:.0}°) is only {distance:.0}° away from the {} {} color #{fg:06X} ({group_hue:.0}°)",
                    group.as_str(),
                    if dark { "dark" } else { "light" },
                );
            }
        }
    }

    #[test]
    fn default_colors_cover_every_extension_backed_group() {
        // If a group that has extensions is left without an assigned color, only that group
        // silently ends up uncolored. This fails when a group is added.
        for group in FileTypeGroup::ALL {
            let has_extensions = !group.extensions().is_empty();
            let has_color = DEFAULT_COLORS.iter().any(|(g, _, _)| g == group);
            assert_eq!(
                has_extensions,
                has_color,
                "the extension table and the default color of {} disagree",
                group.as_str()
            );
        }
    }

    /// Reads "key → `0xRRGGBB`" from the `# [file_colors.<section>]` block of
    /// `config.toml.example`. `section` is one of `light` / `dark` of the extension groups (#865)
    /// and `age_light` / `age_dark` of the elapsed-time bands (#1416).
    fn documented_colors(section: &str) -> BTreeMap<String, u32> {
        let example = include_str!("../../../config.toml.example");
        let header = format!("# [file_colors.{section}]");
        let mut out = BTreeMap::new();
        let mut inside = false;
        for line in example.lines() {
            let line = line.trim_end();
            if line == header {
                inside = true;
                continue;
            }
            if !inside {
                continue;
            }
            // A line of only the comment marker, or a non-comment line, ends the block.
            let Some(body) = line.strip_prefix("# ") else {
                break;
            };
            let Some((name, value)) = body.split_once('=') else {
                break;
            };
            let rgb = parse_hex_rgb(value.trim().trim_matches('"'))
                .unwrap_or_else(|| panic!("cannot read the {section} line of the example: {line}"));
            out.insert(name.trim().to_string(), rgb);
        }
        assert!(!out.is_empty(), "the example has no {header} block");
        out
    }

    #[test]
    fn config_example_documents_the_current_defaults() {
        // Stops drift where the default colors or groups were changed but `config.toml.example`
        // stays stale (the same aim as the key binding list being in sync with the table in
        // `binding.rs`).
        for (theme, dark) in [("light", false), ("dark", true)] {
            let documented = documented_colors(theme);
            let actual: BTreeMap<String, u32> = DEFAULT_COLORS
                .iter()
                .map(|(g, light, dk)| (g.as_str().to_string(), if dark { *dk } else { *light }))
                .collect();
            assert_eq!(
                documented, actual,
                "[file_colors.{theme}] of config.toml.example disagrees with the default colors"
            );
        }
    }

    #[test]
    fn light_and_dark_resolve_to_different_colors() {
        let light = FileColorTable::build(&tokens(false), &default_config());
        let dark = FileColorTable::build(&tokens(true), &default_config());
        let l = light.color_for_extension("exe").expect("no color in light");
        let d = dark.color_for_extension("exe").expect("no color in dark");
        assert_ne!(l, d, "the color does not switch with the theme");
    }

    #[test]
    fn known_extension_gets_group_color() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let expected = to_colorref(DEFAULT_COLORS[0].1).0; // Executable / light
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            Some(expected)
        );
        // An uppercase extension gets the same color.
        assert_eq!(
            decorate(&state, &item("SETUP.EXE", FileType::File, 0)).text_color,
            Some(expected)
        );
    }

    #[test]
    fn flat_id_filesystems_are_colored_by_display_name() {
        // The `path` of Google Drive / Box is an opaque ID such as `gdrive://{id}` /
        // `box://{id}`, with no extension. An implementation that takes the extension from `path`
        // would leave the files of these FSes entirely uncolored (PR#1285 review P2). The judgment
        // is made from the real name (`name`).
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let document = to_colorref(DEFAULT_COLORS[5].1).0; // Document / light
        for path in ["gdrive://1a2B3c4D5e", "box://1234567890"] {
            assert_eq!(
                decorate(&state, &item_at("report.pdf", path, FileType::File, 0)).text_color,
                Some(document),
                "{path} is not color coded by its real name"
            );
        }
    }

    #[test]
    fn opaque_id_path_is_never_read_as_an_extension() {
        // The guard in the opposite direction: even if a `.` slips into the ID, it is not misread
        // as an extension and colored. If the real name has no extension, uncolored is correct.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(
                &state,
                &item_at("README", "gdrive://abc.exe", FileType::File, 0)
            )
            .text_color,
            None
        );
    }

    #[test]
    fn unknown_extension_and_directories_stay_uncolored() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(&state, &item("notes.qqq", FileType::File, 0)).text_color,
            None
        );
        assert_eq!(
            decorate(&state, &item("noext", FileType::File, 0)).text_color,
            None
        );
        // A directory with an extension (`foo.zip\`) is not an archive, so no color is applied.
        assert_eq!(
            decorate(&state, &item("foo.zip", FileType::Directory, 0)).text_color,
            None
        );
    }

    #[test]
    fn hidden_items_are_dimmed_but_parent_dir_is_not() {
        const HIDDEN: u32 = 0x2;
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert!(decorate(&state, &item("secret.txt", FileType::File, HIDDEN)).dimmed);
        assert!(!decorate(&state, &item("plain.txt", FileType::File, 0)).dimmed);
        // `..` may carry the parent's attributes, but it is not made a decoration target.
        let parent = decorate(&state, &item("..", FileType::ParentDir, HIDDEN));
        assert!(!parent.dimmed);
        assert_eq!(parent.text_color, None);
    }

    #[test]
    fn hidden_dimming_survives_disabled_coloring() {
        // `enabled=false` turns off only the color coding. The grayed-out display is an
        // independent setting, so it remains.
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            None
        );
        assert!(decorate(&state, &item("secret.txt", FileType::File, 0x2)).dimmed);
    }

    #[test]
    fn dim_hidden_can_be_turned_off_alone() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                dim_hidden: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert!(!decorate(&state, &item("secret.txt", FileType::File, 0x2)).dimmed);
        // The color coding is still alive.
        assert!(
            decorate(&state, &item("setup.exe", FileType::File, 0))
                .text_color
                .is_some()
        );
    }

    #[test]
    fn high_contrast_disables_both_axes() {
        // #905: neither custom colors nor graying out are applied in high contrast (even if the
        // setting is enabled). Give it high contrast black (equivalent to the default "High
        // Contrast #1").
        let hc = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let state = FileColorState::new();
        state.refresh(&hc, &default_config());
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            None
        );
        assert!(!decorate(&state, &item("secret.txt", FileType::File, 0x2)).dimmed);
    }

    #[test]
    fn config_override_replaces_only_that_group() {
        let mut light = BTreeMap::new();
        light.insert("executable".to_string(), "#123456".to_string());
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                light: Some(light),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let table = FileColorTable::build(&tokens(false), &config);
        assert_eq!(
            table.color_for_extension("exe"),
            Some(to_colorref(0x123456))
        );
        // A group that was not written stays at its default.
        assert_eq!(
            table.color_for_extension("zip"),
            Some(to_colorref(DEFAULT_COLORS[1].1))
        );
    }

    #[test]
    fn broken_override_entries_do_not_take_down_the_rest() {
        // A single broken line must not empty the whole table or collapse everything to the
        // defaults.
        let mut light = BTreeMap::new();
        light.insert("executable".to_string(), "not-a-color".to_string());
        light.insert("nonexistent-group".to_string(), "#FFFFFF".to_string());
        light.insert("archive".to_string(), "#654321".to_string());
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                light: Some(light),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let table = FileColorTable::build(&tokens(false), &config);
        // A group with an unreadable color falls to the default.
        assert_eq!(
            table.color_for_extension("exe"),
            Some(to_colorref(DEFAULT_COLORS[0].1))
        );
        // Another group that was written correctly is reflected.
        assert_eq!(
            table.color_for_extension("zip"),
            Some(to_colorref(0x654321))
        );
    }

    /// How `parse_hex_rgb` / `to_colorref` accept spellings is itself pinned on the
    /// `theme::color_tokens` side where they are implemented (shared in #1430). This only looks at
    /// **the round trip with this module's own `colorref_to_rgb`**.
    #[test]
    fn colorref_conversion_round_trips() {
        // COLORREF is 0x00BBGGRR. Mixing up R and B swaps red and blue.
        assert_eq!(to_colorref(0xFF0000), COLORREF(0x0000_00FF));
        assert_eq!(to_colorref(0x0000FF), COLORREF(0x00FF_0000));
        for rgb in [0x000000, 0xFFFFFF, 0x123456, 0xA1B2C3] {
            assert_eq!(colorref_to_rgb(to_colorref(rgb)), rgb);
        }
    }

    #[test]
    fn dark_surface_detection_matches_theme() {
        assert!(!is_dark_surface(tokens(false).layer_fill_default));
        assert!(is_dark_surface(tokens(true).layer_fill_default));
    }

    #[test]
    fn refresh_swaps_colors_for_live_decorators() {
        // A theme change must not require rebuilding the models (the decorator sees the table
        // shared through the Arc).
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let decorator = state.decorator();
        let mut before = ItemRoles::default();
        decorator.decorate(&item("setup.exe", FileType::File, 0), &mut before);

        state.refresh(&tokens(true), &default_config());
        let mut after = ItemRoles::default();
        decorator.decorate(&item("setup.exe", FileType::File, 0), &mut after);

        assert!(before.text_color.is_some() && after.text_color.is_some());
        assert_ne!(before.text_color, after.text_color);
    }

    // --- Warning color for disguised names (#1372) ---------------------------

    /// The warning color for that theme (the raw value that goes into `ItemRoles::text_color`).
    fn warning(dark: bool) -> Option<u32> {
        let (light_rgb, dark_rgb) = SUSPICIOUS_COLOR;
        Some(to_colorref(if dark { dark_rgb } else { light_rgb }).0)
    }

    /// Reads `# <key> = "#RRGGBB"` from **inside** the `# [file_colors]` block.
    ///
    /// Like `documented_colors`, it cuts the block out starting from the header. If the whole
    /// example were swept, then when a same-named key appears in another section in the future,
    /// the test would pass even with the `[file_colors]` line stale = drift detection would spin
    /// idle to the dangerous side.
    ///
    /// The block ends at "a line that is not a comment" or "the next `# [...]` header". Lines of
    /// explanatory text and the lone `#` separator lines are skipped (unlike `documented_colors`,
    /// which cuts off at a line without `=`, this block has prose interleaved). To pick up the
    /// value even when a comment follows it, only the inside of the quotes is looked at.
    fn documented_scalar_color(key: &str) -> u32 {
        let example = include_str!("../../../config.toml.example");
        let mut inside = false;
        for line in example.lines() {
            let line = line.trim_end();
            if line == "# [file_colors]" {
                inside = true;
                continue;
            }
            if !inside {
                continue;
            }
            if !line.starts_with('#') || line.starts_with("# [") {
                break;
            }
            let Some(body) = line.strip_prefix("# ") else {
                continue;
            };
            let Some((name, value)) = body.split_once('=') else {
                continue;
            };
            if name.trim() != key {
                continue;
            }
            let quoted = value
                .split('"')
                .nth(1)
                .unwrap_or_else(|| panic!("example line {key} has no quoted color: {line}"));
            return parse_hex_rgb(quoted)
                .unwrap_or_else(|| panic!("cannot read example line {key}: {line}"));
        }
        panic!("the [file_colors] block of the example has no {key} line");
    }

    #[test]
    fn config_example_documents_the_warning_color() {
        // As with the group colors, stops drift where the default was changed but the example
        // stays stale.
        assert_eq!(
            documented_scalar_color("suspicious_light"),
            SUSPICIOUS_COLOR.0
        );
        assert_eq!(
            documented_scalar_color("suspicious_dark"),
            SUSPICIOUS_COLOR.1
        );
    }

    #[test]
    fn suspicious_names_get_the_warning_color() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        // Each of the 3 rules must actually reach the color (even if the domain judgment passes,
        // this fails if the decorator does not call `suspicion`).
        for name in [
            "photo\u{202E}gnp.exe",
            "document.txt          .exe",
            "invoice.pdf.exe",
        ] {
            assert_eq!(
                decorate(&state, &item(name, FileType::File, 0)).text_color,
                warning(false),
                "{name} does not get the warning color"
            );
        }
    }

    #[test]
    fn the_warning_outranks_the_extension_color() {
        // `invoice.pdf.exe` is also an executable. If the executable color showed here, it would
        // mean "it is displayed in a form that reveals it is an executable", and the meaning of
        // the warning would vanish.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let executable = to_colorref(DEFAULT_COLORS[0].1).0;
        let colored = decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color;
        assert_eq!(colored, warning(false));
        assert_ne!(colored, Some(executable));
    }

    #[test]
    fn the_warning_follows_the_theme() {
        let state = FileColorState::new();
        for dark in [false, true] {
            state.refresh(&tokens(dark), &default_config());
            assert_eq!(
                decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
                warning(dark),
                "the warning color does not follow the theme with dark={dark}"
            );
        }
    }

    #[test]
    fn suspicious_directories_are_warned_by_name_only() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        // A bidirectional control character breaks the display order in a folder name too, so it
        // is warned about.
        assert_eq!(
            decorate(&state, &item("資料\u{202E}", FileType::Directory, 0)).text_color,
            warning(false)
        );
        // Rules that derive from the extension are not applied to folders (since they do not
        // express the kind of the content).
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::Directory, 0)).text_color,
            None
        );
    }

    #[test]
    fn parent_dir_is_never_warned() {
        // `..` is the entry point to the adjacent folder, and both its name and attributes may be
        // the parent's. If the early return is moved after the warning, this fails.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(
                &state,
                &item_at("photo\u{202E}gnp.exe", "C:\\dir", FileType::ParentDir, 0)
            )
            .text_color,
            None
        );
    }

    #[test]
    fn ordinary_names_keep_their_group_color() {
        // The guard in the opposite direction: adding the warning must not change the color of
        // ordinary files.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(&state, &item("report.pdf", FileType::File, 0)).text_color,
            Some(to_colorref(DEFAULT_COLORS[5].1).0) // Document
        );
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            Some(to_colorref(DEFAULT_COLORS[0].1).0) // Executable
        );
    }

    #[test]
    fn the_warning_survives_disabled_coloring() {
        // Even if the decoration (color coding by extension) is turned off, the warning meant to
        // prevent mistaken execution remains. The same independence as `dim_hidden` — it is
        // resolved before the early return on `enabled`.
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            warning(false)
        );
        // An ordinary executable is uncolored (the color coding is indeed off).
        assert_eq!(
            decorate(&state, &item("setup.exe", FileType::File, 0)).text_color,
            None
        );
    }

    #[test]
    fn the_warning_can_be_turned_off_alone() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                warn_suspicious_names: Some(false),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        // The warning disappears and it returns to the extension group's color (executable).
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            Some(to_colorref(DEFAULT_COLORS[0].1).0)
        );
        // A disguised name with no extension is completely uncolored.
        assert_eq!(
            decorate(&state, &item("資料\u{202E}", FileType::Directory, 0)).text_color,
            None
        );
    }

    #[test]
    fn high_contrast_drops_the_warning_too() {
        // The same decision as #905. High contrast is a color scheme that distinguishes by shape
        // rather than color, so mixing in a warning color only breaks the contrast and conveys
        // nothing.
        let hc = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let state = FileColorState::new();
        state.refresh(&hc, &default_config());
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            None
        );
    }

    #[test]
    fn warning_color_override_applies_per_theme() {
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                suspicious_light: Some("#123456".to_string()),
                suspicious_dark: Some("#654321".to_string()),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        for (dark, expected) in [(false, 0x123456), (true, 0x654321)] {
            state.refresh(&tokens(dark), &config);
            assert_eq!(
                decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
                Some(to_colorref(expected).0),
                "the override does not take effect with dark={dark}"
            );
        }
    }

    #[test]
    fn broken_warning_color_falls_back_instead_of_silencing_the_warning() {
        // The worst case is a slip in the settings silencing a safety feature. An unreadable color
        // falls to the default, and the warning keeps being shown.
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                suspicious_light: Some("not-a-color".to_string()),
                ..Default::default()
            }),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            warning(false)
        );
    }

    #[test]
    fn hidden_suspicious_items_are_dimmed_and_still_warned() {
        // The warning and `dimmed` are separate fields. If the warning returned early, the graying
        // out would be lost.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let roles = decorate(&state, &item("invoice.pdf.exe", FileType::File, 0x2));
        assert_eq!(roles.text_color, warning(false));
        assert!(roles.dimmed);
    }

    #[test]
    fn the_warning_defaults_to_on_through_the_decorator() {
        // An old config that has a `[file_colors]` section but no warning key. Apart from the
        // default of the accessor alone (`test_suspicious_name_warning_defaults_to_on`), this pins
        // the default ON **through the decorator**.
        let config = AppConfig {
            file_colors: Some(FileColorConfig::default()),
            ..AppConfig::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        assert_eq!(
            decorate(&state, &item("invoice.pdf.exe", FileType::File, 0)).text_color,
            warning(false)
        );
    }

    #[test]
    fn non_directory_file_types_go_through_the_extension_rules() {
        // `FileItem::is_dir()` is true only for `Directory`. Items that are archives, symbolic
        // links or shell namespace entries fall under the extension rules as "files" (the same
        // treatment as color coding by extension). It changes if `is_dir()` is mixed up with
        // `FileType::is_dir()` (which also includes `ParentDir`).
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        for file_type in [
            FileType::Archive,
            FileType::Symlink,
            FileType::ShellNamespace,
            FileType::Unknown,
        ] {
            assert_eq!(
                decorate(&state, &item("invoice.pdf.exe", file_type, 0)).text_color,
                warning(false),
                "{file_type:?} is not a target of the extension rules"
            );
        }
    }

    #[test]
    fn flat_id_filesystems_are_warned_by_display_name() {
        // Close the same hole as color coding by extension (PR#1285 review P2) on the warning side
        // too. The material for the judgment is the real name, not `path` — a disguised name does
        // not appear in the opaque ID of `gdrive://`.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(
                &state,
                &item_at("invoice.pdf.exe", "gdrive://1a2B3c4D5e", FileType::File, 0)
            )
            .text_color,
            warning(false)
        );
    }

    // ============================================================
    // Color coding by the elapsed time of the modified time (#1416)
    // ============================================================

    /// The CIELAB color difference (ΔE76) required between bands. The gate for "distinguishable
    /// from the adjacent band".
    ///
    /// In a hot→cold ramp it is **right for the hues of adjacent bands to be close**, so the hue
    /// distance gate used by the warning color of #1372 cannot be reused (reusing it would force
    /// the 4 bands to scatter across the rainbow, and "which is newer" could no longer be read).
    /// 25 is a rule of thumb for "you can tell they are different colors when placed side by
    /// side".
    const MIN_BAND_DELTA_E: f64 = 25.0;

    /// A configuration that enables only color coding by elapsed time (other axes stay at their
    /// defaults).
    fn age_config() -> AppConfig {
        AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// The default color of a band (the raw `COLORREF` value, the same as
    /// `ItemRoles::modified_color`).
    fn age_color(band: AgeBand, dark: bool) -> Option<u32> {
        let (_, light_rgb, dark_rgb) = DEFAULT_AGE_COLORS[band.index()];
        Some(to_colorref(if dark { dark_rgb } else { light_rgb }).0)
    }

    /// An item whose modified time is "`elapsed` before now".
    fn aged_item(name: &str, elapsed: Duration) -> FileItem {
        FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\dir\\{name}")),
            FileType::File,
            0,
            Some(SystemTime::now() - elapsed),
            0,
        )
    }

    /// Converts sRGB (`0xRRGGBB`) to CIELAB (D65, 2°). The inverse gamma is the same as
    /// [`relative_luminance`].
    fn lab(rgb: u32) -> [f64; 3] {
        let channel = |shift: u32| {
            let c = ((rgb >> shift) & 0xFF) as f64 / 255.0;
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        let (r, g, b) = (channel(16), channel(8), channel(0));
        let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.950_47;
        let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.088_83;
        let f = |t: f64| {
            if t > 0.008_856 {
                t.cbrt()
            } else {
                7.787 * t + 16.0 / 116.0
            }
        };
        let (fx, fy, fz) = (f(x), f(y), f(z));
        [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
    }

    /// The CIELAB color difference (ΔE76).
    fn delta_e(a: u32, b: u32) -> f64 {
        let (la, lb) = (lab(a), lab(b));
        ((la[0] - lb[0]).powi(2) + (la[1] - lb[1]).powi(2) + (la[2] - lb[2]).powi(2)).sqrt()
    }

    #[test]
    fn age_bands_split_at_the_documented_boundaries() {
        // The boundaries themselves are pinned with a pure function. Measuring through the
        // decorator would call `SystemTime::now()` twice (building the item and `decorate`), and
        // an elapsed time exactly on a boundary would always overshoot by a few microseconds and
        // fall into the adjacent band = a check whose color changes with the load.
        let h = |hours: u64| Duration::from_secs(hours * 60 * 60);
        for (elapsed, expected) in [
            (Duration::ZERO, AgeBand::Day),
            (h(23), AgeBand::Day),
            // Exactly on a boundary goes to the newer side ("within 24 hours" includes 24 hours).
            (h(24), AgeBand::Day),
            (h(24) + Duration::from_secs(1), AgeBand::Week),
            (h(24 * 7), AgeBand::Week),
            (h(24 * 7) + Duration::from_secs(1), AgeBand::Month),
            (h(24 * 30), AgeBand::Month),
            (h(24 * 30) + Duration::from_secs(1), AgeBand::Older),
            (h(24 * 365 * 10), AgeBand::Older),
        ] {
            assert_eq!(
                AgeBand::of(elapsed),
                expected,
                "the band is wrong for elapsed {elapsed:?}"
            );
        }
    }

    #[test]
    fn each_band_paints_the_modified_column() {
        // Keep the representative value of a band well away from the boundaries (the test above
        // holds the boundaries).
        //
        // **Run both themes through `FileColorTable::build`.** If only the constant tables were
        // compared with each other, a mix-up of the `if dark { .. } else { .. }` in
        // `resolve_age_colors` would slip through together with the contrast gate (which looks
        // only at the constant table), and a dark color meant for light would sit on the dark
        // ground (a self-review medium).
        for dark in [false, true] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &age_config());
            for (hours, band) in [
                (1, AgeBand::Day),
                (24 * 3, AgeBand::Week),
                (24 * 15, AgeBand::Month),
                (24 * 100, AgeBand::Older),
            ] {
                let roles = decorate(
                    &state,
                    &aged_item("a.txt", Duration::from_secs(hours * 3600)),
                );
                assert_eq!(
                    roles.modified_color,
                    age_color(band, dark),
                    "{hours} hours ago is not painted with {band:?} (dark={dark})"
                );
            }
        }
    }

    #[test]
    fn an_age_override_applies_per_theme() {
        // The resolution of overrides does not cross themes either. If the map that
        // `resolve_age_colors` looks up is mixed up, a color written for light also shows in dark
        // (or the reverse).
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                age_light: Some(BTreeMap::from([("day".to_string(), "#123456".to_string())])),
                age_dark: Some(BTreeMap::from([("day".to_string(), "#ABCDEF".to_string())])),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        for (dark, expected) in [(false, 0x123456), (true, 0xABCDEF)] {
            state.refresh(&tokens(dark), &config);
            assert_eq!(
                decorate(&state, &aged_item("a.txt", Duration::from_secs(3600))).modified_color,
                Some(to_colorref(expected).0),
                "the override of the other theme is looked up with dark={dark}"
            );
        }
    }

    #[test]
    fn the_age_color_never_lands_on_the_name() {
        // The Name column is the domain of the extension color (#865) / the disguised-name warning
        // (#1372). If the roles are mixed up, the elapsed-time color overwrites the name and the
        // distinction by extension is lost.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        let roles = decorate(&state, &aged_item("setup.exe", Duration::from_secs(3600)));
        let executable = to_colorref(DEFAULT_COLORS[0].1).0;
        assert_eq!(
            roles.text_color,
            Some(executable),
            "the name is not the extension color"
        );
        assert_eq!(roles.modified_color, age_color(AgeBand::Day, false));
        assert_ne!(
            roles.text_color, roles.modified_color,
            "the name and the modified time have the same color (the roles were mixed up)"
        );
    }

    #[test]
    fn a_future_timestamp_is_treated_as_the_newest_band() {
        // A clock skew, or a future date reported by an archive or a cloud. It falls to the side
        // where `duration_since` returns `Err`, so unless the handling is decided, it would convey
        // "oldest", the exact opposite.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        let future = FileItem::new(
            "tomorrow.txt".to_string(),
            PathBuf::from("C:\\dir\\tomorrow.txt"),
            FileType::File,
            0,
            Some(SystemTime::now() + Duration::from_secs(24 * 3600)),
            0,
        );
        assert_eq!(
            decorate(&state, &future).modified_color,
            age_color(AgeBand::Day, false)
        );
    }

    #[test]
    fn an_item_without_a_timestamp_gets_no_age_color() {
        // A FS or an individual item that supplies no modified time (the column is `----`). If only
        // a color were applied, a cell with no value would look like it "belongs to some band".
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        assert_eq!(
            decorate(&state, &item("a.txt", FileType::File, 0)).modified_color,
            None
        );
    }

    #[test]
    fn the_parent_entry_gets_no_age_color() {
        // `..` is the entry point to the adjacent folder, and its Modified column is empty too
        // (the same shape as #1274 / #1103).
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        let mut parent = aged_item("..", Duration::from_secs(3600));
        parent.file_type = FileType::ParentDir;
        assert_eq!(decorate(&state, &parent).modified_color, None);
    }

    #[test]
    fn directories_are_colored_by_age_too() {
        // The extension color is not applied to directories, but the elapsed time is "when it was
        // touched" and has meaning for folders too (the Modified column also shows a value).
        let state = FileColorState::new();
        state.refresh(&tokens(false), &age_config());
        let mut dir = aged_item("work", Duration::from_secs(3600));
        dir.file_type = FileType::Directory;
        assert_eq!(
            decorate(&state, &dir).modified_color,
            age_color(AgeBand::Day, false)
        );
    }

    #[test]
    fn age_colors_are_off_unless_asked_for() {
        // The default is opt-in. Every file is a target, so turning it on by default would change
        // the look of every row of the list.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        assert_eq!(
            decorate(&state, &aged_item("a.txt", Duration::from_secs(3600))).modified_color,
            None
        );
    }

    #[test]
    fn the_two_color_axes_switch_independently() {
        // The columns they ride on are separate (Name column / Modified column), so turning one off
        // leaves the other.
        let aged = aged_item("setup.exe", Duration::from_secs(3600));
        // Turn off the extension color and enable only the elapsed time.
        let ext_off = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                warn_suspicious_names: Some(false),
                age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &ext_off);
        let roles = decorate(&state, &aged);
        assert_eq!(roles.text_color, None, "the extension color remains");
        assert_eq!(roles.modified_color, age_color(AgeBand::Day, false));
        // The opposite direction: even if the elapsed time is turned off, the extension color
        // remains (the default combination).
        state.refresh(&tokens(false), &default_config());
        let roles = decorate(&state, &aged);
        assert_eq!(roles.text_color, Some(to_colorref(DEFAULT_COLORS[0].1).0));
        assert_eq!(roles.modified_color, None, "the elapsed-time color remains");
    }

    #[test]
    fn high_contrast_drops_the_age_colors_too() {
        // The same decision as #905. High contrast is a color scheme that distinguishes by shape
        // rather than color.
        let hc = ColorTokens::high_contrast(SystemColors {
            window: COLORREF(0x00_00_00_00),
            window_text: COLORREF(0x00_FF_FF_FF),
            highlight: COLORREF(0x00_FF_EB_1A),
            highlight_text: COLORREF(0x00_00_00_00),
            gray_text: COLORREF(0x00_3F_F2_3F),
            hotlight: COLORREF(0x00_00_FF_FF),
        });
        let state = FileColorState::new();
        state.refresh(&hc, &age_config());
        assert_eq!(
            decorate(&state, &aged_item("a.txt", Duration::from_secs(3600))).modified_color,
            None
        );
    }

    #[test]
    fn age_light_and_dark_resolve_to_different_colors() {
        for band in AgeBand::ALL {
            assert_ne!(
                age_color(band, false),
                age_color(band, true),
                "{band:?} does not switch with the theme"
            );
        }
    }

    #[test]
    fn a_broken_age_override_only_drops_its_own_band() {
        // The same convention as `[file_colors.light]`. A slip in a single line does not take down
        // the whole feature.
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                age_light: Some(BTreeMap::from([
                    ("day".to_string(), "not a color".to_string()),
                    ("week".to_string(), "#123456".to_string()),
                    ("bogus".to_string(), "#654321".to_string()),
                ])),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        // A band with an unreadable color falls to the default.
        assert_eq!(
            decorate(&state, &aged_item("a.txt", Duration::from_secs(3600))).modified_color,
            age_color(AgeBand::Day, false)
        );
        // A readable override takes effect.
        assert_eq!(
            decorate(
                &state,
                &aged_item("a.txt", Duration::from_secs(3 * 24 * 3600))
            )
            .modified_color,
            Some(to_colorref(0x123456).0)
        );
        // An unknown band name is ignored and does not break the other bands.
        assert_eq!(
            decorate(
                &state,
                &aged_item("a.txt", Duration::from_secs(100 * 24 * 3600))
            )
            .modified_color,
            age_color(AgeBand::Older, false)
        );
    }

    #[test]
    fn every_band_has_a_default_color_on_both_themes() {
        // If a band is added and its default color line is forgotten, only that band is painted
        // black (`COLORREF(0)`) — `resolve_age_colors` initializes the array with 0, so a gap
        // shows up as a color.
        assert_eq!(DEFAULT_AGE_COLORS.len(), AgeBand::ALL.len());
        for (i, band) in AgeBand::ALL.into_iter().enumerate() {
            assert_eq!(
                DEFAULT_AGE_COLORS[i].0, band,
                "the order of default colors differs from ALL"
            );
            assert_eq!(band.index(), i, "index() differs from the position in ALL");
            assert_eq!(AgeBand::parse(band.as_str()), Some(band));
        }
        assert_eq!(AgeBand::parse("bogus"), None);
    }

    #[test]
    fn default_age_colors_are_readable_on_both_themes() {
        // The same gate as the default colors of #865 (the WCAG 2.1 body-text criterion). The
        // Modified column is body text too, so the criterion is the same.
        for dark in [false, true] {
            let bg = colorref_to_rgb(tokens(dark).layer_fill_default);
            for (band, light_rgb, dark_rgb) in DEFAULT_AGE_COLORS {
                let rgb = if dark { *dark_rgb } else { *light_rgb };
                let ratio = contrast_ratio(rgb, bg);
                assert!(
                    ratio >= MIN_CONTRAST_RATIO,
                    "the default color #{rgb:06X} of {} ({}) has a contrast of only {ratio:.2}:1",
                    band.as_str(),
                    if dark { "dark" } else { "light" }
                );
            }
        }
    }

    #[test]
    fn age_bands_are_mutually_distinguishable() {
        // In a ramp it is right for the hues of adjacent bands to be close, so the gate is the
        // color difference (ΔE76), not the hue distance. If this is loosened, "within a week and
        // within a month look like the same color" gets through.
        //
        // **The normal text color (`text_primary`) is put into the same set too.** If only the
        // bands were compared with each other, a band nearly equal to "the color when color coding
        // is off" would pass the gate, and only that band would convey nothing (a self-review
        // low). The grayish `older` is the closest, so that is where the gate bites.
        for dark in [false, true] {
            let theme = if dark { "dark" } else { "light" };
            let mut colors: Vec<(&str, u32)> = DEFAULT_AGE_COLORS
                .iter()
                .map(|(band, light, dk)| (band.as_str(), if dark { *dk } else { *light }))
                .collect();
            colors.push((
                "(normal text color)",
                colorref_to_rgb(tokens(dark).text_primary),
            ));
            for (i, (name_a, a)) in colors.iter().enumerate() {
                for (name_b, b) in &colors[i + 1..] {
                    let d = delta_e(*a, *b);
                    assert!(
                        d >= MIN_BAND_DELTA_E,
                        "the {theme} default colors of {name_a} and {name_b} are only ΔE {d:.1} apart"
                    );
                }
            }
        }
    }

    #[test]
    fn config_example_documents_the_current_age_defaults() {
        // Apply the same drift detection as the color table of #865 to the elapsed-time bands too.
        for (section, dark) in [("age_light", false), ("age_dark", true)] {
            let documented = documented_colors(section);
            let actual: BTreeMap<String, u32> = DEFAULT_AGE_COLORS
                .iter()
                .map(|(b, light, dk)| (b.as_str().to_string(), if dark { *dk } else { *light }))
                .collect();
            assert_eq!(
                documented, actual,
                "[file_colors.{section}] of config.toml.example disagrees with the default colors"
            );
        }
    }

    // --- Color coding by attribute (#1438) ---------------------------------

    /// The Win32 attribute bits. The test holds the values as a reader, and
    /// `attribute_bits_match_win32` checks that they match the values the implementation
    /// (`FileAttrKind::bit`) takes from the constants of the `windows` crate.
    const READONLY: u32 = 0x0000_0001;
    const HIDDEN_BIT: u32 = 0x0000_0002;
    const SYSTEM: u32 = 0x0000_0004;
    const ARCHIVE_BIT: u32 = 0x0000_0020;
    const COMPRESSED: u32 = 0x0000_0800;
    const ENCRYPTED: u32 = 0x0000_4000;

    /// A configuration that enables only color coding by attribute (the rules are the built-in
    /// defaults).
    fn attr_config() -> AppConfig {
        AppConfig {
            file_colors: Some(FileColorConfig {
                attribute_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    /// A configuration that enables color coding by attribute and specifies the rules explicitly.
    fn attr_config_with(rules: Vec<AttributeRuleConfig>) -> AppConfig {
        AppConfig {
            file_colors: Some(FileColorConfig {
                attribute_colors: Some(true),
                attribute_rules: Some(rules),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn rule(attr: &str, light: Option<&str>, dark: Option<&str>) -> AttributeRuleConfig {
        AttributeRuleConfig {
            attr: Some(attr.to_string()),
            light: light.map(str::to_string),
            dark: dark.map(str::to_string),
        }
    }

    /// The default color of an attribute (the raw `COLORREF` value, the same as
    /// `ItemRoles::text_color`).
    fn attr_color(dark: bool) -> Option<u32> {
        let (light_rgb, dark_rgb) = DEFAULT_ATTRIBUTE_COLOR;
        Some(to_colorref(if dark { dark_rgb } else { light_rgb }).0)
    }

    #[test]
    fn attribute_bits_match_win32() {
        // `FileAttrKind::bit` takes its values from the constants of the `windows` crate. Even if
        // a spelling is mixed up it still compiles (they are all constants of the same type), so
        // the values themselves are matched.
        let pairs = [
            (FileAttrKind::ReadOnly, READONLY),
            (FileAttrKind::Hidden, HIDDEN_BIT),
            (FileAttrKind::System, SYSTEM),
            (FileAttrKind::Archive, ARCHIVE_BIT),
            (FileAttrKind::Compressed, COMPRESSED),
            (FileAttrKind::Encrypted, ENCRYPTED),
        ];
        for (kind, expected) in pairs {
            assert_eq!(
                kind.bit(),
                expected,
                "the bit of {} differs from the Win32 value",
                kind.as_str()
            );
        }
        assert_eq!(
            pairs.len(),
            FileAttrKind::ALL.len(),
            "attributes were added or removed"
        );
    }

    #[test]
    fn attribute_names_round_trip() {
        for kind in FileAttrKind::ALL {
            assert_eq!(FileAttrKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(FileAttrKind::parse("directory"), None);
        assert_eq!(
            FileAttrKind::parse("ReadOnly"),
            None,
            "spellings are case-sensitive"
        );
    }

    #[test]
    fn attribute_color_is_distinct_from_every_group_color() {
        // The attribute color replaces the extension group color on the Name column. If it were
        // made a similar color, a "green name" could no longer be read as an image or as having an
        // attribute, so it goes through the same gate as the warning color (#1372). When the
        // default colors are changed, this is the gate.
        for dark in [false, true] {
            let attribute = if dark {
                DEFAULT_ATTRIBUTE_COLOR.1
            } else {
                DEFAULT_ATTRIBUTE_COLOR.0
            };
            let attribute_hue = hue_degrees(attribute)
                .unwrap_or_else(|| panic!("attribute color #{attribute:06X} is achromatic"));
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let others = DEFAULT_COLORS
                .iter()
                .map(|(group, light_rgb, dark_rgb)| {
                    (group.as_str(), if dark { *dark_rgb } else { *light_rgb })
                })
                .chain(std::iter::once(("disguised name", warning)));
            for (label, fg) in others {
                let Some(other_hue) = hue_degrees(fg) else {
                    continue;
                };
                let distance = hue_distance(attribute_hue, other_hue);
                assert!(
                    distance >= MIN_WARNING_HUE_DISTANCE,
                    "attribute color #{attribute:06X} (hue {attribute_hue:.0}°) is only {distance:.0}° away from the {label} {} color #{fg:06X} ({other_hue:.0}°)",
                    if dark { "dark" } else { "light" },
                );
            }
        }
    }

    #[test]
    fn attribute_colors_are_off_unless_asked_for() {
        // Off by default. It is an axis that overrides the extension color on the Name column, so
        // if it came on by itself the meaning of the existing colors would change.
        assert!(!AppConfig::default().attribute_colors_enabled());
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let roles = decorate(&state, &item("readme.unknownext", FileType::File, READONLY));
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn the_default_rules_paint_readonly_and_system() {
        for dark in [false, true] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &attr_config());
            for bit in [READONLY, SYSTEM] {
                let roles = decorate(&state, &item("notes.unknownext", FileType::File, bit));
                assert_eq!(
                    roles.text_color,
                    attr_color(dark),
                    "the default color is not applied to attribute {bit:#x}"
                );
            }
        }
    }

    #[test]
    fn attributes_outside_the_default_rules_are_not_painted() {
        // The archive attribute is set on almost every file, and hidden is covered by the
        // grayed-out display. If put into the default rules, most of the list would take the
        // attribute color, or there would be two ways of expressing it.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        for bit in [ARCHIVE_BIT, HIDDEN_BIT, COMPRESSED, ENCRYPTED] {
            let roles = decorate(&state, &item("notes.unknownext", FileType::File, bit));
            assert_eq!(
                roles.text_color, None,
                "attribute {bit:#x} is painted by the default rules"
            );
        }
    }

    #[test]
    fn the_attribute_color_outranks_the_extension_color() {
        // If the extension color won, a user who turned the setting on to show attributes would see
        // nothing.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        let plain = decorate(&state, &item("setup.exe", FileType::File, 0));
        assert!(
            plain.text_color.is_some(),
            "premise: an exe gets an extension color"
        );
        let readonly = decorate(&state, &item("setup.exe", FileType::File, READONLY));
        assert_eq!(readonly.text_color, attr_color(false));
        assert_ne!(readonly.text_color, plain.text_color);
    }

    #[test]
    fn the_warning_outranks_the_attribute_color() {
        // A disguised name is a display meant to prevent mistaken execution, and ranks above
        // attributes. If it were painted with the attribute color, it would look like "an ordinary
        // file that is merely read-only".
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                attribute_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let roles = decorate(&state, &item("invoice.pdf.exe", FileType::File, READONLY));
        assert_eq!(roles.text_color, Some(to_colorref(SUSPICIOUS_COLOR.0).0));
    }

    #[test]
    fn a_readonly_directory_is_not_painted() {
        // **`READONLY` on a folder is not "read-only" but the mark of "has a custom view
        // (`desktop.ini`)"**. In a measurement (the dev machine, 2026-09-05), 13 of the 62 folders
        // directly under the user profile have this bit, and Desktop / Documents / Downloads /
        // Pictures / OneDrive line up. If it were applied, the most frequently opened folders
        // would all get the attribute color.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        let dir = decorate(&state, &item("Documents", FileType::Directory, READONLY));
        assert_eq!(dir.text_color, None);
        // `READONLY` on a file has its literal meaning, so it hits (only folders are excluded).
        let file = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(file.text_color, attr_color(false));
    }

    #[test]
    fn a_skipped_rule_does_not_stop_the_scan() {
        // If the scan were cut off at a folder for a user who wrote `readonly` first, the second
        // and later rules would stop working.
        let config = attr_config_with(vec![
            rule("readonly", Some("#111111"), None),
            rule("system", Some("#222222"), None),
        ]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let dir = decorate(&state, &item("d", FileType::Directory, READONLY | SYSTEM));
        assert_eq!(dir.text_color, Some(to_colorref(0x222222).0));
    }

    #[test]
    fn directories_get_the_attribute_color_but_the_parent_entry_does_not() {
        // Unlike color coding by extension, folders are not excluded (for system folders and
        // read-only folders the attribute itself has meaning). `..` is made a target of no
        // decoration.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        let dir = decorate(
            &state,
            &item("System Volume Information", FileType::Directory, SYSTEM),
        );
        assert_eq!(dir.text_color, attr_color(false));
        let parent = decorate(&state, &item("..", FileType::ParentDir, SYSTEM));
        assert_eq!(parent.text_color, None);
    }

    #[test]
    fn items_without_attributes_are_untouched() {
        // Clouds, archives and SFTP have no attributes and put 0 (`filesystem_requirements.md`).
        // If the bit test were of a form that "also hits 0", the whole list on those FSes would
        // take the attribute color.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config());
        let roles = decorate(&state, &item_at("doc", "gdrive://xyz", FileType::File, 0));
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn the_first_matching_rule_wins() {
        // The order is the evaluation order. If a later rule won, the order the user wrote would
        // have no meaning.
        let config = attr_config_with(vec![
            rule("system", Some("#112233"), None),
            rule("readonly", Some("#445566"), None),
        ]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let both = decorate(
            &state,
            &item("a.unknownext", FileType::File, READONLY | SYSTEM),
        );
        assert_eq!(both.text_color, Some(to_colorref(0x112233).0));
        let only_readonly = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(only_readonly.text_color, Some(to_colorref(0x445566).0));
    }

    #[test]
    fn written_rules_replace_the_built_in_ones() {
        // If they were appended, the user could not decide "where the rules they wrote go".
        let config = attr_config_with(vec![rule("compressed", Some("#0000FF"), None)]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let compressed = decorate(&state, &item("a.unknownext", FileType::File, COMPRESSED));
        assert_eq!(compressed.text_color, Some(to_colorref(0x0000FF).0));
        let readonly = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(readonly.text_color, None, "the default rules remain");
    }

    #[test]
    fn an_empty_rule_table_is_not_the_same_as_writing_nothing() {
        // It would be hard to explain the defaults coming back on `Some(&[])` (an empty table was
        // written).
        let state = FileColorState::new();
        state.refresh(&tokens(false), &attr_config_with(Vec::new()));
        let roles = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn a_rule_without_a_color_uses_the_built_in_attribute_color() {
        let config = attr_config_with(vec![rule("encrypted", None, None)]);
        for dark in [false, true] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &config);
            let roles = decorate(&state, &item("a.unknownext", FileType::File, ENCRYPTED));
            assert_eq!(roles.text_color, attr_color(dark));
        }
    }

    #[test]
    fn attribute_rules_apply_per_theme() {
        let config = attr_config_with(vec![rule("readonly", Some("#102030"), Some("#405060"))]);
        for (dark, expected) in [(false, 0x102030), (true, 0x405060)] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &config);
            let roles = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
            assert_eq!(roles.text_color, Some(to_colorref(expected).0));
        }
    }

    #[test]
    fn broken_attribute_rules_only_drop_their_own_row() {
        // A single broken line does not take down the whole feature. An unreadable color falls to
        // the default color while the rule itself is kept, and only a line with no attribute name
        // or with an unknown attribute name is dropped.
        let config = attr_config_with(vec![
            AttributeRuleConfig {
                attr: None,
                light: Some("#FFFFFF".into()),
                dark: None,
            },
            rule("nosuchattr", Some("#FFFFFF"), None),
            rule("system", Some("これは色ではない"), None),
            rule("readonly", Some("#123456"), None),
        ]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let system = decorate(&state, &item("a.unknownext", FileType::File, SYSTEM));
        assert_eq!(
            system.text_color,
            attr_color(false),
            "an unreadable color falls to the default"
        );
        let readonly = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(readonly.text_color, Some(to_colorref(0x123456).0));
    }

    #[test]
    fn all_rules_broken_means_no_attribute_color() {
        // If it went back to the built-in defaults when all were dropped, the rules the user
        // replaced would silently come back.
        let config = attr_config_with(vec![rule("nosuchattr", Some("#FFFFFF"), None)]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let roles = decorate(
            &state,
            &item("a.unknownext", FileType::File, READONLY | SYSTEM),
        );
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn the_attribute_color_survives_disabled_coloring() {
        // Even if color coding by extension is turned off, the attribute color remains (the same
        // independence as `dim_hidden`).
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                enabled: Some(false),
                attribute_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let roles = decorate(&state, &item("setup.exe", FileType::File, READONLY));
        assert_eq!(roles.text_color, attr_color(false));
    }

    #[test]
    fn high_contrast_drops_the_attribute_color_too() {
        let mut hc = tokens(false);
        hc.high_contrast = true;
        let state = FileColorState::new();
        state.refresh(&hc, &attr_config());
        let roles = decorate(&state, &item("a.unknownext", FileType::File, READONLY));
        assert_eq!(roles.text_color, None);
    }

    #[test]
    fn hidden_attribute_items_can_be_both_dimmed_and_colored() {
        // Graying out (the state of the row) and the attribute color (the color of the name) are
        // separate axes, so they take effect at the same time.
        let config = attr_config_with(vec![rule("hidden", None, None)]);
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let roles = decorate(&state, &item("a.txt", FileType::File, HIDDEN_BIT));
        assert_eq!(roles.text_color, attr_color(false));
        assert!(
            roles.dimmed,
            "even the grayed-out display of the hidden attribute has stopped"
        );
    }

    /// Reads the `[[file_colors.attribute_rules]]` blocks of `config.toml.example`. Returns
    /// `(attribute name, light color, dark color)` in the order written.
    fn documented_attribute_rules() -> Vec<(String, u32, u32)> {
        let example = include_str!("../../../config.toml.example");
        let mut out = Vec::new();
        let mut current: Option<(Option<String>, Option<u32>, Option<u32>)> = None;
        let flush = |slot: &mut Option<(Option<String>, Option<u32>, Option<u32>)>,
                     out: &mut Vec<(String, u32, u32)>| {
            if let Some((Some(attr), Some(light), Some(dark))) = slot.take() {
                out.push((attr, light, dark));
            }
        };
        for line in example.lines() {
            let line = line.trim_end();
            if line == "# [[file_colors.attribute_rules]]" {
                flush(&mut current, &mut out);
                current = Some((None, None, None));
                continue;
            }
            let Some(slot) = current.as_mut() else {
                continue;
            };
            let Some(body) = line.strip_prefix("# ") else {
                flush(&mut current, &mut out);
                continue;
            };
            let Some((name, value)) = body.split_once('=') else {
                flush(&mut current, &mut out);
                continue;
            };
            let quoted = value.split('"').nth(1).unwrap_or_default();
            match name.trim() {
                "attr" => slot.0 = Some(quoted.to_string()),
                "light" => slot.1 = parse_hex_rgb(quoted),
                "dark" => slot.2 = parse_hex_rgb(quoted),
                _ => {}
            }
        }
        flush(&mut current, &mut out);
        assert!(
            !out.is_empty(),
            "the example has no [[file_colors.attribute_rules]] block"
        );
        out
    }

    #[test]
    fn config_example_documents_the_current_attribute_defaults() {
        // The same drift detection as #865 / #1416. The first 2 blocks of the example are the
        // built-in defaults themselves.
        let documented = documented_attribute_rules();
        let expected: Vec<(String, u32, u32)> = DEFAULT_ATTRIBUTE_RULES
            .iter()
            .map(|kind| {
                (
                    kind.as_str().to_string(),
                    DEFAULT_ATTRIBUTE_COLOR.0,
                    DEFAULT_ATTRIBUTE_COLOR.1,
                )
            })
            .collect();
        assert_eq!(
            documented[..expected.len()],
            expected[..],
            "[[file_colors.attribute_rules]] of config.toml.example disagrees with the built-in defaults"
        );
    }

    /// The hue distance (in degrees) required of the colors of the rules that `config.toml.example`
    /// **hands out as examples**.
    ///
    /// It is looser than the [`MIN_WARNING_HUE_DISTANCE`] (40°) imposed on the built-in defaults
    /// because, unlike the default colors, whether to adopt these colors is the user's choice.
    /// The gate is still placed because **the example is copied as is** — as the check in
    /// `config_repository` uncomments every line of the example and reads it, this is the users'
    /// only entry point.
    ///
    /// 30° is just below "the smallest distance that the group colors already keep from each
    /// other" (32.0° between `Audio` at 181.1° and `Document` at 213.1°). Loosened further, even
    /// handing out the **identical color** would pass the gate — in fact the first example wrote,
    /// for the compressed attribute, a color bit-for-bit the same as the `document` group, while
    /// only the comment wrongly claimed "the hue is close" (a self-review medium).
    const MIN_EXAMPLE_HUE_DISTANCE: f64 = 30.0;

    #[test]
    fn config_example_rule_colors_are_distinguishable() {
        // The 2 default rules are the same single color, so the attribute color itself is left out
        // of the comparison targets (a distance of 0° from itself).
        for (dark, attribute) in [
            (false, DEFAULT_ATTRIBUTE_COLOR.0),
            (true, DEFAULT_ATTRIBUTE_COLOR.1),
        ] {
            let warning = if dark {
                SUSPICIOUS_COLOR.1
            } else {
                SUSPICIOUS_COLOR.0
            };
            let others: Vec<(String, u32)> = DEFAULT_COLORS
                .iter()
                .map(|(group, light_rgb, dark_rgb)| {
                    (
                        group.as_str().to_string(),
                        if dark { *dark_rgb } else { *light_rgb },
                    )
                })
                .chain([("disguised name".to_string(), warning)])
                .collect();
            for (attr, light_rgb, dark_rgb) in documented_attribute_rules() {
                let rgb = if dark { dark_rgb } else { light_rgb };
                if rgb == attribute {
                    continue; // A rule that wrote the default attribute color as is (the 2 defaults).
                }
                let Some(rule_hue) = hue_degrees(rgb) else {
                    continue;
                };
                for (label, fg) in &others {
                    let Some(other_hue) = hue_degrees(*fg) else {
                        continue;
                    };
                    let distance = hue_distance(rule_hue, other_hue);
                    assert!(
                        distance >= MIN_EXAMPLE_HUE_DISTANCE,
                        "the {} color #{rgb:06X} (hue {rule_hue:.0}°) written for attr = {attr:?} in the example is only {distance:.0}° away from #{fg:06X} ({other_hue:.0}°) of {label}",
                        if dark { "dark" } else { "light" },
                    );
                }
            }
        }
    }

    #[test]
    fn config_example_only_names_real_attributes() {
        // If a spelling written in the example cannot be interpreted by the implementation, the
        // rule of a user who copied it as is would silently be dropped.
        for (attr, _, _) in documented_attribute_rules() {
            assert!(
                FileAttrKind::parse(&attr).is_some(),
                "cannot interpret attr = {attr:?} of config.toml.example"
            );
        }
    }

    // --- Color coding by the elapsed time of the created time (#1438) ------

    /// An item with only the created time set to "`elapsed` before now" (no modified time is
    /// given).
    fn created_item(name: &str, elapsed: Duration) -> FileItem {
        let mut item = FileItem::new(
            name.to_string(),
            PathBuf::from(format!("C:\\dir\\{name}")),
            FileType::File,
            0,
            None,
            0,
        );
        item.created = Some(SystemTime::now() - elapsed);
        item
    }

    /// A configuration that enables only color coding by the created time.
    fn created_age_config() -> AppConfig {
        AppConfig {
            file_colors: Some(FileColorConfig {
                created_age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn created_age_colors_are_off_unless_asked_for() {
        assert!(!AppConfig::default().created_age_colors_enabled());
        let state = FileColorState::new();
        state.refresh(&tokens(false), &default_config());
        let roles = decorate(&state, &created_item("a.txt", Duration::from_secs(60)));
        assert_eq!(roles.created_color, None);
    }

    #[test]
    fn each_band_paints_the_created_column() {
        for dark in [false, true] {
            let state = FileColorState::new();
            state.refresh(&tokens(dark), &created_age_config());
            let cases = [
                (AgeBand::Day, Duration::from_secs(60)),
                (AgeBand::Week, Duration::from_secs(3 * 24 * 60 * 60)),
                (AgeBand::Month, Duration::from_secs(10 * 24 * 60 * 60)),
                (AgeBand::Older, Duration::from_secs(365 * 24 * 60 * 60)),
            ];
            for (band, elapsed) in cases {
                let roles = decorate(&state, &created_item("a.txt", elapsed));
                assert_eq!(
                    roles.created_color,
                    age_color(band, dark),
                    "the color of {:?} does not land on the Created column",
                    band
                );
            }
        }
    }

    #[test]
    fn the_two_date_columns_switch_independently() {
        // The color table is shared but the gate is separate. If the other column got colored when
        // only one is enabled, a misreading such as "the modification is still recent and the
        // creation is also a warm color" would arise.
        let both = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                created_age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut item = aged_item("a.txt", Duration::from_secs(60));
        item.created = Some(SystemTime::now() - Duration::from_secs(365 * 24 * 60 * 60));

        for (config, modified, created) in [
            (age_config(), age_color(AgeBand::Day, false), None),
            (created_age_config(), None, age_color(AgeBand::Older, false)),
            (
                both,
                age_color(AgeBand::Day, false),
                age_color(AgeBand::Older, false),
            ),
        ] {
            let state = FileColorState::new();
            state.refresh(&tokens(false), &config);
            let roles = decorate(&state, &item);
            assert_eq!(roles.modified_color, modified);
            assert_eq!(roles.created_color, created);
        }
    }

    #[test]
    fn the_two_date_columns_share_one_band_table() {
        // The color of a band has one meaning, "new = warm color". If each column had a separate
        // color table, the same "within 24 hours" would be a different color depending on the
        // column. An override also takes effect on both from one place.
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                created_age_colors: Some(true),
                age_light: Some(BTreeMap::from([("day".to_string(), "#010203".to_string())])),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let mut item = aged_item("a.txt", Duration::from_secs(60));
        item.created = Some(SystemTime::now() - Duration::from_secs(60));
        let roles = decorate(&state, &item);
        assert_eq!(roles.modified_color, Some(to_colorref(0x010203).0));
        assert_eq!(roles.created_color, roles.modified_color);
    }

    #[test]
    fn an_item_without_a_created_time_gets_no_color() {
        // A FS that supplies no created time (S3, SFTP/FTP, archives, Dropbox; #1748) has `----` in
        // the column too.
        let state = FileColorState::new();
        state.refresh(&tokens(false), &created_age_config());
        let roles = decorate(&state, &aged_item("a.txt", Duration::from_secs(60)));
        assert_eq!(roles.created_color, None);
    }

    #[test]
    fn the_parent_entry_gets_no_created_color() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &created_age_config());
        let mut item = item("..", FileType::ParentDir, 0);
        item.created = Some(SystemTime::now());
        assert_eq!(decorate(&state, &item).created_color, None);
    }

    #[test]
    fn a_future_created_time_is_treated_as_the_newest_band() {
        let state = FileColorState::new();
        state.refresh(&tokens(false), &created_age_config());
        let mut item = item("a.txt", FileType::File, 0);
        item.created = Some(SystemTime::now() + Duration::from_secs(60 * 60));
        assert_eq!(
            decorate(&state, &item).created_color,
            age_color(AgeBand::Day, false)
        );
    }

    #[test]
    fn high_contrast_drops_the_created_age_colors_too() {
        let mut hc = tokens(false);
        hc.high_contrast = true;
        let state = FileColorState::new();
        state.refresh(&hc, &created_age_config());
        let roles = decorate(&state, &created_item("a.txt", Duration::from_secs(60)));
        assert_eq!(roles.created_color, None);
    }

    #[test]
    fn neither_date_color_lands_on_the_name() {
        // The elapsed-time colors go on the date columns only. If they leaked onto the Name column
        // (extension color, warning color, attribute color), it could no longer be read which
        // axis a color belongs to. The same-named check of #1416 looks only at the Modified
        // column, and the part added by the Created column is measured here.
        let config = AppConfig {
            file_colors: Some(FileColorConfig {
                age_colors: Some(true),
                created_age_colors: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let state = FileColorState::new();
        state.refresh(&tokens(false), &config);
        let mut item = aged_item("notes.unknownext", Duration::from_secs(60));
        item.created = Some(SystemTime::now());
        let roles = decorate(&state, &item);
        assert!(roles.modified_color.is_some());
        assert!(roles.created_color.is_some());
        assert_eq!(roles.text_color, None);
    }
}
