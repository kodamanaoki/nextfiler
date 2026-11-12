//! What a configured `language` resolves to in the real loader and the real catalogs (#2600).
//!
//! It is a separate binary because it switches the process-wide `i18n::LOADER`, which the unit tests
//! read from the side. The tests of the matching itself, with languages that have no catalog yet,
//! are in `src/infrastructure/i18n.rs`.

use nextfiler::infrastructure::i18n;

/// A single test, because the loader it switches is one for the whole process.
#[test]
fn a_configured_language_reports_the_catalog_it_reached() {
    for (configured, reported) in [
        ("ja-JP", "ja"),
        ("en", "en"),
        ("ja", "ja"),
        ("en-GB", "en"),
        // The forms Windows reports for Simplified Chinese all reach the real catalog (#2958).
        ("zh-CN", "zh-CN"),
        ("zh-Hans-CN", "zh-CN"),
        ("zh-Hans", "zh-CN"),
        ("zh-SG", "zh-CN"),
        // German as Windows reports it, in every region (#2960).
        ("de", "de"),
        ("de-DE", "de"),
        ("de-AT", "de"),
        ("de-CH", "de"),
        // Spanish as Windows reports it, in every region incl. Latin America (#3018).
        ("es", "es"),
        ("es-ES", "es"),
        ("es-MX", "es"),
        ("es-419", "es"),
        ("es-US", "es"),
        // Brazilian Portuguese, and every other region of Portuguese (#3019).
        ("pt", "pt-BR"),
        ("pt-BR", "pt-BR"),
        ("pt-PT", "pt-BR"),
        ("pt-AO", "pt-BR"),
        // French, in every region (#3020).
        ("fr", "fr"),
        ("fr-FR", "fr"),
        ("fr-CA", "fr"),
        ("fr-BE", "fr"),
        ("fr-CH", "fr"),
        // The forms Windows reports for Korean all reach the real catalog (#2959).
        ("ko", "ko"),
        ("ko-KR", "ko"),
        ("ko-Kore-KR", "ko"),
        // Traditional Chinese has no catalog yet and must not read the Simplified one.
        ("zh-TW", "en"),
        // No catalog: the application shows English, and the setting is left to the caller.
        ("it-IT", "en"),
    ] {
        i18n::change_language(Some(configured.to_string())).expect("change_language");
        assert_eq!(
            i18n::current_language_code().as_deref(),
            Some(reported),
            "{configured}"
        );
    }
}
