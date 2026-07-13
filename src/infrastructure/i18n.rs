use crate::domain::error::AppError;
use i18n_embed::DesktopLanguageRequester;
use i18n_embed::fluent::{FluentLanguageLoader, fluent_language_loader};
use rust_embed::RustEmbed;
use std::str::FromStr;
use std::sync::RwLock;
use unic_langid::LanguageIdentifier;

#[derive(RustEmbed)]
#[folder = "assets/i18n"]
struct Localizations;

pub static LOADER: RwLock<Option<FluentLanguageLoader>> = RwLock::new(None);

pub use crate::presentation::constants::APP_NAME;

fn build_loader(language: Option<String>) -> Result<FluentLanguageLoader, AppError> {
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
    loader.set_use_isolating(false);

    Ok(loader)
}

pub fn init(language: Option<String>) -> Result<(), AppError> {
    let loader = build_loader(language)?;
    let mut guard = LOADER
        .write()
        .map_err(|_| AppError::InternalError("I18N LOADER lock poisoned".into()))?;
    if guard.is_some() {
        return Err(AppError::InternalError(
            "I18N LOADER already initialized".into(),
        ));
    }
    *guard = Some(loader);
    Ok(())
}

/// 実行時に言語を切り替える。既存のローダーを新しい言語設定で置き換える。
pub fn change_language(language: Option<String>) -> Result<(), AppError> {
    let loader = build_loader(language)?;
    let mut guard = LOADER
        .write()
        .map_err(|_| AppError::InternalError("I18N LOADER lock poisoned".into()))?;
    *guard = Some(loader);
    Ok(())
}

/// 現在ロードされている言語コードを返す（例: "ja", "en"）。
/// i18n 未初期化の場合は None。
pub fn current_language_code() -> Option<String> {
    LOADER
        .read()
        .ok()?
        .as_ref()?
        .current_languages()
        .into_iter()
        .next()
        .map(|l| l.language.to_string())
}

/// 実行時に決まるメッセージ ID（リテラルでない）を解決する。`fl!` マクロはリテラル ID しか
/// 受けないため、カタログのように動的な ID を引く場合に使う。未初期化/未定義は ID をそのまま返す。
pub fn tr(message_id: &str) -> String {
    match LOADER.read() {
        Ok(guard) => match guard.as_ref() {
            Some(loader) => loader.get(message_id),
            None => message_id.to_string(),
        },
        Err(_) => message_id.to_string(),
    }
}

/// 実行時に決まるメッセージ ID を、名前付き引数を差し込んで解決する。`fl!` マクロはキーも引数名も
/// コンパイル時リテラルを要求するため、`AppError` のようにバリアント→(キー, 引数) の写像を単一の
/// データ源（`AppError::message_key()` / `AppError::message_args()`）へ集約したいケースで使う。
/// 引数が空なら `tr` と同じく引数無し解決にフォールバックする。未初期化/lock 失敗時は ID を返す。
pub fn tr_args(message_id: &str, args: &[(&str, String)]) -> String {
    match LOADER.read() {
        Ok(guard) => match guard.as_ref() {
            Some(loader) => {
                if args.is_empty() {
                    loader.get(message_id)
                } else {
                    let map: std::collections::HashMap<&str, String> =
                        args.iter().map(|(k, v)| (*k, v.clone())).collect();
                    loader.get_args(message_id, map)
                }
            }
            None => message_id.to_string(),
        },
        Err(_) => message_id.to_string(),
    }
}

/// Helper macro to get localized string
#[macro_export]
macro_rules! fl {
    ($message_id:literal) => {{
        match $crate::infrastructure::i18n::LOADER.read() {
            Ok(guard) => match guard.as_ref() {
                Some(loader) => i18n_embed_fl::fl!(loader, $message_id),
                None => $message_id.to_string(),
            },
            Err(_) => $message_id.to_string(),
        }
    }};

    ($message_id:literal, $($args:expr),*) => {{
        match $crate::infrastructure::i18n::LOADER.read() {
            Ok(guard) => match guard.as_ref() {
                Some(loader) => i18n_embed_fl::fl!(loader, $message_id, $($args),*),
                None => $message_id.to_string(),
            },
            Err(_) => $message_id.to_string(),
        }
    }};
}
