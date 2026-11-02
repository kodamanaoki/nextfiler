//! Squeezes a file name that does not fit the width into "a middle ellipsis that keeps the
//! extension" (#1470).
//!
//! Win32's `DrawTextW` has no flag for a middle ellipsis (`DT_PATH_ELLIPSIS` is only for
//! `\`-separated paths and has no effect on a bare file name). So the string itself is assembled
//! before drawing.
//!
//! The width measurement is injected by the caller as `measure`. Bringing GDI in here would make
//! the rule itself, "cut the stem until it fits", untestable, so this module is kept as pure logic
//! independent of Win32.

use crate::domain::file_name::split_stem_ext;

/// The ellipsis. The same U+2026 that `DT_END_ELLIPSIS` uses.
const ELLIPSIS: &str = "…";

/// When `name` does not fit `max_width`, returns it squeezed into the form `stem…extension`.
///
/// `None` means "do not use the middle ellipsis", i.e. the caller should draw the original name
/// as it is with `DT_END_ELLIPSIS`. It is `None` in any of these cases:
///
/// - It fits to begin with (no need to squeeze).
/// - There is no extension (`noext` / `.gitignore` / `trailing.`) — there is nothing to keep.
/// - `…extension` alone **exceeds half** of the usable width. This prevents the whole stem from
///   disappearing for a "pseudo long extension" such as `report.2026年度上半期の集計`. It is judged
///   by width rather than by a threshold on the number of characters because the same number of
///   characters takes twice the width in full-width as in half-width.
/// - Not even one character of the stem can be kept — the end ellipsis gives more of a clue than
///   showing only `…extension`.
///
/// `measure` must return the logical width in the DC and font used for drawing. The cut position
/// is a `char` boundary, so surrogate pairs are not split, but combining sequences (such as emoji
/// joined by ZWJ) can be separated.
pub fn fit_with_extension(
    name: &str,
    max_width: i32,
    measure: impl Fn(&str) -> i32,
) -> Option<String> {
    if max_width <= 0 || measure(name) <= max_width {
        return None;
    }
    let (stem, ext) = split_stem_ext(name);
    if ext.is_empty() {
        return None;
    }

    let tail = format!("{ELLIPSIS}{ext}");
    if measure(&tail) * 2 > max_width {
        return None;
    }

    // Binary-search the number of stem characters that can be kept. It is bracketed by the
    // invariants that `lo` always fits (`tail` is at most half the width) and `hi` never fits
    // (since `name` itself does not fit, the full length with the ellipsis added does not fit
    // either).
    let stem_chars: Vec<char> = stem.chars().collect();
    let mut lo = 0usize;
    let mut hi = stem_chars.len();
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if measure(&join(&stem_chars[..mid], &tail)) <= max_width {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return None;
    }
    Some(join(&stem_chars[..lo], &tail))
}

/// Joins `…extension` to the head `head` of the stem.
fn join(head: &[char], tail: &str) -> String {
    let mut s: String = head.iter().collect();
    s.push_str(tail);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pseudo measure that returns the `char` count instead of the width (monospace, 1 char = 1).
    fn mono(s: &str) -> i32 {
        s.chars().count() as i32
    }

    /// A pseudo measure that counts full-width as 2. Used to verify the cases where width and
    /// character count diverge.
    fn proportional(s: &str) -> i32 {
        s.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
    }

    #[test]
    fn a_name_that_fits_is_left_alone() {
        assert_eq!(fit_with_extension("report.txt", 10, mono), None);
        assert_eq!(fit_with_extension("report.txt", 100, mono), None);
    }

    #[test]
    fn a_long_name_keeps_the_whole_extension() {
        // It does not fit → `stem…extension`, and not one character of the extension is lost.
        let fitted = fit_with_extension("very-long-report-name.txt", 12, mono).unwrap();
        assert!(
            fitted.ends_with(".txt"),
            "the extension is not kept: {fitted}"
        );
        assert!(fitted.contains(ELLIPSIS), "there is no ellipsis: {fitted}");
        assert!(
            fitted.starts_with("very"),
            "the head of the stem is not kept: {fitted}"
        );
        assert_eq!(
            mono(&fitted),
            12,
            "the usable width is not used up: {fitted}"
        );
    }

    #[test]
    fn the_result_never_exceeds_the_width() {
        // If the upper bound of the binary search loosens, it overflows by 1 character. Exactly
        // the width is allowed, exceeding it is not.
        for w in 6..40 {
            let fitted = fit_with_extension("a-fairly-long-document-name.docx", w, mono);
            if let Some(s) = fitted {
                assert!(mono(&s) <= w, "exceeded the width {w}: {s}");
            }
        }
    }

    #[test]
    fn a_name_without_an_extension_falls_back() {
        // There is no extension to keep, so it falls to the end ellipsis (folder names and
        // `README` land here).
        assert_eq!(
            fit_with_extension("a-very-long-name-without-ext", 8, mono),
            None
        );
        // A leading dot is not an extension (the rule of `domain::file_name` is used as it is).
        assert_eq!(fit_with_extension(".gitignore-very-long", 8, mono), None);
        // A trailing dot is not an extension either.
        assert_eq!(fit_with_extension("very-long-trailing.", 8, mono), None);
    }

    #[test]
    fn an_extension_that_eats_half_the_width_falls_back() {
        // A name where only "everything after the last dot" is long. `….2026summary` **fits** in
        // width 20 (13) but exceeds half, so it is not used — squeezing would cut the stem down to
        // `monthly…`, which gives less of a clue than the end ellipsis (`monthly-report.202…`).
        //
        // At width 26 the extension is at most half, so this time the middle ellipsis is chosen
        // (a premise check that the gatekeeper has not degenerated into a check of "does not fit
        // in the first place").
        assert_eq!(
            fit_with_extension("monthly-report.2026summary", 20, mono),
            None
        );
        assert_eq!(
            fit_with_extension("monthly-report-of-something.2026summary", 26, mono).as_deref(),
            Some("monthly-repor….2026summary"),
        );
    }

    #[test]
    fn too_narrow_falls_back() {
        assert_eq!(fit_with_extension("report.txt", 0, mono), None);
        assert_eq!(fit_with_extension("report.txt", -5, mono), None);
        // Width 5 is filled exactly by `….txt`, i.e. the extension exceeds half.
        assert_eq!(fit_with_extension("report.txt", 5, mono), None);
    }

    #[test]
    fn no_room_for_even_one_stem_char_falls_back() {
        // The extension fits in half the width, yet the first character of the stem does not fit —
        // insurance beyond the half gatekeeper. It does not happen with linear measures such as
        // monospace or full-width at 2x, so build it with a measure where one character is
        // extremely wide (GDI measurements are not necessarily linear).
        let wide_stem = |s: &str| -> i32 {
            s.chars()
                .map(|c| if c.is_ascii() || c == '…' { 1 } else { 100 })
                .sum()
        };
        assert_eq!(fit_with_extension("🐢🐢.txt", 10, wide_stem), None);
    }

    #[test]
    fn multibyte_names_are_cut_on_char_boundaries() {
        // A full-width stem. The binary search is by width, so it cuts by width, not by character
        // count.
        let fitted =
            fit_with_extension("とても長い日本語のファイル名.txt", 16, proportional).unwrap();
        assert!(
            fitted.ends_with(".txt"),
            "the extension is not kept: {fitted}"
        );
        assert!(
            fitted.starts_with("とても"),
            "the head of the stem is not kept: {fitted}"
        );
        assert!(proportional(&fitted) <= 16, "exceeded the width: {fitted}");
    }

    #[test]
    fn surrogate_pairs_are_not_split() {
        // 𝄞 (U+1D11E) is 2 code units in UTF-16. It is cut by `char`, so it is not split.
        let name = "𝄞𝄞𝄞𝄞𝄞𝄞𝄞𝄞.mid";
        let fitted = fit_with_extension(name, 10, mono).unwrap();
        assert!(fitted.ends_with(".mid"));
        assert!(
            fitted
                .chars()
                .all(|c| c == '𝄞' || c == '…' || ".mid".contains(c)),
            "a character is broken: {fitted}"
        );
    }

    #[test]
    fn the_extension_is_the_last_dot_only() {
        // The extension of `archive.tar.gz` is `.gz`. `.tar` is on the stem side, so it can be
        // elided.
        let fitted = fit_with_extension("archive-of-something.tar.gz", 12, mono).unwrap();
        assert!(fitted.ends_with(".gz"), "{fitted}");
        assert!(!fitted.ends_with(".tar.gz"), "{fitted}");
    }
}
