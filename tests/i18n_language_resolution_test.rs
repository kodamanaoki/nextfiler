//! What a configured `language` resolves to in the real loader and the real catalogs (#2600).
//!
//! It is a separate binary because it switches the process-wide `i18n::LOADER`, which the unit tests
//! read from the side. The tests of the matching itself, with languages that have no catalog yet,
//! are in `src/infrastructure/i18n.rs`.

use nextfiler::infrastructure::i18n;

/// A single test, because the loader it switches is one for the whole process.
#[test]
fn a_configured_language_reports_the_catalog_it_reached() {
    i18n::init(Some("ja-JP".to_string())).expect("i18n::init should succeed");
    assert_eq!(i18n::current_language_code().as_deref(), Some("ja"));

    for (configured, reported) in [
        ("en", "en"),
        ("ja", "ja"),
        ("en-GB", "en"),
        // No catalog: the application shows English, and the setting is left to the caller.
        ("fr-FR", "en"),
    ] {
        i18n::change_language(Some(configured.to_string())).expect("change_language");
        assert_eq!(
            i18n::current_language_code().as_deref(),
            Some(reported),
            "{configured}"
        );
    }
}
