//! 自分自身のソースを `include_str!` で直に読ませない（#2039）。
//!
//! # なぜ機械で押さえるか
//!
//! `include_str!` はバイト列をそのまま渡す。書き方の検査（例: `job_list.rs` の
//! `the_filter_does_not_enumerate_op_types`）は自分のソースを読んで `"\n}\n"` のような
//! LF 前提のパターンを探すため、`core.autocrlf` で CRLF に展開された作業ツリーでは
//! 何にも当たらず、落ちるのは検査対象ではなく後段の `expect` になる。CI は常に LF なので
//! 緑のまま、開発機だけが赤くなる。`crate::source_of!` はこれを均す共通の入口で
//! （`src/tests/source.rs`）、そこを経由しない `include_str!("....rs")` が増えるたびに
//! 同じ壊れ方が戻る。1 か所直しても次に同じ書き方をした行から同じ確率で戻るので、
//! 書き方のほうを縛る。
//!
//! # 縛りの形
//!
//! `include_str!(` の引数が `.rs` で終わる文字列リテラルなら違反とする。`crate::source_of!("foo.rs")`
//! は綴りが `include_str!(` でないので掛からず、`source_of!` の定義側（`include_str!($file)`）は
//! 引数がリテラルでないので掛からない。
//!
//! # 何を対象にしないか
//!
//! - **`.ftl` / `.md` / `config.toml.example` などを読む `include_str!`。** それぞれ
//!   fluent・`.lines()`・toml のパーサを経由して読まれ、いずれも CRLF を吸収する（改行の並びが
//!   検査対象のパターンに直接現れない）。ここが縛るのは「自分のソースを LF 前提の文字列探索で
//!   読む」形だけ。
//! - **`tests/` から `fs::read_to_string` でソースを読む走査。** あちらは `.gitattributes` の
//!   `eol=lf` 宣言（作業ツリーそのものを LF にする）が担う。

mod common;
use common::{Lexed, Literal};
use common::{lex, line_of, rel, rust_files};

/// `haystack` の `from` 以降で、`open` の対応が閉じる位置（`)` の index）を返す。
///
/// `tests/test_wait_budget_test.rs` の同名関数と同じ実装（走査器同士で複製すると、片方だけ
/// 直したときにもう片方が黙って緩む）。
fn matching_paren(haystack: &str, open: usize) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut depth = 0usize;
    for (i, b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `lexed` の `masked`（コメント・リテラルを潰した形）の中から `include_str!(…)` を探し、
/// 引数が `.rs` で終わる文字列リテラルなら違反として、その開始バイト位置を返す。
fn direct_rs_reads(lexed: &Lexed) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(hit) = lexed.masked[from..].find("include_str!(") {
        let open = from + hit + "include_str!".len();
        let Some(close) = matching_paren(&lexed.masked, open) else {
            break;
        };
        // 引数のリテラルは `literals` の中で `start` が `(open, close)` の範囲に入るもの。
        if let Some(Literal { value, .. }) = lexed
            .literals
            .iter()
            .find(|lit| lit.start > open && lit.start < close)
            && value.ends_with(".rs")
        {
            out.push(open);
        }
        from = close;
    }
    out
}

/// リポジトリ全体で、自分のソースを `include_str!` で直に読んでいないこと。
#[test]
fn self_reading_tests_go_through_source_of() {
    let mut violations = Vec::new();
    for path in rust_files() {
        let src = std::fs::read_to_string(&path).expect("Rust ソースを読めない");
        let lexed = lex(&src);
        for at in direct_rs_reads(&lexed) {
            violations.push(format!("{}:{}", rel(&path), line_of(&src, at)));
        }
    }
    assert!(
        violations.is_empty(),
        "自分のソースを `include_str!` で直に読んでいる。`crate::source_of!` を使うこと\
         （CRLF の作業ツリーで検査対象ではなく `expect` が落ちる、#2039）:\n  {}",
        violations.join("\n  ")
    );

    // 合流点そのものが消えたら緑にしない。`source_of!` の定義は `include_str!($file)` という
    // 形（`$file` は識別子でリテラルではないので上の走査には掛からない）。
    let funnel = std::fs::read_to_string(common::repo_root().join("src/tests/source.rs"))
        .expect("src/tests/source.rs を読めない");
    assert!(
        funnel.contains("include_str!($file)"),
        "`source_of!` の定義から `include_str!($file)` が消えている（合流点が壊れている）"
    );
}

/// 走査そのものの固定テスト。通す形と落とす形を両方押さえる——落とす側だけだと、判定を
/// 「常に false」にしても緑になる。
#[test]
fn the_scan_distinguishes_direct_reads_from_the_funnel() {
    let direct = r#"let s = include_str!("foo.rs");"#;
    assert_eq!(direct_rs_reads(&lex(direct)).len(), 1);

    let non_rust_asset = r#"let s = include_str!("../../assets/i18n/en/nextfiler.ftl");"#;
    assert!(direct_rs_reads(&lex(non_rust_asset)).is_empty());

    let via_funnel = r#"let s = crate::source_of!("foo.rs");"#;
    assert!(direct_rs_reads(&lex(via_funnel)).is_empty());

    let commented = r#"// let s = include_str!("foo.rs");"#;
    assert!(direct_rs_reads(&lex(commented)).is_empty());
}

/// `.gitattributes` が作業ツリーの改行を LF に固定していること。
///
/// これが無いと `core.autocrlf=true` の機械で作業ツリーが CRLF に展開される。`source_of!` が
/// 守るのは `include_str!` で自分を読む数本だけで、`tests/` から `fs::read_to_string` でソースを
/// 読む走査はこの宣言だけが頼り。
#[test]
fn the_repository_pins_lf_in_the_working_tree() {
    let path = common::repo_root().join(".gitattributes");
    let contents = std::fs::read_to_string(&path).expect(".gitattributes を読めない");
    let pins_lf = contents.lines().any(|line| {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            return false;
        }
        let mut tokens = line.split_whitespace();
        tokens.next() == Some("*") && line.contains("eol=lf")
    });
    assert!(
        pins_lf,
        "`.gitattributes` が作業ツリーの改行を LF に固定していない（#2039）"
    );
}
