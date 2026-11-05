//! Pins that the cloud error wording moved to the catalogs reads in Japanese end to end (#2974).
//!
//! The catalog tests compare keys and argument names, and the ratchet looks at the source. Neither
//! looks at what `ErrorPresenter::localize` puts on the screen, which is where a nested cause would
//! show as `error-detail-…`. The errors here are built by hand: whether a call site passes the right
//! arguments is `every_error_detail_construction_passes_the_arguments_its_text_uses`.
//!
//! # Why this is a separate test file
//!
//! `change_language` switches the one i18n loader of the process, so this file holds one test and
//! runs as its own process (the same reason as `error_locale_deferral_test.rs`).

use nextfiler::domain::error::{AppError, ErrorDetail};
use nextfiler::infrastructure::i18n;
use nextfiler::presentation::error_notification::ErrorPresenter;

#[test]
fn cloud_details_read_in_japanese() {
    i18n::change_language(Some("ja".to_string())).expect("switching to ja should succeed");

    let nested = ErrorDetail::Localized {
        key: "error-detail-mega-landed-rename-failed",
        args: vec![
            ("node", ErrorDetail::Raw("abcd1234".to_string())),
            (
                "cause",
                ErrorDetail::key("error-detail-mega-no-rubbish-bin"),
            ),
        ],
    };
    // (the error, the Japanese sentence of the inner detail, what is carried as it is)
    let cases: Vec<(AppError, &str, &str)> = vec![
        (
            AppError::BoxError(ErrorDetail::with_diagnostic(
                "error-detail-server-operation-failed",
                "get_item: HTTP 500 - body-marker",
            )),
            "サーバーが失敗を返しました",
            "body-marker",
        ),
        (
            AppError::PCloudError(ErrorDetail::with_diagnostic(
                "error-detail-server-response-invalid",
                "stat: no parentfolderid",
            )),
            "サーバーの応答を解釈できませんでした",
            "no parentfolderid",
        ),
        (
            AppError::MegaError(ErrorDetail::key_with(
                "error-detail-mega-transfer-quota-wait",
                vec![("seconds", "1800".to_string()), ("detail", "g".to_string())],
            )),
            "転送量の上限を超えています",
            "1800",
        ),
        (
            AppError::OneDriveError(ErrorDetail::key_with(
                "error-detail-restore-failed",
                vec![
                    ("name", "name-marker.txt".to_string()),
                    ("detail", "server-marker".to_string()),
                ],
            )),
            "を復元できません",
            "name-marker.txt",
        ),
        (
            AppError::Io(
                ErrorDetail::key("error-detail-upload-cancelled")
                    .into_io(std::io::ErrorKind::Interrupted),
            ),
            "アップロードをキャンセルしました",
            "",
        ),
        (
            // The nested cause goes through the catalog as well, not as the text of its key.
            AppError::Io(nested.into_io(std::io::ErrorKind::Other)),
            "ごみ箱がありません",
            "abcd1234",
        ),
        (
            AppError::AuthenticationError(ErrorDetail::with_diagnostic(
                "error-detail-sign-in-failed",
                "invalid_grant: expired",
            )),
            "サインインに失敗しました",
            "invalid_grant",
        ),
    ];

    for (error, sentence, carried) in &cases {
        let text = ErrorPresenter::localize(error);
        assert!(text.contains(sentence), "{sentence} is missing: {text}");
        assert!(text.contains(carried), "{carried} is missing: {text}");
        assert!(
            !text.contains("error-detail-"),
            "a raw key reached the screen: {text}"
        );
        assert!(!text.contains('$'), "an argument was not filled in: {text}");
    }
}
