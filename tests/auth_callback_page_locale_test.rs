//! OAuth の完了ページが**その時点のロケール**で描かれることを固定する（#1658）。
//!
//! # 何を守るか
//!
//! 起票時のページは HTML に日本語が直書きされていて、en ロケールでも
//! 「認証が完了しました」と出た。`<title>` だけが `Authentication Complete` と英語で、
//! **1 枚の中でロケールが割れて**いた。
//!
//! `tests/browser_page_i18n_test.rs` はソースを静的に走査して「ブラウザーへ渡るリテラルに
//! 日本語が無いこと」を見るが、判定がリテラル 1 個に閉じるので、マークアップと文言を別の
//! リテラルへ割れば素通りする。ここは**実際に描いたページ**を見るので、組み立て方に依らない。
//!
//! # なぜ独立したテストファイルなのか
//!
//! i18n のローダーは**プロセス全体で 1 つ**（`i18n::LOADER`）で、ここでは `change_language` で
//! それを切り替える。同じバイナリ内の他のテストと並行に走ると、相手が読む言語を横から
//! 変えてしまう。結合テストはファイルごとに別プロセスなので、この 1 ファイルを専有させて
//! 隔離する（`tests/error_locale_deferral_test.rs` と同じ理由・同じ形で、テストは 1 本だけ）。

use nextfiler::infrastructure::auth::oauth_callback_page::success_response;
use nextfiler::infrastructure::i18n::{self, APP_NAME, contains_japanese};

#[test]
fn the_page_is_rendered_in_the_current_locale() {
    // --- en ---
    i18n::change_language(Some("en".to_string())).expect("en へ切り替えられるはず");
    let en = success_response();

    // 起票時の現象そのもの。en に切り替えても日本語が出ていた。
    assert!(
        !contains_japanese(&en),
        "en ロケールのページに日本語が残っている:\n{en}"
    );
    assert!(
        en.contains("Authentication complete"),
        "en の文言がカタログから引けていない:\n{en}"
    );
    assert!(en.contains("lang=\"en\""), "lang 属性が en になっていない");

    // --- ja ---
    i18n::change_language(Some("ja".to_string())).expect("ja へ切り替えられるはず");
    let ja = success_response();

    // 空回り防止。`fl!` はローダー未初期化ならキーをそのまま返すので、それだけでも
    // 「en に日本語が無い」は通ってしまう。ja が本当に訳されていることを併せて押さえる。
    assert!(
        ja.contains("認証が完了しました"),
        "ja の文言がカタログから引けていない:\n{ja}"
    );
    assert!(
        ja.contains("このタブは手動で閉じても安全です。"),
        "2 文目がカタログから引けていない:\n{ja}"
    );
    assert!(ja.contains("lang=\"ja\""), "lang 属性が ja になっていない");
    assert_ne!(en, ja, "言語を切り替えたのにページが変わっていない");

    // `<title>` と見出しは同じキーから来る。別々に訳すと、片方だけ訳し忘れたときに
    // 1 枚の中でロケールが割れる（起票の原因）。
    for (locale, page) in [("en", &en), ("ja", &ja)] {
        let title = between(page, "<title>", "</title>");
        let heading = heading(page);
        assert_eq!(
            title, heading,
            "{locale}: <title> と見出しの文言が食い違っている"
        );
        assert!(!title.is_empty(), "{locale}: <title> が空");
    }

    // アプリ名は `APP_NAME` と綴りを揃える（起票時は `Nextfiler` と書かれていた）。
    for (locale, page) in [("en", &en), ("ja", &ja)] {
        assert!(
            page.contains(APP_NAME),
            "{locale}: ページに製品名 {APP_NAME} が出ていない:\n{page}"
        );
    }
}

/// `<h2 …>` の中身。
///
/// 開きタグの `>` から数えるので、見出しのスタイルを変えてもここは赤くならない
/// （属性の写しを置くと、実装の見た目を触っただけでテストが落ちる）。
fn heading(page: &str) -> &str {
    let inner = between(page, "<h2", "</h2>");
    inner
        .split_once('>')
        .unwrap_or_else(|| panic!("<h2 の開きタグが閉じていない:\n{inner}"))
        .1
}

/// `page` の中で `open` と `close` に挟まれた最初の部分。
fn between<'a>(page: &'a str, open: &str, close: &str) -> &'a str {
    let rest = page
        .split_once(open)
        .unwrap_or_else(|| panic!("{open} が見つからない:\n{page}"))
        .1;
    rest.split_once(close)
        .unwrap_or_else(|| panic!("{close} が見つからない:\n{page}"))
        .0
}
