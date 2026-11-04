//! Pins that the detail text of an `AppError` is resolved in the **locale at display time**
//! (#1652 / PR #1655).
//!
//! # What this protects
//!
//! A language change takes effect immediately without a restart (`i18n::change_language`), and
//! jobs run on worker threads. So "the language when the error was created" and "the language when
//! it is shown on screen" can differ. If the detail text were resolved at creation, only the outer
//! message (`error-authentication` and the like) would be resolved in the new language, and
//! **the language would be mixed within one sentence**.
//!
//! Before the change (the first version of #1652) the code was written as
//! `AppError::AuthenticationError(crate::fl!("…"))`, which was exactly this shape. Now it carries
//! `ErrorDetail::Localized { key, args }` as is, and `ErrorPresenter::localize` resolves it every
//! time it is displayed.
//!
//! # Why this is a separate test file
//!
//! There is **one i18n loader for the whole process** (`i18n::LOADER`), and this test switches it
//! with `change_language`. Running in parallel with other tests in the same binary would change the
//! language they read from under them. Integration tests run as separate processes per file, so
//! giving this one file to itself isolates it (this file holds only one test on purpose).

use nextfiler::domain::error::{AppError, ErrorDetail};
use nextfiler::infrastructure::i18n;
use nextfiler::presentation::error_notification::ErrorPresenter;

/// Even when switching from en at creation to ja at display time, the outer message and the detail
/// text come out **both in ja**.
#[test]
fn the_detail_follows_the_locale_at_display_time() {
    i18n::change_language(Some("en".to_string())).expect("switching to en should succeed");
    assert_eq!(i18n::current_language_code().as_deref(), Some("en"));

    // Creation happens here (i.e. while en is active). The detail text is carried as a key and is
    // not resolved yet.
    let error = AppError::AuthenticationError(ErrorDetail::key("error-detail-not-signed-in"));
    let en = ErrorPresenter::localize(&error);
    assert_eq!(
        en, "Authentication error: Not signed in",
        "right after creation it should resolve in en"
    );

    // Between creation and display the user switches the language (the "Language" setting in the
    // settings dialog).
    i18n::change_language(Some("ja".to_string())).expect("switching to ja should succeed");
    assert_eq!(i18n::current_language_code().as_deref(), Some("ja"));

    let ja = ErrorPresenter::localize(&error);
    assert_eq!(
        ja, "認証エラー: 未認証です",
        "after the switch both the outer message and the detail text should resolve in ja"
    );

    // If it were resolved at creation, only the outer message would be ja and the detail text
    // would stay en (`認証エラー: Not signed in`). **Looking at the outer message alone shows no
    // difference**, so assert directly that the detail side changed.
    assert!(
        !ja.contains("Not signed in"),
        "the detail text is frozen in the locale at creation: {ja}"
    );
    assert_ne!(
        en, ja,
        "the output did not change although the language was switched"
    );

    // A key carried inside an `io::Error` (#2972) is resolved at display time as well, and is not
    // frozen into the text of the `io::Error`.
    let io = AppError::Io(
        ErrorDetail::key("error-detail-not-signed-in").into_io(std::io::ErrorKind::NotFound),
    );
    assert!(
        ErrorPresenter::localize(&io).contains("未認証です"),
        "the detail carried by Io should resolve in ja: {}",
        ErrorPresenter::localize(&io)
    );

    // Detail text with arguments works the same way (`{$path}` is not translated, only the outer
    // sentence switches).
    let smb = AppError::SmbConnectionError {
        message: ErrorDetail::key_with(
            "error-detail-smb-share-not-found",
            vec![("path", r"\\srv\share".to_string())],
        ),
        win32_code: Some(67),
    };
    assert_eq!(
        ErrorPresenter::localize(&smb),
        r"SMB接続エラー: 共有名が見つかりません: \\srv\share"
    );
    i18n::change_language(Some("en".to_string())).expect("switching back to en should succeed");
    assert_eq!(
        ErrorPresenter::localize(&smb),
        r"SMB connection error: The share name was not found: \\srv\share"
    );

    // Detail text from the OS or an external source (`Raw`) stays as it is in either locale. It is
    // not something to translate.
    let raw = AppError::Unknown(ErrorDetail::Raw("exit status 128".to_string()));
    assert_eq!(
        ErrorPresenter::localize(&raw),
        "Unknown error: exit status 128"
    );
    i18n::change_language(Some("ja".to_string())).expect("switching back to ja should succeed");
    assert_eq!(
        ErrorPresenter::localize(&raw),
        "不明なエラーが発生しました: exit status 128"
    );

    // When the wrapper type of a partial failure carries another error as its cause (#2363), even
    // the inner one of the nesting is resolved in the locale at display time — if the inner one
    // were frozen at creation or with the `Display` used for logs, only the outer one would switch.
    let nested = AppError::TextNotConverted {
        names: "a.txt".to_string(),
        cause: std::sync::Arc::new(AppError::AuthenticationError(ErrorDetail::key(
            "error-detail-not-signed-in",
        ))),
        mixed: false,
    };
    assert_eq!(
        ErrorPresenter::localize(&nested),
        "次のファイルを変換できませんでした: a.txt。原因: 認証エラー: 未認証です"
    );
    i18n::change_language(Some("en".to_string())).expect("switching back to en should succeed");
    assert_eq!(
        ErrorPresenter::localize(&nested),
        "These files were not converted: a.txt. Cause: Authentication error: Not signed in"
    );
}
