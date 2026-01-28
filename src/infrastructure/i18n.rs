use i18n_embed::DesktopLanguageRequester;
use i18n_embed::fluent::{FluentLanguageLoader, fluent_language_loader};
use rust_embed::RustEmbed;
use std::sync::OnceLock;

#[derive(RustEmbed)]
#[folder = "assets/i18n"]
struct Localizations;

pub static LOADER: OnceLock<FluentLanguageLoader> = OnceLock::new();

pub fn init() {
    let loader = fluent_language_loader!();
    let requested_languages = DesktopLanguageRequester::requested_languages();
    let _ = i18n_embed::select(&loader, &Localizations, &requested_languages);

    // Set fallback language to English if not found
    loader.set_use_isolating(false); // Optional: disable isolation characters if causing issues

    LOADER.set(loader).expect("Failed to set I18N LOADER");
}

/// Helper macro to get localized string
#[macro_export]
macro_rules! fl {
    ($message_id:literal) => {{
        i18n_embed_fl::fl!($crate::infrastructure::i18n::LOADER.get().unwrap(), $message_id)
    }};

    ($message_id:literal, $($args:expr),*) => {{
        i18n_embed_fl::fl!($crate::infrastructure::i18n::LOADER.get().unwrap(), $message_id, $($args),*)
    }};
}
