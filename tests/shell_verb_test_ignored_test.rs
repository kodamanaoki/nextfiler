//! **シェルの verb を実行するテストは `#[ignore]`（手動実行）に置く**（#2683）。
//!
//! `IContextMenu::InvokeCommand` による verb の実行（ごみ箱の `undelete` / `delete`）は、シェルの
//! 進捗集約（class `OperationStatusWindow`、タイトル「N% 完了」「N 件の実行中のアクション」）へ
//! 登録される。`IFileOperation` なら `FOF_SILENT` で窓の生成ごと止まるが、verb には同じ働きの
//! フラグが無い——`CMIC_MASK_FLAG_NO_UI` / `+ CMIC_MASK_NOASYNC` / `CMINVOKECOMMANDINFOEX` の
//! 3 通りとも無効（#1922 で実測）。別デスクトップへ移したスレッドから叩いても、窓はシェル自身の
//! スレッドが既定のデスクトップに作る（#2683 で実測）。だから既定の `cargo test` に置くと、
//! 実行のたびに**開発者の画面へ進捗窓が出る**。
//!
//! #1922 の後も 4 本が残っていて、フル `cargo test` 1 回で窓が 1 個出ていた。#2683 でそれを
//! 0 本にした。この検査はその 0 本を守る——ここが無いと「verb を叩くテストを足すとき数を更新
//! する」という doc の約束だけが残り、破られても何も起きない。
//!
//! # 何を数えるか
//!
//! `#[test]` / `#[tokio::test]` 関数の本体に、verb の実行へ直接届く関数（[`VERB_ENTRIES`]）の
//! **呼び出し**があること。関数呼び出し・メソッド呼び出し・マクロの引数（`assert!(restore_items(..).1.is_ok())`）
//! のどれで書いても拾う。識別子は**完全一致**で見るので、`request_restore_items`（ジョブの投入）
//! や `handle_restore_items`（コントローラー）は当たらない——それらをモックで通すテストは verb に
//! 届かない。
//!
//! # 拾えないもの
//!
//! 呼び出しを遡らない。テストが自前のヘルパー関数を経由して verb を叩く形はすり抜ける。
//! 関数を値として渡す形（`.map(restore_items)`）と、`macro_rules!` が生成する `#[test]` も
//! 拾わない。逆に、`MockFileSystem` に対して `fs.restore_items(..)` を直に呼ぶテストは verb に
//! 届かないのに赤くなる——そのときは呼び出しを `request_restore_items` などの入口側へ寄せるか、
//! この検査に除外を足す（どちらも現時点では該当なし）。
//! 画面に出たかどうかの最終判定は、可視窓の監視つきでフル `cargo test` を回す実測である
//! （#2683 の PR 本文）。

mod common;
use common::{rel, rust_files};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::visit::Visit;

/// verb の実行へ直接届く関数（`src/infrastructure/local_filesystem/shell_action.rs`）。
///
/// `restore_items` / `restore_all_items` は `undelete`、`delete_recycle_bin_items` は `delete`。
/// 下の 3 つはそれらが使う内部関数。`LocalFileSystem` / `ShellFileSystem` の同名メソッドも
/// そのまま委譲するので、メソッド呼び出しの形でも同じ扱いになる。
const VERB_ENTRIES: &[&str] = &[
    "restore_items",
    "restore_all_items",
    "delete_recycle_bin_items",
    "invoke_undelete",
    "invoke_delete",
    "invoke_verb",
];

/// `src` の中で、`#[ignore]` を持たない `#[test]` 関数が verb の実行を呼んでいる箇所
/// （`(行, 関数名, 呼んだ名前)`）。
fn unignored_verb_calls(src: &str) -> Vec<(usize, String, String)> {
    let file = syn::parse_file(src).unwrap_or_else(|e| panic!("構文解析できない: {e}"));
    let mut finder = TestFns { out: Vec::new() };
    finder.visit_file(&file);
    finder.out
}

struct TestFns {
    out: Vec<(usize, String, String)>,
}

/// テスト属性か——`#[test]` も `#[tokio::test]` も拾うため、**経路の最後の成分**で見る
/// （`is_ident` は 1 成分の経路にしか当たらず、`tokio::test` を黙って検査の外へ落とす）。
fn is_test_fn(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .any(|a| a.path().segments.last().is_some_and(|s| s.ident == "test"))
}

fn is_ignored(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| a.path().is_ident("ignore"))
}

impl<'ast> Visit<'ast> for TestFns {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if is_test_fn(&node.attrs) && !is_ignored(&node.attrs) {
            let mut calls = Calls { out: Vec::new() };
            calls.visit_block(&node.block);
            for (line, name) in calls.out {
                self.out.push((line, node.sig.ident.to_string(), name));
            }
        }
        syn::visit::visit_item_fn(self, node);
    }
}

/// 本体の中の呼び出しを集める。
struct Calls {
    out: Vec<(usize, String)>,
}

impl Calls {
    fn hit(&mut self, ident: &proc_macro2::Ident) {
        let name = ident.to_string();
        if VERB_ENTRIES.contains(&name.as_str()) {
            self.out.push((ident.span().start().line, name));
        }
    }

    /// マクロの引数は式として解析されないので、トークン列を見る——識別子の直後に `( … )` が
    /// 続く形を呼び出しとして拾う。
    fn scan_tokens(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        for (i, token) in tokens.iter().enumerate() {
            match token {
                TokenTree::Ident(ident) => {
                    if let Some(TokenTree::Group(g)) = tokens.get(i + 1)
                        && g.delimiter() == Delimiter::Parenthesis
                    {
                        self.hit(ident);
                    }
                }
                TokenTree::Group(g) => self.scan_tokens(g.stream()),
                _ => {}
            }
        }
    }
}

impl<'ast> Visit<'ast> for Calls {
    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let syn::Expr::Path(p) = &*node.func
            && let Some(last) = p.path.segments.last()
        {
            self.hit(&last.ident);
        }
        syn::visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        self.hit(&node.method);
        syn::visit::visit_expr_method_call(self, node);
    }

    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        self.scan_tokens(node.tokens.clone());
    }
}

/// 既定の `cargo test` で走るテストが、シェルの verb を 1 本も実行しないこと。
#[test]
fn every_test_that_invokes_a_shell_verb_is_ignored() {
    let mut offenders = Vec::new();
    for path in rust_files() {
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        for (line, test, name) in unignored_verb_calls(&src) {
            offenders.push(format!(
                "  {}:{line} `{test}` が `{name}` を呼ぶ",
                rel(&path)
            ));
        }
    }

    assert!(
        offenders.is_empty(),
        "既定で走るテストがシェルの verb を実行している（#2683）:\n{}\n\
         verb の実行はシェルの進捗窓（OperationStatusWindow）を出し、抑止する手段が無い。\n\
         突き合わせまでを既定のテストに残し、実 verb を叩く部分は\n\
         `#[ignore = \"シェルの進捗窓（OperationStatusWindow）が出るため手動実行（#2683）\"]` の\n\
         テストへ分ける（例: `shell_action::live_shell_tests::the_undelete_verb_restores_a_plain_and_a_lone_surrogate_row`）。",
        offenders.join("\n")
    );
}

/// 走査器が、禁じた形を書き方によらず拾い、許した形を拾わないこと。
///
/// 上の検査は「違反が無い」しか言わないので、走査器が何も拾わなくなっても緑のままになる。
#[test]
fn the_scanner_separates_verb_calls_from_the_allowed_forms() {
    let src = r#"
        #[test]
        fn direct() { let _ = restore_items(&paths, None); }

        #[test]
        fn qualified() { let _ = shell_action::restore_items(&paths, None); }

        #[test]
        fn method() { let _ = fs.delete_recycle_bin_items(&paths, None); }

        #[test]
        fn in_a_macro() { assert!(restore_all_items(None).1.is_ok()); }

        #[tokio::test]
        async fn async_test() { let _ = fs.restore_items(&paths, None); }

        #[test]
        #[ignore = "manual"]
        fn ignored() { let _ = restore_items(&paths, None); }

        #[test]
        fn through_the_job_manager() { jm.request_restore_items(paths, fs, hwnd); }

        #[test]
        fn through_the_controller() { handle_restore_items(&mut state, hwnd); }

        #[test]
        fn mentions_it_in_a_string() { let _ = "restore_items(paths)"; }

        fn not_a_test() { let _ = restore_items(&paths, None); }
    "#;

    let found: Vec<(String, String)> = unignored_verb_calls(src)
        .into_iter()
        .map(|(_, test, name)| (test, name))
        .collect();
    let expected: Vec<(String, String)> = [
        ("direct", "restore_items"),
        ("qualified", "restore_items"),
        ("method", "delete_recycle_bin_items"),
        ("in_a_macro", "restore_all_items"),
        ("async_test", "restore_items"),
    ]
    .into_iter()
    .map(|(t, n)| (t.to_string(), n.to_string()))
    .collect();
    assert_eq!(found, expected);
}
