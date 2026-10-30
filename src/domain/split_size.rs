//! Conventions for the "size specification" and the "part name" of file splitting (#868).
//!
//! Splitting and joining are **pure byte operations** that have no archive format, so there are only
//! two things to decide.
//!
//! 1. How many bytes one part is ([`parse_split_size`] and the presets [`PRESETS`])
//! 2. What name each part gets ([`part_name`] and [`parse_part_name`])
//!
//! Both have this module as the single source, and the splitting side (generation) and the joining
//! side (parsing) share the same conventions. If only one side were fixed, it would become a state
//! where "only what we split ourselves can be joined", and the round-trip test would still pass
//! green.

/// The minimum number of digits of the part serial number. Three-digit zero padding starting from
/// `.001`, the same spelling as 7-Zip / HJSplit.
///
/// Past 999 it naturally grows to `.1000` without adding digits (the zero padding is the **minimum**
/// number of digits, not a fixed width). It is interpreted as a number, so the grown side is read
/// as is by [`parse_part_name`] too.
pub const PART_DIGITS: usize = 3;

/// The upper limit on the number of parts that one split may create.
///
/// The limit itself has no meaning; it exists so that **a typo in the unit does not become an
/// accident**. Typing `10` meaning "10 MB" gives 10-byte steps, and even a 1 MB file would produce
/// 100 thousand files. Within the range that fits in 5 digits (99,999), realistic specifications
/// such as splitting 100 GB in 10 MB steps pass, and only specifications that got the order of
/// magnitude wrong are rejected.
pub const MAX_PARTS: u64 = 99_999;

/// Generates the split-size presets from **one place**.
///
/// The `$expr` of each row is **an expression that goes through [`parse_split_size`] as is**, and
/// the number of bytes is not written separately in the preset table. This is the convention to
/// make a discrepancy such as "the display says 1440 KB but the value is something else" impossible
/// in principle, and it is also consistent with the combo being editable (whether the preset is
/// chosen or typed by hand, the same string becomes the confirmed value).
///
/// `$note` is the i18n key of a usage note. The display is assembled like `1440 KB (フロッピー)`,
/// but [`parse_split_size`] skips everything after `(`, so the value does not change even if the
/// note is translated. A preset without a note writes `_`.
macro_rules! split_presets {
    ($( $expr:literal => $note:tt );* $(;)?) => {
        /// The candidates of split sizes shown in the UI dropdown (in declaration order).
        pub const PRESETS: &[SplitPreset] = &[
            $( SplitPreset { expr: $expr, note_key: split_presets!(@note $note) }, )*
        ];
    };
    (@note _) => { None };
    (@note $key:literal) => { Some($key) };
}

/// One preset. `expr` is the only source of the value, and `note_key` exists only for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitPreset {
    /// The size expression (a spelling that [`parse_split_size`] can read).
    pub expr: &'static str,
    /// The i18n key of the usage note. `None` if there is no note.
    pub note_key: Option<&'static str>,
}

split_presets! {
    "1440 KB" => "split-size-note-floppy";
    "10 MB"   => "split-size-note-mail";
    "100 MB"  => _;
    "700 MB"  => "split-size-note-cd";
    "2 GB"    => _;
    // The per-file limit of FAT32 is 4 GiB - 1 byte, so exactly `4 GB` exceeds it by 1 byte.
    // 4095 MiB fits for certain and avoids dropping an order of magnitude.
    "4095 MB" => "split-size-note-fat32";
}

impl SplitPreset {
    /// One line shown in the dropdown. If there is a note, it is assembled in the form
    /// `1440 KB (フロッピー)`.
    ///
    /// Choosing it puts this string into the edit field as is, so keep it in a form that
    /// [`parse_split_size`] can read (the note goes inside parentheses, and the parser skips it).
    ///
    /// The **translated text of the note is resolved and passed in by the caller**. Returning
    /// `label_key` and looking up [`tr`](crate::infrastructure::i18n::tr) on the presentation side is
    /// the same convention as [`SyncStatus`](crate::domain::sync_status::SyncStatus) and
    /// [`OverlayState`](crate::domain::overlay_state::OverlayState), and it keeps domain from
    /// depending on i18n (infrastructure).
    pub fn display_with_note(self, note: Option<&str>) -> String {
        match note {
            Some(note) if !note.is_empty() => format!("{} ({note})", self.expr),
            _ => self.expr.to_string(),
        }
    }

    /// The number of bytes of this preset. The expression is one we wrote ourselves, so it can
    /// always be interpreted.
    pub fn bytes(self) -> u64 {
        parse_split_size(self.expr)
            .expect("keep the preset expressions in a spelling that parse_split_size can read")
    }
}

/// The preset selected by default (the value that goes into the edit field the first time).
pub const DEFAULT_PRESET_INDEX: usize = 1;

/// Converts a size-specification string into a number of bytes. `None` if it cannot be read, is 0
/// or less, or is too large.
///
/// Accepted spellings:
///
/// - An integer without a unit (`1048576`) is read as **bytes**
/// - `K` / `KB` / `KIB` / `M` / `MB` / `MIB` / `G` / `GB` / `GIB` / `B` (any case)
/// - Decimals (`1.5 GB`)
/// - Whitespace between the number and the unit is optional
/// - Everything after `(` is skipped as a note (so that the preset's `700 MB (CD-R)` is accepted as
///   is)
///
/// **The prefixes are base 1024.** The file manager's size display
/// (`presentation::utils::format_size`) is base 1024, so being able to type the number shown there
/// as is causes less confusion. Not distinguishing `KB` from `KiB` is for the same reason; the user
/// gains nothing from distinguishing them.
pub fn parse_split_size(input: &str) -> Option<u64> {
    // Drop the note (`(...)`) before reading. The display string of a preset becomes the confirmed
    // value as is, so without passing through here it would be "a value that cannot be read just
    // by choosing it".
    let head = input.split('(').next().unwrap_or("").trim();
    if head.is_empty() {
        return None;
    }

    // Split into the number part and the unit part. The boundary is "the first character that is not
    // numeric".
    let split_at = head
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(head.len());
    let (number, unit) = head.split_at(split_at);
    let number: f64 = number.trim().parse().ok()?;
    if !number.is_finite() || number <= 0.0 {
        return None;
    }

    let multiplier: u64 = match unit.trim().to_ascii_uppercase().as_str() {
        "" | "B" => 1,
        "K" | "KB" | "KIB" => 1024,
        "M" | "MB" | "MIB" => 1024 * 1024,
        "G" | "GB" | "GIB" => 1024 * 1024 * 1024,
        _ => return None,
    };

    let bytes = number * multiplier as f64;
    // It must fit in the representable range of u64 and be at least 1 byte. `as u64` saturates when
    // out of range (a silent truncation rather than rounding), so judge before the cast.
    if bytes < 1.0 || bytes > u64::MAX as f64 {
        return None;
    }
    Some(bytes as u64)
}

/// The `index`-th (1-based) part name of `base`. If `index` is shorter than 3 digits, it is
/// zero-padded.
///
/// `base` is **the real name of the original file itself**, and the extension is not dropped
/// (`report.pdf` → `report.pdf.001`). If it were dropped, the extension could not be restored at
/// join time, and a file named `report` would be created.
pub fn part_name(base: &str, index: u64) -> String {
    format!("{base}.{index:0width$}", width = PART_DIGITS)
}

/// Decomposes a part name into `(base name, serial number)`. `None` if it does not look like a part
/// name.
///
/// It is accepted as a serial number only when **everything after the last `.` is ASCII digits** and
/// the number of digits is [`PART_DIGITS`] or more. This lower bound keeps `report.pdf` or
/// `photo.2026` from being mistaken for parts, and a `.1000` that grew past 999 is read as is.
///
/// **The range of the number is `1..=`[`MAX_PARTS`]**. Splitting starts from `.001` and never makes
/// a part beyond the upper limit, so a number outside that is not a serial number made by this
/// convention. If either side were removed, joining would silently break (#868 review P2):
///
/// - Without the upper limit, a name like `x.999999999999` becomes the scan range of "are all parts
///   up to that number present" on the joining side, and the process dies from a huge allocation
///   before reaching the missing-part error.
/// - Without the lower limit, `x.000` passes as `(x, 0)`. The maximum number of the join becomes 0,
///   the matching `1..=0` spins empty, and it **creates an empty file without reading a single
///   input and returns it as success**.
pub fn parse_part_name(name: &str) -> Option<(&str, u64)> {
    let (base, digits) = name.rsplit_once('.')?;
    if base.is_empty() || digits.len() < PART_DIGITS || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let index: u64 = digits.parse().ok()?;
    (1..=MAX_PARTS).contains(&index).then_some((base, index))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The display string of a preset **becomes the confirmed value as is**, so it must be readable
    /// even with a note. When this fails, it shows up in the UI as "I chose a candidate yet was told
    /// the size is invalid".
    #[test]
    fn every_preset_display_string_parses_back_to_its_own_bytes() {
        for preset in PRESETS {
            let from_expr = parse_split_size(preset.expr);
            assert!(
                from_expr.is_some(),
                "the preset expression '{}' cannot be read",
                preset.expr
            );
            // The translation changes by language, so check that the value does not change whatever
            // goes inside the parentheses.
            for note in ["フロッピー", "Floppy disk (2HD)", ""] {
                assert_eq!(
                    parse_split_size(&preset.display_with_note(Some(note))),
                    from_expr,
                    "the preset '{}' must return to the same value from the display with note {note:?} too",
                    preset.expr
                );
            }
            assert_eq!(parse_split_size(&preset.display_with_note(None)), from_expr);
            assert_eq!(preset.bytes(), from_expr.unwrap());
        }
    }

    #[test]
    fn the_default_preset_index_points_inside_the_table() {
        assert!(DEFAULT_PRESET_INDEX < PRESETS.len());
    }

    /// It must be a preset that fits the per-file limit of FAT32 (4 GiB - 1). If this were set to
    /// `4 GB`, it would exceed by 1 byte and make parts that cannot be placed on a FAT32 USB stick.
    #[test]
    fn the_fat32_preset_fits_under_the_four_gib_limit() {
        let fat32 = PRESETS
            .iter()
            .find(|p| p.note_key == Some("split-size-note-fat32"))
            .expect("there is a FAT32 preset");
        assert!(fat32.bytes() < 4 * 1024 * 1024 * 1024);
    }

    #[test]
    fn parses_units_case_insensitively_on_a_1024_scale() {
        let cases: &[(&str, Option<u64>)] = &[
            ("1048576", Some(1024 * 1024)),
            ("1B", Some(1)),
            ("10K", Some(10 * 1024)),
            ("10 kb", Some(10 * 1024)),
            ("10KiB", Some(10 * 1024)),
            ("10 MB", Some(10 * 1024 * 1024)),
            ("1.5 GB", Some(1024 * 1024 * 1024 + 512 * 1024 * 1024)),
            ("1440 KB", Some(1_474_560)),
            ("700 MB (CD-R)", Some(700 * 1024 * 1024)),
            ("  100  mb  ", Some(100 * 1024 * 1024)),
            // Spellings that cannot be read.
            ("", None),
            ("   ", None),
            ("MB", None),
            ("10 TB", None),
            ("10 QB", None),
            ("abc", None),
            // A 0-byte part cannot be made (the parts would increase without bound).
            ("0", None),
            ("0 MB", None),
            ("0.4", None),
            ("-5 MB", None),
            // A specification that does not fit in u64 is rejected rather than silently saturated.
            ("99999999999999999999 GB", None),
        ];
        for (input, expected) in cases {
            assert_eq!(parse_split_size(input), *expected, "input: {input:?}");
        }
    }

    /// Generation and parsing are inverse mappings. Fixing only one would leave a state where "only
    /// what we split ourselves can be joined", so both directions are checked from the same table.
    #[test]
    fn part_names_round_trip_between_generation_and_parsing() {
        let cases: &[(&str, u64, &str)] = &[
            ("report.pdf", 1, "report.pdf.001"),
            ("report.pdf", 2, "report.pdf.002"),
            ("report.pdf", 999, "report.pdf.999"),
            // Past 999 the digits grow (it is not a fixed width).
            ("report.pdf", 1000, "report.pdf.1000"),
            ("no_extension", 7, "no_extension.007"),
            ("dotted.name.tar.gz", 12, "dotted.name.tar.gz.012"),
        ];
        for (base, index, name) in cases {
            assert_eq!(&part_name(base, *index), name);
            assert_eq!(parse_part_name(name), Some((*base, *index)));
        }
    }

    #[test]
    fn ordinary_file_names_are_not_mistaken_for_parts() {
        for name in [
            "report.pdf",
            // Fewer than 3 digits is not accepted as a serial number (so as not to drag in running
            // numbers like `photo.12`).
            "photo.12",
            "photo.1",
            // Anything mixed with non-digits is not a serial number.
            "archive.00a",
            "archive.0x1",
            // An empty base name (just `.001`) is not a part.
            ".001",
            // No extension.
            "plain",
            // A number beyond the upper limit is not a serial number made by this convention
            // (#868 review P2). Letting it through would make it the scan range on the joining
            // side, and the process would die from a huge allocation.
            "x.999999999999",
            "x.100000",
            // 0 is likewise not a serial number. Letting it through would make the maximum number
            // of the join 0, the matching would spin empty, and it would **create an empty file as
            // a success without reading a single input**.
            "x.000",
            "x.0000",
        ] {
            assert_eq!(parse_part_name(name), None, "name: {name}");
        }
        // Exactly at both ends passes (a contrast showing the boundary was not shifted by one).
        assert_eq!(parse_part_name("x.001"), Some(("x", 1)));
        assert_eq!(
            parse_part_name(&format!("x.{MAX_PARTS}")),
            Some(("x", MAX_PARTS))
        );
    }
}
