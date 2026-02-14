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

pub fn init(language: Option<String>) {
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

    LOADER.set(loader).expect("Failed to set I18N LOADER");
}

/// Helper macro to get localized string
#[macro_export]
macro_rules! fl {
    ($message_id:literal) => {{
        i18n_embed_fl::fl!($crate::infrastructure::i18n::LOADER.get().expect("I18N LOADERが未初期化です。i18n::init()を先に呼び出してください"), $message_id)
    }};

    ($message_id:literal, $($args:expr),*) => {{
        i18n_embed_fl::fl!($crate::infrastructure::i18n::LOADER.get().expect("I18N LOADERが未初期化です。i18n::init()を先に呼び出してください"), $message_id, $($args),*)
    }};
}
