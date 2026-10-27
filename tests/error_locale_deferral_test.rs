//! `AppError` の詳細文が**表示時のロケール**で解決されることを固定する（#1652 / PR #1655）。
//!
//! # 何を守るか
//!
//! 言語変更は再起動なしで即時適用され（`i18n::change_language`）、ジョブはワーカースレッドで
//! 走る。したがって「エラーを作った時点の言語」と「画面に出す時点の言語」は食い違いうる。
//! 詳細文を生成時に解決してしまうと、外側のメッセージ（`error-authentication` 等）だけが
//! 新しい言語で解決され、**1 つの文の中で言語が混ざる**。
//!
//! 変更前（#1652 の初版）は `AppError::AuthenticationError(crate::fl!("…"))` と書いていたので
//! まさにこの形だった。いまは `ErrorDetail::Localized { key, args }` をそのまま運び、
//! `ErrorPresenter::localize` が表示のたびに解決する。
//!
//! # なぜ独立したテストファイルなのか
//!
//! i18n のローダーは**プロセス全体で 1 つ**（`i18n::LOADER`）で、ここでは
//! `change_language` でそれを切り替える。同じバイナリ内の他のテストと並行に走ると、
//! 相手が読む言語を横から変えてしまう。結合テストはファイルごとに別プロセスなので、
//! この 1 ファイルを専有させることで隔離する（このファイルのテストは 1 本だけにしてある）。

use nextfiler::domain::error::{AppError, ErrorDetail};
use nextfiler::infrastructure::i18n;
use nextfiler::presentation::error_notification::ErrorPresenter;

/// 生成時 en → 表示時 ja に切り替えても、外側と詳細文が**揃って ja** になること。
#[test]
fn the_detail_follows_the_locale_at_display_time() {
    i18n::change_language(Some("en".to_string())).expect("en へ切り替えられるはず");
    assert_eq!(i18n::current_language_code().as_deref(), Some("en"));

    // 生成はここ（＝ en の時点）。詳細文はキーのまま運ばれ、まだ解決されない。
    let error = AppError::AuthenticationError(ErrorDetail::key("error-detail-not-signed-in"));
    let en = ErrorPresenter::localize(&error);
    assert_eq!(
        en, "Authentication error: Not signed in",
        "生成直後は en で解決されるはず"
    );

    // 生成と表示の間に利用者が言語を切り替える（設定ダイアログの「言語」）。
    i18n::change_language(Some("ja".to_string())).expect("ja へ切り替えられるはず");
    assert_eq!(i18n::current_language_code().as_deref(), Some("ja"));

    let ja = ErrorPresenter::localize(&error);
    assert_eq!(
        ja, "認証エラー: 未認証です",
        "切り替え後は外側も詳細文も ja で解決されるはず"
    );

    // 生成時に解決していると、外側だけ ja・詳細文は en のまま
    // （`認証エラー: Not signed in`）になる。**外側だけを見ても差が出ない**ので、
    // 詳細文の側が変わったことを直接押さえる。
    assert!(
        !ja.contains("Not signed in"),
        "詳細文が生成時のロケールで固まっている: {ja}"
    );
    assert_ne!(en, ja, "言語を切り替えたのに出力が変わっていない");

    // 引数付きの詳細文も同じ（`{$path}` は訳さず、外側の文だけが切り替わる）。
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
    i18n::change_language(Some("en".to_string())).expect("en へ戻せるはず");
    assert_eq!(
        ErrorPresenter::localize(&smb),
        r"SMB connection error: The share name was not found: \\srv\share"
    );

    // OS／外部由来の詳細文（`Raw`）はどちらのロケールでもそのまま。訳す対象ではない。
    let raw = AppError::Unknown(ErrorDetail::Raw("exit status 128".to_string()));
    assert_eq!(
        ErrorPresenter::localize(&raw),
        "Unknown error: exit status 128"
    );
    i18n::change_language(Some("ja".to_string())).expect("ja へ戻せるはず");
    assert_eq!(
        ErrorPresenter::localize(&raw),
        "不明なエラーが発生しました: exit status 128"
    );

    // 部分失敗の包み型が原因として別のエラーを運ぶとき（#2363）。入れ子の内側まで表示時の
    // ロケールで解決される——内側を生成時やログ用の `Display` で固めると、外側だけが切り替わる。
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
    i18n::change_language(Some("en".to_string())).expect("en へ戻せるはず");
    assert_eq!(
        ErrorPresenter::localize(&nested),
        "These files were not converted: a.txt. Cause: Authentication error: Not signed in"
    );
}
