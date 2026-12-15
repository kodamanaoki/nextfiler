use crate::domain::error::{AppError, ErrorDetail};
use i18n_embed::fluent::{FluentLanguageLoader, fluent_language_loader};
use i18n_embed::{DesktopLanguageRequester, I18nAssets, LanguageLoader};
use rust_embed::RustEmbed;
use std::str::FromStr;
use std::sync::RwLock;
use unic_langid::LanguageIdentifier;

#[derive(RustEmbed)]
#[folder = "assets/i18n"]
struct Localizations;

pub static LOADER: RwLock<Option<FluentLanguageLoader>> = RwLock::new(None);

pub use crate::presentation::constants::APP_NAME;

/// The message every catalog names its own language with, the name a speaker of that language
/// recognizes (`日本語`, not `Japanese`). The language panel lists these.
const SELF_NAME_PREFIX: &str = "language-self-name = ";

fn build_loader(language: Option<String>) -> Result<FluentLanguageLoader, AppError> {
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
    Ok(build_loader_from(&Localizations, &requested_languages))
}

/// Builds a loader holding **one** language, the first of `requested` that has a catalog, and
/// English when none has.
///
/// `i18n_embed::select` is not used. It loads every language that matches, in the order requested,
/// and a message is then resolved in the first of them that has it: with the Windows display
/// languages `de-DE, ja-JP`, a message missing from `de` came out in Japanese instead of English.
/// `load_languages` appends the fallback language by itself, so the chain is always `chosen → en`.
fn build_loader_from(
    assets: &dyn I18nAssets,
    requested: &[LanguageIdentifier],
) -> FluentLanguageLoader {
    let loader = fluent_language_loader!();
    let available = loader.available_languages(assets).unwrap_or_else(|e| {
        log::error!("Failed to enumerate the language catalogs: {e}");
        Vec::new()
    });
    let chosen = best_catalog(requested, &available)
        .unwrap_or_else(|| loader.fallback_language())
        .clone();
    if let Err(e) = loader.load_languages(assets, std::slice::from_ref(&chosen)) {
        log::error!("Failed to load the language catalog {chosen}: {e}");
    }
    loader.set_use_isolating(false);
    loader
}

/// The catalog to show for `requested`, tried in order of preference.
///
/// `fluent_langneg` (behind `i18n_embed::select`) is not used for this because its last step drops
/// the region and treats the missing script as a wildcard, which sends `zh-TW` and `zh-Hant-TW` to
/// the `zh-CN` catalog (measured in #2600). A catalog of the other script is not a translation
/// for that reader, so they stay on English until a `zh-TW` catalog exists.
///
/// Within a language and script, the same region wins, then a catalog with no region, then any
/// other region: `ja-JP` reaches `ja`, and `en-GB` reaches `en`.
fn best_catalog<'a>(
    requested: &[LanguageIdentifier],
    available: &'a [LanguageIdentifier],
) -> Option<&'a LanguageIdentifier> {
    requested.iter().find_map(|wanted| {
        let candidates: Vec<&LanguageIdentifier> = available
            .iter()
            .filter(|catalog| catalog.language == wanted.language)
            .filter(|catalog| same_script(catalog, wanted))
            .collect();
        candidates
            .iter()
            .find(|catalog| catalog.region == wanted.region)
            .or_else(|| candidates.iter().find(|catalog| catalog.region.is_none()))
            .or_else(|| candidates.first())
            .copied()
    })
}

/// Whether two tags are written in the same script. A tag that does not state its script is taken
/// to agree, except Chinese, where the script decides whether the text can be read at all.
fn same_script(a: &LanguageIdentifier, b: &LanguageIdentifier) -> bool {
    match (script_of(a), script_of(b)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// The script a tag states, or for Chinese the one its region implies: Windows reports both
/// `zh-CN` and `zh-Hans-CN`.
fn script_of(language: &LanguageIdentifier) -> Option<String> {
    if let Some(script) = language.script {
        return Some(script.to_string());
    }
    if language.language.as_str() != "zh" {
        return None;
    }
    let region = language.region.as_ref().map(|region| region.as_str());
    let script = if matches!(region, Some("TW" | "HK" | "MO")) {
        "Hant"
    } else {
        "Hans"
    };
    Some(script.to_string())
}

/// A language the application has a catalog for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiLanguage {
    /// The tag, which is also what `language` in the configuration holds (`ja`, `zh-CN`).
    pub tag: String,
    /// The name of the language in that language.
    pub name: String,
}

/// The embedded catalogs in the order of their tags. Adding a catalog directory adds a language
/// here without touching the language panel.
pub fn available_languages() -> Vec<UiLanguage> {
    languages_in(&Localizations)
}

fn languages_in(assets: &dyn I18nAssets) -> Vec<UiLanguage> {
    let loader = fluent_language_loader!();
    let available = loader.available_languages(assets).unwrap_or_else(|e| {
        log::error!("Failed to enumerate the language catalogs: {e}");
        Vec::new()
    });
    let mut languages: Vec<UiLanguage> = available
        .iter()
        .map(|language| {
            let tag = language.to_string();
            let (_, files) = loader.language_files(language, assets);
            let name = files
                .first()
                .and_then(|file| self_name(&String::from_utf8_lossy(file)))
                .unwrap_or_else(|| tag.clone());
            UiLanguage { tag, name }
        })
        .collect();
    languages.sort_by(|a, b| a.tag.cmp(&b.tag));
    languages
}

/// Reads the self-name out of a catalog's source.
///
/// A line is enough: parsing a whole catalog per language only to read one value would cost every
/// opening of the settings dialog. `every_catalog_names_itself` binds this to what the real parser
/// reads.
fn self_name(source: &str) -> Option<String> {
    source
        .lines()
        .find_map(|line| line.strip_prefix(SELF_NAME_PREFIX))
        .map(|name| name.trim().to_string())
}

pub fn init(language: Option<String>) -> Result<(), AppError> {
    let loader = build_loader(language)?;
    let mut guard = LOADER.write().map_err(|_| {
        AppError::InternalError(ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            "I18N LOADER lock poisoned",
        ))
    })?;
    if guard.is_some() {
        return Err(AppError::InternalError(ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            "I18N LOADER already initialized",
        )));
    }
    *guard = Some(loader);
    Ok(())
}

/// Switches the language at run time. Replaces the existing loader with one built from the new
/// language setting.
pub fn change_language(language: Option<String>) -> Result<(), AppError> {
    let loader = build_loader(language)?;
    let mut guard = LOADER.write().map_err(|_| {
        AppError::InternalError(ErrorDetail::with_diagnostic(
            "error-detail-unexpected-state",
            "I18N LOADER lock poisoned",
        ))
    })?;
    *guard = Some(loader);
    Ok(())
}

/// Returns the tag of the catalog currently loaded (for example "ja", "en", "zh-CN").
/// `None` if i18n has not been initialized.
pub fn current_language_code() -> Option<String> {
    with_loader(|loader| language_code(loader?))
}

/// The language code the loader resolves. This is the form for looking it up from inside a
/// [`with_loader`] snapshot.
///
/// It shares its derivation with [`current_language_code`] — if they were written separately,
/// changing only one of them would make `<html lang>` and the language of the screen disagree.
///
/// It carries the whole tag: with only the language subtag, `zh-CN` and a later `zh-TW` would look
/// the same to the language panel and to `<html lang>` (#2600).
pub fn language_code(loader: &FluentLanguageLoader) -> Option<String> {
    loader
        .current_languages()
        .into_iter()
        .next()
        .map(|l| l.to_string())
}

/// Takes the loader's read guard **exactly once** and resolves several strings together while
/// holding it.
///
/// `fl!` / `tr` / [`current_language_code`] re-acquire the lock on every call, so if
/// [`change_language`] slips in between them, **the locales get mixed within a single screen**.
/// A language change takes effect immediately without a restart (the "Language" setting in the
/// settings dialog), and there are routes where a worker thread runs for tens of seconds to
/// minutes, such as waiting for an OAuth callback, so this can actually happen (pointed out in
/// the review of #1658 / PR #1669). Where several strings and the language code **must be
/// consistent**, take a snapshot here.
///
/// `f` receives `Some(loader)` if initialized, and `None` if uninitialized or the lock is
/// poisoned. Inside it, a literal ID can be resolved with `i18n_embed_fl::fl!(loader, "key")`
/// (the existence of the key is verified at compile time, same as the `fl!` macro).
///
/// **Do not call `fl!` / `tr` / `tr_args` / [`current_language_code`] inside `f`.** That would
/// take the read lock twice on the same thread, which can deadlock depending on the `RwLock`
/// implementation.
pub fn with_loader<T>(f: impl FnOnce(Option<&FluentLanguageLoader>) -> T) -> T {
    match LOADER.read() {
        Ok(guard) => f(guard.as_ref()),
        Err(_) => f(None),
    }
}

/// Resolves a message ID that is decided at run time (not a literal). The `fl!` macro accepts
/// only literal IDs, so this is for looking up dynamic IDs such as those in a catalog.
///
/// It **does not return a failure**, so the caller must guarantee by other means that "the key
/// exists" (`every_message_key_is_translated_in_both_locales` in `cheat_sheet` is one example).
/// The returned string takes one of two forms, which are easy to confuse:
///
/// - **Loader uninitialized** (unit tests, lock failure): returns `message_id` as it is.
/// - **Initialized but the key is undefined**: `FluentLanguageLoader::get` returns
///   `No localization for id: "..."` (measured; it is not the ID itself).
pub fn tr(message_id: &str) -> String {
    match LOADER.read() {
        Ok(guard) => match guard.as_ref() {
            Some(loader) => loader.get(message_id),
            None => message_id.to_string(),
        },
        Err(_) => message_id.to_string(),
    }
}

/// Resolves a message ID decided at run time, substituting named arguments. The `fl!` macro
/// requires compile-time literals for both the key and the argument names, so this is for cases
/// like `AppError`, where the mapping from variant to (key, arguments) is to be gathered into a
/// single source of data (`AppError::message_key()` / `AppError::message_args()`). If the
/// arguments are empty, it falls back to resolution without arguments, same as `tr`. When
/// uninitialized or the lock fails, it returns the ID.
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

/// Whether the result of `produce` is `message_id` resolved by the same route as [`tr`]. If it
/// matches, that value is returned as `Ok`; if not, an `Err` carrying the measurement is
/// returned (#1663).
///
/// # Why the expected value is looked up twice
///
/// [`LOADER`] is **one for the whole process**, and in unit tests it is often uninitialized.
/// When uninitialized, `fl!` / `tr` return the message ID as it is, so writing
/// `assert_eq!(actual, "some-key")` turns green — but in the same test binary many tests
/// initialize it with `crate::tests::i18n::init_i18n`, so if one of those runs first the
/// translated text comes back and the test fails depending on the test order.
///
/// If the expected value is built with `tr`, both sides line up as "both unresolved / both
/// translated" … but **only when the expected and actual values are looked up in the same
/// state**; the two take the lock separately, so if `init` completes in between, only one of
/// them becomes translated text (pointed out in the review of PR #1679). The window is narrow,
/// but it has not disappeared.
///
/// So the expected value is looked up **before and after** `produce`, and it suffices that
/// either one matches. Even if the switch slips in between, one of the two lookups was
/// necessarily made in the same state as `produce`.
///
/// # What it does not cover
///
/// A message that substitutes arguments (`fl!("…", n = 1)`) cannot be looked up with [`tr`], so
/// it is out of scope. If the same form is needed, the caller looks up the expected value twice,
/// before and after (`test_get_operation_name_unknown` in `file_operation_logic` is one
/// example).
pub fn resolved_like(message_id: &str, produce: impl FnOnce() -> String) -> Result<String, String> {
    let before = tr(message_id);
    let actual = produce();
    let after = tr(message_id);
    if actual == before || actual == after {
        return Ok(actual);
    }
    Err(format!(
        "{actual:?} is not the resolved result of {message_id:?} (before {before:?} / after {after:?})"
    ))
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

/// Terms that unify the Japanese spelling shown on screen, as `(correct form, prefix that is
/// easily written wrongly)`.
///
/// Terms that have no display string in the catalog were once in a second table, `JA_DOC_TERMS`
/// (#1637), which only the Markdown check read. #2858 removed it together with that check (see
/// "Who reads it" below).
///
/// In #1595, of the 13 places that write `登録フォルダー`, only two
/// (`dialog-settings-category-bookmarks` and `error-mutex-poison-registered`) dropped the long
/// vowel mark (`ー`), so **within the settings dialog** the tree's category name and the dialog
/// title disagreed. The test that checks key consistency does not read the values, so this kind
/// of drift slips in silently each time a new key is added.
///
/// #1598 also aligned the remaining splits — the compound words `フォルダ比較` and
/// `フォルダツリー`, and `新規フォルダ` in `toolbar-mkdir` — to the form with the long vowel
/// mark, so **`フォルダー` can be written as a general rule rather than a word-by-word
/// agreement**. The `登録フォルダー` row is subsumed by it and was folded away.
///
/// Add a row when a term appears that is treated differently word by word. However, **the wrong
/// form must be a proper prefix of the correct form** ([`term_usage`] decides by "does the
/// correct form start at that position"). A form that splits in the middle of a word, such as
/// `フォルダ比較` → `フォルダー比較`, cannot be listed in this table — the correct way is to make
/// a single row of the part **up to the point where it splits**, which also catches the
/// `新規フォルダ` at the end of a line (measuring with the wrong form written as `フォルダ[^ー]`
/// cannot see the end of a line).
///
/// `フィルター` from #1632 was added in the same form. Of the 4 catalog entries, only
/// `placeholder-no-filter-match` had the long vowel mark, and **the moment filtering narrowed
/// to 0 items**, the placeholder in the middle of the view and the cue banner of the address bar
/// disagreed (the same type as #1595).
///
/// **The correct form is decided by the principle "katakana words take the long vowel mark
/// according to the current orthography standard".** It is not decided by which form is in the
/// majority. This principle also agrees in direction with the constraint of the table — only the
/// direction where the wrong form is a proper prefix of the correct form (the side that adds
/// the long vowel mark) can be written here, so making `フィルタ` the correct form would mean
/// rebuilding the mechanism. In the measurement for #1632, the form without the long vowel mark
/// was 97% (409 of 422 places), but we moved to the minority `フィルター`, replacing 402 places
/// mechanically and rephrasing the remaining 7.
///
/// `ビューアー` and `ブラウザー` from #1636 were added on the same principle. Unlike #1595 /
/// #1598 / #1632, these two words were **not split inside the catalog** (7 entries and 2
/// entries, both without the long vowel mark). The split was between the catalog and the
/// documents: `既定のブラウザー` in the user-facing `docs/user/installation.md` and
/// `ブラウザで認証を完了してください` in the authentication dialog disagreed. We mechanically
/// replaced 284 places without the long vowel mark (`ビューア` 92, `ブラウザ` 192), and there
/// were **0 derived words that needed rephrasing** — the 9 places of `ビューアアプリ` could
/// simply be extended to `ビューアーアプリ`.
///
/// When counting wrong forms, **measure with a negative lookahead** such as `ビューア(?!ー)`.
/// `[^ー]` does not match at the end of a line (the same hole as `新規フォルダ` above), and it
/// also cannot prevent doubly extending places already written in the correct form
/// (`ビューアー` → `ビューアーー`).
///
/// A derived word to which the long vowel mark cannot be added (`フィルタリング`) was handled
/// by **moving the data side**, as in #1607 — it was rephrased to `フィルター処理` or `絞り込み`,
/// and there is not a single exclusion. The types in the file dialog and the general nouns in
/// key events are also aligned to the same spelling (it is not a word-by-word agreement).
///
/// # Who reads it
///
/// - `ja_catalog_uses_consistent_terminology` (this file): the display strings of the ja
///   catalog.
///
/// Until #2858, `markdown_uses_consistent_terminology` (`tests/user_docs_test.rs`) also checked
/// all Markdown in the repository with this table and `JA_DOC_TERMS` (#1607). With the English
/// translation (D2/D3, `docs/dev/development/english_policy.md` §2), Markdown no longer has
/// Japanese prose, and the only Japanese spellings left are the Japanese column of
/// `docs/dev/glossary.md`. `tests/glossary_test.rs` already binds that column to "is contained in
/// the named ja catalog values", and this table checks the catalog's spelling. The Markdown check
/// would only look at that column a second time, and its vacuity guard would turn red the moment
/// a term disappeared from Markdown, so instead of narrowing it, it was removed together with
/// `JA_DOC_TERMS`.
///
/// Comments in `src/` are not checked. Letting through the places that cannot drop the long
/// vowel mark — this doc comment itself, where the explanation of `term_usage` **quotes wrong
/// forms as examples**, and the expected value decoded from CP932 bytes
/// (`local_filesystem/archive.rs`) — would need an allowlist, which weakens the check. Comments
/// appear neither on screen nor in documents, so the real harm of #1595 / #1598 (the screen and
/// the documents disagreeing) is covered by the catalog check above (on the documents' side the
/// English translation left nothing to check).
///
/// However, **this test does not reach display strings that are not in the catalog**. In #1636
/// this applied to `"ブラウザーの起動に失敗しました"` in `auth/oauth_token_provider.rs` (written
/// directly into `AppError`), which was aligned by hand.
///
/// This `AppError` hole was closed in #1652 — the 26 places written directly into payloads were
/// moved to `error-detail-*` keys, and `tests/error_message_i18n_test.rs` binds "no Japanese
/// string literal inside the parentheses following `AppError::<variant>`". It was a problem one
/// level deeper — **not translated at all** rather than a spelling drift — so it is covered by a
/// dedicated check rather than by `JA_TERMS`.
///
/// #1658 also closed another face of the same hole — **the HTML returned to the user's
/// browser** (the OAuth completion page). `tests/browser_page_i18n_test.rs` checks "no Japanese
/// in the string literals handed to the browser". It decides its target by **content** rather
/// than by location, so it still works when a page is assembled in another file next time.
/// Hence, among the Japanese literals in `src/`, the ones currently subject to a check are two:
/// "payloads of `AppError` / `ErrorDetail`" and "what is handed to the browser"; the rest
/// (things that do not appear on screen, such as the assert messages of tests) are subject to no
/// check at all.
#[cfg(test)]
pub(crate) const JA_TERMS: &[(&str, &str)] = &[
    ("フォルダー", "フォルダ"),
    ("フィルター", "フィルタ"),
    ("ビューアー", "ビューア"),
    ("ブラウザー", "ブラウザ"),
    // With #1490, `エディター` became a display string of the catalog. Until then it was a word
    // only in documents and code, split as `エディター` 24 / `エディタ` 14 — **the moment it
    // appears on screen it is seen next to its sibling `ビューアー`** (adjacent categories in the
    // settings tree), so it cannot be left split.
    ("エディター", "エディタ"),
];

/// For one row of [`JA_TERMS`], counts `(occurrences, violations)` within `text`.
///
/// The occurrence count is the number of times the wrong-form prefix appears, including places
/// written correctly — **so that the caller can fail when the term itself has disappeared and
/// the check becomes vacuous**.
///
/// A mistake in the table (not a prefix, or both the same) is rejected here. If it were placed
/// in the callers, a caller added later could forget it and the check would slip through.
#[cfg(test)]
pub(crate) fn term_usage(text: &str, canonical: &str, prefix: &str) -> (usize, usize) {
    assert!(
        canonical.starts_with(prefix) && canonical != prefix,
        "`{prefix}` in JA_TERMS must be a proper prefix of `{canonical}`"
    );
    let mut occurrences = 0usize;
    let mut violations = 0usize;
    for (at, _) in text.match_indices(prefix) {
        occurrences += 1;
        if !text[at..].starts_with(canonical) {
            violations += 1;
        }
    }
    (occurrences, violations)
}

/// Searches `text` for `name` ignoring case and returns `(byte position, actual spelling)`.
///
/// If positions are taken on a `to_lowercase()` copy, a single character whose length changes
/// (such as `İ`) shifts all later positions relative to the original string. We look only at the
/// original string.
///
/// # Who reads it
///
/// - `the_catalog_spells_the_product_name_the_same_way_everywhere` (this file): the product name
///   that appears in the catalog's **display strings** matches [`APP_NAME`].
/// - `the_product_name_is_spelled_one_of_three_ways` (`tests/product_name_test.rs`): the
///   spelling across the whole repository is one of the 3 correct forms (#1662).
///
/// The permitted spellings differ by context (the catalog allows only [`APP_NAME`]; across the
/// repository lowercase and uppercase are also legitimate), so **each check owns its policy**,
/// but if the part that reads "what is written where" were split in two, loosening only one
/// would leave the other green (the same form as #1625). The reader is kept in this one place.
pub fn spellings_of<'a>(text: &'a str, name: &str) -> Vec<(usize, &'a str)> {
    let mut out = Vec::new();
    for at in 0..text.len() {
        if !text.is_char_boundary(at) || !text.is_char_boundary(at + name.len()) {
            continue;
        }
        let candidate = &text[at..at + name.len()];
        if candidate.eq_ignore_ascii_case(name) {
            out.push((at, candidate));
        }
    }
    out
}

/// Whether `text` contains characters used for Japanese display (hiragana, katakana, kanji,
/// Japanese punctuation, full-width forms).
///
/// # Who reads it
///
/// - `error_detail_messages_are_translated_in_the_reference_locale` (this file): Japanese has not
///   been copied into the `error-detail-*` entries of the en catalog.
/// - `app_error_payloads_carry_no_japanese_literals` (`tests/error_message_i18n_test.rs`): no
///   Japanese literal is written directly into an `AppError` payload.
///
/// Two places make the same "is it Japanese" decision, so the table of code points is kept to
/// one — if a range were added to only one, the other would let the same character through (the
/// same form as sharing `term_usage` in #1607).
pub fn contains_japanese(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c as u32,
            0x3000..=0x303F   // Japanese punctuation (`　、。「」〜`)
            | 0x3040..=0x309F // Hiragana
            | 0x30A0..=0x30FF // Katakana
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFF01..=0xFF60 // Full-width ASCII
            | 0xFF66..=0xFF9F // Half-width katakana
        )
    })
}

/// A shared component only for checks, which reads the access key notation of menu strings (the
/// trailing `(&X)`) (#1666).
///
/// There are two users of the reader — the convention measurable from the catalog alone (the
/// checks in this file), and the duplicates that cannot be measured without knowing "which items
/// line up in the same menu" (the checks in [`components::menu`]). If the notation reading were
/// written in both, **loosening only one would leave the other green** (if a gatekeeper is split
/// in two places, removing one still passes, the same form as #1625), so the reader is kept in
/// this one place.
///
/// [`components::menu`]: crate::presentation::components::menu
#[cfg(test)]
pub(crate) mod menu_access_key {
    use std::collections::BTreeMap;

    /// Takes the character from the access key notation placed at the end of a string. For
    /// `ネットワーク(&N)` it is `'N'`.
    ///
    /// The point is to **measure anchored at the end**. Measuring by whether it contains `(&`
    /// would read a string where the parentheses are part of the word, such as
    /// `OneDrive (&Personal) Login`, as "has a notation" (a form that really existed when #1666
    /// was filed). A trailing ellipsis (`...` / `…`) and the colon of a field label (`変換先(&T):`)
    /// are outside the notation, so they are dropped first — with the no-break space French
    /// writes before the colon (`Convertir en(&T) :`, #3020).
    ///
    /// The inline form (`&Network`), and a string in which an `&` remains besides the trailing
    /// notation, give `None`. Whether "the access key is closed in the single place at the end"
    /// is also decided here.
    pub(crate) fn of(label: &str) -> Option<char> {
        let trimmed = label.trim_end_matches(['.', '…', ' ', '\u{3000}', '\u{a0}', ':', '：']);
        let (head, key) = trimmed.strip_suffix(')')?.rsplit_once("(&")?;
        let mut keys = key.chars();
        let access_key = keys.next()?;
        if keys.next().is_some()
            || !access_key.is_ascii_alphanumeric()
            || head.replace("&&", "").contains('&')
        {
            return None;
        }
        Some(access_key)
    }

    /// The character after the first `&` of the inline form (`&Overwrite`, `Rege&x`), which only
    /// the English labels outside menus use. `&&` is a literal ampersand, not a key.
    pub(crate) fn inline(label: &str) -> Option<char> {
        let label = label.replace("&&", "");
        let (_, after) = label.split_once('&')?;
        after.chars().next().filter(char::is_ascii_alphanumeric)
    }

    /// Whether `label` has an `&` that is neither a key nor the literal `&&`. A Win32 control takes
    /// it as a prefix: `Disconnect & Remove` loses the `&` and underlines the space.
    pub(crate) fn has_bare_ampersand(label: &str) -> bool {
        let label = label.replace("&&", "");
        label.match_indices('&').any(|(at, _)| {
            !label[at + 1..]
                .chars()
                .next()
                .is_some_and(|next| next.is_ascii_alphanumeric())
        })
    }

    /// The display strings of `menu-*` for each locale.
    ///
    /// It does not touch the global loader ([`init`](super::init)) — a test that depends on
    /// initialization order occasionally fails under parallel execution (#1663).
    pub(crate) fn labels_by_locale() -> BTreeMap<String, BTreeMap<String, String>> {
        super::tests::locales()
            .into_iter()
            .map(|locale| {
                let labels = super::tests::message_texts(&locale)
                    .into_iter()
                    .filter(|(key, _)| key.starts_with("menu-"))
                    .collect();
                (locale, labels)
            })
            .collect()
    }
}

/// Verification of key consistency between catalogs (#697).
///
/// `fl!` verifies the existence of a key at compile time, but only against the fallback
/// language's catalog, and an omission of an addition to the other one passes silently through
/// the run-time fallback. `tr` / `tr_args` even put an undefined key on screen as it is. Here
/// the embedded ftl files are parsed with the actual FTL parser, and we verify that the set of
/// keys of all locales and the set of variables each message references match.
#[cfg(test)]
mod tests {
    use super::{
        APP_NAME, JA_TERMS, Localizations, best_catalog, build_loader_from, contains_japanese,
        language_code, languages_in, self_name, spellings_of, term_usage,
    };
    use fluent_syntax::ast;
    use i18n_embed::I18nAssets;
    use std::borrow::Cow;
    use std::collections::{BTreeMap, BTreeSet};
    use unic_langid::LanguageIdentifier;

    /// The reference locale. All other locales must have the same set of keys as this one.
    const REFERENCE_LOCALE: &str = "en";

    /// Message ID → the set of variable names that message references.
    ///
    /// Attributes are placed in the same space with the ID `id.attr`, and terms with `-id` (the
    /// current ftl files use neither, but they automatically become subject to verification the
    /// moment they start to).
    type Catalog = BTreeMap<String, BTreeSet<String>>;

    /// Enumerates the embedded ftl files as `(locale, path)`. The locale is the directory name.
    fn embedded_catalogs() -> Vec<(String, String)> {
        let mut files: Vec<(String, String)> = Localizations::iter()
            .filter(|path| path.ends_with(".ftl"))
            .filter_map(|path| {
                let locale = path.split('/').next()?.to_string();
                Some((locale, path.to_string()))
            })
            .collect();
        files.sort();
        files
    }

    pub(super) fn locales() -> BTreeSet<String> {
        embedded_catalogs()
            .into_iter()
            .map(|(locale, _)| locale)
            .collect()
    }

    /// The list of locales to be matched against the reference locale.
    ///
    /// If there is not a single counterpart, the following comparison loops become vacuous and
    /// **the more catalogs are deleted, the greener it gets**, so this fails here together with
    /// the existence of the reference locale.
    fn comparison_locales() -> Vec<String> {
        let locales = locales();
        assert!(
            locales.contains(REFERENCE_LOCALE),
            "the catalog of the reference locale {REFERENCE_LOCALE} is not embedded: {locales:?}"
        );
        let others: Vec<String> = locales
            .into_iter()
            .filter(|locale| locale != REFERENCE_LOCALE)
            .collect();
        assert!(
            !others.is_empty(),
            "there is not a single locale to match against {REFERENCE_LOCALE}"
        );
        others
    }

    fn read_source(path: &str) -> String {
        let file = Localizations::get(path)
            .unwrap_or_else(|| panic!("cannot get {path}, which should be embedded"));
        String::from_utf8(file.data.into_owned())
            .unwrap_or_else(|e| panic!("{path} is not UTF-8: {e}"))
    }

    fn parse_source<'a>(path: &str, source: &'a str) -> ast::Resource<&'a str> {
        match fluent_syntax::parser::parse(source) {
            Ok(resource) => resource,
            Err((_, errors)) => panic!("{path}: FTL syntax error: {errors:?}"),
        }
    }

    /// The collection result for one locale.
    #[derive(Default)]
    struct LocaleCatalog {
        /// The flat key space used for key comparison and variable comparison (`id` /
        /// `id.attr` / `-term`).
        entries: Catalog,
        /// The same ID space as `FluentBundle`. Messages and terms go in **the same table**, and
        /// a term also goes in under its bare name without the leading `-`
        /// (`fluent_bundle::FluentBundle::add_resource`). The duplicate check must be done on
        /// this rather than on the flat key space, because a message with only attributes and no
        /// value does not show its parent ID in `entries`, and a collision would be missed if the
        /// attribute names differ.
        entry_ids: BTreeSet<String>,
        /// Places where the same ID was defined twice. `add_resource` **keeps the earlier
        /// definition and discards the later one**, and i18n-embed only writes the `FluentError`
        /// to the log, so at run time it silently disappears.
        duplicates: Vec<String>,
    }

    /// Gathers all ftl files under a locale into one catalog.
    fn catalog_for(locale: &str) -> LocaleCatalog {
        let mut collected = LocaleCatalog::default();
        for (file_locale, path) in embedded_catalogs() {
            if file_locale != locale {
                continue;
            }
            let source = read_source(&path);
            let resource = parse_source(&path, &source);
            collect_entries(&resource, &mut collected);
        }
        collected
    }

    fn collect_entries(resource: &ast::Resource<&str>, collected: &mut LocaleCatalog) {
        for entry in &resource.body {
            // `id` is the flat key for variable comparison; `bundle_id` is FluentBundle's ID
            // space.
            let (id, bundle_id, value, attributes) = match entry {
                ast::Entry::Message(message) => (
                    message.id.name.to_string(),
                    message.id.name.to_string(),
                    message.value.as_ref(),
                    &message.attributes,
                ),
                ast::Entry::Term(term) => (
                    format!("-{}", term.id.name),
                    term.id.name.to_string(),
                    Some(&term.value),
                    &term.attributes,
                ),
                _ => continue,
            };
            if !collected.entry_ids.insert(bundle_id.clone()) {
                collected.duplicates.push(bundle_id);
            }
            if let Some(pattern) = value {
                collected.entries.insert(id.clone(), variables_in(pattern));
            }
            // A duplicate attribute name likewise silently disappears with the first one winning,
            // but that is closed within an entry, so look at it per entry (so that the duplicate
            // entries are not counted twice).
            let mut seen_attributes = BTreeSet::new();
            for attribute in attributes {
                let key = format!("{id}.{}", attribute.id.name);
                if !seen_attributes.insert(attribute.id.name) {
                    collected.duplicates.push(key.clone());
                }
                collected
                    .entries
                    .insert(key, variables_in(&attribute.value));
            }
        }
    }

    fn variables_in(pattern: &ast::Pattern<&str>) -> BTreeSet<String> {
        let mut variables = BTreeSet::new();
        collect_pattern(pattern, &mut variables);
        variables
    }

    fn collect_pattern(pattern: &ast::Pattern<&str>, variables: &mut BTreeSet<String>) {
        for element in &pattern.elements {
            if let ast::PatternElement::Placeable { expression } = element {
                collect_expression(expression, variables);
            }
        }
    }

    fn collect_expression(expression: &ast::Expression<&str>, variables: &mut BTreeSet<String>) {
        match expression {
            ast::Expression::Inline(inline) => collect_inline(inline, variables),
            ast::Expression::Select { selector, variants } => {
                collect_inline(selector, variables);
                for variant in variants {
                    collect_pattern(&variant.value, variables);
                }
            }
        }
    }

    fn collect_inline(inline: &ast::InlineExpression<&str>, variables: &mut BTreeSet<String>) {
        match inline {
            ast::InlineExpression::VariableReference { id } => {
                variables.insert(id.name.to_string());
            }
            ast::InlineExpression::FunctionReference { arguments, .. } => {
                collect_arguments(arguments, variables)
            }
            ast::InlineExpression::TermReference {
                arguments: Some(arguments),
                ..
            } => collect_arguments(arguments, variables),
            ast::InlineExpression::Placeable { expression } => {
                collect_expression(expression, variables)
            }
            ast::InlineExpression::StringLiteral { .. }
            | ast::InlineExpression::NumberLiteral { .. }
            | ast::InlineExpression::MessageReference { .. }
            | ast::InlineExpression::TermReference { .. } => {}
        }
    }

    fn collect_arguments(arguments: &ast::CallArguments<&str>, variables: &mut BTreeSet<String>) {
        for positional in &arguments.positional {
            collect_inline(positional, variables);
        }
        for named in &arguments.named {
            collect_inline(&named.value, variables);
        }
    }

    /// Gathers `ID → literal string shown on screen` from all ftl files under a locale.
    ///
    /// The key and variable verification above does not look at the **content** of messages, so
    /// checks that look only at values draw from here. The range collected matches what the
    /// resolver puts on screen (the list is in [`collect_inline_text`]).
    pub(super) fn message_texts(locale: &str) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for (file_locale, path) in embedded_catalogs() {
            if file_locale != locale {
                continue;
            }
            let source = read_source(&path);
            out.extend(texts_in_source(&path, &source));
        }
        out
    }

    /// `ID → display string` for one ftl file.
    fn texts_in_source(path: &str, source: &str) -> BTreeMap<String, String> {
        let resource = parse_source(path, source);
        let mut out = BTreeMap::new();
        for entry in &resource.body {
            let (id, value, attributes) = match entry {
                ast::Entry::Message(message) => (
                    message.id.name.to_string(),
                    message.value.as_ref(),
                    &message.attributes,
                ),
                ast::Entry::Term(term) => (
                    format!("-{}", term.id.name),
                    Some(&term.value),
                    &term.attributes,
                ),
                _ => continue,
            };
            if let Some(pattern) = value {
                out.insert(id.clone(), text_in(pattern));
            }
            for attribute in attributes {
                out.insert(
                    format!("{id}.{}", attribute.id.name),
                    text_in(&attribute.value),
                );
            }
        }
        out
    }

    fn text_in(pattern: &ast::Pattern<&str>) -> String {
        let mut text = String::new();
        collect_text(pattern, &mut text);
        text
    }

    fn collect_text(pattern: &ast::Pattern<&str>, text: &mut String) {
        for element in &pattern.elements {
            match element {
                ast::PatternElement::TextElement { value } => text.push_str(value),
                ast::PatternElement::Placeable { expression } => {
                    collect_expression_text(expression, text)
                }
            }
        }
    }

    fn collect_expression_text(expression: &ast::Expression<&str>, text: &mut String) {
        match expression {
            ast::Expression::Inline(inline) => collect_inline_text(inline, text),
            // Every variant of a select can be displayed, so they are joined into one string
            // separated by newlines (so that a join does not look like the middle of a word and
            // cause a false detection).
            ast::Expression::Select { variants, .. } => {
                for variant in variants {
                    text.push('\n');
                    collect_text(&variant.value, text);
                }
            }
        }
    }

    /// Collects only the inline expressions **that the resolver puts on screen as strings**.
    ///
    /// If written with a catch-all, one cannot tell whether the choice not to collect is
    /// intended or a miss — in fact the review of PR#1599 pointed out that string literals
    /// (`key = { "登録フォルダ" }` is a valid way of writing that is displayed as is) were being
    /// silently discarded. All variants are listed explicitly, and a reason is written for those
    /// not collected.
    fn collect_inline_text(inline: &ast::InlineExpression<&str>, text: &mut String) {
        match inline {
            ast::InlineExpression::StringLiteral { value } => {
                text.push_str(&unescape_string_literal(value))
            }
            // Nesting such as `{ { $n -> ... } }`. The text inside is displayed too.
            ast::InlineExpression::Placeable { expression } => {
                collect_expression_text(expression, text)
            }
            // The referenced message / term is checked individually as another entry of the same
            // catalog (expanding it here would count the same text twice).
            ast::InlineExpression::MessageReference { .. }
            | ast::InlineExpression::TermReference { .. } => {}
            // The value of a variable is decided at run time, and a number comes out in a
            // locale-dependent format. A function argument is a format specification, not text
            // that is displayed. None of them has text in the catalog.
            ast::InlineExpression::VariableReference { .. }
            | ast::InlineExpression::NumberLiteral { .. }
            | ast::InlineExpression::FunctionReference { .. } => {}
        }
    }

    /// Restores the escapes of a Fluent string literal to the same form as the resolver.
    ///
    /// Syntactically only 4 kinds are permitted, `\\` / `\"` / `\uHHHH` / `\UHHHHHH`; anything
    /// else fails in parsing and never gets here. Without restoring them, a wrong spelling
    /// written as `登...` would slip through.
    fn unescape_string_literal(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('u') => push_code_point(&mut chars, 4, &mut out),
                Some('U') => push_code_point(&mut chars, 6, &mut out),
                Some(escaped) => out.push(escaped),
                None => out.push('\\'),
            }
        }
        out
    }

    fn push_code_point(chars: &mut std::str::Chars<'_>, digits: usize, out: &mut String) {
        let hex: String = chars.by_ref().take(digits).collect();
        match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
            Some(c) => out.push(c),
            // An invalid code point such as a surrogate becomes U+FFFD in the resolver too.
            None => out.push('\u{FFFD}'),
        }
    }

    /// [`collect_text`] does not miss the text the resolver emits.
    ///
    /// **If this collection silently leaks, the terminology check below loosens by the same
    /// amount** (even if a wrong spelling is added in the leaked form, it passes with 0
    /// violations). A message only for the check cannot be placed in the catalog itself, so only
    /// here a small ftl is parsed on the spot and pinned form by form.
    #[test]
    fn collect_text_covers_what_the_resolver_displays() {
        const SOURCE: &str = r#"plain = 登録フォルダー
literal = { "登録フォルダー" }
escaped = { "\u767B録フォルダ\U0030FC" }
quoted = { "\"登録フォルダー\"" }
nested = { { "登録フォルダー" } }
variable = { $n }
selected = { $n ->
    [one] 登録フォルダー
   *[other] 登録フォルダーたち
}
-term = 登録フォルダー
"#;
        let texts = texts_in_source("<for testing collect_text>", SOURCE);
        let got = |key: &str| {
            texts
                .get(key)
                .unwrap_or_else(|| panic!("could not read {key}: {:?}", texts.keys()))
                .as_str()
        };

        assert_eq!(got("plain"), "登録フォルダー");
        assert_eq!(
            got("literal"),
            "登録フォルダー",
            "a string literal is displayed too"
        );
        // Both `\uHHHH` and `\UHHHHHH`. Without restoring them, a wrong spelling slips through.
        assert_eq!(
            got("escaped"),
            "登録フォルダー",
            "the escapes were not restored"
        );
        assert_eq!(
            got("quoted"),
            "\"登録フォルダー\"",
            "`\\\"` was not restored"
        );
        assert_eq!(
            got("nested"),
            "登録フォルダー",
            "could not follow the nested placeable"
        );
        assert_eq!(got("-term"), "登録フォルダー");
        // The value of a variable is decided at run time, so the catalog side has no text.
        assert_eq!(got("variable"), "");
        // Every variant can be displayed, so all are collected, separated by newlines.
        assert_eq!(got("selected"), "\n登録フォルダー\n登録フォルダーたち");
    }

    /// The display strings of the ja catalog are unified in the spelling of [`JA_TERMS`].
    #[test]
    fn ja_catalog_uses_consistent_terminology() {
        let texts = message_texts("ja");
        assert!(
            !texts.is_empty(),
            "could not read a single message from the ja catalog"
        );

        let mut violations = Vec::new();
        for (canonical, prefix) in JA_TERMS {
            let mut occurrences = 0usize;
            for (key, text) in &texts {
                let (found, wrong) = term_usage(text, canonical, prefix);
                occurrences += found;
                for _ in 0..wrong {
                    violations.push(format!("  {key} = {text}"));
                }
            }
            // If the term disappears from the catalog, it turns green with 0 violations. The
            // vacuity is rejected here.
            assert!(
                occurrences > 0,
                "`{prefix}` is not in the ja catalog even once. If you changed the term, update JA_TERMS too"
            );
        }
        assert!(
            violations.is_empty(),
            "the terms of the ja catalog are inconsistent. Align them to the spelling of JA_TERMS:\n{}",
            violations.join("\n")
        );
    }

    /// The messages of the `zh-CN` catalog that read the same as English on purpose: service,
    /// protocol and product names, configuration keys, and the `URL:` label (policy §4.1).
    const ZH_CN_SAME_AS_ENGLISH: &[&str] = &[
        "address-scheme-davs",
        "address-scheme-mega",
        "address-scheme-seafile",
        "cloud-connection-edit-label-url",
        "cloud-connections-service-box",
        "cloud-connections-service-dropbox",
        "cloud-connections-service-google-drive",
        "cloud-connections-service-onedrive",
        "cloud-connections-service-sharepoint",
        "connections-new-ftp",
        "connections-new-mega",
        "connections-new-seafile",
        "connections-new-sftp",
        "connections-new-webdav",
        "dialog-settings-category-box",
        "dialog-settings-category-google-drive",
        "file-size-dir",
        "ipc-forward-failed-title",
        "settings-box-client-id-label",
        "settings-box-client-secret-label",
        "settings-google-drive-client-id-label",
        "settings-google-drive-client-secret-label",
        "split-size-note-cd",
        "tree-box",
        "tree-dropbox",
        "tree-google-drive",
        "tree-onedrive",
        "tree-onedrive-business",
        "tree-onedrive-personal",
        "tree-pcloud",
        "tree-section-wsl",
        "tree-sharepoint",
        "zone-internet",
    ];

    /// The messages of the `ko` catalog that read the same as English on purpose: service,
    /// protocol and product names, configuration keys, and the `URL:` label (policy §4.1).
    const KO_SAME_AS_ENGLISH: &[&str] = &[
        "address-scheme-davs",
        "address-scheme-mega",
        "address-scheme-seafile",
        "cloud-connection-edit-label-url",
        "cloud-connections-service-box",
        "cloud-connections-service-dropbox",
        "cloud-connections-service-google-drive",
        "cloud-connections-service-onedrive",
        "cloud-connections-service-sharepoint",
        "connections-new-ftp",
        "connections-new-mega",
        "connections-new-seafile",
        "connections-new-sftp",
        "connections-new-webdav",
        "dialog-settings-category-box",
        "dialog-settings-category-google-drive",
        "file-size-dir",
        "ipc-forward-failed-title",
        "settings-box-client-id-label",
        "settings-box-client-secret-label",
        "settings-google-drive-client-id-label",
        "settings-google-drive-client-secret-label",
        "split-size-note-cd",
        "status-box-connected",
        "status-dropbox-connected",
        "status-gd-connected",
        "status-m365-connected",
        "status-odp-connected",
        "status-pcloud-connected",
        "tree-box",
        "tree-dropbox",
        "tree-google-drive",
        "tree-onedrive",
        "tree-onedrive-business",
        "tree-onedrive-personal",
        "tree-pcloud",
        "tree-section-wsl",
        "tree-sharepoint",
    ];

    /// The messages of the `ko` catalog that show a Japanese sample on purpose.
    const KO_JAPANESE_SAMPLE: &[&str] = &["settings-migemo-description"];

    /// Asserts that no value of the `locale` catalog is a whole copy of the English one, apart
    /// from `same_as_english`. A value translated only in part is not detected.
    ///
    /// The key-parity tests are satisfied by a copy of the English value, and a new message added
    /// that way (policy §3.4) would reach the screen in English with every test green.
    fn assert_translated(locale: &str, same_as_english: &[&str]) {
        let reference = message_texts(REFERENCE_LOCALE);
        let texts = message_texts(locale);
        // Guard against vacuity: a catalog that could not be read has nothing to compare.
        assert!(
            texts.len() >= 2000,
            "only {} messages in {locale}",
            texts.len()
        );
        let has_a_word = |text: &str| {
            let mut letters = 0;
            text.chars().any(|c| {
                letters = if c.is_ascii_alphabetic() {
                    letters + 1
                } else {
                    0
                };
                letters >= 2
            })
        };

        let copied: BTreeSet<&str> = texts
            .iter()
            .filter(|(key, text)| reference.get(*key) == Some(*text) && has_a_word(text))
            .map(|(key, _)| key.as_str())
            .collect();
        let allowed: BTreeSet<&str> = same_as_english.iter().copied().collect();
        assert_eq!(
            copied.difference(&allowed).collect::<Vec<_>>(),
            Vec::<&&str>::new(),
            "these {locale} messages are still English"
        );
        assert_eq!(
            allowed.difference(&copied).collect::<Vec<_>>(),
            Vec::<&&str>::new(),
            "these entries of the {locale} same-as-English list have been translated: remove them"
        );
    }

    /// No value of the `zh-CN` catalog is a whole copy of the English one, and none picked up
    /// Japanese (#2958). Kana is the mark of a value taken from the `ja` catalog, which policy
    /// §3.1 forbids.
    #[test]
    fn zh_cn_catalog_copies_no_english_value_and_has_no_kana() {
        assert_translated("zh-CN", ZH_CN_SAME_AS_ENGLISH);
        assert_no_kana("zh-CN");
    }

    /// The samples of a date format are translated outside English (#2985).
    ///
    /// In the English letters `M` is both the month and the minute, and the message about an
    /// unreadable shift sends the reader to this very sample. A catalog with the sample left in
    /// English passes every parity check. German, Spanish, Portuguese and French are exempt from the
    /// time samples only: `H:M:S` and `HHMM` are their own letters too (`Stunde`, `Minute`,
    /// `Sekunde`; `hora`, `minuto`, `segundo`; `heure`, `minute`, `seconde`; #3018, #3019, #3020).
    #[test]
    fn date_samples_are_translated_outside_english() {
        const DATE_SAMPLES: [&str; 2] = ["Y:M:D", "Y-M-D"];
        const TIME_SAMPLES: [&str; 2] = ["H:M:S", "HHMM"];

        // Guard against vacuity: if English rewords the samples, these lists have to follow.
        let english = message_texts(REFERENCE_LOCALE);
        for sample in DATE_SAMPLES.iter().chain(&TIME_SAMPLES) {
            assert!(
                english.values().any(|text| text.contains(sample)),
                "{sample} is no longer an English sample"
            );
        }

        for locale in comparison_locales() {
            let time_samples: &[&str] = if matches!(locale.as_str(), "de" | "es" | "pt-BR" | "fr") {
                &[]
            } else {
                &TIME_SAMPLES
            };
            let left: Vec<String> = message_texts(&locale)
                .into_iter()
                .filter(|(_, text)| {
                    DATE_SAMPLES
                        .iter()
                        .chain(time_samples)
                        .any(|sample| text.contains(sample))
                })
                .map(|(key, _)| key)
                .collect();
            assert!(
                left.is_empty(),
                "English date samples in {locale}: {left:?}"
            );
        }
    }

    /// Asserts that no value of the `locale` catalog holds kana, the mark of a value taken from the
    /// `ja` catalog.
    fn assert_no_kana(locale: &str) {
        let is_kana = |c: char| matches!(c as u32, 0x3040..=0x30FF | 0xFF66..=0xFF9F);
        let with_kana: Vec<String> = message_texts(locale)
            .into_iter()
            .filter(|(_, text)| text.chars().any(is_kana))
            .map(|(key, _)| key)
            .collect();
        assert!(with_kana.is_empty(), "kana in {locale}: {with_kana:?}");
    }

    /// The messages of the `de` catalog that read the same as English on purpose: names, and words
    /// German shares with English (`Name`, `Status`, `Filter`, ...).
    const DE_SAME_AS_ENGLISH: &[&str] = &[
        "about-repository",
        "about-version",
        "address-scheme-davs",
        "address-scheme-mega",
        "address-scheme-seafile",
        "batch-rename-col-status",
        "batch-rename-name-label",
        "batch-rename-seq-start",
        "batch-rename-token-album",
        "bulk-create-col-name",
        "bulk-create-col-status",
        "bulk-create-start-label",
        "bulk-create-suffix-label",
        "checksum-create-format-label",
        "checksum-verify-status-match",
        "cloud-connection-edit-label-url",
        "cloud-connections-col-label",
        "cloud-connections-service-box",
        "cloud-connections-service-dropbox",
        "cloud-connections-service-google-drive",
        "cloud-connections-service-onedrive",
        "cloud-connections-service-sharepoint",
        "common-ok",
        "connections-col-status",
        "connections-new-ftp",
        "connections-new-mega",
        "connections-new-seafile",
        "connections-new-sftp",
        "connections-new-webdav",
        "dialog-property-system",
        "dialog-settings-category-box",
        "dialog-settings-category-editor",
        "dialog-settings-category-filter",
        "dialog-settings-category-google-drive",
        "dialog-settings-category-layout",
        "dialog-settings-category-movement",
        "dialog-settings-category-navigation",
        "dialog-settings-category-search",
        "dialog-tags-label-name",
        "duplicate-col-name",
        "export-list-col-name",
        "export-list-format-label",
        "file-size-dir",
        "file-type-group-audio",
        "file-type-group-video",
        "ftp-connect-dialog-host",
        "ftp-connect-dialog-port",
        "info-link-junction",
        "info-row-tags",
        "info-tab-details",
        "ipc-forward-failed-title",
        "job-list-col-status",
        "label-col-album",
        "label-col-name",
        "label-col-status",
        "label-col-tags",
        "label-col-zone",
        "menu-filter-submenu",
        "menu-layout-submenu",
        "menu-tags-submenu",
        "notification-kind-info",
        "op-compress-format-label",
        "op-compress-level-normal",
        "op-transfer-as-name-label",
        "operation-log-origin-forward",
        "preview-attr-system",
        "s3-connect-dialog-port",
        "s3-connect-dialog-region",
        "seafile-connect-dialog-port",
        "seafile-connect-dialog-server",
        "settings-bookmarks-alias",
        "settings-bookmarks-alias-title",
        "settings-box-client-id-label",
        "settings-box-client-secret-label",
        "settings-config-list-filter",
        "settings-editor-command-label",
        "settings-google-drive-client-id-label",
        "settings-google-drive-client-secret-label",
        "settings-keybindings-filter",
        "settings-mark-presets-name-label",
        "settings-saved-filters-name-label",
        "settings-theme-system",
        "sftp-connect-dialog-host",
        "sftp-connect-dialog-passphrase",
        "sftp-connect-dialog-port",
        "sharepoint-site-name-label",
        "shortcut-category-navigation",
        "similar-sort-col-name",
        "smb-connect-dialog-server",
        "smb-connections-dialog-col-server",
        "smb-connections-dialog-col-status",
        "split-size-note-cd",
        "status-box-connected",
        "status-dropbox-connected",
        "status-gd-connected",
        "status-m365-connected",
        "status-odp-connected",
        "status-pcloud-connected",
        "tag-color-orange",
        "tag-view-name",
        "text-convert-col-status",
        "transfer-report-col-name",
        "tree-box",
        "tree-dropbox",
        "tree-google-drive",
        "tree-onedrive",
        "tree-onedrive-business",
        "tree-onedrive-personal",
        "tree-pcloud",
        "tree-section-tags",
        "tree-section-wsl",
        "tree-sharepoint",
        "undo-history-col-status",
        "virtual-trash-col-name",
        "virtual-trash-col-status",
        "webdav-connect-dialog-host",
        "webdav-connect-dialog-port",
        "zone-internet",
    ];

    /// No value of the `de` catalog is a whole copy of the English one, and none picked up
    /// Japanese (#2960). The same check as `zh_cn_catalog_copies_no_english_value_and_has_no_kana`.
    #[test]
    fn de_catalog_copies_no_english_value_and_has_no_kana() {
        assert_translated("de", DE_SAME_AS_ENGLISH);
        assert_no_kana("de");
    }

    /// A count is resolved with the plural rules of English: one takes `[one]`, the others —
    /// zero included — `*[other]` (#3056). It fails if the selector is dropped from the message;
    /// `tests/i18n_english_plural_test.rs` fails on a counted message that never had one.
    #[test]
    fn english_counts_select_the_singular_for_one() {
        let loader = build_loader_from(&Localizations, &tags(&["en"]));
        assert_eq!(language_code(&loader).as_deref(), Some("en"));
        let resolve = |count: i64| {
            let args: std::collections::HashMap<&str, i64> = [("count", count)].into();
            loader.get_args("status-items", args)
        };
        assert_eq!(resolve(1), "1 item");
        assert_eq!(resolve(2), "2 items");
        assert_eq!(resolve(0), "0 items");
    }

    /// A count is resolved with the plural rules of German: one takes `[one]`, the others
    /// `*[other]`. It fails if the selector is dropped from the message, or if the plural rules do
    /// not run for `de`. The count is a number, as policy §4.3 requires: a string selector is
    /// compared literally and never matches `[one]`.
    #[test]
    fn german_counts_select_the_singular_for_one() {
        let loader = build_loader_from(&Localizations, &tags(&["de"]));
        assert_eq!(language_code(&loader).as_deref(), Some("de"));
        let resolve = |count: i64| {
            let args: std::collections::HashMap<&str, i64> = [("count", count)].into();
            loader.get_args("toast-unblock-done", args)
        };
        assert_eq!(resolve(1), "1 Element entsperrt");
        assert_eq!(resolve(2), "2 Elemente entsperrt");
    }

    /// The messages of the `es` catalog that read the same as English on purpose: names, and words
    /// Spanish spells like English (`General`, `Error`, `Color`, ...).
    const ES_SAME_AS_ENGLISH: &[&str] = &[
        "address-scheme-davs",
        "address-scheme-mega",
        "address-scheme-seafile",
        "batch-rename-insert-metadata",
        "batch-rename-insert-metadata-name",
        "cloud-connection-edit-label-url",
        "cloud-connections-service-box",
        "cloud-connections-service-dropbox",
        "cloud-connections-service-google-drive",
        "cloud-connections-service-onedrive",
        "cloud-connections-service-sharepoint",
        "connections-new-ftp",
        "connections-new-mega",
        "connections-new-seafile",
        "connections-new-sftp",
        "connections-new-webdav",
        "dialog-settings-category-box",
        "dialog-settings-category-editor",
        "dialog-settings-category-general",
        "dialog-settings-category-google-drive",
        "dialog-settings-category-navigation",
        "dialog-tags-label-color",
        "error-title-default",
        "error-title-with-op",
        "file-size-dir",
        "file-type-group-audio",
        "ftp-connect-dialog-host",
        "group-size-empty",
        "ipc-forward-failed-title",
        "notification-kind-error",
        "op-compress-level-normal",
        "operation-log-origin-forward",
        "settings-bookmarks-alias",
        "settings-bookmarks-alias-title",
        "settings-box-client-id-label",
        "settings-box-client-secret-label",
        "settings-editor-command-label",
        "settings-google-drive-client-id-label",
        "settings-google-drive-client-secret-label",
        "sftp-connect-dialog-host",
        "split-size-note-cd",
        "status-box-connected",
        "status-dropbox-connected",
        "status-gd-connected",
        "status-m365-connected",
        "status-odp-connected",
        "status-pcloud-connected",
        "tree-box",
        "tree-dropbox",
        "tree-google-drive",
        "tree-onedrive",
        "tree-onedrive-business",
        "tree-onedrive-personal",
        "tree-pcloud",
        "tree-section-wsl",
        "tree-sharepoint",
        "webdav-connect-dialog-host",
        "zone-internet",
    ];

    /// No value of the `es` catalog is a whole copy of the English one, and none picked up
    /// Japanese (#3018).
    #[test]
    fn es_catalog_copies_no_english_value_and_has_no_kana() {
        assert_translated("es", ES_SAME_AS_ENGLISH);
        assert_no_kana("es");
    }

    /// A count is resolved with the plural rules of Spanish: one takes `[one]`, the others
    /// `*[other]`. The count is a number (policy §4.3).
    #[test]
    fn spanish_counts_select_the_singular_for_one() {
        let loader = build_loader_from(&Localizations, &tags(&["es"]));
        assert_eq!(language_code(&loader).as_deref(), Some("es"));
        let resolve = |count: i64| {
            let args: std::collections::HashMap<&str, i64> = [("count", count)].into();
            loader.get_args("status-items", args)
        };
        assert_eq!(resolve(1), "1 elemento");
        assert_eq!(resolve(2), "2 elementos");
    }

    /// The messages of the `pt-BR` catalog that read the same as English on purpose.
    const PT_BR_SAME_AS_ENGLISH: &[&str] = &[
        "acc-name-menu",
        "address-scheme-davs",
        "address-scheme-mega",
        "address-scheme-seafile",
        "batch-rename-col-status",
        "batch-rename-insert-metadata",
        "batch-rename-insert-metadata-name",
        "bulk-create-col-status",
        "checksum-verify-status-match",
        "cloud-connection-edit-label-url",
        "cloud-connections-service-box",
        "cloud-connections-service-dropbox",
        "cloud-connections-service-google-drive",
        "cloud-connections-service-onedrive",
        "cloud-connections-service-sharepoint",
        "common-ok",
        "connections-col-status",
        "connections-new-ftp",
        "connections-new-mega",
        "connections-new-seafile",
        "connections-new-sftp",
        "connections-new-webdav",
        "dialog-settings-category-box",
        "dialog-settings-category-editor",
        "dialog-settings-category-google-drive",
        "dialog-settings-category-layout",
        "dialog-settings-category-navigation",
        "dialog-settings-category-settings-transfer",
        "file-size-dir",
        "file-verify-col-item",
        "ftp-connect-dialog-host",
        "group-size-empty",
        "ipc-forward-failed-title",
        "job-list-col-status",
        "label-col-status",
        "label-datetime-picker",
        "menu-layout-submenu",
        "op-compress-level-normal",
        "operation-log-origin-forward",
        "settings-bookmarks-alias",
        "settings-bookmarks-alias-title",
        "settings-box-client-id-label",
        "settings-box-client-secret-label",
        "settings-editor-command-label",
        "settings-google-drive-client-id-label",
        "settings-google-drive-client-secret-label",
        "sftp-connect-dialog-host",
        "smb-connections-dialog-col-status",
        "split-size-note-cd",
        "status-box-connected",
        "status-dropbox-connected",
        "status-gd-connected",
        "status-m365-connected",
        "status-pcloud-connected",
        "text-convert-col-status",
        "tree-box",
        "tree-dropbox",
        "tree-google-drive",
        "tree-onedrive",
        "tree-pcloud",
        "tree-section-wsl",
        "tree-sharepoint",
        "undo-history-col-status",
        "virtual-trash-col-status",
        "webdav-connect-dialog-host",
        "zone-internet",
    ];

    /// No value of the `pt-BR` catalog is a whole copy of the English one, and none picked up
    /// Japanese (#3019).
    #[test]
    fn pt_br_catalog_copies_no_english_value_and_has_no_kana() {
        assert_translated("pt-BR", PT_BR_SAME_AS_ENGLISH);
        assert_no_kana("pt-BR");
    }

    /// A count is resolved with the plural rules of Portuguese: one takes `[one]`, the others
    /// `*[other]`. The count is a number (policy §4.3).
    #[test]
    fn portuguese_counts_select_the_singular_for_one() {
        let loader = build_loader_from(&Localizations, &tags(&["pt-BR"]));
        assert_eq!(language_code(&loader).as_deref(), Some("pt-BR"));
        let resolve = |count: i64| {
            let args: std::collections::HashMap<&str, i64> = [("count", count)].into();
            loader.get_args("status-items", args)
        };
        assert_eq!(resolve(1), "1 item");
        assert_eq!(resolve(2), "2 itens");
        // CLDR `pt` puts 0 in `one` (as it does for French), so 0 takes the singular. The `[one]`
        // variant must therefore not write the digit 1: it reads "0 item", never "1 item".
        assert_eq!(resolve(0), "0 item");
    }

    /// The messages of the `fr` catalog that read the same as English on purpose.
    const FR_SAME_AS_ENGLISH: &[&str] = &[
        "about-version",
        "acc-name-menu",
        "address-scheme-davs",
        "address-scheme-mega",
        "address-scheme-seafile",
        "batch-rename-insert-metadata",
        "batch-rename-insert-metadata-name",
        "batch-rename-token-album",
        "batch-rename-token-ext",
        "batch-rename-token-pages",
        "checksum-verify-status-match",
        "cloud-connections-col-service",
        "cloud-connections-service-box",
        "cloud-connections-service-dropbox",
        "cloud-connections-service-google-drive",
        "cloud-connections-service-onedrive",
        "cloud-connections-service-sharepoint",
        "common-ok",
        "confirmation-overwrite-source",
        "confirmation-title",
        "connections-new-ftp",
        "connections-new-mega",
        "connections-new-seafile",
        "connections-new-sftp",
        "connections-new-webdav",
        "dialog-property-archive",
        "dialog-settings-category-box",
        "dialog-settings-category-cloud-general",
        "dialog-settings-category-confirm-automation",
        "dialog-settings-category-google-drive",
        "dialog-settings-category-movement",
        "dialog-settings-category-search",
        "export-list-col-extension",
        "file-size-dir",
        "file-type-group-archive",
        "file-type-group-audio",
        "file-type-group-document",
        "file-type-group-image",
        "file-type-summary-col-kind",
        "group-pages-few",
        "group-pages-many",
        "group-pages-one",
        "ipc-forward-failed-title",
        "label-col-album",
        "label-col-dimensions",
        "label-col-pages",
        "label-col-type",
        "label-col-zone",
        "label-datetime-picker",
        "menu-archive-submenu",
        "notification-history-col-message",
        "op-compress-format-label",
        "op-compress-level-normal",
        "op-duplicate-count-label",
        "op-link-mode-label",
        "operation-log-origin-forward",
        "preview-details-type",
        "settings-bookmarks-alias-title",
        "settings-box-client-id-label",
        "settings-box-client-secret-label",
        "settings-google-drive-client-id-label",
        "settings-google-drive-client-secret-label",
        "settings-google-drive-export-document-label",
        "settings-saved-filters-query-label",
        "shortcut-category-navigation",
        "shortcut-help-column-action",
        "similar-sort-col-dest",
        "split-size-note-cd",
        "sync-preview-col-action",
        "tag-color-orange",
        "tree-box",
        "tree-dropbox",
        "tree-google-drive",
        "tree-onedrive",
        "tree-pcloud",
        "tree-section-wsl",
        "tree-sharepoint",
        "zone-internet",
    ];

    /// No value of the `fr` catalog is a whole copy of the English one, and none picked up
    /// Japanese (#3020).
    #[test]
    fn fr_catalog_copies_no_english_value_and_has_no_kana() {
        assert_translated("fr", FR_SAME_AS_ENGLISH);
        assert_no_kana("fr");
    }

    /// A count is resolved with the plural rules of French: one takes `[one]`, the others
    /// `*[other]`. The count is a number (policy §4.3).
    #[test]
    fn french_counts_select_the_singular_for_one() {
        let loader = build_loader_from(&Localizations, &tags(&["fr"]));
        assert_eq!(language_code(&loader).as_deref(), Some("fr"));
        let resolve = |count: i64| {
            let args: std::collections::HashMap<&str, i64> = [("count", count)].into();
            loader.get_args("status-items", args)
        };
        assert_eq!(resolve(1), "1 élément");
        assert_eq!(resolve(2), "2 éléments");
        // CLDR `fr` puts 0 in `one` (as it does for Portuguese), so 0 takes the singular. The
        // `[one]` variant must therefore not write the digit 1: it reads "0 élément".
        assert_eq!(resolve(0), "0 élément");
    }

    /// The `fr` catalog writes a no-break space (U+00A0) before `:` `;` `?` `!` and inside
    /// `« »` (#3020).
    ///
    /// Not U+202F, the narrow no-break space of French typography: Meiryo UI, Yu Gothic UI and
    /// MS UI Gothic have no glyph for it (measured), so it would draw as a box. Not a plain
    /// space either: it lets the mark wrap alone onto the next line. A missing space is caught
    /// too, where the mark is punctuation and not a sample: `: ; ? !` glued to a word and followed
    /// by a space or the end. `H:M:S` and `C:\` are not followed by a space, and a search-syntax
    /// token (`content:`, `in:`) is written as the English value writes it, so it is left alone.
    #[test]
    fn french_punctuation_uses_a_no_break_space() {
        let is_word = |c: char| c.is_alphanumeric() || matches!(c, ')' | '}');
        let english = message_texts(REFERENCE_LOCALE);
        let offenders: Vec<String> = message_texts("fr")
            .into_iter()
            .filter(|(key, text)| {
                let chars: Vec<char> = text.chars().collect();
                let english = english.get(key).map(String::as_str).unwrap_or_default();
                let glued = (1..chars.len()).any(|i| {
                    if !is_word(chars[i - 1])
                        || !matches!(chars[i], ':' | ';' | '?' | '!')
                        || !chars.get(i + 1).is_none_or(|next| next.is_whitespace())
                    {
                        return false;
                    }
                    // The word in front of a colon, with the colon: a token copied from English.
                    let start = chars[..i]
                        .iter()
                        .rposition(|c| !c.is_alphanumeric())
                        .map_or(0, |at| at + 1);
                    let token: String = chars[start..=i].iter().collect();
                    // Only a lowercase ASCII word is a token: `Source:` copied from English is
                    // still a missing space.
                    let is_token = token.len() >= 2
                        && token[..token.len() - 1]
                            .chars()
                            .all(|c| c.is_ascii_lowercase())
                        && english.contains(&token);
                    chars[i] != ':' || !is_token
                });
                chars.contains(&'\u{202F}')
                    || glued
                    || chars.windows(2).any(|w| {
                        (w[0] == ' ' && matches!(w[1], ':' | ';' | '?' | '!' | '»'))
                            || (w[0] == '«' && w[1] == ' ')
                    })
            })
            .map(|(key, _)| key)
            .collect();
        assert!(
            offenders.is_empty(),
            "a plain space, no space or U+202F at French punctuation: {offenders:?}"
        );
    }

    /// No value of the `ko` catalog is a whole copy of the English one, and none holds Han or
    /// kana (#2959). Han or kana in this catalog is the mark of a value taken from the `ja` or
    /// `zh-CN` catalog, which policy §3.1 forbids. The messages in `KO_JAPANESE_SAMPLE` are the
    /// exception, and each of them must still hold Han so that the exception cannot outlive the
    /// need.
    #[test]
    fn ko_catalog_copies_no_english_value_and_has_no_han_or_kana() {
        assert_translated("ko", KO_SAME_AS_ENGLISH);
        let is_han_or_kana = |c: char| {
            matches!(
                c as u32,
                0x3040..=0x30FF | 0xFF66..=0xFF9F | 0x3400..=0x9FFF | 0xF900..=0xFAFF
            )
        };
        let is_han = |c: char| matches!(c as u32, 0x3400..=0x9FFF | 0xF900..=0xFAFF);
        let texts = message_texts("ko");
        let found: Vec<&String> = texts
            .iter()
            .filter(|(key, text)| {
                !KO_JAPANESE_SAMPLE.contains(&key.as_str()) && text.chars().any(is_han_or_kana)
            })
            .map(|(key, _)| key)
            .collect();
        assert!(found.is_empty(), "Han or kana in ko: {found:?}");
        for key in KO_JAPANESE_SAMPLE {
            assert!(
                texts.get(*key).is_some_and(|t| t.chars().any(is_han)),
                "{key} no longer holds Han: remove it from KO_JAPANESE_SAMPLE"
            );
        }
    }

    /// The `menu-*` entries for which having no access key is correct.
    ///
    /// **Only items that cannot be selected** are listed. `menu-tags-empty` is the placeholder
    /// for "no tags" (`タグがありません` in ja), which lines up as a disabled item
    /// (`add_disabled_item`) and so is never selected by keystroke. Adding an executable item
    /// here would make it possible to silently remove that item's access key.
    const MENU_KEYS_WITHOUT_ACCESS_KEY: &[&str] = &["menu-tags-empty"];

    /// [`menu_access_key::of`] reads **only the trailing notation** (#1666).
    ///
    /// If this reader loosens, the 3 menu checks below and the duplicate check of
    /// `components::menu` loosen by the same amount (even if a string of the loosened form is
    /// added, it passes with 0 violations). Each form is pinned here.
    #[test]
    fn access_keys_are_read_only_from_the_end_of_the_label() {
        use super::menu_access_key::of;
        assert_eq!(of("ネットワーク(&N)"), Some('N'));
        assert_eq!(of("Network(&N)"), Some('N'));
        // The ellipsis is outside the notation. Both `...` and `…` are in the catalog.
        assert_eq!(of("ファイルの分割(&S)..."), Some('S'));
        assert_eq!(of("書庫の文字コードを指定(&Z)…"), Some('Z'));
        // Digits are also assigned (`menu-s3-connect` and others).
        assert_eq!(of("Group by Name(&1)"), Some('1'));
        // The inline form is read as "no notation". This is the form that was missing from the
        // screen in #1666.
        assert_eq!(of("&Network"), None);
        assert_eq!(of("Open in File E&xplorer"), None);
        // A string where the parentheses are part of the word. Measuring by whether it contains
        // `(&` would let it through (it really existed when the issue was filed).
        assert_eq!(of("OneDrive (&Personal) Login"), None);
        // Even with a trailing notation, one in which another `&` remains is not let through.
        assert_eq!(of("Ta&gs(&G)"), None);
        assert_eq!(of("アクセスキー無し"), None);
        assert_eq!(of("末尾が閉じていない(&N"), None);
        assert_eq!(of(""), None);
    }

    /// The `menu-*` entries of every locale carry the trailing `(&X)` access key notation
    /// (#1666).
    ///
    /// The reason is that the format **changes how it looks on screen**. In `(&N)` the `&`
    /// disappears and `(N)` remains as characters, so it is always visible, but an inline `&`
    /// relies on an underline, and the menu bar shows none until Alt is pressed, while the
    /// self-drawn popup (`LABEL_TEXT_FLAGS` is fixed to `DT_HIDEPREFIX`) shows an underline
    /// **never**. When the issue was filed, 24 entries of en were in the inline form, and in the
    /// English popup there was no clue to the access key on screen at all.
    #[test]
    fn menu_labels_carry_a_trailing_access_key() {
        let labels_by_locale = super::menu_access_key::labels_by_locale();
        assert!(
            labels_by_locale.len() >= 2,
            "not enough locales to match against: {:?}",
            labels_by_locale.keys().collect::<Vec<_>>()
        );

        let mut violations = Vec::new();
        for (locale, labels) in &labels_by_locale {
            // Guard against vacuity. If the key naming changes, fix this lower bound too.
            assert!(
                labels.len() >= 90,
                "the {locale} catalog has only {} `menu-*` entries",
                labels.len()
            );
            for (key, label) in labels {
                if MENU_KEYS_WITHOUT_ACCESS_KEY.contains(&key.as_str()) {
                    assert!(
                        !label.contains('&'),
                        "  {locale}/{key} = {label} (it is on the allowlist but has an access key)"
                    );
                    continue;
                }
                if super::menu_access_key::of(label).is_none() {
                    violations.push(format!("  {locale}/{key} = {label}"));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "menu strings must take the trailing `(&X)` form (an inline `&` does not show on screen):\n{}",
            violations.join("\n")
        );
    }

    /// The access key of the same key agrees across locales (#1666).
    ///
    /// If the assignments are split, merely switching the language changes the keystroke for the
    /// same operation. When the issue was filed, `menu-cloud-manage` had `(&M)` only in ja and
    /// none in en, and for the 5 logout entries ja used the initial of the service while en used
    /// the `G` of `Lo&gout`, so **both presence and character** disagreed.
    #[test]
    fn menu_access_keys_agree_across_locales() {
        let labels_by_locale = super::menu_access_key::labels_by_locale();
        let reference = labels_by_locale
            .get(REFERENCE_LOCALE)
            .unwrap_or_else(|| panic!("no `menu-*` for the reference locale {REFERENCE_LOCALE}"));

        let mut violations = Vec::new();
        for (locale, labels) in &labels_by_locale {
            if locale == REFERENCE_LOCALE {
                continue;
            }
            for (key, label) in labels {
                // A mismatch of the key sets themselves is covered by
                // `all_locales_have_identical_message_keys`.
                let Some(reference_label) = reference.get(key) else {
                    continue;
                };
                if super::menu_access_key::of(reference_label) != super::menu_access_key::of(label)
                {
                    violations.push(format!(
                        "  {key}: {REFERENCE_LOCALE} = {reference_label} / {locale} = {label}"
                    ));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "the access keys disagree across locales:\n{}",
            violations.join("\n")
        );
    }

    /// The labels outside menus keep the English access key in every locale, at the end as `(&X)`
    /// (#2600, policy §3.2). English itself may write it inline (`&Overwrite`).
    ///
    /// `menu-*` is left to the tests above, which also read what a menu needs beyond this.
    ///
    /// Every other message is read, not only those that reach a control, because the catalog does
    /// not say which do. So a bare `&` fails even in text that no control prefixes, such as the
    /// browser page: there, reword it instead of writing `&&`, which would show both characters.
    #[test]
    fn labels_keep_their_access_key_across_locales() {
        use super::menu_access_key::{has_bare_ampersand, inline, of};
        let is_label = |key: &str| !key.starts_with("menu-");
        let reference = message_texts(REFERENCE_LOCALE);
        let translations: Vec<(String, BTreeMap<String, String>)> = comparison_locales()
            .into_iter()
            .map(|locale| {
                let texts = message_texts(&locale);
                (locale, texts)
            })
            .collect();
        let mut labels_with_a_key = 0usize;
        let mut violations = Vec::new();
        for (key, label) in reference.iter().filter(|(key, _)| is_label(key)) {
            if has_bare_ampersand(label) {
                violations.push(format!("  {key}: bare `&` in {REFERENCE_LOCALE}: {label}"));
            }
            let expected = of(label).or_else(|| inline(label));
            labels_with_a_key += usize::from(expected.is_some());
            for (locale, texts) in &translations {
                // A mismatch of the key sets is covered by
                // `all_locales_have_identical_message_keys`.
                let Some(translated) = texts.get(key) else {
                    continue;
                };
                let same_key = of(translated).map(|c| c.to_ascii_uppercase())
                    == expected.map(|c| c.to_ascii_uppercase());
                // `of` reads only the trailing form, so an inline key in a label with no English
                // key would otherwise look like no key at all.
                let inline_key = of(translated).is_none() && inline(translated).is_some();
                if !same_key || inline_key || has_bare_ampersand(translated) {
                    violations.push(format!(
                        "  {key}: {REFERENCE_LOCALE} = {label} / {locale} = {translated}"
                    ));
                }
            }
        }
        // Guard against vacuity: the reader would find nothing if the notation changed.
        assert!(
            labels_with_a_key >= 30,
            "only {labels_with_a_key} labels outside menus have an access key"
        );
        assert!(
            violations.is_empty(),
            "the access keys of labels disagree across locales:\n{}",
            violations.join("\n")
        );
    }

    #[test]
    fn the_label_reader_tells_the_forms_apart() {
        use super::menu_access_key::{has_bare_ampersand, inline, of};
        assert_eq!(of("変換先(&T):"), Some('T'));
        assert_eq!(of("差し込み(&M)..."), Some('M'));
        assert_eq!(of("&Overwrite"), None);
        assert_eq!(of("A && B(&R)"), Some('R'));
        assert_eq!(of("A & B(&R)"), None);
        assert_eq!(inline("削除&D"), Some('D'));
        assert_eq!(inline("&Overwrite"), Some('O'));
        assert_eq!(inline("Rege&x"), Some('x'));
        assert_eq!(inline("Disconnect && Remove"), None);
        assert!(has_bare_ampersand("Disconnect & Remove"));
        assert!(has_bare_ampersand("trailing &"));
        assert!(!has_bare_ampersand("Disconnect && Remove"));
        assert!(!has_bare_ampersand("&Overwrite"));
    }

    /// Login and logout have the same access key (#1666).
    ///
    /// These two are **swapped into the same position of the menu** (`WM_INITMENUPOPUP` swaps
    /// them depending on the authentication state). If the characters differ, whether the same
    /// place can be reached with the same key changes with the connection state. Only the login
    /// side is placed in the menu bar layout (`MENUBAR`), so the duplicate check also looks only
    /// at the login side, **on the premise that these agree**.
    #[test]
    fn login_and_logout_share_their_access_key() {
        let labels_by_locale = super::menu_access_key::labels_by_locale();
        let mut pairs = 0usize;
        let mut violations = Vec::new();
        for (locale, labels) in &labels_by_locale {
            for (key, login) in labels {
                let Some(stem) = key.strip_suffix("-login") else {
                    continue;
                };
                let logout_key = format!("{stem}-logout");
                let Some(logout) = labels.get(&logout_key) else {
                    violations.push(format!("  {locale}/{key} has no matching {logout_key}"));
                    continue;
                };
                pairs += 1;
                if super::menu_access_key::of(login) != super::menu_access_key::of(logout) {
                    violations.push(format!("  {locale}: {login} / {logout}"));
                }
            }
        }
        // Guard against vacuity. 5 cloud families line up per locale.
        assert!(pairs >= 10, "there are only {pairs} login/logout pairs");
        assert!(
            violations.is_empty(),
            "the access keys of items swapped into the same position do not agree:\n{}",
            violations.join("\n")
        );
    }

    /// The detail strings substituted into `AppError` payloads (`error-detail-*`, #1652) are
    /// **translated** in the reference locale.
    ///
    /// `tests/error_message_i18n_test.rs` does not allow Japanese literals on the code side, but
    /// it cannot stop **copying Japanese as is into an en value** in passing while adding a key.
    /// Doing so would erase the point of moving payloads to the catalog, and the phenomenon of
    /// #1652 (Japanese appearing in the en locale) would come straight back.
    ///
    /// The target is limited to `error-detail-*` because the en catalog as a whole has
    /// **intended Japanese** (`決算資料.xlsx` in `settings-migemo-description` is the very
    /// explanation that a Japanese file name can be found by typing romaji). Widening it to the
    /// whole would need an allowlist, and the exclusions fall to the side of missed detections.
    #[test]
    fn error_detail_messages_are_translated_in_the_reference_locale() {
        let texts = message_texts(REFERENCE_LOCALE);
        let details: Vec<(&String, &String)> = texts
            .iter()
            .filter(|(key, _)| key.starts_with("error-detail-"))
            .collect();
        // Guard against vacuity. If the key naming changes, fix this lower bound too.
        assert!(
            details.len() >= 20,
            "the {REFERENCE_LOCALE} catalog has only {} `error-detail-*` entries. \
             If you changed the naming, update this check too",
            details.len()
        );
        let untranslated: Vec<String> = details
            .iter()
            .filter(|(_, text)| contains_japanese(text))
            .map(|(key, text)| format!("  {key} = {text}"))
            .collect();
        assert!(
            untranslated.is_empty(),
            "Japanese remains in `error-detail-*` of the {REFERENCE_LOCALE} catalog. \
             That erases the point of moving payloads to the catalog:\n{}",
            untranslated.join("\n")
        );
    }

    /// The product name appearing in the catalog's display strings matches [`APP_NAME`] down to
    /// the spelling (#1658).
    ///
    /// The convention is that the product name, being a proper noun, is written directly into
    /// values rather than made a variable (12 places such as `ipc-forward-failed-message` /
    /// `settings-transfer-*`). **Being able to write it means being able to write it wrongly**,
    /// and the OAuth completion page of #1658 was in fact written with a lowercase f. All values
    /// in the catalog are display strings, so here they may match [`APP_NAME`] without
    /// exception.
    ///
    /// The spelling across the whole repository is pinned separately by
    /// `tests/product_name_test.rs` (#1662). That one also accepts lowercase for executable and
    /// crate names and uppercase for environment variable names as legitimate, so **the strong
    /// convention "display strings are exactly [`APP_NAME`]" can be measured only here**.
    #[test]
    fn the_catalog_spells_the_product_name_the_same_way_everywhere() {
        let mut occurrences = 0usize;
        let mut wrong = Vec::new();
        for locale in locales() {
            for (key, text) in message_texts(&locale) {
                for (at, found) in spellings_of(&text, APP_NAME) {
                    occurrences += 1;
                    if found != APP_NAME {
                        wrong.push(format!("  {locale}: {key} = {text} (at {at}: {found})"));
                    }
                }
            }
        }
        // If the term disappears from the catalog, it turns green with 0 violations. The
        // vacuity is rejected here.
        assert!(
            occurrences > 0,
            "the product name is not in the catalog's display strings even once. The check is vacuous"
        );
        assert!(
            wrong.is_empty(),
            "the product name in the catalog does not match `{APP_NAME}`:\n{}",
            wrong.join("\n")
        );
    }

    /// [`contains_japanese`] picks up the scripts that reach the screen.
    #[test]
    fn contains_japanese_covers_the_scripts_that_reach_the_screen() {
        for text in [
            "ひらがな",
            "カタカナ",
            "漢字",
            "（）", // full-width parentheses
            "ｶﾀｶﾅ", // half-width katakana
            "、",   // ideographic comma
        ] {
            assert!(
                contains_japanese(text),
                "{text:?} was not judged to be Japanese"
            );
        }
        for text in ["Not signed in", "SMB error (Win32=53)", "", "C:\\Users\\x"] {
            assert!(
                !contains_japanese(text),
                "{text:?} was wrongly judged to be Japanese"
            );
        }
    }

    /// Catalogs held in memory, so that a language can be tested before it has a real catalog, and
    /// a catalog can lack a message although the key-parity tests forbid that in the real ones.
    struct MemoryAssets(&'static [(&'static str, &'static str)]);

    impl I18nAssets for MemoryAssets {
        fn get_files(&self, file_path: &str) -> Vec<Cow<'_, [u8]>> {
            self.0
                .iter()
                .filter(|(path, _)| *path == file_path)
                .map(|(_, source)| Cow::Borrowed(source.as_bytes()))
                .collect()
        }

        fn filenames_iter(&self) -> Box<dyn Iterator<Item = String> + '_> {
            Box::new(self.0.iter().map(|(path, _)| path.to_string()))
        }
    }

    const CHAIN_ASSETS: MemoryAssets = MemoryAssets(&[
        ("de/nextfiler.ftl", "only-de = de\n"),
        (
            "en/nextfiler.ftl",
            "only-de = en\nin-ja = en\nonly-en = en\n",
        ),
        ("ja/nextfiler.ftl", "only-de = ja\nin-ja = ja\n"),
        (
            "zh-CN/nextfiler.ftl",
            "language-self-name = 简体中文\nonly-de = zh\n",
        ),
    ]);

    fn tags(tags: &[&str]) -> Vec<LanguageIdentifier> {
        tags.iter()
            .map(|tag| {
                tag.parse()
                    .unwrap_or_else(|e| panic!("{tag} is not a tag: {e}"))
            })
            .collect()
    }

    /// The catalog `requested` reaches among `available`.
    fn reached(requested: &[&str], available: &[&str]) -> Option<String> {
        best_catalog(&tags(requested), &tags(available)).map(ToString::to_string)
    }

    /// The catalogs shipped so far.
    const SHIPPED: &[&str] = &["de", "en", "es", "fr", "ja", "ko", "pt-BR", "zh-CN"];

    /// Windows reports Simplified Chinese with or without the script, and these all read it.
    #[test]
    fn simplified_chinese_tags_reach_the_zh_cn_catalog() {
        for tag in [
            "zh-CN",
            "zh-Hans-CN",
            "zh-Hans",
            "zh",
            "zh-SG",
            "zh-Hans-SG",
        ] {
            assert_eq!(reached(&[tag], SHIPPED).as_deref(), Some("zh-CN"), "{tag}");
        }
    }

    /// A Traditional Chinese reader is not sent to the Simplified catalog, which is what
    /// `fluent_langneg` did (#2600), and reaches `zh-TW` the moment it exists.
    #[test]
    fn traditional_chinese_does_not_fall_into_simplified() {
        for tag in ["zh-TW", "zh-Hant", "zh-Hant-TW", "zh-HK", "zh-Hant-HK"] {
            assert_eq!(reached(&[tag], SHIPPED), None, "{tag}");
            assert_eq!(
                reached(&[tag], &["en", "zh-CN", "zh-TW"]).as_deref(),
                Some("zh-TW"),
                "{tag}"
            );
        }
    }

    /// Portuguese of Portugal, Angola and Mozambique read the Brazilian catalog (#3019).
    ///
    /// The spelling is shared since the 1990 agreement and only the vocabulary differs, so the
    /// Brazilian catalog reads better than English. `zh-TW` is the opposite case and stays on
    /// English, because a Simplified catalog is unreadable text to a Traditional reader. A `pt-PT`
    /// catalog would win the moment it exists.
    #[test]
    fn portuguese_of_portugal_reads_the_brazilian_catalog() {
        for tag in ["pt", "pt-BR", "pt-PT", "pt-AO", "pt-MZ"] {
            assert_eq!(reached(&[tag], SHIPPED).as_deref(), Some("pt-BR"), "{tag}");
        }
        let with_portugal = ["en", "pt-BR", "pt-PT"];
        assert_eq!(
            reached(&["pt-PT"], &with_portugal).as_deref(),
            Some("pt-PT")
        );
        assert_eq!(
            reached(&["pt-BR"], &with_portugal).as_deref(),
            Some("pt-BR")
        );
    }

    #[test]
    fn region_variants_reach_a_regionless_catalog() {
        for (tag, catalog) in [
            ("ja-JP", "ja"),
            ("en-US", "en"),
            ("en-GB", "en"),
            ("de-AT", "de"),
            ("ko-KR", "ko"),
            ("es-MX", "es"),
            ("es-ES", "es"),
            ("fr-FR", "fr"),
            ("fr-CA", "fr"),
            ("fr-BE", "fr"),
            ("fr-CH", "fr"),
        ] {
            assert_eq!(reached(&[tag], SHIPPED).as_deref(), Some(catalog), "{tag}");
        }
        assert_eq!(reached(&["it-IT"], SHIPPED), None);
    }

    #[test]
    fn the_first_request_with_a_catalog_wins() {
        assert_eq!(
            reached(&["it-IT", "ja-JP", "en-US"], SHIPPED).as_deref(),
            Some("ja")
        );
        assert_eq!(reached(&["en-US", "ja-JP"], SHIPPED).as_deref(), Some("en"));
    }

    /// A message missing from the chosen language is resolved in English, not in the next language
    /// the user happens to have listed in Windows, which is what `i18n_embed::select` did.
    #[test]
    fn a_missing_message_falls_back_to_english() {
        let loader = build_loader_from(&CHAIN_ASSETS, &tags(&["de-DE", "ja-JP"]));
        assert_eq!(language_code(&loader).as_deref(), Some("de"));
        assert_eq!(loader.get("only-de"), "de");
        assert_eq!(
            loader.get("in-ja"),
            "en",
            "resolved in a language other than the chosen one and English"
        );
        assert_eq!(loader.get("only-en"), "en");
    }

    /// With no catalog for anything requested, the application still has a language.
    #[test]
    fn a_language_without_a_catalog_is_shown_in_english() {
        let loader = build_loader_from(&CHAIN_ASSETS, &tags(&["it-IT"]));
        assert_eq!(language_code(&loader).as_deref(), Some("en"));
        assert_eq!(loader.get("only-en"), "en");
    }

    #[test]
    fn language_code_keeps_the_region() {
        let loader = build_loader_from(&CHAIN_ASSETS, &tags(&["zh-Hans-CN"]));
        assert_eq!(language_code(&loader).as_deref(), Some("zh-CN"));
    }

    /// A catalog directory is a language in the list without anything else being touched.
    #[test]
    fn available_languages_follow_the_catalogs() {
        let languages = languages_in(&CHAIN_ASSETS);
        let tags: Vec<&str> = languages.iter().map(|l| l.tag.as_str()).collect();
        assert_eq!(tags, ["de", "en", "ja", "zh-CN"]);
        assert_eq!(languages[3].name, "简体中文");
    }

    /// Every real catalog names its own language, and the line read for the language panel is what
    /// the real parser reads: a multi-line value or another spacing would come out wrong in the
    /// panel only.
    #[test]
    fn every_catalog_names_itself() {
        let languages = super::available_languages();
        let tags: BTreeSet<String> = languages.iter().map(|l| l.tag.clone()).collect();
        assert_eq!(tags, locales());
        for (locale, path) in embedded_catalogs() {
            let parsed = message_texts(&locale)
                .remove("language-self-name")
                .unwrap_or_else(|| panic!("{locale} does not name itself"));
            assert_eq!(
                self_name(&read_source(&path)).as_deref(),
                Some(parsed.as_str()),
                "{locale}"
            );
            assert!(!parsed.trim().is_empty(), "{locale}");
        }
        let names: BTreeSet<&str> = languages.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            names.len(),
            languages.len(),
            "two languages share a name: {languages:?}"
        );
        let name_of = |tag: &str| languages.iter().find(|l| l.tag == tag).map(|l| &*l.name);
        assert_eq!(name_of("en"), Some("English"));
        assert_eq!(name_of("ja"), Some("日本語"));
        assert_eq!(name_of("zh-CN"), Some("简体中文"));
        assert_eq!(name_of("ko"), Some("한국어"));
        assert_eq!(name_of("de"), Some("Deutsch"));
        assert_eq!(name_of("pt-BR"), Some("Português (Brasil)"));
        assert_eq!(name_of("fr"), Some("Français"));
    }

    /// A catalog is loaded from `<tag>/nextfiler.ftl`, with the tag in its canonical spelling. A
    /// directory named `zh-cn` would be listed, and selecting it finds no file, which panics inside
    /// `load_languages` (i18n_embed 0.16 expects a bundle per language other than the fallback too).
    #[test]
    fn catalog_directories_are_canonical_tags() {
        for locale in locales() {
            let parsed: LanguageIdentifier = locale
                .parse()
                .unwrap_or_else(|e| panic!("{locale} is not a tag: {e}"));
            assert_eq!(parsed.to_string(), locale);
        }
    }

    #[test]
    fn catalogs_parse_without_syntax_errors() {
        let files = embedded_catalogs();
        assert!(!files.is_empty(), "there is not a single embedded ftl file");
        for (_, path) in files {
            let source = read_source(&path);
            let resource = parse_source(&path, &source);
            let junk: Vec<&str> = resource
                .body
                .iter()
                .filter_map(|entry| match entry {
                    ast::Entry::Junk { content } => Some(*content),
                    _ => None,
                })
                .collect();
            assert!(
                junk.is_empty(),
                "{path}: there are unparsable fragments: {junk:?}"
            );
        }
    }

    #[test]
    fn catalogs_have_no_duplicate_message_ids() {
        for locale in locales() {
            let duplicates = catalog_for(&locale).duplicates;
            assert!(
                duplicates.is_empty(),
                "{locale}: duplicate IDs (the earlier definition remains and the later one is silently discarded): {duplicates:?}"
            );
        }
    }

    #[test]
    fn all_locales_have_identical_message_keys() {
        let reference = catalog_for(REFERENCE_LOCALE).entries;
        assert!(
            !reference.is_empty(),
            "the catalog of the reference locale {REFERENCE_LOCALE} is empty"
        );
        for locale in comparison_locales() {
            let target = catalog_for(&locale).entries;
            let missing: Vec<&String> = reference
                .keys()
                .filter(|key| !target.contains_key(*key))
                .collect();
            let extra: Vec<&String> = target
                .keys()
                .filter(|key| !reference.contains_key(*key))
                .collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "keys do not match between {locale} and {REFERENCE_LOCALE}\n  missing in {locale}: {missing:#?}\n  only in {locale}: {extra:#?}"
            );
        }
    }

    /// Messages into which the service name must be substituted (key, required variable).
    ///
    /// `auth-dialog-*` was originally wording fixed to SharePoint, and for the login of any cloud
    /// it showed "SharePoint login / Microsoft's login screen" (#1515).
    const SERVICE_DEPENDENT_MESSAGES: &[(&str, &str)] = &[
        ("auth-dialog-title", "service"),
        ("auth-dialog-description", "service"),
    ];

    /// Verifies that [`SERVICE_DEPENDENT_MESSAGES`] keep referencing their variable in all
    /// locales.
    ///
    /// [`shared_messages_have_identical_variables`] only looks at "agreement between locales",
    /// so it cannot catch a regression that reverts all locales together to fixed text.
    #[test]
    fn service_dependent_messages_reference_their_variable() {
        for locale in locales() {
            let entries = catalog_for(&locale).entries;
            for (key, variable) in SERVICE_DEPENDENT_MESSAGES {
                let variables = entries
                    .get(*key)
                    .unwrap_or_else(|| panic!("{locale}: {key} is missing"));
                assert!(
                    variables.contains(*variable),
                    "{locale}: {key} does not reference {{${variable}}} (the service name has reverted to fixed text): {variables:?}"
                );
            }
        }
    }

    #[test]
    fn shared_messages_have_identical_variables() {
        let reference = catalog_for(REFERENCE_LOCALE).entries;
        assert!(
            !reference.is_empty(),
            "the catalog of the reference locale {REFERENCE_LOCALE} is empty"
        );
        for locale in comparison_locales() {
            let target = catalog_for(&locale).entries;
            let mut mismatches = Vec::new();
            for (key, expected) in &reference {
                if let Some(actual) = target.get(key)
                    && actual != expected
                {
                    mismatches.push(format!(
                        "{key}: {REFERENCE_LOCALE}={expected:?} / {locale}={actual:?}"
                    ));
                }
            }
            assert!(
                mismatches.is_empty(),
                "the variables referenced differ between {locale} and {REFERENCE_LOCALE}\n{}",
                mismatches.join("\n")
            );
        }
    }

    #[test]
    fn the_new_file_name_is_a_valid_file_name() {
        // The value becomes the name of the file the create-file command makes, so a translation
        // that Windows rejects would make the command fail.
        for locale in locales() {
            let texts = message_texts(&locale);
            let name = texts
                .get("new-file-default-name")
                .unwrap_or_else(|| panic!("{locale}: new-file-default-name is missing"));
            assert!(!name.is_empty(), "{locale}: the name is empty");
            assert!(
                !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']),
                "{locale}: {name:?} has a character a file name cannot have"
            );
            assert!(
                !name.ends_with([' ', '.']),
                "{locale}: {name:?} ends with a space or a dot"
            );
        }
    }
}
