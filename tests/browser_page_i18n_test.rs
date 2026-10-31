//! 利用者の**ブラウザーへ返すページ**に、開発者が書いた日本語が直書きされていないことを
//! 担保する（#1658）。
//!
//! # なぜ機械で押さえるか
//!
//! OAuth のコールバックは、認可コードを受け取った直後にブラウザーへ完了ページを返す。ここは
//! アプリのウィンドウではないので `AppError` も Win32 の描画も通らず、**HTML を組み立てて
//! ソケットへ書くだけ**。起票時点ではその HTML に日本語が 3 か所直書きされていて、en ロケール
//! でも日本語が出ていた。しかも `<title>` だけ英語で、1 枚の中でロケールが割れていた。
//! `make_auth_service` が単一の `OAuthTokenProvider` を 5 系統へ配るので、**OAuth ログインが
//! 成功するたびに必ず通る**経路だった。
//!
//! 既存の検査はどれも届かない——`app_error_payloads_carry_no_japanese_literals`（#1652）は
//! `AppError::…` / `ErrorDetail::…` の括弧の中しか見ず、`ja_catalog_uses_consistent_terminology`
//! は ftl の値しか読まず、`markdown_uses_consistent_terminology` (removed in #2858) は `.md` しか読まない。
//!
//! # 縛りの形
//!
//! **「利用者のブラウザーへ渡る文字列リテラル」に日本語文字が無いこと。**
//!
//! 対象は場所ではなく**内容**で決める（[`is_served_to_a_browser`]）。`src/` には日本語の文字列
//! リテラルが 5000 件以上あり、その大半はテストの期待値やログなので一律には禁止できない。かと
//! いって「`oauth_token_provider.rs` を見る」と場所を名指しすると、次に別の場所でページを組み
//! 立てた瞬間に破れる（#1652 の走査が `AppError::` の span に閉じているのと同じ理由）。
//! 内容で決めておけば、**どのファイルに新しいページを書いても**同じ検査が効く。
//!
//! # 何を対象にしないか
//!
//! - **相手のレスポンスを解析するためのフィクスチャ。** WebDAV の `PROPFIND` 応答のように、
//!   XML の中へ `HTTP/1.1 200 OK` が現れるものは「自分が返すページ」ではない。この種の
//!   フィクスチャは日本語のファイル名を含むのが正常なので、ステータス行は**リテラルの先頭に
//!   あるときだけ**レスポンスと見なす。
//! - **コメント。** doc コメントに例として書いたマークアップは字句解析で潰される
//!   （`tests/common/mod.rs`）。
//!
//! # この検査だけでは足りないところ
//!
//! 判定はリテラル 1 個に閉じるので、`let msg = "…"; format!("<html>{msg}</html>")` のように
//! **マークアップと文言を別のリテラルへ割ると素通りする**。組み立て方に依らず押さえるのは
//! `tests/auth_callback_page_locale_test.rs` の役目で、あちらは実際に描画したページを見る。
//! 静的な走査は「新しいページがどこかに増えた」ことを、動的な検査は「既にあるページの中身」を
//! 見る——どちらか片方では穴が残る。

use std::fs;

// 日本語かどうかの判定は `i18n.rs`（および #1652 の検査）と共有する。符号位置の範囲を
// 片方だけ足して素通しが生まれるのを防ぐ。
use nextfiler::infrastructure::i18n::contains_japanese;

mod common;
use common::{lex, line_of, rel, rust_files};

/// この文字列リテラルは、そのまま利用者のブラウザーへ渡るか。
///
/// - HTTP レスポンスとして**自分が組み立てる**もの: ステータス行で始まる。
/// - HTML 文書: `<html` か `<!doctype html` を含む。
///
/// ステータス行を `contains` で見ないのは、相手のレスポンスを解析するフィクスチャ（WebDAV の
/// `PROPFIND` 応答の `<d:status>HTTP/1.1 200 OK</d:status>` など）を巻き込まないため。
fn is_served_to_a_browser(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.starts_with("http/1.") || lower.contains("<html") || lower.contains("<!doctype html")
}

/// 走査の集計。下限ガード（空回り防止）に使う。
#[derive(Debug, Default)]
struct Tally {
    files: usize,
    literals: usize,
    served: usize,
}

/// 1 ファイルぶんの違反を集める。返すのは `(行, リテラルの抜粋)`。
fn violations_in(src: &str, tally: &mut Tally) -> Vec<(usize, String)> {
    let lexed = lex(src);
    let mut out = Vec::new();
    for literal in &lexed.literals {
        tally.literals += 1;
        if !is_served_to_a_browser(&literal.value) {
            continue;
        }
        tally.served += 1;
        if contains_japanese(&literal.value) {
            out.push((line_of(src, literal.start), excerpt(&literal.value)));
        }
    }
    out
}

/// 報告用の抜粋。ページ 1 枚ぶんのマークアップは長いので頭だけ出す。
fn excerpt(value: &str) -> String {
    const LIMIT: usize = 120;
    if value.chars().count() <= LIMIT {
        return value.to_string();
    }
    let head: String = value.chars().take(LIMIT).collect();
    format!("{head}…")
}

// ---------------------------------------------------------------------------
// 1. 本題: リポジトリに違反が無いこと
// ---------------------------------------------------------------------------

#[test]
fn pages_served_to_the_browser_carry_no_japanese_literals() {
    let mut tally = Tally::default();
    let mut report = String::new();
    let mut count = 0usize;

    for path in rust_files() {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        tally.files += 1;
        for (line, value) in violations_in(&src, &mut tally) {
            count += 1;
            report.push_str(&format!("  {}:{}  {:?}\n", rel(&path), line, value));
        }
    }

    assert!(
        count == 0,
        "ブラウザーへ返すページに日本語リテラルが {count} 件ある。文言はカタログのキー\n\
         （`auth-callback-*` のような）へ移し、`fl!` で引いてエスケープしてから差し込むこと。\n\
         直書きすると en ロケールでも日本語のページが出る:\n{report}"
    );

    // 空回り防止。走査器や分類器が壊れると「違反 0 件」で緑のまま倒れる。下限は #1658 の実測
    // （ファイル 608 / リテラル 30824 / ブラウザーへ渡るもの 24）から取った、通常の増減では
    // 割らない値。
    assert!(
        tally.files >= 400,
        "走査した .rs が {} 件しかない。走査の起点が壊れている",
        tally.files
    );
    assert!(
        tally.literals >= 20000,
        "文字列リテラルが {} 件しか取れていない。字句解析が壊れている",
        tally.literals
    );
    assert!(
        tally.served >= 10,
        "ブラウザーへ渡るリテラルが {} 件しか見つからない。分類器が壊れている",
        tally.served
    );
}

// ---------------------------------------------------------------------------
// 2. 分類器と走査器そのものの固定
// ---------------------------------------------------------------------------
//
// 実コードだけを相手にすると、何も見つけられなくなった状態と「違反が無い」状態を区別できない。
//
// フィクスチャは**マークアップと日本語を別のリテラルに分けて**組み立てる。1 つのリテラルに
// まとめて書くと、このファイル自身が上の
// `pages_served_to_the_browser_carry_no_japanese_literals` に引っかかる。

/// 「認証が完了しました」。マークアップを含むリテラルとは別に置く（上の注記）。
const JAPANESE: &str = "認証が完了しました";

fn violations(src: &str) -> Vec<String> {
    let mut tally = Tally::default();
    violations_in(src, &mut tally)
        .into_iter()
        .map(|(_, value)| value)
        .collect()
}

#[test]
fn the_classifier_flags_a_response_we_build() {
    assert!(is_served_to_a_browser(
        "HTTP/1.1 200 OK\\r\\nContent-Type: text/html\\r\\n\\r\\n"
    ));
    assert!(is_served_to_a_browser("<!DOCTYPE html><body>hi</body>"));
    assert!(
        is_served_to_a_browser("<HTML>"),
        "タグ名の大小で取りこぼさないこと"
    );
}

#[test]
fn the_classifier_ignores_a_status_line_inside_a_document() {
    // 相手のレスポンスを解析するためのフィクスチャ（WebDAV の PROPFIND 応答）。自分が返す
    // ページではないので対象外。この種のフィクスチャは日本語のファイル名を含むのが正常。
    let propfind = format!(
        "<d:response><d:href>/dav/{}.txt</d:href><d:status>HTTP/1.1 200 OK</d:status></d:response>",
        JAPANESE
    );
    assert!(!is_served_to_a_browser(&propfind));
}

#[test]
fn the_classifier_ignores_ordinary_text() {
    assert!(!is_served_to_a_browser("C:\\\\Users\\\\x"));
    assert!(!is_served_to_a_browser(""));
    assert!(
        !is_served_to_a_browser("a < b && c > d"),
        "不等号だけでマークアップ扱いしないこと"
    );
}

#[test]
fn the_scanner_flags_japanese_in_a_page() {
    let src = format!(r#"let page = "<html><h2>{JAPANESE}</h2></html>";"#);
    assert_eq!(
        violations(&src),
        vec![format!("<html><h2>{JAPANESE}</h2></html>")]
    );
}

#[test]
fn the_scanner_flags_japanese_in_a_response_header_literal() {
    let src = format!(r#"format!("HTTP/1.1 200 OK\r\n\r\n<p>{JAPANESE}</p>")"#);
    assert_eq!(violations(&src).len(), 1, "ステータス行で始まる形");
}

#[test]
fn the_scanner_ignores_a_localized_page() {
    // 直したあとの形。文言はカタログから来るので、マークアップのリテラルに日本語は無い。
    let src = r#"format!("<html><h2>{}</h2></html>", escape_html(&crate::fl!("auth-callback-success-title")))"#;
    assert_eq!(violations(src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_japanese_outside_served_literals() {
    // 画面に出ない日本語（テストの期待値・ログ）まで縛ると `src/` の 5000 件超が巻き添えになる。
    let src = format!(r#"assert_eq!(name, "{JAPANESE}");"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_markup_examples_in_comments() {
    // doc コメントにページの例を書けること。潰さないと、このモジュールの説明そのものが
    // 違反として挙がる。
    // このフィクスチャの文字列自身がマークアップ扱いになるので、日本語は別リテラルのまま
    // 差し込む（ファイル冒頭の注記）。
    let src = format!("/// <html><h2>{JAPANESE}</h2></html>\nfn f() {{}}");
    assert_eq!(violations(&src), Vec::<String>::new());
}
