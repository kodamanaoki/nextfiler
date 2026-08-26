//! [`AppError::message_key`] が返すキーが、実際に i18n カタログに在ることを担保する（#1868）。
//!
//! # なぜ機械で押さえるか
//!
//! `message_key()` はキー文字列を返すだけで、解決するのは表示側（`ErrorPresenter::localize`）。
//! **綴りを間違えても型は通り、テストも通る**——`#1868` で新しいバリアントを足したときに
//! キーを 1 文字変える変異を入れてみたところ、`cargo test` は全件緑のままだった。壊れるのは
//! 実行時、そのエラーが出たときだけで、しかも出るのは「そのエラーが起きた場面」なので
//! 気付きにくい。
//!
//! 既存の検査はどれもここへ届かない:
//!
//! - `all_locales_have_identical_message_keys`（`i18n.rs`）は **ja と en のキー集合が同じか**
//!   しか見ない。両方に無いキーは両方に無いまま一致する。
//! - `error_message_i18n_test` は `AppError` の**payload に日本語リテラルが無いか**を見る。
//! - `i18n_key_expectation_test` は**テストの期待値**にキーを直書きさせない縛りで、向きが逆。
//!
//! # 縛りの形
//!
//! **`message_key()` の本文に現れる文字列リテラルが、すべて ja / en 両方のカタログの
//! メッセージ ID であること。**
//!
//! ja / en を両方見るのは、`all_locales_have_identical_message_keys` に寄りかからないため。
//! あちらは別のテストバイナリで走る別の不変条件で、片方だけの追加を将来そちらが許す形に
//! 変わったとき、ここが黙って緩む。
//!
//! # 解析は AST で行う
//!
//! Rust 側は `syn`、ftl 側は `fluent-syntax`（どちらも既に dev-dependency）。行ベースで
//! `=> "…"` を拾う形では、ブロックを開く腕
//! （`ArchivePasswordUnsupportedFormat(_) => { … }`）の中のキーを落とす——実際、この縛りを
//! 書く前に素振りした正規表現がそれを取りこぼしていた。**取りこぼしは緑になる**ので、
//! 書き方の揺れに依らない読み方をする。
//!
//! # 空回り防止
//!
//! 抽出器が壊れると「キー 0 件」で緑のまま倒れる。そこで
//!
//! - 拾ったキー数に下限を置き、
//! - **抽出器そのものを fixture で固定する**（実コードだけを相手にすると、`message_key` を
//!   見つけられなくなっても検出できない）。

use std::collections::BTreeSet;
use std::path::PathBuf;

/// 走査対象。`AppError::message_key` の定義ファイル。
const ERROR_SOURCE: &str = "src/domain/error.rs";

/// カタログ。ここに挙げた**すべて**にキーが在ることを要求する。
const CATALOGS: &[&str] = &[
    "assets/i18n/ja/nextfiler.ftl",
    "assets/i18n/en/nextfiler.ftl",
];

/// 拾えるべきキー数の下限（2026-08-26 時点で 55）。抽出器が壊れて 0 件になったのを
/// 「違反なし」と読まないための番人であって、正確な件数を固定するものではない。
const MIN_KEYS: usize = 50;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// `message_key` の本文に現れる文字列リテラルをすべて集める。
///
/// 腕の形（式で返す / ブロックを開く / 別の実装へ委譲する）に依らず、本文の AST を丸ごと
/// 辿って `ExprLit` の文字列だけを拾う。`Unresolved(inner) => inner.message_key()` のような
/// リテラルを持たない腕は自然に対象外になる。
fn keys_in_message_key(source: &str) -> Vec<String> {
    use syn::visit::Visit;

    struct Literals(Vec<String>);
    impl<'ast> Visit<'ast> for Literals {
        fn visit_expr_lit(&mut self, node: &'ast syn::ExprLit) {
            if let syn::Lit::Str(s) = &node.lit {
                self.0.push(s.value());
            }
        }
    }

    struct FindFn(Option<syn::Block>);
    impl<'ast> Visit<'ast> for FindFn {
        fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
            if node.sig.ident == "message_key" {
                self.0 = Some(node.block.clone());
            }
        }
    }

    let file = syn::parse_file(source).expect("error.rs should parse as Rust");
    let mut finder = FindFn(None);
    finder.visit_file(&file);
    let block = finder
        .0
        .expect("`fn message_key` が見つからない。改名したなら ERROR_SOURCE ごと見直すこと");
    let mut literals = Literals(Vec::new());
    literals.visit_block(&block);
    literals.0
}

/// ftl のメッセージ ID を集める（`fluent-syntax` の AST から。用語 `-term` は対象外）。
fn message_ids(source: &str) -> BTreeSet<String> {
    use fluent_syntax::ast;

    let resource =
        fluent_syntax::parser::parse(source).unwrap_or_else(|(resource, _errors)| resource);
    resource
        .body
        .iter()
        .filter_map(|entry| match entry {
            ast::Entry::Message(message) => Some(message.id.name.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn every_message_key_exists_in_every_catalog() {
    let source = std::fs::read_to_string(repo_root().join(ERROR_SOURCE))
        .unwrap_or_else(|e| panic!("{ERROR_SOURCE} が読めない: {e}"));
    let keys = keys_in_message_key(&source);
    assert!(
        keys.len() >= MIN_KEYS,
        "`message_key` から拾えたキーが {} 件しかない（下限 {MIN_KEYS}）。抽出器が壊れている疑い",
        keys.len()
    );

    for catalog in CATALOGS {
        let text = std::fs::read_to_string(repo_root().join(catalog))
            .unwrap_or_else(|e| panic!("{catalog} が読めない: {e}"));
        let ids = message_ids(&text);
        assert!(
            !ids.is_empty(),
            "{catalog}: メッセージ ID が 1 件も取れない"
        );
        let missing: Vec<&String> = keys.iter().filter(|k| !ids.contains(*k)).collect();
        assert!(
            missing.is_empty(),
            "{catalog}: `AppError::message_key` が返すキーがカタログに無い（実行時に生のキーが\
             画面へ出る）: {missing:#?}"
        );
    }
}

#[test]
fn extractor_reads_keys_from_both_arm_shapes() {
    let fixture = r#"
        impl AppError {
            pub fn message_key(&self) -> &'static str {
                match self {
                    AppError::Unresolved(inner) => inner.message_key(),
                    AppError::Plain => "error-plain",
                    AppError::Blocky(_) => {
                        if true { "error-blocky-a" } else { "error-blocky-b" }
                    }
                }
            }
        }
    "#;
    let keys = keys_in_message_key(fixture);
    assert_eq!(
        keys,
        vec!["error-plain", "error-blocky-a", "error-blocky-b"]
    );
}

#[test]
fn extractor_ignores_other_functions() {
    let fixture = r#"
        impl AppError {
            pub fn message_key(&self) -> &'static str { "error-only-this" }
            pub fn other(&self) -> &'static str { "not-a-message-key" }
        }
    "#;
    assert_eq!(keys_in_message_key(fixture), vec!["error-only-this"]);
}
