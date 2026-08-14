//! OAuth のコールバックで、利用者のブラウザーへ返すページ（#1658）。
//!
//! # なぜモジュールにするか
//!
//! 元は [`super::oauth_token_provider`] の `login` の中に HTML が直書きされていて、表示文字列
//! （3 文）が日本語のリテラルだった。`make_auth_service` が単一の `OAuthTokenProvider` を 5 系統
//! （SharePoint / OneDrive 個人 / Google Drive / Dropbox / Box）へ配るので、**OAuth ログインが
//! 成功するたびに必ず通る**経路で en ロケールでも日本語が出ていた。しかも `<title>` だけ英語
//! （`Authentication Complete`）で、1 枚の中でロケールが割れていた。
//!
//! ページを組み立てる責務をここへ集めると、文言はカタログ、マークアップは Rust という境界が
//! 1 ファイルの中で閉じる。コールバックが失敗したときのページ（#1659）も同じ形で足せる。
//!
//! # ロケールをどこから取るか
//!
//! **アプリの設定言語**（`fl!` ＝ `i18n::LOADER`）から取る。リクエストの `Accept-Language` は
//! 見ない——このページは利用者がアプリで「ログイン」を押した続きに出るものなので、アプリの
//! 画面と同じ言語で揃うほうが自然で、ブラウザーの言語が別でも混乱しない。`<html lang>` も
//! 同じ源から出すので、読み上げと表示がずれない。
//!
//! **ロケールの読み取りは 1 回のスナップショット**（`i18n::with_loader`）。詳細は
//! [`success_page`] に書いた。
//!
//! # カタログの値はプレーンテキスト
//!
//! マークアップは**このファイルにしか無い**。カタログ側は `<br>` すら持たず、2 文を別々の
//! キーに分けてある。値は [`escape_html`] を通してから差し込むので、翻訳に `<` や `&` が
//! 入ってもページは壊れない（「入れない規約」は機械で守れないので、壊れない側を選ぶ）。
//!
//! `<title>` と本文の見出しは**同じキー**を引く。別のキーにすると、片方だけ訳し忘れた
//! ときに 1 枚の中でロケールが割れる——起票の原因そのものなので、構造で消してある。

use crate::infrastructure::i18n;

/// 認可コードを受け取った直後にブラウザーへ返す HTTP レスポンス（ステータス行・ヘッダー・本文）。
pub fn success_response() -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{}",
        success_page()
    )
}

/// `<html lang>` に載せる既定の言語コード。
///
/// i18n 未初期化のときに出す。`i18n.toml` の `fallback_language` と同じ値だが、あちらは
/// ビルド時に `fl!` へ埋め込まれるだけで実行時には読めないので、**別々の定数としてたまたま
/// 一致している**。ここを空にすると `lang=""` という不正な属性になるため、必ず何か出す。
const FALLBACK_LANG: &str = "en";

/// 完了ページの HTML。
///
/// **ローダーの読み取りは 1 回だけ**（[`i18n::with_loader`]）。`fl!` を 3 回と
/// `current_language_code()` を別々に呼ぶと lock を 4 回取り直すことになり、その合間に
/// 利用者が設定ダイアログで言語を切り替えると**1 枚の中で文言と `lang` が食い違う**——
/// このページは OAuth のコールバックを最大 120 秒待つワーカースレッドで組み立てられるので、
/// 切り替えが挟まる余地が実際にある（PR #1669 のレビュー指摘）。消したい現象そのものなので、
/// 4 つとも同じスナップショットから出す。
fn success_page() -> String {
    i18n::with_loader(|loader| match loader {
        Some(loader) => page(
            &i18n::language_code(loader).unwrap_or_else(|| FALLBACK_LANG.to_string()),
            &i18n_embed_fl::fl!(loader, "auth-callback-success-title"),
            &i18n_embed_fl::fl!(loader, "auth-callback-success-message"),
            &i18n_embed_fl::fl!(loader, "auth-callback-success-hint"),
        ),
        // 未初期化（単体テスト・lock 破損）。`fl!` と同じくキーをそのまま出す。
        None => page(
            FALLBACK_LANG,
            "auth-callback-success-title",
            "auth-callback-success-message",
            "auth-callback-success-hint",
        ),
    })
}

/// 文言を受け取ってページ 1 枚に組み立てる。**日本語のリテラルをここへ置かないこと**
/// （`tests/browser_page_i18n_test.rs` が落とす）。
///
/// 引数は 4 つとも**同じスナップショットから来ること**が前提（[`success_page`]）。
fn page(lang: &str, title: &str, message: &str, hint: &str) -> String {
    format!(
        "<!DOCTYPE html>\
        <html lang=\"{lang}\">\
        <head><meta charset=\"utf-8\"><title>{title}</title></head>\
        <body style=\"font-family: sans-serif; display: flex; align-items: center; justify-content: center; height: 100vh; margin: 0; background-color: #f3f4f6;\">\
            <div style=\"text-align: center; padding: 2.5rem; background: white; border-radius: 12px; box-shadow: 0 10px 15px -3px rgba(0,0,0,0.1); max-width: 400px; width: 90%;\">\
                <div style=\"color: #10b981; font-size: 4rem; line-height: 1; margin-bottom: 1rem;\">✓</div>\
                <h2 style=\"color: #111827; margin-bottom: 0.5rem;\">{title}</h2>\
                <p style=\"color: #4b5563; font-size: 1.1rem; line-height: 1.5;\">{message}<br>{hint}</p>\
                <script>setTimeout(function() {{ window.close(); }}, 1500);</script>\
            </div>\
        </body>\
        </html>",
        lang = escape_html(lang),
        title = escape_html(title),
        message = escape_html(message),
        hint = escape_html(hint),
    )
}

/// HTML のテキスト／属性値として安全な形へ直す。
///
/// `s3_filesystem::xml` に同じ形の `escape_text` があるが、あれは private で、共有すると
/// S3 の XML 生成と HTML 生成が 1 つの関数に縛られる。実体の選び方も違う——XML の `&apos;` は
/// HTML4 に無い実体で古い解釈系では素通しになるため、ここは数値参照（`&#39;`）を出す。
fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_html_neutralizes_markup_and_quotes() {
        assert_eq!(
            escape_html(r#"<a href="x">&'"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        assert_eq!(escape_html("plain text"), "plain text");
    }

    /// カタログの値がマークアップを含んでもページが壊れないこと。
    ///
    /// 翻訳は後から誰でも足せるので、「値に `<` を書かない」という規約では守れない。
    #[test]
    fn catalog_values_cannot_inject_markup() {
        let html = page("en", "<script>alert(1)</script>", "a & b", "\"quoted\"");
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "カタログの値がタグとして解釈される形で入っている: {html}"
        );
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("a &amp; b"));
        assert!(html.contains("&quot;quoted&quot;"));
    }

    /// 見出しとタイトルが同じ文言から出ること（1 枚の中でロケールが割れない）。
    #[test]
    fn the_title_and_the_heading_come_from_the_same_text() {
        let html = page("en", "Signed in", "back to the app", "safe to close");
        assert!(html.contains("<title>Signed in</title>"));
        assert!(html.contains(">Signed in</h2>"));
    }

    /// レスポンスがヘッダーと本文の形になっていること。
    #[test]
    fn the_response_carries_the_html_after_the_headers() {
        let response = success_response();
        let (headers, body) = response
            .split_once("\r\n\r\n")
            .expect("ヘッダーと本文が空行で区切られているはず");
        assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(headers.contains("Content-Type: text/html; charset=utf-8"));
        assert!(body.starts_with("<!DOCTYPE html>"));
        assert!(body.ends_with("</html>"));
    }

    /// `<html lang>` が空にならないこと。
    ///
    /// **ここでは i18n のローダーに触らない。** `i18n::LOADER` はプロセス全体で 1 つなので、
    /// `init` / `change_language` を呼ぶと同じバイナリ内の他のテストが読む言語を横から変える
    /// （`presentation::breadcrumb` のテストは「未初期化ならキーがそのまま返る」ことに依存して
    /// いる）。ロケールごとの中身は専有プロセスの `tests/auth_callback_page_locale_test.rs` が見る。
    #[test]
    fn the_lang_attribute_is_never_empty() {
        let html = success_page();
        let lang = html
            .split_once("<html lang=\"")
            .expect("lang 属性が無い")
            .1
            .split_once('"')
            .expect("lang 属性が閉じていない")
            .0;
        assert!(!lang.is_empty(), "lang 属性が空:\n{html}");
    }
}
