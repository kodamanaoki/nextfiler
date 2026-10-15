//! テストの i18n 初期化は `crate::tests::i18n::init_i18n` の 1 か所に寄せる（#2404）。
//!
//! # なぜ機械で押さえるか
//!
//! 未初期化の `fl!` はメッセージキーをそのまま返すので、文言の中身を見るテストは先頭で
//! i18n ローダーを初期化しておく必要がある。これを各テストが `i18n::init(...)` を直接呼んで
//! 済ませると、言語の引数（`Some("ja")` などでロケールを切り替えると、`LOADER` はプロセス
//! 全体で 1 つなので並行に走る他のテストへ波及する）や初期化の事後条件がばらつく。
//! 1 か所（`init_i18n`）に寄せてあるので、複製が増えないことを検査にする。
//!
//! # 縛りの形
//!
//! `src/` と `tests/` の Rust ファイルで、コメントと文字列リテラルを潰したソースに直接
//! 呼び出しの形が現れてよいのは許可リスト（製品の起動 `src/main.rs` と集約先
//! `src/tests/i18n.rs`）だけ。各テストモジュールが持っていた局所の `Once` ガードは、どんな
//! 名前で書いても中で直接呼ぶしかないので、この 1 本で捕まる。
//!
//! 結合テストは別バイナリで別のローダーを持つが、`nextfiler::tests` は cfg なしで公開されて
//! いるので、同じ `nextfiler::tests::i18n::init_i18n()` を呼べる。`tests/window_state_test.rs`
//! は `Once` と言語指定つきの初期化を 2 か所に複製していたので、そこへ寄せた（#2656）。
//! そのとき `ja` 固定をやめて OS ロケールに揃えた（日本語の文字列そのものを比べるテストは無く、
//! 期待値はどれも `fl!` で作っている）。
//!
//! # 対象にしないもの
//!
//! - `change_language`。製品のランタイム言語切り替えで、テストの初期化ではない。
//! - コメントと文字列リテラル（字句解析で潰す。`tests/common/mod.rs`）。

mod common;
use common::{lex, line_of, rel, rust_files};

/// 直接呼び出しの目印。ソースに連続して書かないよう実行時に組み立てる。
fn banned_call() -> String {
    format!("{}{}", "i18n::in", "it(")
}

/// 許可リスト。腐っていないことは [`the_allow_list_is_alive`] が見る。
const ALLOWED: [&str; 2] = ["src/main.rs", "src/tests/i18n.rs"];

/// `needle` が（コメントと文字列を除いた）ソースに現れる行番号。
///
/// 行は**元のソース**で数える。`lex` は複数行のコメント・文字列を改行ごと空白で潰すので、
/// マスク後で数えるとその後ろの行番号が詰まる（バイト位置は保たれる）。
fn violations(src: &str, needle: &str) -> Vec<usize> {
    let masked = lex(src).masked;
    masked
        .match_indices(needle)
        .map(|(at, _)| line_of(src, at))
        .collect()
}

fn scanned_files() -> Vec<(String, String)> {
    rust_files()
        .into_iter()
        .map(|p| (rel(&p), p))
        .filter(|(r, _)| r.starts_with("src/") || r.starts_with("tests/"))
        .map(|(r, p)| {
            let text = std::fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("{} を読めない: {e}", p.display()));
            (r, text)
        })
        .collect()
}

#[test]
fn no_test_calls_i18n_init_directly() {
    let needle = banned_call();
    let mut offenders = Vec::new();
    for (path, text) in scanned_files() {
        if ALLOWED.contains(&path.as_str()) {
            continue;
        }
        for line in violations(&text, &needle) {
            offenders.push(format!("  {path}:{line}"));
        }
    }
    assert!(
        offenders.is_empty(),
        "i18n の初期化を直接呼んでいる（#2404）:\n{}\n\
         テストでは `crate::tests::i18n::init_i18n()`（結合テストは `nextfiler::tests::i18n::init_i18n()`）を使う。",
        offenders.join("\n")
    );
}

#[test]
fn the_allow_list_is_alive() {
    let needle = banned_call();
    let files = scanned_files();
    for allowed in ALLOWED {
        let (_, text) = files
            .iter()
            .find(|(r, _)| r == allowed)
            .unwrap_or_else(|| panic!("{allowed} が無い。移動したなら ALLOWED を更新すること"));
        assert!(
            !violations(text, &needle).is_empty(),
            "{allowed} に直接呼び出しが無い。許可リストから外すこと"
        );
    }
}

#[test]
fn extractor_detects_a_direct_call() {
    let needle = banned_call();
    let src = format!("fn f() {{\n    let _ = crate::infrastructure::{needle}None);\n}}\n");
    assert_eq!(violations(&src, &needle), vec![2]);
}

#[test]
fn extractor_reports_the_source_line_after_multiline_comments_and_strings() {
    let needle = banned_call();
    let src = format!(
        "/* a\nb */\nconst S: &str = \"x\ny\";\nconst R: &str = r#\"p\nq\"#;\nfn f() {{ crate::infrastructure::{needle}None); }}\n"
    );
    assert_eq!(violations(&src, &needle), vec![7]);
}

#[test]
fn extractor_ignores_comments_and_string_literals() {
    let needle = banned_call();
    let src = format!(
        "// {needle}None)\n/// {needle}None)\n/* {needle}None) */\nfn f() {{ let s = \"{needle}None)\"; }}\n"
    );
    assert!(violations(&src, &needle).is_empty());
}

#[test]
fn extractor_does_not_match_the_sanctioned_helper() {
    let needle = banned_call();
    let src = "fn f() { crate::tests::i18n::init_i18n(); }";
    assert!(violations(src, &needle).is_empty());
}
