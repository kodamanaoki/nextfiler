//! `fl!` / `tr` を本体で使うテストは、それより前に `init_i18n()` を呼ぶ（#2652 の続き）。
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
//! 同じ形を src 全体で数えると 90 本あり（うち 1 本は直した当日に並行マージで入った）、
//! 規約を書くだけでは同じ確率で戻るので、書き方のほうを縛る。
//!
//! # 縛りの形
//!
//! `src/` と `tests/` の `#[test]` / `#[tokio::test]` 関数の本体で、最初の解決の呼び出し
//! （`fl!(` と、修飾の有無を問わない `tr(` / `tr_args(`）より**前に**、次のどちらかが現れること。
//!
//! - `init_i18n(` の呼び出し（結合テストは `nextfiler::tests::i18n::init_i18n()`。#2656）
//! - 同じファイルで初期化を本体に持つ関数（各モジュールの `setup()` など）の呼び出し。
//!   初期化関数を呼ぶ関数も初期化関数とみなし、推移的に辿る（`tests/window_state_test.rs` の
//!   `setup_window_state` → `setup_window_state_with_notifier` → `init_i18n` の 2 段）
//!
//! # ロケールを専有する結合テスト
//!
//! `change_language(` を呼ぶ `tests/` のファイルは順序の検査から外す。そこでは未初期化から
//! 始めることや言語を切り替えること自体が検査の対象で（`i18n_resolved_like_test.rs` は
//! `None → Some` の遷移を見る）、先に `init_i18n` を呼ぶと検査が成り立たない。代わりに
//! **`#[test]` がちょうど 1 本**であることを要求する。結合テストはファイルごとに別プロセス
//! なので、1 本なら言語を切り替えても並行する相手がいない。2 本目を足すと、同じプロセスで
//! 並行に走る相手の読む言語を横から変える（#2656 の時点で 3 ファイルとも 1 本）。
//!
//! 本体には入れ子の関数・クロージャも含む（期待値を引く `keys_of` のような入れ子関数が
//! 本体の中にあれば、その `tr(` も数える）。コメントと文字列リテラルは潰して読む
//! （`tests/common/mod.rs` の `lex`）。関数の切り出しは `tests/common/fn_scan.rs` と別系統で、
//! あちらは `src/presentation` の製品コードだけを読む（テストを読まない）ので共有しない。
//!
//! # この検査だけでは足りないところ
//!
//! - **本体の外のヘルパー経由**。テストモジュールのヘルパー関数が `fl!` を呼び、テスト本体は
//!   それを呼ぶだけの形は見ない。導入時に数えた該当は、文言を入力として渡すだけで比較しない
//!   もの（`file_ops_properties.rs` の `timestamp_target`）だけだった。
//! - **期待値を literal で書く形**（`"引き上げの確認"`）。これは単独実行で落ちるので見つかる。
//! - **名前だけで照合する**。初期化関数は同じファイルの関数名で辿り、同名の別関数（別モジュールの
//!   `setup`）や `path::name(` の呼び出しを区別しない。推移的に辿るぶん、取り違えは連鎖の各段で
//!   起こりうる（通す側に倒れる）。

mod common;
use common::{lex, line_of, rel, rust_files};

/// 解決の呼び出し。`tr(` / `tr_args(` は `i18n::` の有無を問わない（`use … i18n::tr;` の後の
/// 修飾なし呼び出しが実在する）。`tr` / `tr_args` という名の関数は i18n にしか無い。
const RESOLVER_MACRO: &str = "fl!(";
const RESOLVER_FNS: [&str; 2] = ["tr", "tr_args"];

/// 初期化の関数名。
const INIT: &str = "init_i18n";

/// ロケールを切り替える関数名。これを呼ぶ結合テストのファイルはローダーを専有する。
const SWITCH: &str = "change_language";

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

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `masked` の `fn` を位置順に拾う。宣言だけ（括弧の外で `;` が `{` より先に来る）のものは
/// 飛ばす。シグネチャ内の `[u8; 4]` の `;` は括弧の中なので宣言扱いしない。
fn functions(masked: &str) -> Vec<Func<'_>> {
    let mut out = Vec::new();
    for (fn_at, _) in masked.match_indices("fn ") {
        // 識別子の一部（`async_fn ` など）は関数の宣言ではない。
        if masked[..fn_at].chars().next_back().is_some_and(is_ident) {
            continue;
        }
        let name: String = masked[fn_at + 3..]
            .trim_start()
            .chars()
            .take_while(|c| is_ident(*c))
            .collect();
        if name.is_empty() {
            // `macro_rules!` の中の `fn $name()` など。名前で呼び出しを照合できない。
            continue;
        }
        let mut depth = 0i32;
        let mut open = None;
        for (i, b) in masked.bytes().enumerate().skip(fn_at) {
            match b {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b';' if depth == 0 => break,
                b'{' if depth == 0 => {
                    open = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(open) = open else {
            continue;
        };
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

/// `body` で関数 `name` を呼ぶ最初の位置。`other_name(` の後方一致とメソッド呼び出し
/// （`.name(`）は除く。`path::name(` は関数呼び出しとして数える。
fn first_call(body: &str, name: &str) -> Option<usize> {
    let needle = format!("{name}(");
    body.match_indices(&needle).map(|(at, _)| at).find(|&at| {
        !body[..at]
            .chars()
            .next_back()
            .is_some_and(|c| is_ident(c) || c == '.')
    })
}

/// 本体で最初に文言を解決する位置。
fn first_resolve(body: &str) -> Option<usize> {
    let macro_at = body
        .find(RESOLVER_MACRO)
        .filter(|&at| !body[..at].chars().next_back().is_some_and(is_ident));
    RESOLVER_FNS
        .iter()
        .filter_map(|n| first_call(body, n))
        .chain(macro_at)
        .min()
}

/// 初期化とみなす関数名。`init_i18n` に、本体で初期化関数を呼ぶ同じファイルの関数を
/// 不動点まで足す（ヘルパーを何段包んでも辿る）。
fn initializers<'a>(funcs: &'a [Func<'a>]) -> Vec<&'a str> {
    let mut names = vec![INIT];
    loop {
        let before = names.len();
        for f in funcs {
            if !names.contains(&f.name.as_str())
                && names.iter().any(|n| first_call(f.body, n).is_some())
            {
                names.push(f.name.as_str());
            }
        }
        if names.len() == before {
            return names;
        }
    }
}

/// テスト属性の直後にある関数の、`funcs` 内の位置（昇順・重複なし。属性を重ねても 1 本）。
fn test_indices(masked: &str, funcs: &[Func<'_>]) -> Vec<usize> {
    let mut tests: Vec<usize> = TEST_ATTRS
        .iter()
        .flat_map(|a| masked.match_indices(a).map(|(at, _)| at))
        .filter_map(|at| funcs.iter().position(|f| f.at > at))
        .collect();
    tests.sort_unstable();
    tests.dedup();
    tests
}

/// `src` の中で、文言を解決するより前に初期化しないテスト関数の `(行番号, 関数名)`。
fn offenders(src: &str) -> Vec<(usize, String)> {
    let masked = lex(src).masked;
    let funcs = functions(&masked);
    let initializers = initializers(&funcs);

    test_indices(&masked, &funcs)
        .into_iter()
        .map(|i| &funcs[i])
        .filter(|f| {
            let Some(resolve) = first_resolve(f.body) else {
                return false;
            };
            let init = initializers
                .iter()
                .filter_map(|n| first_call(f.body, n))
                .min();
            !init.is_some_and(|at| at < resolve)
        })
        .map(|f| (line_of(src, f.at), f.name.clone()))
        .collect()
}

/// ロケールを切り替える（`change_language(` を呼ぶ）ファイルなら、そのテスト関数の
/// `(行番号, 関数名)`。切り替えないファイルなら `None`。
fn locale_owner_tests(src: &str) -> Option<Vec<(usize, String)>> {
    let masked = lex(src).masked;
    first_call(&masked, SWITCH)?;
    let funcs = functions(&masked);
    Some(
        test_indices(&masked, &funcs)
            .into_iter()
            .map(|i| (line_of(src, funcs[i].at), funcs[i].name.clone()))
            .collect(),
    )
}

/// 走査する `(リポジトリ相対パス, 本文)`。lib テスト（`src/`）と結合テスト（`tests/`）。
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
fn tests_that_resolve_messages_initialize_i18n_first() {
    let mut report = Vec::new();
    for (r, text) in scanned_files() {
        if r.starts_with("tests/") && locale_owner_tests(&text).is_some() {
            // ロケールを専有するファイル。本数は下の検査が見る。
            continue;
        }
        for (line, name) in offenders(&text) {
            report.push(format!("  {r}:{line} {name}"));
        }
    }
    assert!(
        report.is_empty(),
        "fl! / tr を使うのに、それより前に i18n を初期化しないテストがある（実行順で落ちる）:\n{}\n\
         本体の先頭で `crate::tests::i18n::init_i18n();`（結合テストは \
         `nextfiler::tests::i18n::init_i18n();`）を呼ぶ。",
        report.join("\n")
    );
}

#[test]
fn a_test_file_that_switches_the_locale_has_a_single_test() {
    let mut owners = 0;
    let mut report = Vec::new();
    for (r, text) in scanned_files() {
        if !r.starts_with("tests/") {
            continue;
        }
        let Some(tests) = locale_owner_tests(&text) else {
            continue;
        };
        owners += 1;
        if tests.len() != 1 {
            let names: Vec<String> = tests
                .iter()
                .map(|(l, n)| format!("{n}（{l} 行）"))
                .collect();
            report.push(format!("  {r}: {} 本 [{}]", tests.len(), names.join(", ")));
        }
    }
    // 走査が空回りしていないこと（導入時は 3 ファイル）。
    assert!(
        owners > 0,
        "change_language を呼ぶ結合テストが 1 つも見つからない"
    );
    assert!(
        report.is_empty(),
        "change_language を呼ぶ結合テストのファイルに、#[test] が 1 本でないものがある:\n{}\n\
         同じプロセスで並行に走る他のテストの読む言語を横から変える。1 本にまとめるか別ファイルへ分ける。",
        report.join("\n")
    );
}

#[test]
fn passes_a_test_that_initializes_through_a_wrapped_helper() {
    // `outer` → `middle` → `inner` → `init_i18n` の連鎖（window_state_test.rs の setup の形）は
    // 通す。呼ぶ側を先に定義しておくので、1 回の走査で止めると `outer` を拾えずに落ちる。
    // 初期化に届かないヘルパーの包み（`plain` → `nothing`）は通さない。
    let src = "fn outer() { middle(); }\nfn middle() { inner(); }\n\
               fn inner() { nextfiler::tests::i18n::init_i18n(); }\n\
               fn plain() { nothing(); }\nfn nothing() {}\n\
               #[test]\nfn a() { outer(); let _ = nextfiler::fl!(\"k\"); }\n\
               #[test]\nfn b() { plain(); let _ = nextfiler::fl!(\"k\"); }\n";
    assert_eq!(offenders(src), vec![(9, "b".to_string())]);
}

#[test]
fn a_file_that_switches_the_locale_lists_its_tests() {
    let one = "#[test]\nfn a() { i18n::change_language(Some(\"en\".into())); }\nfn helper() {}\n";
    assert_eq!(locale_owner_tests(one), Some(vec![(2, "a".to_string())]));
    let two = "#[test]\nfn a() { i18n::change_language(None); }\n\
               #[test]\n#[ignore]\nfn b() {}\n";
    assert_eq!(
        locale_owner_tests(two),
        Some(vec![(2, "a".to_string()), (5, "b".to_string())])
    );
    // コメント・文字列の中の名前と、メソッド呼び出しは切り替えとみなさない。
    let none = "// change_language(\n#[test]\nfn a() { let _ = \"change_language(\"; x.change_language(); }\n";
    assert_eq!(locale_owner_tests(none), None);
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
fn an_init_after_the_first_resolve_does_not_count() {
    // 期待値を引いた後で初期化しても競争は残る。
    let src = "#[test]\nfn a() {\n    let e = crate::fl!(\"k\");\n    crate::tests::i18n::init_i18n();\n}\n";
    assert_eq!(offenders(src), vec![(2, "a".to_string())]);
}

#[test]
fn passes_a_test_that_initializes_through_a_local_setup_helper() {
    // `setup()` が初期化を持つので通る。名前の後方一致（`my_setup(`）とメソッド呼び出し
    // （`x.setup(`）では通さない。
    let src = "fn setup() { crate::tests::i18n::init_i18n(); }\nfn my_setup() {}\n\
               #[test]\nfn a() { setup(); let _ = crate::fl!(\"k\"); }\n\
               #[test]\nfn b() { my_setup(); let _ = crate::fl!(\"k\"); }\n\
               #[test]\nfn c() { x.setup(); let _ = crate::fl!(\"k\"); }\n";
    assert_eq!(
        offenders(src),
        vec![(6, "b".to_string()), (8, "c".to_string())]
    );
}

#[test]
fn sees_unqualified_tr_inside_a_nested_fn() {
    // `use … i18n::tr;` の後の修飾なし `tr(`。期待値を入れ子関数で引く形（cheat_sheet.rs の
    // `keys_of`）も本体の一部として数える。`.tr(` のメソッドや `str(` は数えない。
    let src = "#[test]\nfn a() {\n    fn keys_of(l: &str) -> String { tr(l) }\n    keys_of(\"k\");\n}\n\
               #[test]\nfn b() { let _ = x.tr(\"k\"); let _ = to_str(\"k\"); }\n";
    assert_eq!(offenders(src), vec![(2, "a".to_string())]);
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
fn a_semicolon_in_the_signature_does_not_shift_the_test_to_the_next_fn() {
    // `-> [u8; 4]` の `;` を宣言の終わりと読むと、属性が次の関数へずれて取り違える。
    let src = "#[test]\nfn a() -> [u8; 4] {\n    let _ = crate::fl!(\"k\");\n    [0; 4]\n}\n\
               fn b() { crate::tests::i18n::init_i18n(); }\n";
    assert_eq!(offenders(src), vec![(2, "a".to_string())]);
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
