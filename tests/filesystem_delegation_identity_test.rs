//! 能力を基底 FS へ委譲する FS が、**同一性判定でも基底を名乗る**ことを書き方の側で縛る（#1763）。
//!
//! `is_same_filesystem` はインスタンス同一性（`std::ptr::eq`）で答える。別アカウントの
//! サーバーサイド copy を防ぐための意図的な規約だが、`as_writable` / `as_shell_actionable` /
//! `as_web_openable` / `as_exportable` を**別の FS インスタンスへ丸ごと転送する**ラッパー——検索結果の
//! `SearchFileSystem`——にとっては、読み書きも OS シェル操作も実際に行うのは基底 FS である。
//! それでもラッパー自身の番地で答えていたため、基底がまったく同じローカル FS でも常に
//! 「別の FS」になり、冗長（no-op）ガード・自己/子孫への move 拒否・D&D の既定 move・
//! ネイティブ転送の振り分けが、検索結果を出所にした途端に軒並み効かなくなっていた。
//!
//! この事故は 2 度目である。#1278 は同じ漏れの**シェル委譲の部分だけ**を
//! `is_same_shell_backend` で塞いだもので、残り全部が #1763 として出てきた。次に委譲ラッパーを
//! 足す人が `delegation_base` を書き忘れても、症状は「検索結果からの転送だけ振る舞いが違う」
//! という気付きにくい形で出る——だから場所を名指しせず、**委譲していることそれ自体**から要求する。
//!
//! # なぜ実際の Rust パーサーを使うか
//!
//! 最初の実装は行ベースだった。`impl` で始まり `FileSystem for ` を含む**同じ 1 行**しか数えず、
//! 正規表現版はジェネリック（`impl<P: CloudProvider> FileSystem for …`）とパス修飾
//! （`impl crate::domain::FileSystem for …`）を落としていた。行判定へ替えてそこは通ったが、
//! **ヘッダーが改行で折れた形は数える側と本文を取る側が揃って空振りする**——両方が同じ行述語を
//! 共有しているので、件数の一致テストまで緑のまま素通りする（PR#1767 レビュー P2）。
//! 書き方の揺れを数え上げる代わりに `syn` の AST を辿る。構文エラーも同じ経路で失敗になる。
//!
//! 剥がすのは委譲の層だけで、剥がした後の基底どうしには従来の規約がそのまま効くこと
//! （基底が違えば別 FS）は `src/domain/file_system.rs` と
//! `src/infrastructure/search_filesystem.rs` の単体テストが測っている。

use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// 検査対象。`impl FileSystem for …` はすべてこの下にある。
const SRC_DIR: &str = "src";

/// 委譲していると見なす能力アクセサ。**転送・実行が実際に通る入口**だけを載せる。
///
/// `as_compressible` は入れない。`SearchFileSystem` はこれを**わざと委譲していない**
/// （圧縮の宛先既定が検索 URL になり実体を持たないため）ので、委譲の有無の判別材料にならない。
const DELEGATED_CAPABILITIES: [&str; 4] = [
    "as_writable",
    "as_shell_actionable",
    "as_web_openable",
    "as_exportable",
];

/// 委譲ラッパーが基底を名乗るためのフック（`FileSystem::delegation_base`）。
const IDENTITY_HOOK: &str = "delegation_base";

#[test]
fn every_delegating_filesystem_declares_its_identity_base() {
    let mut offenders = Vec::new();
    for (file, blocks) in collect_impl_blocks() {
        for block in blocks {
            let Some(capability) = block.delegated else {
                continue;
            };
            if !block.declares_identity_base {
                offenders.push(format!(
                    "{}: `impl FileSystem for {}` は `{}` を基底 FS へ委譲しているのに \
                     `{}` を実装していない",
                    file.display(),
                    block.type_name,
                    capability,
                    IDENTITY_HOOK
                ));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "能力を基底 FS へ委譲する FS は、同一性判定でも基底を名乗ること（#1763）。\n\
         `fn delegation_base(&self) -> Option<&dyn FileSystem> {{ Some(self.<基底>.as_ref()) }}` \
         を実装する。\n{}",
        offenders.join("\n")
    );
}

/// 委譲ラッパーが実在することを確かめる。0 件なら上のテストは何も見ていない（#1663 の
/// 「常に真」を作らないための対）。
#[test]
fn at_least_one_delegating_filesystem_exists_to_be_checked() {
    let found: Vec<String> = collect_impl_blocks()
        .into_iter()
        .flat_map(|(_, blocks)| blocks)
        .filter(|b| b.delegated.is_some())
        .map(|b| b.type_name)
        .collect();

    assert!(
        !found.is_empty(),
        "委譲ラッパーが 1 つも見つからない。判別条件（{DELEGATED_CAPABILITIES:?}）が実装の書き方とずれている"
    );
}

/// **書き方の揺れで見落とさない**ことを、書き方を並べた見本で直に測る（PR#1767 レビュー P2）。
///
/// 実ツリーに今その形が無くても、次に足された 1 件を落とさないためにここで固定する。
/// 素朴に「1 行を見る」実装なら、少なくとも複数行ヘッダーの 1 件でここが落ちる。
#[test]
fn the_parser_handles_every_header_shape() {
    const SAMPLE: &str = r#"
        struct A; struct B; struct C; struct D<P>(P);

        impl FileSystem for A {
            fn as_writable(&self) -> Option<&dyn WritableFileSystem> { self.base.as_writable() }
        }

        impl crate::domain::FileSystem for B {
            fn as_writable(&self) -> Option<&dyn WritableFileSystem> { self.base.as_writable() }
        }

        impl<P: CloudProvider> FileSystem for C<P> {
            fn as_shell_actionable(&self) -> Option<&dyn ShellActionFileSystem> { self.0.as_shell_actionable() }
        }

        impl<P>
            FileSystem for D<P>
        where
            P: CloudProvider + Send + Sync,
        {
            fn as_web_openable(&self) -> Option<&dyn WebOpenableFileSystem> { self.inner.as_web_openable() }
        }

        // 別トレイトと、委譲していない実装は対象外。
        impl WritableFileSystem for A {
            fn as_writable(&self) -> Option<&dyn WritableFileSystem> { self.base.as_writable() }
        }
        impl FileSystem for B {
            fn as_writable(&self) -> Option<&dyn WritableFileSystem> { Some(self) }
        }
    "#;

    let blocks = parse_impl_blocks(SAMPLE, Path::new("<sample>"));
    let delegating: Vec<&str> = blocks
        .iter()
        .filter(|b| b.delegated.is_some())
        .map(|b| b.type_name.as_str())
        .collect();

    assert_eq!(
        delegating,
        vec!["A", "B", "C", "D"],
        "1 行・パス修飾・ジェネリック・複数行ヘッダーの 4 形すべてを委譲ラッパーとして拾うこと"
    );
    assert!(
        blocks.iter().all(|b| !b.declares_identity_base),
        "見本はどれも `delegation_base` を持たない（門番が反応する側の材料）"
    );
}

/// `impl … FileSystem for <型> { … }` 1 つ分。
struct ImplBlock {
    type_name: String,
    /// 基底 FS へ委譲している能力アクセサ（無ければ `None`）。
    delegated: Option<&'static str>,
    declares_identity_base: bool,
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

/// `syn` の AST から `FileSystem` トレイトの実装を拾う。
///
/// **構文エラーは黙って飛ばさない。** 読めないファイルを skip すると、そのファイルに入った
/// 委譲ラッパーが検査対象から消えたまま緑になる。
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
        let is_filesystem = path
            .segments
            .last()
            .is_some_and(|seg| seg.ident == "FileSystem");
        if !is_filesystem {
            return;
        }

        let declares_identity_base = node.items.iter().any(|item| match item {
            syn::ImplItem::Fn(f) => f.sig.ident == IDENTITY_HOOK,
            _ => false,
        });
        let mut calls = DelegationVisitor { found: None };
        for item in &node.items {
            calls.visit_impl_item(item);
        }
        self.blocks.push(ImplBlock {
            type_name: type_name(&node.self_ty),
            delegated: calls.found,
            declares_identity_base,
        });
    }
}

/// `self.<フィールド>.<能力>()` の呼び出しを探す。
///
/// 受け手を `self` のフィールドに限る——`Some(self)` を返す普通の FS（自分自身が
/// `WritableFileSystem`）と、別インスタンスへ丸投げするラッパーを分けるのがここの役目。
struct DelegationVisitor {
    found: Option<&'static str>,
}

impl<'ast> Visit<'ast> for DelegationVisitor {
    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        syn::visit::visit_expr_method_call(self, node);

        if self.found.is_some() {
            return;
        }
        let Some(cap) = DELEGATED_CAPABILITIES
            .iter()
            .copied()
            .find(|cap| node.method == cap)
        else {
            return;
        };
        // 受け手が `self.<フィールド>`（名前付き・タプルどちらも）か。
        if let syn::Expr::Field(field) = node.receiver.as_ref()
            && let syn::Expr::Path(base) = field.base.as_ref()
            && base.path.is_ident("self")
        {
            self.found = Some(cap);
        }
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
