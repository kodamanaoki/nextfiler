//! The spelling of the product name is uniform across the whole repository (#1662).
//!
//! # Why a machine enforces this
//!
//! The product name is a proper noun, so it is not translated and can only be **written
//! literally as a value** in both code and documents. Being writable means being writable wrongly,
//! and when #1662 was filed there were 92 places with a lowercase f in the spelling — 6 of them
//! window class names, 1 a clipboard format name used for the self-drag decision, and the rest
//! doc comments and the running text of documents. **Nobody can notice that it has split on their
//! own** (the same shape that #1595 / #1607 / #1637 have been blocking).
//!
//! # Why there is no exclusion
//!
//! This word has **3 correct forms that differ in case**, and each is decided by its form, not by
//! context ([`ALLOWED`]). Once the 3 are accepted, everything else is wrong, so not a single
//! allowlist entry is needed. #1662 also considered the choice "do not touch it because it is a
//! registered identifier", and then **aligned even the identifiers to `NextFiler`** — leaving
//! them would keep the wrong form as a legitimate use and give this check an individual
//! allowlist, and **an item put into an allowlist can be silently broken afterwards** (the lesson
//! of #1666).
//!
//! # Not falling out of the scan
//!
//! The target is not narrowed by extension. Only files that could not be read as text are
//! excluded, and the test confirms that all of them are under [`common::BINARY_PLACES`], and that
//! scanned count + excluded count == total count by an equation (the lesson of #1544. An
//! exclusion is an operation that *discards*, so a mistake tips toward the dangerous side of a
//! missed detection = silently passing).

mod common;

use std::fmt::Write as _;
use std::fs;

use nextfiler::infrastructure::i18n::{APP_NAME, spellings_of};

/// The correct spellings, and the reason each form is needed.
///
/// All 3 are case variants of [`APP_NAME`], and **their uses do not overlap**:
///
/// - `NextFiler` — the product name itself (on screen and in the running text of documents), and
///   identifiers carrying it as a prefix (all window class names such as `NextFilerMainWindow`,
///   and `NextFilerVirtualSource`)
/// - `nextfiler` — the crate name `nextfiler::`, `nextfiler.exe`, `%APPDATA%\nextfiler\`, and the
///   GitHub URL. Writing `NextFiler` where lowercase is correct **stops it from working**
/// - `NEXTFILER` — the prefix of environment variable names (`NEXTFILER_WEBDAV_HOST` etc., for
///   verification)
const ALLOWED: &[(&str, &str)] = &[
    (
        APP_NAME,
        "the product name itself; also the prefix of window class names and clipboard format names",
    ),
    (
        "nextfiler",
        "crate name, executable name, settings folder name, GitHub URL",
    ),
    (
        "NEXTFILER",
        "prefix of environment variable names (NEXTFILER_WEBDAV_HOST etc.)",
    ),
];

/// The product name in the repository is written as one of the 3 of [`ALLOWED`].
#[test]
fn the_product_name_is_spelled_one_of_three_ways() {
    // A mistake in the table fails here. If a word that is not a case variant is added, that word
    // would pass through as a "correct spelling" (the caller cannot notice).
    for (spelling, why) in ALLOWED {
        assert!(
            spelling.eq_ignore_ascii_case(APP_NAME),
            "`{spelling}` ({why}) of ALLOWED is not a case variant of `{APP_NAME}`"
        );
    }

    let files = common::all_files();
    let mut scanned = 0usize;
    let mut skipped = Vec::new();
    // The number of occurrences per spelling. If a form ends at 0, that row is no longer needed or
    // the check is vacuous.
    let mut occurrences = vec![0usize; ALLOWED.len()];
    let mut wrong = String::new();

    for path in &files {
        let bytes =
            fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", common::rel(path)));
        // UTF-8 containing NUL is an archive or a disk image. Tell them apart by content, not by
        // extension.
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => {
                skipped.push(common::rel(path));
                continue;
            }
        };
        scanned += 1;
        for (at, found) in spellings_of(&text, APP_NAME) {
            match ALLOWED.iter().position(|(spelling, _)| *spelling == found) {
                Some(i) => occurrences[i] += 1,
                None => {
                    let _ = writeln!(
                        wrong,
                        "  {}:{}: {found}",
                        common::rel(path),
                        common::line_of(&text, at)
                    );
                }
            }
        }
    }

    assert_eq!(
        scanned + skipped.len(),
        files.len(),
        "files dropped out of the scan were miscounted"
    );
    let stray: Vec<&String> = skipped
        .iter()
        .filter(|rel| !common::is_allowed_binary(rel))
        .collect();
    assert!(
        stray.is_empty(),
        "files that cannot be read as text are outside {:?}. \
         Check whether they need no scan:\n{stray:#?}",
        common::BINARY_PLACES
    );
    for (i, (spelling, why)) in ALLOWED.iter().enumerate() {
        assert!(
            occurrences[i] > 0,
            "`{spelling}` ({why}) does not appear anywhere in the repository. \
             If that use is gone, remove it from ALLOWED too"
        );
    }
    assert!(
        wrong.is_empty(),
        "the spelling of the product name is not uniform. Only these 3 are correct:\n{}\n\n{wrong}",
        ALLOWED
            .iter()
            .map(|(spelling, why)| format!("  {spelling} — {why}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// The scanner ([`spellings_of`]) can also pick up, with positions, a spelling embedded in the
/// middle of a word.
///
/// Most real violations are a part of an identifier (the prefix of a window class name) or a
/// single word in a sentence, so switching to an implementation that cuts at word boundaries
/// would **silently drop only the production violations**. Pinned with a fixed test.
#[test]
fn the_reader_finds_the_name_inside_identifiers_and_sentences() {
    // The wrong form is assembled. Writing it in the source would make this file itself a
    // violation of `the_product_name_is_spelled_one_of_three_ways`.
    let odd = format!("{}{}", APP_NAME[..5].to_uppercase(), &APP_NAME[5..]);
    let text = format!("ここは {APP_NAME} です\nconst C: &str = \"{odd}_BAR\";\n");

    let found = spellings_of(&text, APP_NAME);
    let spellings: Vec<&str> = found.iter().map(|(_, s)| *s).collect();
    assert_eq!(spellings, vec![APP_NAME, odd.as_str()]);
    assert_eq!(common::line_of(&text, found[0].0), 1);
    assert_eq!(common::line_of(&text, found[1].0), 2);
}
