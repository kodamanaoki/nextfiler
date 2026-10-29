//! テストの**期待値**に i18n のメッセージキーを直書きさせない（#1663）。
//!
//! # なぜ機械で押さえるか
//!
//! `fl!` / `tr` はローダーが未初期化なら**メッセージ ID をそのまま返す**。単体テストでは
//! たいてい未初期化なので、`assert_eq!(label, "tree-section-wsl")` と書けば緑になる。
//!
//! ところが `i18n::LOADER` は**プロセス全体で 1 つ**で、同じテストバイナリでは
//! 多くのテストが `crate::tests::i18n::init_i18n` で初期化する。`cargo test` は既定で
//! 並行に走るので、初期化側が先に通ったときだけ `fl!` が訳文を返し、キーを期待値に書いたテストが落ちる。
//! `--test-threads=1` では初期化側が後ろに並ぶので**常に緑**——つまり
//! **CI が緑でも安全ではない**。#1658 の作業中に実際に踏み（全体で 1 回・
//! `4989 passed; 1 failed`）、直後 35 回以上・CPU 飽和下 15 回では再現しなかった。
//!
//! 起票時点で依存していたのは 2 本（`presentation::breadcrumb` と
//! `application::navigator::scheme_registry`）で、どちらも直した。これを書いても
//! **次に同じ書き方をした 1 行から同じ確率で戻る**ので、書き方のほうを縛る。
//!
//! # 縛りの形
//!
//! **アサーションの引数に「i18n のメッセージキーそのもの」の文字列リテラルが現れないこと。**
//!
//! 通す形は 2 つあり、どちらも「ローダーの状態に依存しない」という一点で選んである。
//!
//! - **同じ解決経路から期待値を作る**（`crate::fl!("…")` / `i18n::tr("…")`）。未初期化なら
//!   両辺ともキー、初期化済みなら両辺とも訳文になるので、どちらでも成立する。
//!   **ただし両辺を解決する時刻の間に別テストが初期化すると片側だけ訳文になる**ので、
//!   この形を使うテストは本体の先頭で初期化する（`tests/i18n_test_init_order_test.rs`）。
//! - **キーそのものを見ていると読める**（`ErrorDetail::key("…")` / `label_key()` /
//!   `message_key()` / `text_key()`）。これらはローダーを引かず、キーを運ぶ・返す API なので、
//!   期待値がキー文字列なのが正しい。
//!
//! # 何を対象にしないか
//!
//! - **アサーションの外**。カタログ検査の `for key in ["…"]`（`settings_transfer.rs` /
//!   `cheat_sheet.rs`）や、キーを持つ構造体リテラル（`ViewPlaceholder::Error { key: "…" }`）は
//!   ftl を直読みする・値を運ぶだけで、`fl!` の解決結果を比べていない。
//! - **キーでない文字列**。`"settings-migemo-status-"` のような接頭辞は ftl に同名の
//!   メッセージが無いので対象外。訳文そのもの（`"Not signed in"`）も同じ。
//! - **コメント**。doc コメントに例として書いたアサーションは字句解析で潰される
//!   （`tests/common/mod.rs`）。
//!
//! # この検査だけでは足りないところ
//!
//! 判定は「アサーション 1 個」に閉じるので、`let expected = "tree-section-wsl";` と外へ出して
//! から比べると素通りする。また、同じアサーションの中にキー API の呼び出しが 1 つでもあれば
//! 全体を通すので、`assert_eq!(x.message_key(), "a", resolved, "b")` のような混在も通る。
//! どちらも「キーを期待値に書く」意図が要る形なので、うっかり書ける経路のほうを押さえている。

use std::collections::BTreeSet;
use std::fs;

mod common;
use common::{Lexed, lex, line_of, rel, repo_root, rust_files};

// ---------------------------------------------------------------------------
// カタログのメッセージ ID
// ---------------------------------------------------------------------------

/// 基準ロケール。キー集合は全ロケールで一致することが
/// `all_locales_have_identical_message_keys`（`src/infrastructure/i18n.rs`）で担保されている
/// ので、片方だけ読めばよい。
const REFERENCE_CATALOG: &str = "assets/i18n/en/nextfiler.ftl";

/// ftl のメッセージ ID を集める。
///
/// 属性（`  .attr = …`）と継続行は `=` の前が字下げされているので落ちる。term（`-id = …`）は
/// `fl!` から引けないので拾わない。
fn message_keys() -> BTreeSet<String> {
    let path = repo_root().join(REFERENCE_CATALOG);
    let src =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
    let mut out = BTreeSet::new();
    for line in src.lines() {
        let Some((head, _)) = line.split_once('=') else {
            continue;
        };
        // 行頭に空白があるものは属性・継続行。
        if head.trim_end() != head.trim() {
            continue;
        }
        let id = head.trim_end();
        if !id.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            continue;
        }
        out.insert(id.to_string());
    }
    out
}

// ---------------------------------------------------------------------------
// 走査
// ---------------------------------------------------------------------------

/// 期待値にキー文字列を書いてよい呼び出し。**i18n のキーを受け取る／返すものだけ**を名指しする。
///
/// `*_key` / `key_*` という**名前の形では判定しない**。リポジトリには i18n と無関係な同形の
/// 名前が多数あり（実測で `credential_key` 85・`contains_key` 51・`natural_key` 15・
/// `name_key` 32・`dir_key` 24・`key_of` 8 ほか）、形で許すと関係ない呼び出しが 1 つ混ざる
/// だけで [`asserts_about_a_key`] が真になり、同じアサーションの中の裸のキーを素通しする
/// （PR #1679 のレビュー指摘）。**除外は検出漏れ側へ倒れる**ので、増やすときは
/// 「ローダーの状態に依存しないか」を確かめてから足す。
///
/// 表記は「末尾 1 セグメント」か「末尾 2 セグメント」。`tr` のような短い名前は修飾込みで
/// 書く（`use` で裸に呼ぶと通らないが、そのときは修飾して書けばよい）。
const KEY_APIS: &[&str] = &[
    // 同じ解決経路（未初期化なら両辺ともキー、初期化済みなら両辺とも訳文）。
    "fl!",
    "i18n::tr",
    "i18n::tr_args",
    // 期待値を産出の前後 2 回引く述語（`src/infrastructure/i18n.rs`）。
    "i18n::resolved_like",
    // キーそのものを運ぶ・返す（ローダーを引かない）。
    "ErrorDetail::key",
    "ErrorDetail::key_with",
    "label_key",
    "message_key",
    "text_key",
];

/// 呼び出しのパス（`crate::fl!` / `ErrorDetail::key` / `label_key`）が [`KEY_APIS`] のどれかか。
fn is_key_api(path: &str) -> bool {
    let segments: Vec<&str> = path.rsplit("::").take(2).collect();
    let Some(last) = segments.first() else {
        return false;
    };
    if KEY_APIS.contains(last) {
        return true;
    }
    match segments.get(1) {
        Some(prev) => KEY_APIS.contains(&format!("{prev}::{last}").as_str()),
        None => false,
    }
}

/// パス付きの呼び出し名を構成しうるバイト（`crate::fl!` の `crate`・`::`・`!` を含む）。
fn is_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'!')
}

/// `at` の直前から遡って、`at` を囲んでいる関数／マクロ呼び出しのパスを返す。
///
/// `[` や `{` が先に開いていれば呼び出しではない（`vec!["…"]` の要素など）ので `None`。
fn enclosing_callee(masked: &str, at: usize) -> Option<&str> {
    let bytes = masked.as_bytes();
    let mut depth = 0usize;
    let mut i = at;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' if depth == 0 => {
                let path = callee_before(masked, i);
                return (!path.is_empty()).then_some(path);
            }
            b'[' | b'{' if depth == 0 => return None,
            b'(' | b'[' | b'{' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// `open`（開き括弧の位置）の直前にある呼び出しのパス。メソッド呼び出しは `.` で切れるので
/// `label_key` のように受け手を含まない形になる。
fn callee_before(text: &str, open: usize) -> &str {
    let bytes = text.as_bytes();
    let mut start = open;
    while start > 0 && is_path_byte(bytes[start - 1]) {
        start -= 1;
    }
    &text[start..open]
}

/// `masked` の中のアサーションマクロの引数範囲 `[開き括弧の次, 閉じ括弧)`。
///
/// マクロ名は「`assert` / `assert_eq` / `assert_ne` で終わる識別子」で見る（`debug_assert!` や
/// 将来の別名も同じ扱いになる）。区切りは `(` / `[` / `{` のどれでもよい。
fn assert_spans(masked: &str) -> Vec<(usize, usize)> {
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    for (bang, _) in masked.match_indices('!') {
        let mut start = bang;
        while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            start -= 1;
        }
        let name = &masked[start..bang];
        if !(name.ends_with("assert") || name.ends_with("assert_eq") || name.ends_with("assert_ne"))
        {
            continue;
        }
        let mut open = bang + 1;
        while open < bytes.len() && bytes[open].is_ascii_whitespace() {
            open += 1;
        }
        let close = match bytes.get(open) {
            Some(b'(') => matching(bytes, open, b'(', b')'),
            Some(b'[') => matching(bytes, open, b'[', b']'),
            Some(b'{') => matching(bytes, open, b'{', b'}'),
            _ => continue,
        };
        if let Some(close) = close {
            out.push((open + 1, close));
        }
    }
    out
}

/// `open` にある開き括弧に対応する閉じ括弧の位置。
fn matching(bytes: &[u8], open: usize, opener: u8, closer: u8) -> Option<usize> {
    let mut depth = 0usize;
    for (i, b) in bytes.iter().enumerate().skip(open) {
        if *b == opener {
            depth += 1;
        } else if *b == closer {
            // 対応が崩れているソース（マクロの中の裸のトークンなど）では諦める。
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// アサーション 1 つが「キーそのものを見ている」形か。
///
/// `assert_eq!(ErrorDetail::key("…").to_string(), "…")` のように、比べている値のほうがキーで
/// ある場合は期待値がキー文字列なのが正しい。呼び出し名で判定するので、「キー」という語を
/// 変数名やコメントに書いただけでは通らない。
fn asserts_about_a_key(masked: &str, span: (usize, usize)) -> bool {
    let text = &masked[span.0..span.1];
    text.match_indices('(')
        .any(|(at, _)| is_key_api(callee_before(text, at)))
}

/// 走査の集計。空回りガードに使う。
#[derive(Debug, Default)]
struct Tally {
    files: usize,
    asserts: usize,
    keys_in_asserts: usize,
}

/// 1 ファイルぶんの違反 `(行, キー)`。
fn violations_in(src: &str, keys: &BTreeSet<String>, tally: &mut Tally) -> Vec<(usize, String)> {
    let Lexed {
        masked, literals, ..
    } = lex(src);
    let spans = assert_spans(&masked);
    tally.asserts += spans.len();
    let mut out = Vec::new();
    for literal in &literals {
        if !keys.contains(&literal.value) {
            continue;
        }
        let Some(span) = spans
            .iter()
            .find(|(from, to)| (*from..*to).contains(&literal.start))
        else {
            continue;
        };
        tally.keys_in_asserts += 1;
        // 同じ解決経路（`fl!` / `tr`）か、キーを運ぶ API（`ErrorDetail::key`）の引数。
        if enclosing_callee(&masked, literal.start - 1).is_some_and(is_key_api) {
            continue;
        }
        // 比べている値のほうがキー（`label_key()` など）。
        if asserts_about_a_key(&masked, *span) {
            continue;
        }
        out.push((line_of(src, literal.start), literal.value.clone()));
    }
    out
}

// ---------------------------------------------------------------------------
// 1. 本題: リポジトリに違反が無いこと
// ---------------------------------------------------------------------------

#[test]
fn assertions_never_expect_a_bare_message_key() {
    let keys = message_keys();
    assert!(
        keys.len() >= 500,
        "{REFERENCE_CATALOG} から {} 件しかキーを読めていない。ftl の読み取りが壊れている",
        keys.len()
    );

    let mut tally = Tally::default();
    let mut report = String::new();
    let mut count = 0usize;

    for path in rust_files() {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        tally.files += 1;
        for (line, key) in violations_in(&src, &keys, &mut tally) {
            count += 1;
            report.push_str(&format!("  {}:{}  {:?}\n", rel(&path), line, key));
        }
    }

    assert!(
        count == 0,
        "アサーションの期待値に i18n のメッセージキーが直書きされている箇所が {count} 件ある。\n\
         `fl!` はローダー未初期化のときだけキーを返すので、同じテストバイナリの中で\n\
         `i18n::init` を呼ぶテストが先に走ると落ちる（テスト順に依存する = CI が緑でも安全でない）。\n\
         期待値も `crate::fl!(\"…\")` で作るか、キーを返す API（`*_key()`）と比べること:\n{report}"
    );

    // 空回り防止。走査器が壊れると「違反 0 件」で緑のまま倒れる。下限は #1663 の実測
    // （ファイル 610 / アサーション 12240 / アサーション内のキー 51）から取った、通常の
    // 増減では割らない値。
    assert!(
        tally.files >= 400,
        "走査した .rs が {} 件しかない。走査の起点が壊れている",
        tally.files
    );
    assert!(
        tally.asserts >= 8000,
        "アサーションが {} 件しか取れていない。マクロの検出が壊れている",
        tally.asserts
    );
    assert!(
        tally.keys_in_asserts >= 30,
        "アサーションの中のキーが {} 件しか見つからない。キー集合か走査が壊れている",
        tally.keys_in_asserts
    );
}

// ---------------------------------------------------------------------------
// 2. 走査器そのものの固定
// ---------------------------------------------------------------------------
//
// 実コードだけを相手にすると、何も見つけられなくなった状態と「違反が無い」状態を区別できない。
//
// フィクスチャは `format!` でソース片を組み立てる。アサーションを直に書くと、このファイル自身が
// 上の `assertions_never_expect_a_bare_message_key` に引っかかる（キーはアサーションの外の
// 定数として持つ）。

/// フィクスチャに使う実在のキー。アサーションの外に置く（上の注記）。
const KEY: &str = "tree-section-wsl";

fn violations(src: &str) -> Vec<String> {
    let keys = message_keys();
    let mut tally = Tally::default();
    violations_in(src, &keys, &mut tally)
        .into_iter()
        .map(|(_, key)| key)
        .collect()
}

#[test]
fn the_catalog_supplies_the_fixture_key() {
    // フィクスチャのキーが実在しなくなると、以下の検査が揃って空回りする。
    assert!(message_keys().contains(KEY), "{KEY} がカタログに無い");
}

#[test]
fn the_scanner_flags_a_bare_key_expectation() {
    let src = format!(r#"assert_eq!(label, "{KEY}");"#);
    assert_eq!(violations(&src), vec![KEY.to_string()]);
}

#[test]
fn the_scanner_flags_a_key_inside_a_collection_expectation() {
    // 起票時の形。`vec![…]` の要素は呼び出しの引数ではないので、囲みを辿るだけでは
    // 見逃しうる。
    let src = format!(r#"assert_eq!(labels, vec!["{KEY}", "Ubuntu", "home"]);"#);
    assert_eq!(violations(&src), vec![KEY.to_string()]);
}

#[test]
fn the_scanner_flags_a_key_wrapped_in_some() {
    let src = format!(r#"assert_eq!(label.as_deref(), Some("{KEY}"));"#);
    assert_eq!(
        violations(&src),
        vec![KEY.to_string()],
        "`Some(…)` は解決経路ではない"
    );
}

#[test]
fn the_scanner_ignores_an_expectation_resolved_through_the_same_path() {
    // 直したあとの形。未初期化なら両辺ともキー、初期化済みなら両辺とも訳文になる。
    let src = format!(r#"assert_eq!(label, Some(crate::fl!("{KEY}")));"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_an_assertion_about_the_key_itself() {
    // `ErrorDetail` の `Display` はキーをそのまま書く（ローダーを引かない）。期待値が
    // キー文字列なのが正しい。
    let src = format!(r#"assert_eq!(ErrorDetail::key("{KEY}").to_string(), "{KEY}");"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_an_assertion_about_a_key_returning_api() {
    let src = format!(r#"assert_eq!(format.label_key(), "{KEY}");"#);
    assert_eq!(violations(&src), Vec::<String>::new());
    let src = format!(r#"assert_eq!(detail, ErrorDetail::key_with("{KEY}", args));"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_an_expectation_checked_by_the_two_sample_predicate() {
    // `i18n::resolved_like` は期待値を産出の前後 2 回引く（`src/infrastructure/i18n.rs`）。
    let src = format!(r#"assert!(i18n::resolved_like("{KEY}", || produce()).is_ok());"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_key_api_check_does_not_match_unrelated_key_shaped_names() {
    // 除外は検出漏れ側へ倒れる。リポジトリに多数ある i18n と無関係な `*_key` / `key_*` は
    // 通してはならない（PR #1679 のレビュー指摘）。
    for callee in [
        "natural_key",
        "credential_key",
        "name_key",
        "dir_key",
        "keys_of",
        "key_of",
        "key_msg",
    ] {
        let src = format!(r#"assert_eq!({callee}(x), "{KEY}");"#);
        assert_eq!(
            violations(&src),
            vec![KEY.to_string()],
            "{callee} を i18n のキー API として通している"
        );
    }
    // 同じアサーションの中に無関係な `*_key` が混ざっても素通ししない。
    let src = format!(r#"assert_eq!(map.contains_key(x), true, "{KEY}");"#);
    assert_eq!(violations(&src), vec![KEY.to_string()]);
}

#[test]
fn the_key_api_check_needs_the_qualifier_for_short_names() {
    // `tr` のような短い名前は修飾込みでしか通らない（`attr` 等との取り違えを避ける）。
    let src = format!(r#"assert_eq!(label, i18n::tr("{KEY}"));"#);
    assert_eq!(violations(&src), Vec::<String>::new());
    let src = format!(r#"assert_eq!(label, crate::infrastructure::i18n::tr("{KEY}"));"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_keys_outside_assertions() {
    // ftl を直読みするカタログ検査と、キーを運ぶ構造体リテラル。
    let src = format!(r#"for key in ["{KEY}"] {{ check(key); }}"#);
    assert_eq!(violations(&src), Vec::<String>::new());
    let src = format!(r#"ViewPlaceholder::Error {{ key: "{KEY}", args: vec![] }}"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_strings_that_are_not_keys() {
    // 接頭辞（同名のメッセージは無い）と、訳文そのもの。
    let src = r#"assert_eq!(label, "tree-section-"); assert_eq!(label, "WSL");"#;
    assert_eq!(violations(src), Vec::<String>::new());
}

#[test]
fn the_scanner_ignores_assertions_inside_comments() {
    // doc コメントに直った形／直す前の形を例として書けること。潰さないと、このモジュールの
    // 説明そのものが違反として挙がる。
    let src = format!("/// assert_eq!(label, \"{KEY}\");\nfn f() {{}}");
    assert_eq!(violations(&src), Vec::<String>::new());
}

#[test]
fn the_span_finder_covers_the_assertion_macros() {
    for macro_name in ["assert", "assert_eq", "assert_ne", "debug_assert"] {
        let src = format!(r#"{macro_name}!(label == "{KEY}");"#);
        assert_eq!(
            violations(&src),
            vec![KEY.to_string()],
            "{macro_name}! を見ていない"
        );
    }
    // アサーションでない呼び出しは対象外（`fl!` で引くのが正しい形なので、ここを
    // 拾うと実装コードが軒並み違反になる）。
    let src = format!(r#"let label = crate::fl!("{KEY}");"#);
    assert_eq!(violations(&src), Vec::<String>::new());
}
