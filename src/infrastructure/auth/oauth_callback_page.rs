//! OAuth のコールバックで、利用者のブラウザーへ返すページ（#1658・#1659）。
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
//! 1 ファイルの中で閉じる。
//!
//! # 結果ごとに 1 枚（#1659）
//!
//! 起票時は**成功したときしかページが無かった**。認可コードを取り出せないと呼び出し側が早期
//! `return` し、`write_all` に到達しないまま `stream` が drop されるので、ブラウザーは空応答を
//! 受け取って「このページは動作していません」の類を出していた。利用者が同意画面で拒否した
//! ときが典型で、**自分の意思による正常な操作なのにブラウザーが壊れたように見える**。
//!
//! そこでコールバックの解釈結果を [`CallbackOutcome`] という 1 つの型にし、
//! [`response_for`] が**その全域で**ページを返す。`match` は網羅なので、結果を増やしたら
//! ページを書くまでコンパイルが通らない。「答えを返さない経路」を型で消すのが要点で、
//! 呼び出し側が `?` で抜けられる余地を残さないことは [`super::oauth_token_provider`] 側の
//! 責務（そちらの `interpret_callback` は `Result` を返さない）。
//!
//! # ロケールをどこから取るか
//!
//! **アプリの設定言語**（`fl!` ＝ `i18n::LOADER`）から取る。リクエストの `Accept-Language` は
//! 見ない——このページは利用者がアプリで「ログイン」を押した続きに出るものなので、アプリの
//! 画面と同じ言語で揃うほうが自然で、ブラウザーの言語が別でも混乱しない。`<html lang>` も
//! 同じ源から出すので、読み上げと表示がずれない。
//!
//! **ロケールの読み取りは 1 回のスナップショット**（`i18n::with_loader`）。詳細は
//! [`page_for`] に書いた。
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

/// コールバックのリクエストを解釈した結果。
///
/// **ページの出し分けと、アプリ側のエラー種別の両方がこの 1 つの型から出る。** 片方を
/// 増やしたときにもう片方を忘れないよう、分岐を 1 か所に寄せてある。
/// アプリ側への写像は [`super::oauth_token_provider`] が持つ（domain のエラー型は
/// このモジュールの関心ではない）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallbackOutcome {
    /// 認可コードを受け取った。`0` はコードそのもの。
    Success(String),
    /// 利用者が同意画面で拒否・キャンセルした（`error=access_denied`）。
    ///
    /// **失敗ではない。** ページの文言もやり直しを促さず、アプリ側は
    /// `AppError::AuthenticationCancelled`（`severity()` は `Notice`）になる。
    Denied,
    /// 認可コードが得られなかった。`0` は開発者向けの詳細（サービスが返した
    /// `error_description`、または URL の解析エラー）。
    ///
    /// **この詳細はページに出さない。** 訳せない外部由来の文字列で、出しても利用者の次の
    /// 一手は変わらない。アプリ側は `AppError::AuthenticationError` としてこれを持つので、
    /// 原因はアプリの通知で読める（ページとアプリで同じ文字列を二重に出さない）。
    Failed(String),
}

/// コールバックを受けてブラウザーへ返す HTTP レスポンス（ステータス行・ヘッダー・本文）。
///
/// # なぜどの結果でも `200 OK` か
///
/// 失敗したのは**認可**であって HTTP ではない。リクエストは受理できていて、意味のある
/// ページを返している。`4xx` にしても利用者に見えるのは同じ本文で、分岐が増えるだけ。
///
/// # なぜ長さを明示するか
///
/// `Content-Length` が無い応答は、本文の終端が**接続が閉じたこと**でしか決まらない。
/// 応答を書いた直後に接続を手放す実装なので実際には届くが、途中で切れたのか最後まで来たのかを
/// ブラウザーが区別できない形ではある。このページの目的は「利用者に必ず何かを見せる」ことなので、
/// 曖昧さは残さない。`Connection: close` は「1 本受けたら終わり」というこのサーバーの実態を
/// そのまま伝えるもので、ブラウザーが keep-alive を期待して待つのを防ぐ。
pub fn response_for(outcome: &CallbackOutcome) -> String {
    let body = page_for(outcome);
    format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {len}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        // 文字数ではなくバイト長。日本語のページは 1 文字が 3 バイトになる。
        len = body.len(),
    )
}

/// トークン（implicit）フローの中継ページ（pCloud、#2534）。
///
/// トークンフローはトークンを URL の**フラグメント**（`#access_token=…`）で返す。ブラウザーは
/// フラグメントをサーバーへ送らないので、リダイレクト先（`/`）にはクエリの無いリクエストしか
/// 届かない。このページの JS がフラグメントをクエリへ移して `/cb` へ読み直させ、2 本目の
/// リクエストで初めてトークンがこちらへ届く。
///
/// **文言を持たない。** 表示される前に次のページへ置き換わるので、訳す対象が無い（結果の
/// ページは `/cb` の側で [`response_for`] が出す）。`location.replace` にするのは、戻るボタンで
/// トークン入りの URL へ戻れないようにするため。
pub fn relay_response() -> String {
    const BODY: &str = "<!DOCTYPE html>\
        <html><head><meta charset=\"utf-8\">\
        <script>location.replace('/cb?' + location.hash.slice(1));</script>\
        </head><body></body></html>";
    format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {len}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\
         \r\n\
         {BODY}",
        len = BODY.len(),
    )
}

/// 認可応答でないリクエスト（ブラウザーが勝手に取りに来る `/favicon.ico` など）への応答。
///
/// トークンフローの受け付けは**認可応答が来るまで接続を受け続ける**ので、これらにも何か
/// 返して閉じる（返さずに drop すると、ブラウザーによっては再試行して受け付けを塞ぐ）。
pub fn not_found_response() -> String {
    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
}

/// `<html lang>` に載せる既定の言語コード。
///
/// i18n 未初期化のときに出す。`i18n.toml` の `fallback_language` と同じ値だが、あちらは
/// ビルド時に `fl!` へ埋め込まれるだけで実行時には読めないので、**別々の定数としてたまたま
/// 一致している**。ここを空にすると `lang=""` という不正な属性になるため、必ず何か出す。
const FALLBACK_LANG: &str = "en";

/// カタログのキーを 1 回だけ書いて解決する。
///
/// `fl!` はリテラルの ID しか受けず、未初期化（単体テスト・lock 破損）のときは呼べない。
/// 素直に書くと `Some` / `None` の両腕に同じキー名を並べることになり、**片方だけ直した
/// ときに黙ってずれる**。マクロにすればキーは 1 回で済む。
///
/// `$loader` は [`i18n::with_loader`] が渡す `Option<&FluentLanguageLoader>` を想定する。
/// 同じ guard の中で何度展開しても、見ているスナップショットは 1 つ。
macro_rules! catalog_text {
    ($loader:expr, $key:literal) => {
        match $loader {
            Some(loader) => i18n_embed_fl::fl!(loader, $key),
            // 未初期化。`fl!` と同じくキーをそのまま出す。
            None => $key.to_string(),
        }
    };
}

/// 結果ごとのページの見た目。
///
/// **色だけで区別しない。** 字形（`glyph`）も変える——ハイコントラストや色覚特性、
/// モノクロ印刷で色が落ちても成功と失敗が読み分けられるように（アプリ本体の配色方針と同じ）。
#[derive(Clone, Copy)]
struct Look {
    glyph: &'static str,
    color: &'static str,
    /// タブを自動で閉じるか。
    ///
    /// **失敗側では閉じない。** 何が起きたのかを伝えるのがこのページの目的なので、
    /// 読む前に消えたら意味が無い。成功は伝えることが無いので閉じてよい。
    auto_close: bool,
}

impl Look {
    fn of(outcome: &CallbackOutcome) -> Self {
        match outcome {
            CallbackOutcome::Success(_) => Self {
                glyph: "✓",
                color: "#10b981",
                auto_close: true,
            },
            // 拒否は利用者の選択であって異常ではないので、赤にしない。
            CallbackOutcome::Denied => Self {
                glyph: "✕",
                color: "#6b7280",
                auto_close: false,
            },
            CallbackOutcome::Failed(_) => Self {
                glyph: "!",
                color: "#ef4444",
                auto_close: false,
            },
        }
    }
}

/// 結果に対応する HTML。
///
/// **ローダーの読み取りは 1 回だけ**（[`i18n::with_loader`]）。`fl!` を 3 回と
/// `current_language_code()` を別々に呼ぶと lock を 4 回取り直すことになり、その合間に
/// 利用者が設定ダイアログで言語を切り替えると**1 枚の中で文言と `lang` が食い違う**——
/// このページは OAuth のコールバックを最大 120 秒待つワーカースレッドで組み立てられるので、
/// 切り替えが挟まる余地が実際にある（PR #1669 のレビュー指摘）。4 つとも同じスナップ
/// ショットから出す。
fn page_for(outcome: &CallbackOutcome) -> String {
    i18n::with_loader(|loader| {
        let lang = loader
            .and_then(i18n::language_code)
            .unwrap_or_else(|| FALLBACK_LANG.to_string());
        let (title, message) = match outcome {
            CallbackOutcome::Success(_) => (
                catalog_text!(loader, "auth-callback-success-title"),
                catalog_text!(loader, "auth-callback-success-message"),
            ),
            CallbackOutcome::Denied => (
                catalog_text!(loader, "auth-callback-denied-title"),
                catalog_text!(loader, "auth-callback-denied-message"),
            ),
            CallbackOutcome::Failed(_) => (
                catalog_text!(loader, "auth-callback-failed-title"),
                catalog_text!(loader, "auth-callback-failed-message"),
            ),
        };
        // どの結果でも同じ文（タブを手で閉じてよい）。
        let hint = catalog_text!(loader, "auth-callback-close-hint");
        page(Look::of(outcome), &lang, &title, &message, &hint)
    })
}

/// タブを自動で閉じる本体。[`Look::auto_close`] が真のときだけ差し込む。
const AUTO_CLOSE_SCRIPT: &str =
    "<script>setTimeout(function() { window.close(); }, 1500);</script>";

/// 文言を受け取ってページ 1 枚に組み立てる。**日本語のリテラルをここへ置かないこと**
/// （`tests/browser_page_i18n_test.rs` が落とす）。
///
/// 引数は 4 つとも**同じスナップショットから来ること**が前提（[`page_for`]）。
fn page(look: Look, lang: &str, title: &str, message: &str, hint: &str) -> String {
    format!(
        "<!DOCTYPE html>\
        <html lang=\"{lang}\">\
        <head><meta charset=\"utf-8\"><title>{title}</title></head>\
        <body style=\"font-family: sans-serif; display: flex; align-items: center; justify-content: center; height: 100vh; margin: 0; background-color: #f3f4f6;\">\
            <div style=\"text-align: center; padding: 2.5rem; background: white; border-radius: 12px; box-shadow: 0 10px 15px -3px rgba(0,0,0,0.1); max-width: 400px; width: 90%;\">\
                <div style=\"color: {color}; font-size: 4rem; line-height: 1; margin-bottom: 1rem;\">{glyph}</div>\
                <h2 style=\"color: #111827; margin-bottom: 0.5rem;\">{title}</h2>\
                <p style=\"color: #4b5563; font-size: 1.1rem; line-height: 1.5;\">{message}<br>{hint}</p>\
                {script}\
            </div>\
        </body>\
        </html>",
        lang = escape_html(lang),
        title = escape_html(title),
        message = escape_html(message),
        hint = escape_html(hint),
        color = look.color,
        glyph = look.glyph,
        script = if look.auto_close {
            AUTO_CLOSE_SCRIPT
        } else {
            ""
        },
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

    /// 結果の全種類。**新しい結果を足したらここへ足す**（下の
    /// `every_outcome_is_covered_here` が忘れを落とす）。
    fn every_outcome() -> Vec<CallbackOutcome> {
        vec![
            CallbackOutcome::Success("the-code".to_string()),
            CallbackOutcome::Denied,
            CallbackOutcome::Failed("boom".to_string()),
        ]
    }

    /// [`every_outcome`] に取りこぼしが無いこと。
    ///
    /// `Vec` の中身は網羅性を検査してもらえないので、`match` を 1 つ噛ませて型に見張らせる。
    /// 結果を足すとこの `match` がコンパイルエラーになり、一覧を直すまで先へ進めない。
    #[test]
    fn every_outcome_is_covered_here() {
        let mut seen = [false; 3];
        for outcome in every_outcome() {
            let index = match outcome {
                CallbackOutcome::Success(_) => 0,
                CallbackOutcome::Denied => 1,
                CallbackOutcome::Failed(_) => 2,
            };
            seen[index] = true;
        }
        assert!(
            seen.iter().all(|&s| s),
            "every_outcome() が全種類を並べていない: {seen:?}"
        );
    }

    /// **どの結果でもブラウザーへ答えが返ること**（#1659 の本題）。
    ///
    /// 起票時は成功以外にページが無く、ブラウザーは空応答を受け取っていた。ここは
    /// 「ページが在る」ことだけを見る。`?` で書かずに抜ける経路が無いことは
    /// `oauth_token_provider` 側のソケット越しのテストが見る。
    #[test]
    fn every_outcome_answers_the_browser_with_a_page() {
        for outcome in every_outcome() {
            let response = response_for(&outcome);
            let (headers, body) = response
                .split_once("\r\n\r\n")
                .unwrap_or_else(|| panic!("{outcome:?}: ヘッダーと本文が空行で区切られていない"));
            assert!(
                headers.starts_with("HTTP/1.1 200 OK\r\n"),
                "{outcome:?}: ステータス行が違う: {headers:?}"
            );
            assert!(
                headers.contains("Content-Type: text/html; charset=utf-8"),
                "{outcome:?}: Content-Type が無い: {headers:?}"
            );
            assert!(
                body.starts_with("<!DOCTYPE html>") && body.ends_with("</html>"),
                "{outcome:?}: 本文が HTML 文書になっていない:\n{body}"
            );
            // 長さは**バイト**で数える。文字数で書くと日本語のページだけ本文が途中で
            // 切れる（1 文字 3 バイト）——ロケールでしか出ない壊れ方なので機械で押さえる。
            assert!(
                headers.contains(&format!("Content-Length: {}", body.len())),
                "{outcome:?}: Content-Length が本文のバイト長と合っていない（本文 {} バイト）: {headers:?}",
                body.len()
            );
        }
    }

    /// 失敗側のページが**読む前に閉じない**こと。
    ///
    /// 成功ページの自動クローズをそのまま流用すると、何が起きたのかを伝える前にタブが
    /// 消える——このページを足した理由そのものが無くなる。
    #[test]
    fn only_the_success_page_closes_itself() {
        for outcome in every_outcome() {
            let closes = response_for(&outcome).contains("window.close()");
            let expected = matches!(outcome, CallbackOutcome::Success(_));
            assert_eq!(
                closes, expected,
                "{outcome:?}: 自動クローズの有無が想定と違う（成功だけ閉じる）"
            );
        }
    }

    /// 結果ごとに**字形が違う**こと（色だけに頼らない）。
    #[test]
    fn the_outcomes_are_told_apart_by_shape_not_only_by_color() {
        let glyphs: Vec<&str> = every_outcome()
            .iter()
            .map(|outcome| Look::of(outcome).glyph)
            .collect();
        let mut unique = glyphs.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            glyphs.len(),
            "字形が重複している（色を落とすと見分けられない）: {glyphs:?}"
        );
    }

    /// 失敗の詳細（サービス由来の文字列）がページへ漏れないこと。
    ///
    /// 訳せない外部由来の文字列で、出しても利用者の次の一手は変わらない。原因はアプリ側の
    /// 通知が `AppError::AuthenticationError` として持つ。
    #[test]
    fn the_failure_detail_stays_out_of_the_page() {
        let detail = "AADSTS65004: user declined ...";
        let page = response_for(&CallbackOutcome::Failed(detail.to_string()));
        assert!(
            !page.contains("AADSTS65004"),
            "サービス由来の詳細がページに出ている:\n{page}"
        );
    }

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
        let html = page(
            Look::of(&CallbackOutcome::Denied),
            "en",
            "<script>alert(1)</script>",
            "a & b",
            "\"quoted\"",
        );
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
        let html = page(
            Look::of(&CallbackOutcome::Success(String::new())),
            "en",
            "Signed in",
            "back to the app",
            "safe to close",
        );
        assert!(html.contains("<title>Signed in</title>"));
        assert!(html.contains(">Signed in</h2>"));
    }

    /// `<html lang>` が空にならないこと。
    ///
    /// **ここでは i18n のローダーに触らない。** `i18n::LOADER` はプロセス全体で 1 つなので、
    /// `init` / `change_language` を呼ぶと同じバイナリ内の他のテストが読む言語を横から変える
    /// （`presentation::breadcrumb` のテストは「未初期化ならキーがそのまま返る」ことに依存して
    /// いる）。ロケールごとの中身は専有プロセスの `tests/auth_callback_page_locale_test.rs` が見る。
    #[test]
    fn the_lang_attribute_is_never_empty() {
        for outcome in every_outcome() {
            let html = page_for(&outcome);
            let lang = html
                .split_once("<html lang=\"")
                .unwrap_or_else(|| panic!("{outcome:?}: lang 属性が無い"))
                .1
                .split_once('"')
                .unwrap_or_else(|| panic!("{outcome:?}: lang 属性が閉じていない"))
                .0;
            assert!(!lang.is_empty(), "{outcome:?}: lang 属性が空:\n{html}");
        }
    }
}
