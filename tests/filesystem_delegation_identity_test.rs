//! 能力を基底 FS へ委譲する FS が、**同一性判定でも基底を名乗る**ことを書き方の側で縛る（#1763）。
//!
//! `is_same_filesystem` はインスタンス同一性（`std::ptr::eq`）で答える。別アカウントの
//! サーバーサイド copy を防ぐための意図的な規約だが、`as_writable` / `as_shell_actionable` /
//! `as_web_openable` を**別の FS インスタンスへ丸ごと転送する**ラッパー——検索結果の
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
//! 剥がすのは委譲の層だけで、剥がした後の基底どうしには従来の規約がそのまま効くこと
//! （基底が違えば別 FS）は `src/domain/file_system.rs` と
//! `src/infrastructure/search_filesystem.rs` の単体テストが測っている。

use regex::Regex;
use std::fs;
use std::path::{Path, PathBuf};

/// 検査対象。`impl FileSystem for …` はすべてこの下にある。
const SRC_DIR: &str = "src";

/// 委譲していると見なす能力アクセサ。**転送・実行が実際に通る入口**だけを載せる。
///
/// `as_compressible` は入れない。`SearchFileSystem` はこれを**わざと委譲していない**
/// （圧縮の宛先既定が検索 URL になり実体を持たないため）ので、委譲の有無の判別材料にならない。
const DELEGATED_CAPABILITIES: [&str; 3] = ["as_writable", "as_shell_actionable", "as_web_openable"];

/// 委譲ラッパーが基底を名乗るためのフック（`FileSystem::delegation_base`）。
const IDENTITY_HOOK: &str = "fn delegation_base";

/// 見つかるべき `impl FileSystem for …` の最低数。**解析が黙って空振りするのを防ぐ**ための
/// 自己検査で、許可リストではない（名前を並べると、その名前を避けるだけで素通りする）。
/// FS の実装は増えこそすれ、この数を割ることは無い。
const MIN_IMPL_BLOCKS: usize = 10;

#[test]
fn every_delegating_filesystem_declares_its_identity_base() {
    let blocks = collect_impl_blocks();
    assert!(
        blocks.len() >= MIN_IMPL_BLOCKS,
        "`impl FileSystem for …` を {} 個しか拾えていない（解析が壊れている疑い）",
        blocks.len()
    );

    let mut offenders = Vec::new();
    for block in &blocks {
        let Some(capability) = delegated_capability(&block.body) else {
            continue;
        };
        if !block.body.contains(IDENTITY_HOOK) {
            offenders.push(format!(
                "{}: `impl FileSystem for {}` は `{}` を基底 FS へ委譲しているのに \
                 `{}` を実装していない",
                block.file.display(),
                block.type_name,
                capability,
                IDENTITY_HOOK
            ));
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
        .filter(|b| delegated_capability(&b.body).is_some())
        .map(|b| b.type_name)
        .collect();

    assert!(
        !found.is_empty(),
        "委譲ラッパーが 1 つも見つからない。判別条件（{:?}）が実装の書き方とずれている",
        DELEGATED_CAPABILITIES
    );
}

struct ImplBlock {
    file: PathBuf,
    type_name: String,
    body: String,
}

/// `impl FileSystem for <型> { … }` を切り出す。`impl FileSystem for` を含む行から
/// 対応する閉じ括弧までを本文とする。
fn collect_impl_blocks() -> Vec<ImplBlock> {
    let header = Regex::new(r"impl\s+FileSystem\s+for\s+([A-Za-z0-9_:<>' ,]+?)\s*\{").unwrap();
    let mut blocks = Vec::new();
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("ソースを読めること");
        for m in header.captures_iter(&text) {
            let open = m.get(0).expect("マッチ全体").end() - 1;
            let Some(body) = balanced_block(&text[open..]) else {
                panic!("{}: `impl FileSystem` の括弧が閉じていない", file.display());
            };
            blocks.push(ImplBlock {
                file: file.clone(),
                type_name: m[1].trim().to_string(),
                body,
            });
        }
    }
    blocks
}

/// 本文が `self.<フィールド>.<能力>()` の形で能力を委譲していれば、その能力名を返す。
///
/// 行コメント（`//` / `///`）は落としてから見る——委譲していない FS の doc コメントが
/// 委譲の話を書いているだけで拾ってしまうため。
fn delegated_capability(body: &str) -> Option<&'static str> {
    let code: String = body
        .lines()
        .map(|line| match line.find("//") {
            Some(i) => &line[..i],
            None => line,
        })
        .collect::<Vec<&str>>()
        .join("\n");

    DELEGATED_CAPABILITIES.iter().copied().find(|cap| {
        let call = format!(".{cap}()");
        code.match_indices(&call).any(|(at, _)| {
            // 直前が `self.<フィールド式>` の形か（`self.as_writable()` 自身は除く）。
            let before = &code[..at];
            let Some(start) = before.rfind("self.") else {
                return false;
            };
            let receiver = &before[start + "self.".len()..];
            !receiver.is_empty() && !receiver.contains(['(', ')', ';', '\n', ' '])
        })
    })
}

/// `text` の先頭 `{` に対応する `}` までを返す（文字列リテラルと行コメント内の括弧は数えない）。
fn balanced_block(text: &str) -> Option<String> {
    let bytes: Vec<char> = text.chars().collect();
    let mut depth = 0usize;
    let mut i = 0usize;
    let mut in_string = false;
    let mut in_char = false;
    let mut in_line_comment = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_line_comment {
            if c == '\n' {
                in_line_comment = false;
            }
        } else if in_string {
            match c {
                '\\' => i += 1,
                '"' => in_string = false,
                _ => {}
            }
        } else if in_char {
            match c {
                '\\' => i += 1,
                '\'' => in_char = false,
                _ => {}
            }
        } else {
            match c {
                '/' if bytes.get(i + 1) == Some(&'/') => in_line_comment = true,
                '"' => in_string = true,
                // ライフタイム（`'a`）はクォートを開かない。
                '\'' if bytes.get(i + 1).is_some_and(|n| !n.is_alphanumeric()) => in_char = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(bytes[..=i].iter().collect());
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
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
