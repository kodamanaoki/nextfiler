//! 部分実績を返せる FS が、**ごみ箱送りと恒久削除の両方**でそれを返すことを書き方の側で縛る（#1764）。
//!
//! `WritableFileSystem::delete_items_partial` /
//! `delete_items_permanently_partial` は「失敗しても実績を返す」版で、ジョブ層はこちらしか
//! 呼ばない。どちらも既定実装を持ち、既定は**非 partial 版への委譲**——つまり `Err` になった
//! 時点で実績が空になる。
//!
//! ここに罠がある。片方（ごみ箱送り）だけを override すると、`Delete` は部分実績を返すのに
//! `Shift+Delete` は返さない、という**片肺**になる。しかも症状は無言で、恒久削除が途中まで
//! 進んだのに履歴へ何も載らず、直後の `Z` が一つ前の無関係な操作を取り消す（#1758 / #1764）。
//! **取り返しのつかない側だけが落ちる**ので、気付くのは失ってからになる。
//!
//! 対で塞ぐ（#1727 の「入口でなく対を数える」）。片方を直したときにもう片方が取り残されない
//! ことを、実装の書き方それ自体から要求する。
//!
//! # なぜ「既定に寄せる」で済ませないか
//!
//! `delete_items_permanently_partial` の既定を `delete_items_partial` への委譲にすれば
//! 対の問題は消える——が、それは**ローカル FS を壊す**。ローカルは恒久削除だけを別実装で
//! 持つ（`FOF_ALLOWUNDO` を外す）ので、`delete_items_partial` へ委譲するとごみ箱送りに化ける。
//! 既定は安全側（非 partial 版へ委譲）に置いたまま、override の対を門番で守る。
//!
//! # なぜ実際の Rust パーサーを使うか
//!
//! 行や正規表現で `fn delete_items_partial` を数えると、引数が改行で折れた正当な書き方や
//! パス修飾・ジェネリックのヘッダーで揺れる（#1763 / PR#1767 レビュー P2 と同じ理由）。
//! `syn` の AST を辿れば書き方に依らず、構文エラーも同じ経路で失敗になる。

use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// 検査対象。`impl WritableFileSystem for …` はすべてこの下にある。
const SRC_DIR: &str = "src";

/// ごみ箱送りの「失敗しても実績を返す」版。
const TRASH_PARTIAL: &str = "delete_items_partial";
/// 恒久削除の「失敗しても実績を返す」版。
const PERMANENT_PARTIAL: &str = "delete_items_permanently_partial";

#[test]
fn a_filesystem_that_returns_partial_delete_results_returns_them_for_permanent_delete_too() {
    let mut offenders = Vec::new();
    for (file, blocks) in collect_impl_blocks() {
        for block in blocks {
            if block.overrides_trash_partial && !block.overrides_permanent_partial {
                offenders.push(format!(
                    "{}: `impl WritableFileSystem for {}` は `{}` を実装しているのに `{}` を \
                     実装していない",
                    file.display(),
                    block.type_name,
                    TRASH_PARTIAL,
                    PERMANENT_PARTIAL
                ));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "部分実績を返せる FS は恒久削除でも返すこと（#1764）。既定実装は非 partial 版へ委譲する\n\
         ので、片方だけだと `Shift+Delete` が途中まで進んでも履歴に載らず、直後の `Z` が\n\
         一つ前の無関係な操作を取り消す。\n{}",
        offenders.join("\n")
    );
}

/// 対象の FS が実在することを確かめる。0 件なら上のテストは何も見ていない（#1663 の
/// 「常に真」を作らないための対）。
#[test]
fn at_least_one_filesystem_overrides_the_partial_delete_to_be_checked() {
    let found: Vec<String> = collect_impl_blocks()
        .into_iter()
        .flat_map(|(_, blocks)| blocks)
        .filter(|b| b.overrides_trash_partial)
        .map(|b| b.type_name)
        .collect();

    assert!(
        !found.is_empty(),
        "`{TRASH_PARTIAL}` を実装した FS が 1 つも見つからない。判別条件が実装の書き方とずれている"
    );
}

/// **書き方の揺れで見落とさない**ことを、書き方を並べた見本で直に測る。
///
/// 実ツリーに今その形が無くても、次に足された 1 件を落とさないためにここで固定する。
#[test]
fn the_parser_handles_every_header_shape() {
    const SAMPLE: &str = r#"
        struct A; struct B; struct C; struct D<P>(P); struct E;

        impl WritableFileSystem for A {
            fn delete_items_partial(&self) {}
        }

        impl crate::domain::file_system::WritableFileSystem for B {
            fn delete_items_partial(&self) {}
        }

        impl<P: CloudProvider> WritableFileSystem for C<P> {
            fn delete_items_partial(&self) {}
        }

        impl<P>
            WritableFileSystem for D<P>
        where
            P: CloudProvider + Send + Sync,
        {
            fn delete_items_partial(&self) {}
            fn delete_items_permanently_partial(&self) {}
        }

        // 別トレイトの同名メソッドは対象外。
        impl SomethingElse for E {
            fn delete_items_partial(&self) {}
        }
    "#;

    let blocks = parse_impl_blocks(SAMPLE, Path::new("<sample>"));
    let overriding: Vec<&str> = blocks
        .iter()
        .filter(|b| b.overrides_trash_partial)
        .map(|b| b.type_name.as_str())
        .collect();

    assert_eq!(
        overriding,
        vec!["A", "B", "C", "D"],
        "1 行・パス修飾・ジェネリック・複数行ヘッダーの 4 形すべてを拾うこと"
    );
    let paired: Vec<&str> = blocks
        .iter()
        .filter(|b| b.overrides_permanent_partial)
        .map(|b| b.type_name.as_str())
        .collect();
    assert_eq!(
        paired,
        vec!["D"],
        "対で実装しているのは D だけ（門番が反応する側の材料）"
    );
}

/// `impl … WritableFileSystem for <型> { … }` 1 つ分。
struct ImplBlock {
    type_name: String,
    overrides_trash_partial: bool,
    overrides_permanent_partial: bool,
}

fn collect_impl_blocks() -> Vec<(PathBuf, Vec<ImplBlock>)> {
    rust_sources(Path::new(SRC_DIR))
        .into_iter()
        .map(|file| {
            let text = fs::read_to_string(&file).expect("ソースを読めること");
            let blocks = parse_impl_blocks(&text, &file);
            (file, blocks)
        })
        .collect()
}

/// `syn` の AST から `WritableFileSystem` トレイトの実装を拾う。
///
/// **構文エラーは黙って飛ばさない。** 読めないファイルを skip すると、そのファイルに入った
/// 実装が検査対象から消えたまま緑になる。
fn parse_impl_blocks(text: &str, file: &Path) -> Vec<ImplBlock> {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} を Rust として解析できない: {e}", file.display()));
    let mut visitor = ImplVisitor { blocks: Vec::new() };
    visitor.visit_file(&ast);
    visitor.blocks
}

struct ImplVisitor {
    blocks: Vec<ImplBlock>,
}

impl<'ast> Visit<'ast> for ImplVisitor {
    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        // ネストした `mod` / 関数内の `impl` も辿るので、先に既定の巡回を回す。
        syn::visit::visit_item_impl(self, node);

        let (Some((path, _)), None) = (&node.trait_, &node.modifiers.polarity) else {
            return;
        };
        let is_writable = path
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "WritableFileSystem");
        if !is_writable {
            return;
        }

        let has = |name: &str| {
            node.items.iter().any(|item| match item {
                syn::ImplItem::Fn(f) => f.sig.ident == name,
                _ => false,
            })
        };
        self.blocks.push(ImplBlock {
            type_name: type_name(&node.self_ty),
            overrides_trash_partial: has(TRASH_PARTIAL),
            overrides_permanent_partial: has(PERMANENT_PARTIAL),
        });
    }
}

/// 実装対象の型名（メッセージ用）。ジェネリック引数は落として末尾の識別子だけにする。
fn type_name(ty: &syn::Type) -> String {
    match ty {
        syn::Type::Path(p) => p
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .unwrap_or_else(|| "<型>".into()),
        _ => "<型>".into(),
    }
}

/// `dir` 配下の `.rs` を全部集める。
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{} を読めない: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("ディレクトリ項目").path();
        if path.is_dir() {
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}
