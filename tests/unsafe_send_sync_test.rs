//! `unsafe impl Send` / `unsafe impl Sync` が許可リストの 7 本だけであることを検証する（#2044）。
//!
//! # なぜ機械で押さえるか
//!
//! `unsafe impl Send/Sync` は「この型を別スレッドへ渡してよい」とコンパイラへ約束する。
//! 約束が要らない型に書くと検査だけが黙り、**後から本当に別スレッドへ渡したときに何の
//! 診断も出ない**。#2036 でこれが尖った——進捗ダイアログの中身が `Rc<RefCell<…>>` へ変わり、
//! `unsafe` ブロックを通らない `Drop` やクローンで未定義動作へ届く形になっていた。
//!
//! 数えたら 19 本のうち 16 本が同じ状態だった。フィールドが全部 `Send + Sync` で自動導出で
//! 足りる型（`DirectoryWatcher` / `FileOperationWindowsNotifier` / モック）にまで書いてあり、
//! それらは外しても型のトレイト集合が 1 bit も変わらない。一度に棚卸ししても、次に誰かが
//! 「念のため」と書き足せば同じ状態へ戻るので、書き方のほうを縛る。
//!
//! # 縛りの形
//!
//! `src/` と `tests/` の全 `.rs` から `unsafe impl Send for <型>` / `unsafe impl Sync for <型>`
//! を拾い、[`ALLOWED`] と**集合として一致**することを見る。足すときは許可リストへ
//! 「どの境界が要求しているか」を添えて 1 行足す。消すときは許可リストからも消す（残すと表が
//! 嘘になる）。各 impl の直上には `SAFETY:` のコメントも要る（要求元はそこに書く）。
//!
//! 走査は **`syn` の AST を辿る**（`tests/filesystem_delegation_identity_test.rs`（#1763）と同じ
//! 理由）。文字列で探す形は PR#2047 のレビューで 3 回続けて抜け道を示された——`unsafe\nimpl`
//! の改行、`impl<T: Trait<Option<u8>>>` のネスト、`impl<T: Bound<{ 1 > 0 }>>` の const 式中の
//! 演算子——どれも有効な Rust で、綴りの規則を継ぎ足すたびに次の形が残る。パーサに載せれば
//! コメント・文字列・`mod tests` のインデント・関数内の impl・ジェネリクスの形の全部を
//! 同じ経路で扱える（#2044 の起票時は行頭固定の grep で `mod tests` 内の 4 本を取りこぼした）。
//! 構文エラーは黙って飛ばさない——読めないファイルを skip すると、そこに入った impl が
//! 検査対象から消えたまま緑になる。
//!
//! マクロは展開前のトークン列のまま AST に載るので、`macro_rules!` の本体と呼び出しの引数は
//! トークン木を別に読んで同じ並びを拾う（[`ImplVisitor::scan_tokens`]）。
//!
//! # 何を対象にしないか
//!
//! - `Send` / `Sync` 以外の `unsafe impl`（たとえば `GlobalAlloc`）。ここで守るのは
//!   スレッド境界の約束だけ。
//! - **他クレートの proc-macro が生成する impl。** 展開結果はこのリポジトリのソースに無く、
//!   `cargo expand` 無しには見えない。依存クレートの derive が `unsafe impl Send` を出すなら、
//!   それは依存の選定の問題として扱う。

mod common;
use common::{rel, rust_files};

use std::collections::BTreeSet;
use std::fs;
use syn::visit::Visit;

/// 許可された `unsafe impl` 1 本。
#[derive(Debug)]
struct Allowed {
    /// リポジトリルートからの相対パス（区切りは `/`）。
    file: &'static str,
    /// impl 対象の型名。
    ty: &'static str,
    /// `Send` か `Sync`。
    trait_name: &'static str,
    /// この impl を要求している境界。失敗メッセージで表として出す。
    required_by: &'static str,
}

/// 許可リスト。3 本は `*mut c_void` を包む Win32 ハンドルを持つ型、1 本（`CancelRef`）は借用を
/// 写した `NonNull`、3 本（`Wpd*`）は `PortableDeviceFTM` から得た COM インターフェースを持つ型で、
/// どれも自動導出では `Send` にならない（windows-rs の COM 型は `!Send`）。**`Sync` は 1 本も
/// 要らない**（ハンドルと COM の 6 本は共有せず move するだけ、`CancelRef` は `Mutex` の中身として
/// `Send` だけが要る）。
///
/// 足すときは「要求元」を必ず書く。「外して通るなら外す」で棚卸しできるのは、要求元が
/// 表に残っているときだけ——#2044 では要求元を分けずに測っていて、`PipeServer` の `Send` を
/// 「不要」と誤記した（`main.rs` の `thread::spawn` が要求している）。
const ALLOWED: [Allowed; 7] = [
    Allowed {
        file: "src/infrastructure/wic_image.rs",
        ty: "WicDib",
        trait_name: "Send",
        required_by: "`PreviewBitmap: Send`（src/application/preview.rs）/ `ThumbBitmap: Send`（src/application/roles_updater.rs）",
    },
    Allowed {
        file: "src/infrastructure/single_instance/pipe.rs",
        ty: "PipeServer",
        trait_name: "Send",
        required_by: "`std::thread::spawn(move || ipc_server.serve(…))`（src/main.rs）",
    },
    Allowed {
        file: "src/infrastructure/thumbnail.rs",
        ty: "GdiThumbBitmap",
        trait_name: "Send",
        required_by: "`ThumbBitmap: Send`（src/application/roles_updater.rs）",
    },
    Allowed {
        file: "src/infrastructure/thumbnail.rs",
        ty: "CancelRef",
        trait_name: "Send",
        required_by: "`static ARCHIVE_READS` の `Mutex<CoordinatorState>: Sync`（src/infrastructure/thumbnail.rs）",
    },
    Allowed {
        file: "src/infrastructure/wpd_filesystem/com.rs",
        ty: "WpdSession",
        trait_name: "Send",
        required_by: "`ConnectionProvider::Session: Send`（src/domain/connection_provider.rs。接続プールが別スレッドのジョブへ貸す）",
    },
    Allowed {
        file: "src/infrastructure/wpd_filesystem/com.rs",
        ty: "WpdUpload",
        trait_name: "Send",
        required_by: "`open_write` の戻り値 `Box<dyn Write + Send>`（`WpdWriter` が保持。src/infrastructure/wpd_filesystem/transfer.rs）",
    },
    Allowed {
        file: "src/infrastructure/wpd_filesystem/com.rs",
        ty: "WpdDownload",
        trait_name: "Send",
        required_by: "`open_read` の戻り値 `Box<dyn Read + Send>`（`WpdReader` が保持。src/infrastructure/wpd_filesystem/transfer.rs）",
    },
];

/// 走査で見つけた `unsafe impl Send/Sync` 1 本。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Found {
    file: String,
    ty: String,
    trait_name: String,
    line: usize,
}

impl Found {
    fn key(&self) -> (String, String, String) {
        (self.file.clone(), self.ty.clone(), self.trait_name.clone())
    }
}

/// ソースを `syn` で解析し、`unsafe impl Send for <型>` / `unsafe impl Sync for <型>` を拾う。
///
/// `mod` の入れ子・関数本体の中・ジェネリクスの形（ネストした境界・const 式・`where` 節）は
/// すべてパーサが読むので、ここに綴りの規則は無い。負の impl（`impl !Send for …`）は対象外。
/// 型名は末尾の識別子だけ（`Foo<T, U>` は `Foo`）——許可リストの鍵はそれで足りる。
fn find_impls(file: &str, src: &str) -> Vec<Found> {
    let ast =
        syn::parse_file(src).unwrap_or_else(|e| panic!("{file} を Rust として解析できない: {e}"));
    let mut visitor = ImplVisitor {
        file,
        found: Vec::new(),
    };
    visitor.visit_file(&ast);
    visitor.found
}

struct ImplVisitor<'a> {
    file: &'a str,
    found: Vec<Found>,
}

impl<'ast> Visit<'ast> for ImplVisitor<'_> {
    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        // ネストした `mod` / 関数内の `impl` も辿るので、先に既定の巡回を回す。
        syn::visit::visit_item_impl(self, node);

        let Some(unsafe_token) = node.unsafety else {
            return;
        };
        let (Some((path, _)), None) = (&node.trait_, &node.modifiers.polarity) else {
            return;
        };
        let Some(trait_name) = path.segments.last().map(|s| s.ident.to_string()) else {
            return;
        };
        if trait_name != "Send" && trait_name != "Sync" {
            return;
        }
        self.found.push(Found {
            file: self.file.to_string(),
            ty: type_name(&node.self_ty),
            trait_name,
            line: unsafe_token.span.start().line,
        });
    }

    /// マクロの中身は展開前の**トークン列**のまま AST に載る（`macro_rules!` の本体も、
    /// 呼び出しの引数も）。`unsafe impl Send for $t {}` をマクロで生成されると `ItemImpl` は
    /// 現れないので、トークン列を別に読む（PR#2047 レビュー再確認）。
    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        syn::visit::visit_macro(self, node);
        self.scan_tokens(node.tokens.clone());
    }
}

impl ImplVisitor<'_> {
    /// トークン列から `unsafe` `impl` `[<…>]` `Send|Sync` `for` `<型>` `{…}` の並びを拾う。
    ///
    /// トークン**木**で読むので、`{ 1 > 0 }` や `(…)` の中身はグループに畳まれていて、
    /// ジェネリクスの `<` `>` の深さ数えに混ざらない（文字列の走査で失敗した形）。`->` / `=>`
    /// の `>` は直前のパンクトが結合しているので除く。グループの中も再帰して読む。
    fn scan_tokens(&mut self, tokens: proc_macro2::TokenStream) {
        use proc_macro2::{Delimiter, Spacing, TokenTree};

        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        let is_ident =
            |t: Option<&TokenTree>, s: &str| matches!(t, Some(TokenTree::Ident(id)) if id == s);
        let punct = |t: Option<&TokenTree>| match t {
            Some(TokenTree::Punct(p)) => Some((p.as_char(), p.spacing())),
            _ => None,
        };

        let mut i = 0;
        while i < trees.len() {
            if let TokenTree::Group(g) = &trees[i] {
                self.scan_tokens(g.stream());
                i += 1;
                continue;
            }
            if !(is_ident(trees.get(i), "unsafe") && is_ident(trees.get(i + 1), "impl")) {
                i += 1;
                continue;
            }
            let line = trees[i].span().start().line;
            let mut j = i + 2;
            // ジェネリクスの頭 `<…>`。
            if punct(trees.get(j)).is_some_and(|(c, _)| c == '<') {
                let mut depth = 0usize;
                while j < trees.len() {
                    match punct(trees.get(j)) {
                        Some(('<', _)) => depth += 1,
                        Some(('>', _)) => {
                            let arrow = j > 0
                                && punct(trees.get(j - 1)).is_some_and(|(c, sp)| {
                                    (c == '-' || c == '=') && sp == Spacing::Joint
                                });
                            if !arrow {
                                depth -= 1;
                                if depth == 0 {
                                    j += 1;
                                    break;
                                }
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
            }
            // トレイトのパス（`::` 区切り、末尾に `<…>` の引数が付きうる）。トレイトの
            // **同一性を担うのは最後のパスセグメント**で、それだけを見る：
            // - 識別子なら `Send` / `Sync` のときだけ拾う。
            // - `$tr` のようなメタ変数なら、展開するまで何のトレイトか分からないので
            //   **保守的に拾う**（PR#2047 レビュー再確認。定義と呼び出し `make_auto!(Send, Foo)`
            //   は別々のトークン列で結び付けられない）。綴りのまま残すので許可リストと一致せず
            //   必ず落ちる。
            // - 途中のセグメント（`$crate::MyTrait` の `$crate`）や引数の中（`MyTrait<$arg>`）の
            //   `$` は同一性に関わらないので見ない——ここで弾くと無関係な正当なマクロを
            //   禁止してしまう（同レビュー再確認 ×5）。
            #[derive(PartialEq)]
            enum Segment {
                Literal(String),
                Metavar(String),
            }
            let mut last: Option<Segment> = None;
            while j < trees.len() {
                match &trees[j] {
                    TokenTree::Ident(id) if id == "for" => break,
                    TokenTree::Ident(id) => last = Some(Segment::Literal(id.to_string())),
                    TokenTree::Punct(p) if p.as_char() == '$' => {
                        // `$name` か `$(…)*` の繰り返し。どちらも 1 セグメントとして読む。
                        let mut spelling = String::from("$");
                        match trees.get(j + 1) {
                            Some(TokenTree::Ident(id)) => {
                                spelling.push_str(&id.to_string());
                                j += 1;
                            }
                            Some(TokenTree::Group(g))
                                if g.delimiter() == Delimiter::Parenthesis =>
                            {
                                spelling.push_str(&g.to_string());
                                j += 1;
                                if let Some(TokenTree::Punct(rep)) = trees.get(j + 1)
                                    && matches!(rep.as_char(), '*' | '+' | '?')
                                {
                                    spelling.push(rep.as_char());
                                    j += 1;
                                }
                            }
                            _ => {}
                        }
                        last = Some(Segment::Metavar(spelling));
                    }
                    // トレイトの引数 `<…>` は同一性に関わらないので読み飛ばす。
                    TokenTree::Punct(p) if p.as_char() == '<' => {
                        let mut depth = 0usize;
                        while j < trees.len() {
                            match punct(trees.get(j)) {
                                Some(('<', _)) => depth += 1,
                                Some(('>', _)) => {
                                    let arrow = j > 0
                                        && punct(trees.get(j - 1)).is_some_and(|(c, sp)| {
                                            (c == '-' || c == '=') && sp == Spacing::Joint
                                        });
                                    if !arrow {
                                        depth -= 1;
                                        if depth == 0 {
                                            break;
                                        }
                                    }
                                }
                                _ => {}
                            }
                            j += 1;
                        }
                    }
                    // `for` 無しで本体に達した＝固有 impl（または `for` ごとメタ変数に包まれた形）。
                    TokenTree::Group(_) => break,
                    _ => {}
                }
                j += 1;
            }
            let has_for = is_ident(trees.get(j), "for");
            let trait_name = match last {
                // メタ変数なら `for` が見えなくても拾う（`unsafe impl $($rest)* {}` のように
                // `for` ごと包まれる形も、展開しないと何か分からないのは同じ）。
                Some(Segment::Metavar(spelling)) => Some(spelling),
                Some(Segment::Literal(name)) if has_for && (name == "Send" || name == "Sync") => {
                    Some(name)
                }
                _ => None,
            };
            if let Some(trait_name) = trait_name {
                // 型は `for` の後ろから本体の `{…}` グループの手前まで。型引数の中の
                // `{ N > 0 }` も波括弧グループなので、ジェネリクスの深さ 0 のものだけを本体とみなす。
                let mut ty = String::new();
                // `for` が無い（メタ変数に包まれた）形は型を切り出せないので空のまま。
                let mut k = if has_for { j + 1 } else { trees.len() };
                let mut depth = 0usize;
                while k < trees.len() {
                    match &trees[k] {
                        TokenTree::Group(g) if g.delimiter() == Delimiter::Brace && depth == 0 => {
                            break;
                        }
                        TokenTree::Punct(p) if p.as_char() == '<' => depth += 1,
                        TokenTree::Punct(p) if p.as_char() == '>' => {
                            depth = depth.saturating_sub(1)
                        }
                        _ => {}
                    }
                    ty.push_str(&trees[k].to_string());
                    k += 1;
                }
                self.found.push(Found {
                    file: self.file.to_string(),
                    ty: format!("{ty}（マクロ内）"),
                    trait_name,
                    line,
                });
            }
            i += 1;
        }
    }
}

/// 実装対象の型名。ジェネリック引数は落として末尾の識別子だけにする。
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

fn scan() -> Vec<Found> {
    let files = rust_files();
    // 走査が空振りしていないこと。パスの組み立てを間違えると 0 ファイルでも
    // 「許可リスト外は無い」が成立してしまう。
    assert!(
        files.len() > 100,
        "走査結果が {} ファイルしかない。走査対象の組み立てに失敗している可能性がある",
        files.len()
    );
    let mut out = Vec::new();
    for path in files {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        // 解析するのはキーワード `unsafe` を含むファイルだけ（必要条件なので取りこぼさない）。
        if !src.contains("unsafe") {
            continue;
        }
        out.extend(find_impls(&rel(&path), &src));
    }
    out.sort();
    out
}

/// impl 行の直上に連なるコメント行（`//` で始まる行）を、近い順に返す。
fn comment_block_above(src: &str, line: usize) -> Vec<&str> {
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    let mut i = line.saturating_sub(1); // `line` は 1 始まりなので index は line-1、その 1 つ上から
    while i > 0 {
        i -= 1;
        let t = lines[i].trim_start();
        if t.starts_with("//") {
            out.push(lines[i]);
        } else {
            break;
        }
    }
    out
}

fn allowed_table() -> String {
    ALLOWED
        .iter()
        .map(|a| {
            format!(
                "  {}: `unsafe impl {} for {}` ← {}",
                a.file, a.trait_name, a.ty, a.required_by
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `unsafe impl Send/Sync` は [`ALLOWED`] の 7 本だけ。
///
/// 増えていたら、まずフィールドが全部 `Send`（`Sync`）で自動導出で足りないかを見る。足りるなら
/// `unsafe impl` は要らない（書くと検査だけが黙る）。足りないなら、どの境界が要求しているかを
/// `SAFETY:` コメントと許可リストの両方に書いて足す。
#[test]
fn unsafe_send_sync_impls_are_exactly_the_allowlisted_ones() {
    let found = scan();
    let found_keys: BTreeSet<_> = found.iter().map(Found::key).collect();
    let allowed_keys: BTreeSet<_> = ALLOWED
        .iter()
        .map(|a| {
            (
                a.file.to_string(),
                a.ty.to_string(),
                a.trait_name.to_string(),
            )
        })
        .collect();

    let extra: Vec<String> = found
        .iter()
        .filter(|f| !allowed_keys.contains(&f.key()))
        .map(|f| {
            format!(
                "  {}:{}: `unsafe impl {} for {}`",
                f.file, f.line, f.trait_name, f.ty
            )
        })
        .collect();
    let missing: Vec<String> = ALLOWED
        .iter()
        .filter(|a| {
            !found_keys.contains(&(
                a.file.to_string(),
                a.ty.to_string(),
                a.trait_name.to_string(),
            ))
        })
        .map(|a| format!("  {}: `unsafe impl {} for {}`", a.file, a.trait_name, a.ty))
        .collect();

    assert!(
        extra.is_empty() && missing.is_empty(),
        "`unsafe impl Send/Sync` は許可リストと一致させる（#2044）。\n\
         許可リストに無いもの:\n{}\n\
         許可リストにあるのに見つからないもの（消した・移した・改名したなら許可リストも直す）:\n{}\n\
         許可リスト:\n{}",
        if extra.is_empty() {
            "  （なし）".to_string()
        } else {
            extra.join("\n")
        },
        if missing.is_empty() {
            "  （なし）".to_string()
        } else {
            missing.join("\n")
        },
        allowed_table()
    );
}

/// 許可された impl の直上には `SAFETY:` のコメントがあり、要求元がそこに書かれていること。
///
/// 許可リストは「何本あるか」を守り、こちらは「なぜ要るか」がコードの隣に残っていることを守る。
/// 次に棚卸しする人が、また全部外して測り直す羽目にならないように。
#[test]
fn every_unsafe_send_sync_impl_carries_a_safety_comment() {
    let found = scan();
    assert!(
        !found.is_empty(),
        "走査が 1 本も拾っていない。走査器が壊れている"
    );
    let mut offenders = Vec::new();
    for f in &found {
        let src = fs::read_to_string(common::repo_root().join(&f.file))
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", f.file));
        let block = comment_block_above(&src, f.line);
        if !block.iter().any(|l| l.contains("SAFETY")) {
            offenders.push(format!(
                "  {}:{}: `unsafe impl {} for {}`",
                f.file, f.line, f.trait_name, f.ty
            ));
        }
    }
    assert!(
        offenders.is_empty(),
        "`unsafe impl Send/Sync` の直上には `// SAFETY:` で根拠と要求元を書く（#2044）:\n{}",
        offenders.join("\n")
    );
}

/// 走査器の固定テスト。PR#2047 のレビューで順に示された抜け道を全部並べてある——文字列で
/// 探す走査器はこのどれかで緑のまま素通りした。
///
/// - `mod tests` の中でインデントされた行を拾う（#2044 起票時に行頭固定の grep が取りこぼした形）。
/// - 関数本体の中の impl も拾う。
/// - コメント・文字列リテラルの中は拾わない。
/// - `Send` / `Sync` 以外の `unsafe impl` は拾わない。負の impl（`impl !Send`）は unstable
///   なので対象外（`syn` は解析できるが `modifiers.polarity` の bang で弾く）。
/// - `unsafe` と `impl` の間が改行・タブ・複数空白でも拾う（1 回目: 半角空白 1 個に固定
///   されていると `unsafe` の直後で改行すれば素通りできた）。
/// - `unsafe_impl` のような識別子は拾わない。
/// - ジェネリクス境界がネストしていても（`impl<T: Trait<Option<u8>>>`）拾う（2 回目: 最初の
///   `>` で切るとトレイト名が `>>` になった）。型引数が複数でも `where` 節が付いても拾う。
/// - const 式中の演算子（`impl<T: Bound<{ 1 > 0 }>>`）や `=>` があっても拾う（3 回目:
///   文字単位で `<` `>` を数える限り、式の中の `>` で深さがずれる）。
/// - `macro_rules!` の本体にある `unsafe impl Send for $t {}` も拾う（4 回目: `syn` の AST は
///   展開前で、マクロ本体はトークン列のまま。`ItemImpl` を訪ねるだけでは見えない）。境界の
///   `Send` や `->` の `>`、const 式の `{ N > 0 }` に惑わされず、`Send` / `Sync` 以外は拾わない。
/// - マクロ本体でトレイトがメタ変数（`unsafe impl $tr for $ty {}` / `unsafe impl $($rest)* {}`）
///   なら、何のトレイトか展開しないと分からないので**保守的に拾う**（5 回目: 定義と呼び出し
///   `make_auto!(Send, A)` は別々のトークン列で結び付けられない）。トレイト名は綴りのまま
///   残るので許可リストとは一致せず、必ず落ちる。
/// - ただし見るのは**トレイトの同一性を担う最後のパスセグメント**だけ。`MyUnsafeTrait<$arg>`
///   の引数や `$crate::MyUnsafeTrait` の `$crate`、境界の中の `$crate` は同一性に関わらない
///   ので拾わない（6 回目: 任意の `$` で弾くと無関係な正当なマクロを禁止してしまう）。
///   `$crate::$tr` は最後がメタ変数なので拾う。
/// - 行番号は `unsafe` トークンの行（直上の `SAFETY` コメント探索の起点）。
#[test]
fn the_scanner_sees_indented_impls_and_ignores_comments() {
    let snippet = "\
struct A;
// SAFETY: 説明
unsafe impl Send for A {}
struct B<T>(T);
unsafe impl<T> Sync for B<T> {}
// unsafe impl Send for InComment {}
const S: &str = \"unsafe impl Sync for InString {}\";
unsafe impl std::alloc::GlobalAlloc for A {}
#[cfg(test)]
mod tests {
    struct C;
    unsafe impl Send for C {}
    unsafe impl Sync for C {}
}
struct D;
unsafe
impl Send for D {}
unsafe\timpl   Sync for D {}
struct E;
unsafe  impl<T>Sync for E {}
fn unsafe_impl() {}
struct F<T, U>(T, U);
unsafe impl<T: Iterator<Item = Option<u8>>, U> Send for F<T, U> {}
unsafe impl<T, U> Sync for F<T, U> where T: Send {}
struct G<T>(T);
unsafe impl<F: Fn() -> Option<u8>> Send for G<F> {}
trait Bound<const B: bool> {}
struct H<T>(T);
unsafe impl<T: Bound<{ 1 > 0 }>> Send for H<T> {}
unsafe impl<T: Bound<{ match 1 { _ => true } }>> Sync for H<T> {}
fn body() {
    struct I;
    unsafe impl Send for I {}
}
macro_rules! make_send {
    ($t:ty) => {
        unsafe impl Send for $t {}
    };
}
make_send!(A);
macro_rules! make_sync {
    ($t:ident) => {
        unsafe impl<F: Fn() -> u8 + Send, const N: usize> Sync for $t<F, { N > 0 }> {}
        unsafe impl std::alloc::GlobalAlloc for $t {}
    };
}
macro_rules! make_auto {
    ($tr:path, $ty:ty) => {
        unsafe impl $tr for $ty {}
    };
    ($($rest:tt)*) => {
        unsafe impl $($rest)* {}
    };
}
make_auto!(Send, A);
trait MyUnsafeTrait<T> {}
macro_rules! not_send {
    ($arg:ty, $ty:ty) => {
        unsafe impl MyUnsafeTrait<$arg> for $ty {}
        unsafe impl $crate::MyUnsafeTrait<u8> for $ty {}
        unsafe impl<T: $crate::Bound<{ 1 > 0 }>> MyUnsafeTrait<T> for $ty {}
        impl $ty { fn inherent() {} }
    };
    ($tr:ident, $ty:ty) => {
        unsafe impl $crate::$tr for $ty {}
    };
}
";
    let found = find_impls("x.rs", snippet);
    let got: Vec<(String, String, usize)> = found
        .iter()
        .map(|f| (f.trait_name.clone(), f.ty.clone(), f.line))
        .collect();
    assert_eq!(
        got,
        vec![
            ("Send".to_string(), "A".to_string(), 3),
            ("Sync".to_string(), "B".to_string(), 5),
            ("Send".to_string(), "C".to_string(), 12),
            ("Sync".to_string(), "C".to_string(), 13),
            ("Send".to_string(), "D".to_string(), 16),
            ("Sync".to_string(), "D".to_string(), 18),
            ("Sync".to_string(), "E".to_string(), 20),
            ("Send".to_string(), "F".to_string(), 23),
            ("Sync".to_string(), "F".to_string(), 24),
            ("Send".to_string(), "G".to_string(), 26),
            ("Send".to_string(), "H".to_string(), 29),
            ("Sync".to_string(), "H".to_string(), 30),
            ("Send".to_string(), "I".to_string(), 33),
            ("Send".to_string(), "$t（マクロ内）".to_string(), 37),
            (
                "Sync".to_string(),
                "$t<F,{ N > 0 }>（マクロ内）".to_string(),
                43
            ),
            ("$tr".to_string(), "$ty（マクロ内）".to_string(), 49),
            ("$($ rest)*".to_string(), "（マクロ内）".to_string(), 52),
            ("$tr".to_string(), "$ty（マクロ内）".to_string(), 65),
        ],
        "走査器の拾い方が変わっている: {found:#?}"
    );

    // `SAFETY` コメントの拾い方。A の直上にはある、C には無い。
    assert!(
        comment_block_above(snippet, 3)
            .iter()
            .any(|l| l.contains("SAFETY"))
    );
    assert!(comment_block_above(snippet, 12).is_empty());
}
