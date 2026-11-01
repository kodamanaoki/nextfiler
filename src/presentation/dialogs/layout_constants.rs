/// Client-area width of a standard dialog (at 96 DPI).
pub const DIALOG_WIDTH: i32 = 400;

/// Margin between the top of the button area and the top of the buttons (at 96 DPI).
pub const BUTTON_AREA_TOP_MARGIN: i32 = 12;

/// The base DPI of Windows (the value at 100% scaling).
pub const BASE_DPI: u32 = 96;

/// Line pitch of a static label (at 96 DPI). Measured at 144 DPI: 30px (calibrated in
/// `panel_editor`).
///
/// A label that may wrap takes a height that is an integer multiple of this value. If too little is
/// reserved, **the overflowing lines are silently cut off below the frame** — no error, no
/// warning, and nobody notices until they see it on a real machine.
pub const LABEL_LINE_H: i32 = 20;

/// Rough width of one half-width character (at 96 DPI, in px).
///
/// A **conservative** value taken from measurements of the dialog font. The exact glyph width is
/// only available from `GetTextExtentPoint32W`, but layout constants are `const` and cannot
/// measure — so this serves as the estimate that lets a test pin down "nothing is cut off".
const HALF_WIDTH_PX: i32 = 7;

/// **Estimated number of rows** when `text` is poured into a label of width `width_px` (at 96 DPI).
///
/// Non-ASCII characters are counted as full-width (two half-width characters). The row count
/// needed differs between Japanese and English, which is the typical form of this kind of accident
/// (a heading becomes two rows in ja only), so measure **in both languages**.
pub fn estimated_label_rows(text: &str, width_px: i32) -> i32 {
    let units: i32 = text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum();
    let needed_px = units * HALF_WIDTH_PX;
    // A fractional remainder counts as one row (round up).
    (needed_px + width_px - 1) / width_px.max(1)
}

/// How many rows fit in a label of height `height_px`.
///
/// By convention a one-row heading reserves 18px (the glyph height is lower than the line pitch),
/// so the lower bound is one row.
pub fn reserved_label_rows(height_px: i32) -> i32 {
    (height_px / LABEL_LINE_H).max(1)
}

/// Reads the value of `key` from the `.ftl` of `locale` **as it is** (test only).
///
/// `i18n::tr` is not used because it holds only one locale for the whole process. The height of a
/// label needs a different number of rows **per language**, so both must be measured, but if a test
/// calls `i18n::init` to switch the locale, the other tests running in parallel get dragged along
/// and read a different language (the same kind of accident as #1663). This reads the catalog file
/// directly.
///
/// Only a one-line `key = value` is supported. Multi-line values (attributes, select expressions)
/// are not used, so they are not handled — if the format changes the lookup fails and panics, so a
/// stale value is never measured silently.
#[cfg(test)]
pub(crate) fn ftl_message(locale: &str, key: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets/i18n")
        .join(locale)
        .join("nextfiler.ftl");
    let catalog = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let prefix = format!("{key} = ");
    catalog
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .unwrap_or_else(|| panic!("{key} is not in the {locale} catalog"))
        .to_string()
}
