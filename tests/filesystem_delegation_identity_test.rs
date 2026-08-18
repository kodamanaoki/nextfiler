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

#[test]
fn every_delegating_filesystem_declares_its_identity_base() {
    let blocks = collect_impl_blocks();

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

/// 解析が **`impl` 行を 1 つも取りこぼしていない**ことを確かめる（#1763）。
///
/// 数を決め打ちにはしない（実装は増えるし、数だけ合わせても中身は保証されない）。
/// 代わりに「`FileSystem for` を含む `impl` 行」を素朴に数え、切り出せた本文の数と**一致**する
/// ことを要求する。ジェネリック（`impl<P: CloudProvider> FileSystem for …`）やパス修飾
/// （`impl crate::domain::FileSystem for …`）といった**書き方の揺れで黙って見落とす**のを、
/// この等式が止める。実際、最初の実装は正規表現でこの 2 形を落としていた。
#[test]
fn the_parser_sees_every_filesystem_impl_line() {
    let mut header_lines = 0usize;
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("ソースを読めること");
        header_lines += text.lines().filter(|line| is_impl_header(line)).count();
    }

    assert_eq!(
        collect_impl_blocks().len(),
        header_lines,
        "`impl … FileSystem for …` の行数と切り出せた本文の数が食い違う（解析の取りこぼし）"
    );
    assert!(
        header_lines > 0,
        "`impl FileSystem for` が 1 つも見つからない"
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

/// `FileSystem` トレイトの実装ヘッダー行か。
///
/// 判定は**行の形だけ**で行い、正規表現は使わない。ジェネリック
/// （`impl<P: CloudProvider> FileSystem for RestCloudFileSystem<P> {`）とパス修飾
/// （`impl crate::domain::FileSystem for ProbingFileSystem {`）が実在するため、
/// `impl` の直後にトレイト名が来ることを前提にすると落ちる。
///
/// `WritableFileSystem` 等の**別トレイト**を拾わないよう、`FileSystem` の直前が
/// 語を構成する文字でないことまで見る。
fn is_impl_header(line: &str) -> bool {
    let trimmed = line.trim_start();
    if !trimmed.starts_with("impl") {
        return false;
    }
    trait_name_at(trimmed).is_some()
}

/// ヘッダー行の中で `FileSystem for ` が始まる位置（別トレイトの語尾なら `None`）。
fn trait_name_at(line: &str) -> Option<usize> {
    line.match_indices("FileSystem for ").find_map(|(at, _)| {
        let preceded_by_word = line[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        (!preceded_by_word).then_some(at)
    })
}

/// `impl … FileSystem for <型> { … }` を切り出す。ヘッダー行の後の最初の `{` から
/// 対応する閉じ括弧までを本文とする。
fn collect_impl_blocks() -> Vec<ImplBlock> {
    let mut blocks = Vec::new();
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("ソースを読めること");
        let mut offset = 0usize;
        for line in text.split_inclusive('\n') {
            let line_start = offset;
            offset += line.len();
            let Some(at) = trait_name_at(line.trim_start()) else {
                continue;
            };
            if !is_impl_header(line) {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            let after = line_start + indent + at + "FileSystem for ".len();
            let Some(open) = text[after..].find('{').map(|i| after + i) else {
                panic!("{}: `impl FileSystem` の本文が始まらない", file.display());
            };
            let Some(body) = balanced_block(&text[open..]) else {
                panic!("{}: `impl FileSystem` の括弧が閉じていない", file.display());
            };
            blocks.push(ImplBlock {
                file: file.clone(),
                type_name: text[after..open].trim().to_string(),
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
