use crate::domain::error::AppError;
use i18n_embed::DesktopLanguageRequester;
use i18n_embed::fluent::{FluentLanguageLoader, fluent_language_loader};
use rust_embed::RustEmbed;
use std::str::FromStr;
use std::sync::OnceLock;
use unic_langid::LanguageIdentifier;

#[derive(RustEmbed)]
#[folder = "assets/i18n"]
struct Localizations;

pub static LOADER: OnceLock<FluentLanguageLoader> = OnceLock::new();

pub use crate::presentation::constants::APP_NAME;

pub fn init(language: Option<String>) -> Result<(), AppError> {
    let loader = fluent_language_loader!();

    let requested_languages = if let Some(lang_code) = language {
        match LanguageIdentifier::from_str(&lang_code) {
            Ok(lang_id) => vec![lang_id],
            Err(e) => {
                log::error!(
                    "Invalid language code configured: {}. Using system default. Error: {}",
                    lang_code,
                    e
                );
                DesktopLanguageRequester::requested_languages()
            }
        }
    } else {
        DesktopLanguageRequester::requested_languages()
    };
    let _ = i18n_embed::select(&loader, &Localizations, &requested_languages);

    // Set fallback language to English if not found
    loader.set_use_isolating(false); // Optional: disable isolation characters if causing issues

    LOADER
        .set(loader)
        .map_err(|_| AppError::InternalError("I18N LOADER already initialized".into()))?;
    Ok(())
}

/// 現在ロードされている言語コードを返す（例: "ja", "en"）。
/// i18n 未初期化の場合は None。
pub fn current_language_code() -> Option<String> {
    LOADER.get().and_then(|loader| {
        loader
            .current_languages()
            .into_iter()
            .next()
            .map(|l| l.language.to_string())
    })
}

/// Helper macro to get localized string
#[macro_export]
macro_rules! fl {
    ($message_id:literal) => {{
        match $crate::infrastructure::i18n::LOADER.get() {
            Some(loader) => i18n_embed_fl::fl!(loader, $message_id),
            None => $message_id.to_string(),
        }
    }};

    ($message_id:literal, $($args:expr),*) => {{
        match $crate::infrastructure::i18n::LOADER.get() {
            Some(loader) => i18n_embed_fl::fl!(loader, $message_id, $($args),*),
            None => $message_id.to_string(),
        }
    }};
}
