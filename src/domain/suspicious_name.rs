//! Detection of file names put together with the aim of disguise (#1372).
//!
//! Picks up only names that were **crafted** so that the extension looks different from what it
//! really is. The judgment is completed by scanning the name string alone, and makes neither a query
//! to the file system nor a lookup of attributes (because the caller, [`RowDecorator`], runs for
//! every visible row and every repaint).
//!
//! [`RowDecorator`]: crate::application::item_model::RowDecorator
//!
//! # What it picks up and what it does not
//!
//! All three rules are deliberately written narrowly so that they hit "**names built to deceive**"
//! and not "names that came about by accident". If false positives were produced, users would start
//! ignoring the warning color and the files that are really dangerous would be buried — not missing
//! one takes priority over casting a wider net.
//!
//! | Rule | Example (picked up) | Example (not picked up) |
//! | --- | --- | --- |
//! | [`BidiControl`](SuspicionKind::BidiControl) | `photo\u{202E}gnp.exe` | — |
//! | [`PaddedExtension`](SuspicionKind::PaddedExtension) | `document.txt          .exe` | `my file .txt` (one space) |
//! | [`DoubleExtension`](SuspicionKind::DoubleExtension) | `invoice.pdf.exe` / `invoice.pdf.lnk` | `setup.v1.exe` / `data.tar.gz` |
//!
//! The two extension rules are **built so as to leave no gap**. Whitespace around the extension is
//! dropped by [`normalized`], so `invoice.pdf .exe` (one space = below the padding threshold) is
//! also picked up as a double extension. If this were not connected, merely adding one space to
//! `invoice.pdf.exe` would slip past both rules.
//!
//! # A name is not a "path"
//!
//! [`std::path::Path`] is not used to cut out the extension. `Path` interprets `/` and `\` as
//! separators, but what arrives here is the **display name** of one item, and on flat-ID file
//! systems (Google Drive / Box) a name can contain characters equivalent to separators. Feeding it
//! to `Path` would throw away part of the name as a "parent directory", and the judgment for that
//! item alone would silently change.

use std::borrow::Cow;

use crate::domain::file_type_group::FileTypeGroup;

/// If this many whitespace characters run right before the extension, it is regarded as a
/// disguise.
///
/// One to three also appear in hand-typed names such as `report .txt`. The only reason to place four
/// or more right before the extension is to **push the real extension out of the list width**.
/// Lowering the value causes false positives, and raising it lets short padding such as
/// `document.txt   .exe` leak through.
const MIN_PADDING: usize = 4;

/// Extensions regarded as dangerous when they come on the **outside** of a double extension
/// (lowercase, without the dot).
///
/// # Why [`FileTypeGroup::Executable`] is not used as is
///
/// That is **a visual group for color coding and `type=` search**, and it does not hold things like
/// `lnk` / `js` / `hta` — "things that run but that we do not want to present as executable files
/// in terms of file kind". Riding on it breaks in two directions — (1) it misses wholesale the most
/// common trick, `invoice.pdf.lnk` / `請求書.pdf.js`, and (2) the moment someone removes a word from
/// `Executable` for color-coding reasons, **the security rule silently narrows**. With the tables
/// separated, `risky_extensions_cover_every_executable_group_extension` makes the inclusion a gate
/// (adding a word to `Executable` fails there).
///
/// # Criteria for inclusion
///
/// Things that "run when double-clicked on Windows, and for which the spelling
/// `<harmless extension>.<this>` has no legitimate use". Extensions that run depending on the file
/// association, like `py` / `sh`, are not included (the presence of an association cannot be known
/// from the name, so false positives would certainly increase more than false executions).
const RISKY_FINAL_EXTENSIONS: &[&str] = &[
    // The same 12 words as FileTypeGroup::Executable (the gatekeeper test guards the inclusion).
    "exe",
    "com",
    "bat",
    "cmd",
    "ps1",
    "msi",
    "msix",
    "appx",
    "scr",
    "vbs",
    "vbe",
    "wsf",
    // Shortcuts, scripts and system settings — not "executable files" by appearance, but they run.
    "lnk",
    "pif",
    "scf",
    "url",
    "hta",
    "js",
    "jse",
    "wsh",
    "msc",
    "cpl",
    "reg",
    "msp",
    "jar",
    // ClickOnce. `application` is the deployment manifest and `appref-ms` is the launch file of an
    // installed app; both launch via `dfshim` on double-click. This is the only pair with a hyphen
    // in the extension, and as long as it is cut with `rsplit_once('.')` it can be handled the same
    // as the others.
    "application",
    "appref-ms",
];

/// The kind of disguise. One name can hit several, so [`suspicion`] returns only one, in **order of
/// strength of deception** (the definition order of this enum).
///
/// The current use (painting a single warning color, #1372) does not distinguish the kinds, but
/// returning which rule hit makes **the tests fail per rule**. It will also be the supplier when a
/// tooltip shows the reason in the future.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspicionKind {
    /// Contains a Unicode bidirectional control character. It reverses the display order and garbles
    /// the extension itself, so it is the strongest deception of the three, and **it applies to
    /// folder names too**.
    BidiControl,
    /// [`MIN_PADDING`] or more whitespace characters right before the final extension. A trick to
    /// push the real extension out past the right edge of the list.
    PaddedExtension,
    /// A double extension of "a harmless-looking extension + an executable extension"
    /// (`invoice.pdf.exe`).
    DoubleExtension,
}

/// Whether `name` is put together with the aim of disguise. `None` if harmless.
///
/// When `is_dir` is true, the two rules derived from the extension are not examined. What follows
/// the `.` of a folder does not represent the kind of its contents (the same judgment as the
/// per-extension coloring excluding `is_dir`). Only bidirectional control characters are judged for
/// folders too — a folder name like `重要な資料\u{202E}` breaks even the display order of the other
/// rows at the same level by itself.
pub fn suspicion(name: &str, is_dir: bool) -> Option<SuspicionKind> {
    if name.chars().any(is_bidi_control) {
        return Some(SuspicionKind::BidiControl);
    }
    if is_dir {
        return None;
    }
    let (stem, ext) = split_extension(name)?;
    if trailing_whitespace(stem) >= MIN_PADDING {
        return Some(SuspicionKind::PaddedExtension);
    }
    // Judge **always starting from the final extension**. The outside only needs to look up the 27
    // words of [`RISKY_FINAL_EXTENSIONS`], and if it misses here, it does not proceed to the inner
    // group lookup (`FileTypeGroup::for_extension` is a linear scan of the whole table = about 90
    // words). In the reverse order, even a perfectly ordinary `report.2026.pdf` would sweep the whole
    // table — `decorate` runs for every visible row and every repaint, so that difference counts as
    // is.
    if is_risky_final(ext)
        && let Some(inner) = inner_extension(stem)
        && group_of(inner).is_some()
        && !is_risky_final(inner)
    {
        return Some(SuspicionKind::DoubleExtension);
    }
    None
}

/// Whether the character has the Unicode Bidi_Control property.
///
/// Only these 12 characters have the power to change the display order, and the set is fixed on the
/// Unicode side too (no new bidirectional control characters are added). It is not widened to "all
/// invisible characters" because picking up even combining marks and zero-width joiners would turn a
/// large number of legitimate names containing Japanese and emoji into the warning color.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// For display only, replaces bidirectional control characters with a visible spelling such as
/// `<U+202E>` (#1987).
///
/// A name that contains no control characters — nearly all of them — is returned as a borrow, so
/// calling it for every visible row and every repaint causes no allocation.
///
/// # Do not let it flow into the "real name"
///
/// The return value is **a string to put on the screen**, not a name. If it were mixed into the
/// original of inline rename (`state.inline.original`), the matching target of the instant filter,
/// or the material for the D&D decision, then the moment the name opened with F2 is confirmed as is,
/// the file would get another name, `photo<U+202E>gnp.exe`. This is the reason #1372 stopped at
/// color coding, and the neutralization takes effect only **right before drawing**.
///
/// # Why not an abbreviation (`<RLO>`)
///
/// Among the standard abbreviations of the 12 characters, `U+202C` is **`PDF`** (Pop Directional
/// Formatting), and the file list would show `photo<PDF>gnp.exe`. A display meant to convey a
/// disguised extension would take the form of impersonating another extension, so the spelling is
/// unified to the code point.
///
/// # Why not removal
///
/// If they were dropped, the display name and the real name would silently disagree, and a user who
/// types "the name exactly as it looks" would end up looking for a file that does not exist. What is
/// buried is shown as buried.
pub fn display_safe(name: &str) -> Cow<'_, str> {
    if !name.chars().any(is_bidi_control) {
        return Cow::Borrowed(name);
    }
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if is_bidi_control(c) {
            // `{:04X}` does not cut digits even for U+10000 and above (it specifies a minimum width).
            // All of Bidi_Control is in the BMP, but we do not create a dependency on that here, given
            // the nature of the format.
            out.push_str(&format!("<U+{:04X}>", c as u32));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Splits `name` into "before the final extension" and "the final extension". `None` if there is no
/// extension.
///
/// `.gitignore` (a leading dot = not an extension) and `foo.` (an empty extension) are both `None`.
/// **Only the handling of the leading dot and the trailing dot** is aligned with the same convention
/// as [`std::path::Path::extension`] (the
/// [`FileItem::extension_str`](crate::domain::file_system::FileItem::extension_str) that color
/// coding uses goes through `Path`, so only there must they not disagree). The handling of
/// separators **intentionally differs** — as the head of the module says, here a name is treated as
/// a single string.
fn split_extension(name: &str) -> Option<(&str, &str)> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some((stem, ext))
}

/// Takes the **inner** extension from `stem`, the remainder after dropping the final extension.
/// `None` if there is none.
///
/// Unlike [`split_extension`], it does **not** apply "a leading dot is not an extension". The
/// convention for not picking up `.gitignore` has meaning only for the final extension, and carrying
/// it into the inner one would make `.pdf.exe` pass without a warning because "the inner cannot be
/// taken" — a double extension with a leading dot is not a legitimate name.
fn inner_extension(stem: &str) -> Option<&str> {
    let (_, inner) = stem.rsplit_once('.')?;
    (!inner.is_empty()).then_some(inner)
}

/// The number of whitespace characters running at the end of `s`.
///
/// It counts all Unicode White_Space, not only the half-width space. U+00A0 (NBSP) and U+3000
/// (full-width space) can be used for padding just the same, and limiting it to the half-width one
/// would let the same trick pass straight through.
fn trailing_whitespace(s: &str) -> usize {
    s.chars().rev().take_while(|c| c.is_whitespace()).count()
}

/// Normalizes an extension for matching (drops surrounding whitespace and folds ASCII uppercase).
///
/// **Dropping the whitespace is the key.** If it were not dropped, the inner part of
/// `invoice.pdf .exe` would be `"pdf "` and would not hit the table, and merely adding one space to
/// `invoice.pdf.exe` would slip past the detection of double extensions (one to three spaces do not
/// reach [`MIN_PADDING`] either, so it would become a gap between the two rules). The whitespace
/// around an extension is **itself part of the disguise**, not decoration that may be ignored.
///
/// The static table is ASCII lowercase, so it allocates only when uppercase is present (the same
/// way of looking up as `FileColorTable`, avoiding an allocation per row).
fn normalized(ext: &str) -> Cow<'_, str> {
    let trimmed = ext.trim();
    if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(trimmed.to_ascii_lowercase())
    } else {
        Cow::Borrowed(trimmed)
    }
}

/// Whether it is an extension that is dangerous when it comes on the outside of a double extension
/// ([`RISKY_FINAL_EXTENSIONS`]).
fn is_risky_final(ext: &str) -> bool {
    RISKY_FINAL_EXTENSIONS.contains(&normalized(ext).as_ref())
}

/// The group an extension (without the dot, any case) belongs to. `None` if it is not in the table.
fn group_of(ext: &str) -> Option<FileTypeGroup> {
    FileTypeGroup::for_extension(&normalized(ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Judge as a file (most cases).
    fn file(name: &str) -> Option<SuspicionKind> {
        suspicion(name, false)
    }

    #[test]
    fn bidi_controls_are_flagged_everywhere() {
        // All 12 characters must hit on their own. If even one is missed, a disguise using only that
        // character passes straight through.
        for c in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            let name = format!("photo{c}gnp.exe");
            assert_eq!(
                file(&name),
                Some(SuspicionKind::BidiControl),
                "U+{:04X} is not detected",
                c as u32
            );
        }
    }

    #[test]
    fn display_safe_opens_every_bidi_control() {
        // Detection (`suspicion`) and neutralization (`display_safe`) must look at the same 12
        // characters. Adding a word to only one would result in either "the warning color is applied
        // but it stays reversed" or "it is opened but without a warning".
        for c in [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            let name = format!("photo{c}gnp.exe");
            let safe = display_safe(&name);
            assert!(
                !safe.chars().any(is_bidi_control),
                "U+{:04X} remains",
                c as u32
            );
            assert!(
                safe.contains(&format!("<U+{:04X}>", c as u32)),
                "the spelling of U+{:04X} does not appear: {safe}",
                c as u32
            );
        }
    }

    #[test]
    fn display_safe_keeps_the_rest_of_the_name_in_place() {
        // Only the control characters are opened. The purpose of this feature is that the characters
        // before and after, and the **real extension**, are seen lined up as they are (stopping the
        // actual `photo\u{202E}gnp.exe` from being garbled into `photoexe.png`).
        assert_eq!(display_safe("photo\u{202E}gnp.exe"), "photo<U+202E>gnp.exe");
        assert_eq!(display_safe("資料\u{202E}"), "資料<U+202E>");
        // Even if one name contains several, all are opened.
        assert_eq!(display_safe("\u{202B}a\u{202C}b"), "<U+202B>a<U+202C>b");
    }

    #[test]
    fn display_safe_does_not_allocate_for_ordinary_names() {
        // It is called for every visible row and every repaint (`item_list_view::display_name`).
        // Allocating on the branch that nearly all names pass through would be paid for directly in
        // `WM_PAINT`.
        for name in ["報告書.pdf", "写真📷.jpg", "a\u{200B}b.txt", ""] {
            assert!(
                matches!(display_safe(name), Cow::Borrowed(_)),
                "it allocates for {name}"
            );
        }
    }

    #[test]
    fn display_safe_does_not_spell_a_control_as_a_file_extension() {
        // In the Unicode standard abbreviations, U+202C is `PDF` (Pop Directional Formatting), and the
        // list would show `photo<PDF>gnp.exe`. A display conveying a disguised extension would
        // impersonate another extension, so the spelling is unified to the code point.
        let safe = display_safe("photo\u{202C}gnp.exe");
        assert!(
            !safe.contains("PDF"),
            "{safe} contains a word that looks like an extension"
        );
    }

    #[test]
    fn bidi_controls_are_flagged_on_directories_too() {
        // Folders are excluded from the rules derived from the extension, but bidirectional control
        // characters alone are different (because they break the display order itself). This fails if
        // the early return on `is_dir` is placed before this rule.
        assert_eq!(
            suspicion("資料\u{202E}", true),
            Some(SuspicionKind::BidiControl)
        );
    }

    #[test]
    fn ordinary_names_are_not_bidi_flagged() {
        // Japanese, emoji and combining marks are not control characters. Widening it to "all
        // invisible characters" makes this fail.
        for name in [
            "報告書.pdf",
            "写真📷.jpg",
            "cafe\u{0301}.txt", // e + combining accent
            "a\u{200B}b.txt",   // ZWSP (neither White_Space nor Bidi_Control)
        ] {
            assert_eq!(file(name), None, "{name} was falsely detected");
        }
    }

    #[test]
    fn padding_before_the_extension_is_flagged() {
        assert_eq!(
            file("document.txt          .exe"),
            Some(SuspicionKind::PaddedExtension)
        );
        // Even if it is not executable, the padding itself shows the intent to disguise.
        assert_eq!(file("readme    .pdf"), Some(SuspicionKind::PaddedExtension));
        // The same trick works with full-width spaces and NBSP.
        assert_eq!(
            file("請求書\u{3000}\u{3000}\u{3000}\u{3000}.exe"),
            Some(SuspicionKind::PaddedExtension)
        );
        assert_eq!(
            file("invoice\u{00A0}\u{00A0}\u{00A0}\u{00A0}.exe"),
            Some(SuspicionKind::PaddedExtension)
        );
    }

    #[test]
    fn padding_below_the_threshold_is_not_flagged() {
        // Up to just below the threshold passes as names that could be typed by accident. Lowering
        // `MIN_PADDING` makes this fail.
        assert_eq!(file("my file .txt"), None);
        assert_eq!(file("my file   .txt"), None);
        assert_eq!(
            file("my file    .txt"),
            Some(SuspicionKind::PaddedExtension),
            "it does not hit exactly at the threshold"
        );
    }

    #[test]
    fn padding_without_an_extension_is_not_flagged() {
        // Without an extension, the disguise of "pushing the extension out" does not hold.
        assert_eq!(file("spaces          "), None);
        assert_eq!(file("          "), None);
    }

    #[test]
    fn executable_hidden_behind_a_harmless_extension_is_flagged() {
        for name in [
            "invoice.pdf.exe",
            "photo.jpg.scr",
            "report.docx.bat",
            "backup.zip.vbs",
        ] {
            assert_eq!(
                file(name),
                Some(SuspicionKind::DoubleExtension),
                "{name} is not detected"
            );
        }
        // Case is folded.
        assert_eq!(
            file("INVOICE.PDF.EXE"),
            Some(SuspicionKind::DoubleExtension)
        );
    }

    #[test]
    fn risky_extensions_cover_every_executable_group_extension() {
        // As the price of separating the tables, a mismatch can occur where the security rule does
        // not follow when a word is added to `FileTypeGroup::Executable`. This is the gate.
        for ext in FileTypeGroup::Executable.extensions() {
            assert!(
                RISKY_FINAL_EXTENSIONS.contains(ext),
                "{ext} is not in RISKY_FINAL_EXTENSIONS (it leaks from Executable)"
            );
        }
    }

    #[test]
    fn risky_extensions_are_lowercase_and_unique() {
        // The lookup side folds to lowercase before matching, so if uppercase is mixed into the table,
        // only that row never matches (the same aim as the similar test of `FileTypeGroup`).
        let mut seen = std::collections::HashSet::new();
        for ext in RISKY_FINAL_EXTENSIONS {
            assert!(
                !ext.is_empty() && !ext.starts_with('.') && ext.to_ascii_lowercase() == **ext,
                "{ext} is not lowercase without a dot"
            );
            assert!(seen.insert(*ext), "{ext} is duplicated");
        }
    }

    #[test]
    fn shortcut_and_script_extensions_are_flagged() {
        // Extensions that are not in `FileTypeGroup::Executable` (= not treated as executable files
        // by color coding) but run on double-click. The most common tricks in practice are gathered
        // here.
        for name in [
            "invoice.pdf.lnk",
            "invoice.pdf.js",
            "photo.jpg.hta",
            "report.docx.url",
            "backup.zip.jar",
            "notes.txt.reg",
        ] {
            assert_eq!(
                file(name),
                Some(SuspicionKind::DoubleExtension),
                "{name} is not detected"
            );
        }
    }

    #[test]
    fn clickonce_launch_extensions_are_flagged() {
        // ClickOnce is the typical case that "runs on double-click" although the extension does not
        // look like an executable file (PR#1986 review P1). `appref-ms` contains a hyphen, so this
        // also checks that it is not dropped by normalization or by the cutting.
        for name in [
            "invoice.pdf.application",
            "invoice.pdf.appref-ms",
            "photo.jpg.APPLICATION",
            "photo.jpg.Appref-MS",
            // The evasion of putting whitespace before and after the extension must also be blocked.
            "invoice.pdf .appref-ms",
        ] {
            assert_eq!(
                file(name),
                Some(SuspicionKind::DoubleExtension),
                "{name} is not detected"
            );
        }
    }

    #[test]
    fn a_single_space_between_extensions_does_not_open_a_gap() {
        // One to three spaces do not reach the padding threshold (4). If the whitespace around the
        // extension were not dropped, this would become a gap between the two rules, and merely
        // adding one space to `invoice.pdf.exe` would make it completely free of warnings.
        for name in [
            "invoice.pdf .exe",
            "invoice.pdf  .exe",
            "invoice.pdf   .exe",
            "invoice.pdf\u{3000}.exe",
            "invoice.pdf\u{00A0}.exe",
            "invoice. pdf.exe",
        ] {
            assert_eq!(
                file(name),
                Some(SuspicionKind::DoubleExtension),
                "{name} is not detected (a gap between the rules)"
            );
        }
        // Four or more spaces hit the padding rule first (a warning is given either way).
        assert_eq!(
            file("invoice.pdf    .exe"),
            Some(SuspicionKind::PaddedExtension)
        );
    }

    #[test]
    fn a_leading_dot_does_not_hide_a_double_extension() {
        // The convention that regards a leading dot as "not an extension" has meaning only for the
        // final extension. Carrying it into the inner one would make `.pdf.exe` pass without a warning
        // (it is not a legitimate name).
        assert_eq!(file(".pdf.exe"), Some(SuspicionKind::DoubleExtension));
        assert_eq!(file(".jpg.scr"), Some(SuspicionKind::DoubleExtension));
    }

    #[test]
    fn double_extension_needs_a_known_inner_extension() {
        // Using version numbers or dot-separated naming for executables is ordinary, and picking it
        // up would produce false positives everywhere. It is read as "hiding" only when the inner part
        // is a **known extension**.
        for name in ["setup.v1.exe", "python3.11.exe", "node.20.bat"] {
            assert_eq!(file(name), None, "{name} was falsely detected");
        }
    }

    #[test]
    fn double_extension_needs_an_executable_outer_extension() {
        // If the final extension is not executable, the double extension itself is not dangerous.
        for name in ["data.tar.gz", "archive.zip.001", "report.pdf", "photo.jpg"] {
            assert_eq!(file(name), None, "{name} was falsely detected");
        }
    }

    #[test]
    fn executable_hiding_an_executable_is_not_flagged() {
        // If the inner is also executable, it is not the setup of "making it look harmless".
        assert_eq!(file("installer.msi.exe"), None);
    }

    #[test]
    fn directories_skip_extension_rules() {
        // What follows the `.` of a folder does not represent the kind of its contents (the same
        // judgment as the per-extension coloring).
        assert_eq!(suspicion("invoice.pdf.exe", true), None);
        assert_eq!(suspicion("backup.txt          .exe", true), None);
    }

    #[test]
    fn dotfiles_and_trailing_dots_have_no_extension() {
        // The same convention as `Path::extension`. If this drifts, the extension that color coding
        // sees and the extension that the warning sees will disagree.
        assert_eq!(file(".gitignore"), None);
        assert_eq!(file("foo."), None);
        assert_eq!(file("."), None);
        assert_eq!(file(""), None);
    }

    #[test]
    fn separators_in_the_name_are_not_treated_as_a_path() {
        // On a flat-ID file system, a name can contain characters equivalent to separators. Passing it
        // through `Path` would throw away the `a/` of `a/b` as a parent and it would no longer be seen
        // as `b.pdf.exe`... or rather, conversely, "the part before the extension" changes and the way
        // the rules hit changes silently. Here the name is treated as a single string.
        assert_eq!(
            file("2026/01\\invoice.pdf.exe"),
            Some(SuspicionKind::DoubleExtension)
        );
    }

    #[test]
    fn the_strongest_deception_wins() {
        // A name that hits all three. What is returned is the first in definition order (`BidiControl`).
        assert_eq!(
            file("photo\u{202E}gnp.pdf          .exe"),
            Some(SuspicionKind::BidiControl)
        );
        // Remove the bidirectional control character, and the next strongest is `PaddedExtension`.
        assert_eq!(
            file("photognp.pdf          .exe"),
            Some(SuspicionKind::PaddedExtension)
        );
    }
}
