//! `unsafe impl Send` / `unsafe impl Sync` が許可リストの 3 本だけであることを検証する（#2044）。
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
//! 走査はコメントと文字列リテラルを潰してから行う（`common::lex`）。doc コメントや
//! このファイルの文言に書かれた `unsafe impl Send for` は数えない。`mod tests` の中の
//! インデントされた行も拾う——#2044 の起票時は行頭固定の grep で 4 本を取りこぼした。
//!
//! # 何を対象にしないか
//!
//! `Send` / `Sync` 以外の `unsafe impl`（たとえば `GlobalAlloc`）。ここで守るのは
//! スレッド境界の約束だけ。

mod common;
use common::{lex, line_of, rel, rust_files};

use std::collections::BTreeSet;
use std::fs;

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

/// 許可リスト。3 本とも `*mut c_void` を包む Win32 ハンドルを持つ型で、自動導出では `Send` に
/// ならない。**`Sync` は 1 本も要らない**（どれも共有せず move するだけ）。
///
/// 足すときは「要求元」を必ず書く。「外して通るなら外す」で棚卸しできるのは、要求元が
/// 表に残っているときだけ——#2044 では要求元を分けずに測っていて、`PipeServer` の `Send` を
/// 「不要」と誤記した（`main.rs` の `thread::spawn` が要求している）。
const ALLOWED: [Allowed; 3] = [
    Allowed {
        file: "src/infrastructure/preview_resolver.rs",
        ty: "WicPreviewBitmap",
        trait_name: "Send",
        required_by: "`PreviewBitmap: Send`（src/application/preview.rs）",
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

/// コメントと文字列リテラルを潰したソースから `unsafe impl Send/Sync for <型>` を拾う。
///
/// `unsafe` と `impl` の間は**任意の空白**（改行・タブ・複数空白）として読む。`unsafe\nimpl`
/// は有効な Rust で、綴りを `"unsafe impl"` の 1 文字列で探すと素通りする（PR#2047 レビュー
/// P2）。`cargo fmt` が均すことには頼らない——門番が整形器の実行に依存すると、整形前の
/// ツリーで測ったときだけ緩む。
///
/// `unsafe impl<T> Send for Foo<T>` のようにジェネリクスが付く形も、`impl` 直後の `<…>` を
/// 読み飛ばして拾う。型名は `for` の次のトークンから `{` を落としたもの。
fn find_impls(file: &str, src: &str) -> Vec<Found> {
    let masked = lex(src).masked;
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = masked[from..].find("unsafe") {
        let at = from + i;
        from = at + "unsafe".len();
        // 前後が識別子の一部なら `unsafe` というキーワードではない（`unsafe_fn` など）。
        if at > 0
            && masked[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let after_unsafe = &masked[from..];
        let after_impl = after_unsafe.trim_start();
        // `unsafe` の直後に空白を挟んで `impl` が来て、その後ろが識別子でないこと。
        if after_impl.len() == after_unsafe.len() {
            continue; // 空白が無い＝`unsafe` の続きが識別子（`unsafeimpl` など）か記号
        }
        let Some(rest) = after_impl.strip_prefix("impl") else {
            continue;
        };
        if rest
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let rest = rest.trim_start();
        // ジェネリクスの頭 `<…>` は**深さを数えて**読み飛ばす。最初の `>` で切ると
        // `impl<T: Trait<Option<u8>>> Send for Foo<T>` のように境界がネストした有効な Rust で
        // トレイト名が `>>` になり、許可リスト一致が緑のまま素通りする（PR#2047 レビュー再確認）。
        let rest = match skip_generic_header(rest) {
            Some(after) => after,
            None => continue,
        };
        let mut tokens = rest.split_whitespace();
        let Some(trait_name) = tokens.next() else {
            continue;
        };
        if trait_name != "Send" && trait_name != "Sync" {
            continue;
        }
        if tokens.next() != Some("for") {
            continue;
        }
        // 型は `for` の後ろから本体の `{` まで（`Foo<T, U>` のように空白を含みうる）。
        // `where` 節が挟まる形は、そこまでを型とする。
        let after_for = rest
            .trim_start()
            .strip_prefix(trait_name)
            .and_then(|s| s.trim_start().strip_prefix("for"))
            .unwrap_or("");
        let Some(brace) = after_for.find('{') else {
            continue;
        };
        let ty = after_for[..brace].trim();
        let ty = match ty.find(" where ") {
            Some(w) => ty[..w].trim(),
            None => ty,
        };
        if ty.is_empty() {
            continue;
        }
        out.push(Found {
            file: file.to_string(),
            ty: ty.to_string(),
            trait_name: trait_name.to_string(),
            line: line_of(&masked, at),
        });
    }
    out
}

/// `impl` の直後に `<…>` があれば、`<` と `>` の対応を数えて閉じたところまで読み飛ばす。
/// 無ければそのまま返す。閉じないなら `None`（壊れたソースは拾わない）。
///
/// `->`（関数ポインタ型の戻り値）の `>` は対応の `>` ではないので数えない。
fn skip_generic_header(s: &str) -> Option<&str> {
    let Some(inner) = s.strip_prefix('<') else {
        return Some(s);
    };
    let mut depth = 1usize;
    let mut prev = '<';
    for (i, c) in inner.char_indices() {
        match c {
            '<' => depth += 1,
            '>' if prev != '-' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&inner[i + c.len_utf8()..]);
                }
            }
            _ => {}
        }
        prev = c;
    }
    None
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
        // 前置の絞り込みも綴りに固定しない（`unsafe\nimpl` をここで落とすと走査器へ届かない）。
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

/// `unsafe impl Send/Sync` は [`ALLOWED`] の 3 本だけ。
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

/// 走査器の固定テスト。
///
/// - `mod tests` の中でインデントされた行を拾う（#2044 起票時に行頭固定の grep が取りこぼした形）。
/// - ジェネリクス付きも拾う。
/// - コメント・文字列リテラルの中は拾わない。
/// - `Send` / `Sync` 以外の `unsafe impl` は拾わない。
/// - `unsafe` と `impl` の間が改行・タブ・複数空白でも拾う（PR#2047 レビュー P2。ここが
///   半角空白 1 個に固定されていると、`unsafe` の直後で改行すれば許可リストを素通りできる）。
/// - `unsafe_impl` のような識別子は拾わない。
/// - ジェネリクス境界がネストしていても（`impl<T: Trait<Option<u8>>>`）拾う。型引数が複数
///   （`Foo<T, U>`）でも、`where` 節が付いても、型名を正しく切り出す（PR#2047 レビュー再確認。
///   最初の `>` で切るとトレイト名が `>>` になって素通りしていた）。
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
            ("Sync".to_string(), "B<T>".to_string(), 5),
            ("Send".to_string(), "C".to_string(), 12),
            ("Sync".to_string(), "C".to_string(), 13),
            ("Send".to_string(), "D".to_string(), 16),
            ("Sync".to_string(), "D".to_string(), 18),
            ("Sync".to_string(), "E".to_string(), 20),
            ("Send".to_string(), "F<T, U>".to_string(), 23),
            ("Sync".to_string(), "F<T, U>".to_string(), 24),
            ("Send".to_string(), "G<F>".to_string(), 26),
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
