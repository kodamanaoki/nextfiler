//! `fl!` / `i18n::tr` を本体で使うテストは、同じ本体で `init_i18n()` を呼ぶ（#2652 の続き）。
//!
//! # なぜ機械で押さえるか
//!
//! 未初期化の `fl!` はメッセージキーをそのまま返し、`i18n::LOADER` はプロセス全体で 1 つ。
//! `tests/i18n_key_expectation_test.rs`（#1663）は「期待値を `fl!` で作れば、未初期化なら
//! 両辺ともキー、初期化済みなら両辺とも訳文になる」として `fl!` 同士の比較を通している。
//! ところが**両辺を解決する時刻は違う**。製品コードがテスト内で文言を作った後、期待値の
//! `fl!` を評価するまでの間に、並行する別テストが初期化を済ませると、左辺はキー・右辺は
//! 訳文になって落ちる。単独実行では両辺ともキーで一致するので緑のまま（何も検証していない）。
//!
//! 実際に `command_handler::tests::lift_contents_confirms_regardless_of_settings_and_submits_a_move`
//! がフル `--lib` でまれに `left: "confirm-lift-title" right: "引き上げの確認"` で落ちた。
//! 同じ形を src 全体で数えると 88 本あり（うち 1 本は直した当日に並行マージで入った）、
//! 規約を書くだけでは同じ確率で戻るので、書き方のほうを縛る。
//!
//! # 縛りの形
//!
//! `src/` の `#[test]` / `#[tokio::test]` 関数の本体に、解決の呼び出し（[`RESOLVERS`]）が
//! 現れるなら、同じ本体に `init_i18n(` が現れるか、同じファイルで `init_i18n(` を本体に持つ
//! 関数（各モジュールの `setup()` など）を呼んでいること。コメントと文字列リテラルは潰して
//! 読む（`tests/common/mod.rs` の `lex`）。
//!
//! # この検査だけでは足りないところ
//!
//! - **ヘルパー経由**。テストモジュール内のヘルパーが `fl!` を呼び、テスト本体はそれを呼ぶだけ
//!   の形は見ない。導入時に src 全体を推移的に数えたところ、該当は文言を入力として渡すだけで
//!   比較しないもの（`file_ops_properties.rs` の `timestamp_target`）しかなかった。
//! - **期待値を literal で書く形**（`"引き上げの確認"`）。これは単独実行で落ちるので見つかる。

mod common;
use common::{lex, line_of, rel, rust_files};

/// 本体に現れたら初期化を要する呼び出し（`lex` で潰した後のソースで探す）。
const RESOLVERS: [&str; 3] = ["fl!(", "i18n::tr(", "i18n::tr_args("];

/// 初期化の目印。
const INIT: &str = "init_i18n(";

/// テスト属性の目印。`#[tokio::test(flavor = …)]` も前方一致で拾う。
const TEST_ATTRS: [&str; 2] = ["#[test]", "#[tokio::test"];

/// 潰したソース中の関数 1 つ。
struct Func<'a> {
    /// `fn` の位置（バイト）。
    at: usize,
    name: String,
    /// 本体（`{` から対応する `}` の手前まで）。
    body: &'a str,
}

/// `masked` の `fn` を位置順に拾う。`at` の直後で最初の `fn ` を対象とし、宣言だけ（`;` が
/// 先に来る）のものは飛ばす。
fn functions(masked: &str) -> Vec<Func<'_>> {
    let mut out = Vec::new();
    for (fn_at, _) in masked.match_indices("fn ") {
        // 識別子の一部（`async_fn ` など）は関数の宣言ではない。
        let prev = masked[..fn_at].chars().next_back();
        if prev.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let name: String = masked[fn_at + 3..]
            .trim_start()
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let rest = &masked[fn_at..];
        let (Some(rel_open), semi) = (rest.find('{'), rest.find(';')) else {
            continue;
        };
        if semi.is_some_and(|s| s < rel_open) {
            continue;
        }
        let open = fn_at + rel_open;
        let mut depth = 0usize;
        let mut close = masked.len();
        for (i, b) in masked.bytes().enumerate().skip(open) {
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = i;
                        break;
                    }
                }
                _ => {}
            }
        }
        out.push(Func {
            at: fn_at,
            name,
            body: &masked[open..close],
        });
    }
    out
}

/// `body` が `name(` を呼んでいるか（`other_name(` の後方一致は除く）。
fn calls(body: &str, name: &str) -> bool {
    let needle = format!("{name}(");
    body.match_indices(&needle).any(|(at, _)| {
        !body[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// `src` の中で、解決を使いながら初期化しないテスト関数の `(行番号, 関数名)`。
///
/// 同じファイルの `setup()` のような**初期化を本体に持つ関数**を呼んでいれば初期化済みと
/// みなす（1 段だけ。初期化するヘルパーを更に包む形は見ない）。
fn offenders(src: &str) -> Vec<(usize, String)> {
    let masked = lex(src).masked;
    let funcs = functions(&masked);
    let initializers: Vec<&str> = funcs
        .iter()
        .filter(|f| f.body.contains(INIT))
        .map(|f| f.name.as_str())
        .collect();
    let mut tests: Vec<usize> = TEST_ATTRS
        .iter()
        .flat_map(|a| masked.match_indices(a).map(|(at, _)| at))
        .filter_map(|at| funcs.iter().position(|f| f.at > at))
        .collect();
    tests.sort_unstable();
    tests.dedup();

    tests
        .into_iter()
        .map(|i| &funcs[i])
        .filter(|f| RESOLVERS.iter().any(|r| f.body.contains(r)))
        .filter(|f| !f.body.contains(INIT) && !initializers.iter().any(|n| calls(f.body, n)))
        .map(|f| (line_of(src, f.at), f.name.clone()))
        .collect()
}

#[test]
fn tests_that_resolve_messages_initialize_i18n_first() {
    let mut report = Vec::new();
    for path in rust_files() {
        let r = rel(&path);
        if !r.starts_with("src/") {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        for (line, name) in offenders(&text) {
            report.push(format!("  {r}:{line} {name}"));
        }
    }
    assert!(
        report.is_empty(),
        "fl! / i18n::tr を使うのに i18n を初期化しないテストがある（実行順で落ちる）:\n{}\n\
         本体の先頭で `crate::tests::i18n::init_i18n();` を呼ぶ。",
        report.join("\n")
    );
}

#[test]
fn detects_a_test_that_resolves_without_init() {
    let src = "#[test]\nfn a() {\n    assert_eq!(x(), crate::fl!(\"k\"));\n}\n";
    assert_eq!(offenders(src), vec![(2, "a".to_string())]);
}

#[test]
fn passes_a_test_that_initializes() {
    let src = "#[test]\nfn a() {\n    crate::tests::i18n::init_i18n();\n    assert_eq!(x(), crate::fl!(\"k\"));\n}\n";
    assert!(offenders(src).is_empty());
}

#[test]
fn passes_a_test_that_initializes_through_a_local_setup_helper() {
    // `setup()` が初期化を持つので通る。名前の後方一致（`my_setup(`）では通さない。
    let src = "fn setup() { crate::tests::i18n::init_i18n(); }\nfn my_setup() {}\n\
               #[test]\nfn a() { setup(); let _ = crate::fl!(\"k\"); }\n\
               #[test]\nfn b() { my_setup(); let _ = crate::fl!(\"k\"); }\n";
    assert_eq!(offenders(src), vec![(6, "b".to_string())]);
}

#[test]
fn sees_tokio_tests_qualified_tr_and_stacked_attributes() {
    let src = "#[tokio::test(flavor = \"multi_thread\")]\n#[ignore]\nasync fn a() {\n    let _ = i18n::tr(\"k\");\n}\n\
               #[test]\nfn b() { let _ = crate::infrastructure::i18n::tr_args(\"k\", &[]); }\n";
    assert_eq!(
        offenders(src),
        vec![(3, "a".to_string()), (7, "b".to_string())]
    );
}

#[test]
fn ignores_non_tests_comments_strings_and_the_next_function() {
    // テストでない関数・コメント・文字列の中の `fl!(` は数えない。本体の範囲は対応する
    // `}` で閉じ、後続の関数の `fl!` を前のテストへ数え込まない（文字列中の `}` も無視）。
    let src = "fn helper() -> String { crate::fl!(\"k\") }\n\
               #[test]\nfn a() {\n    // crate::fl!(\"k\")\n    let _ = \"}} crate::fl!(\";\n}\n\
               fn after() { crate::fl!(\"k\"); }\n";
    assert!(offenders(src).is_empty());
}
