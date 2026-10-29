//! Rust ソースを走査する検査で共有する字句解析とファイル列挙。
//!
//! # なぜ共有するか
//!
//! 「開発者が書いた日本語が、カタログを通らずに利用者へ届く」経路を押さえる検査が 2 本ある。
//!
//! - [`tests/error_message_i18n_test.rs`] — `AppError` / `ErrorDetail` の payload（#1652）
//! - [`tests/browser_page_i18n_test.rs`] — ブラウザーへ返す HTTP レスポンス／HTML（#1658）
//!
//! どちらも「コメントと文字列リテラルを見分けたうえで、リテラルの中身を読む」ところから始まる。
//! ここを複製すると、片方だけ直したときにもう片方が黙って緩む（門番を 2 か所に割ると片方を
//! 外しても緑になる、#1625 と同じ形）。走査器そのものの固定テストは、それを使う側のファイルに
//! 置いてある。
//!
//! コメントの言語の検査（`tests/english_comments_test.rs`, #2596）も同じ走査器でコメントだけを
//! 取り出す——文字列リテラル中の `"//"` をコメントの始まりと誤認しないため。
//!
//! [`tests/error_message_i18n_test.rs`]: ../error_message_i18n_test.rs
//! [`tests/browser_page_i18n_test.rs`]: ../browser_page_i18n_test.rs

// 片方の結合テストからしか使わない項目がある。テストバイナリごとに別々にコンパイルされるので、
// 使われない側で `dead_code` になる。
#![allow(dead_code)]

/// `src/presentation` の関数を拾い、呼び出しを遡って閉包を作る走査器（#1725 / #1896）。
pub mod fn_scan;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// 走査に入れないディレクトリ。ビルド成果物と、リポジトリに含まれない入れ子の作業領域だけ。
const SKIPPED_DIRS: &[&str] = &["target", ".git", ".claude", "node_modules"];

/// 走査対象。Rust ソースは実装（`src/`）と結合テスト（`tests/`）にしか無い。
const SCANNED_ROOTS: &[&str] = &["src", "tests"];

pub fn rust_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in SCANNED_ROOTS {
        collect(&repo_root().join(root), &mut out, &|path| {
            path.extension().is_some_and(|e| e == "rs")
        });
    }
    out.sort();
    assert!(
        !out.is_empty(),
        "Rust ソースが 1 つも見つからない。走査の起点かスキップ規則が壊れている"
    );
    out
}

/// リポジトリ内のファイルを種類で絞らずに全部集める。
///
/// 製品名の綴り（`tests/product_name_test.rs`, #1662）は Rust にも Markdown にも設定サンプルにも
/// PowerShell にも書かれるので、**拡張子の許可リストを持たない**。テキストかどうかは中身で見る
/// ——拡張子で絞ると、新しい種類のファイルが黙って走査の外へ落ちる。
pub fn all_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect(&repo_root(), &mut out, &|_| true);
    out.sort();
    assert!(
        !out.is_empty(),
        "ファイルが 1 つも見つからない。走査の起点かスキップ規則が壊れている"
    );
    out
}

/// **リポジトリーに載る**ファイルだけを集める（`.gitignore` を効かせる）。
///
/// [`all_files`] との違いは、そこに無いファイルを見ないこと。公開の不変条件を測る検査
/// （`tests/publishing_test.rs`, #1511）にとっては、これが正しい母集合になる——利用者
/// ごとの `config.toml` や `.agent/` のようなローカル実データは**個人の値が入っているのが
/// 正当**なので、ディスクを素直に舐めると検査が「正しい状態」で赤になる。
///
/// `--cached --others --exclude-standard` は「追跡済み ＋ 未追跡だが無視されていない」を
/// 返す。追跡済みだけに絞ると、`git add` 前の新しいファイルが走査の外へ落ちる——公開前に
/// 見たいのは**コミットされうるもの全部**なので、そこは落とさない。
pub fn tracked_files() -> Vec<PathBuf> {
    let root = repo_root();
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output()
        .expect("git ls-files を実行できない");
    assert!(
        out.status.success(),
        "git ls-files が失敗した: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // `-z` は NUL 区切りで、パスの引用（`core.quotepath`）も無効になる。
    let listing = String::from_utf8(out.stdout).expect("git ls-files の出力が UTF-8 でない");
    let mut files: Vec<PathBuf> = listing
        .split('\0')
        .filter(|line| !line.is_empty())
        .map(|line| root.join(line))
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "リポジトリーに載るファイルが 1 つも見つからない。git ls-files の呼び方が壊れている"
    );
    files
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>, keep: &dyn Fn(&Path) -> bool) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{} を読めない: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("ディレクトリエントリを読めない").path();
        if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if SKIPPED_DIRS.contains(&name) {
                continue;
            }
            collect(&path, out, keep);
        } else if keep(&path) {
            out.push(path);
        }
    }
}

pub fn rel(path: &Path) -> String {
    path.strip_prefix(repo_root())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn line_of(src: &str, byte: usize) -> usize {
    src[..byte.min(src.len())].matches('\n').count() + 1
}

/// テキストとして読めないファイルが置かれてよい場所（ディレクトリは末尾 `/`、単体は
/// リポジトリ相対パス）。全ファイル走査の検査（`tests/product_name_test.rs` /
/// `tests/publishing_test.rs` / `tests/control_char_test.rs`）が共有する。
///
/// - `tests/fixtures/` — 書庫の展開を検証するためのデータ（`.zip` / `.7z` / `.iso` など）。
/// - `assets/icons/nextfiler.ico` — アプリアイコン（#2193）。`gen_app_icon` が SVG から作る
///   生成物で、綴りや識別子を持ちうる原本は `nextfiler.svg` のほう（そちらは走査に入る）。
///
/// ここ以外に現れたら、それが本当に走査しなくてよいものか人が決める必要がある。
pub const BINARY_PLACES: &[&str] = &["tests/fixtures/", "assets/icons/nextfiler.ico"];

/// `rel`（[`rel`] の形）が [`BINARY_PLACES`] のどれかに当たるか。
pub fn is_allowed_binary(rel: &str) -> bool {
    BINARY_PLACES.iter().any(|place| {
        if place.ends_with('/') {
            rel.starts_with(place)
        } else {
            rel == *place
        }
    })
}

// ---------------------------------------------------------------------------
// 字句解析
// ---------------------------------------------------------------------------

/// 1 つの文字列リテラル。`start` は**中身**の先頭バイト位置（引用符の次）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Literal {
    pub start: usize,
    pub value: String,
}

/// ソースを、括弧の対応を数えられる形へ均した結果。
#[derive(Debug)]
pub struct Lexed {
    /// 元ソースと**同じバイト長**。文字列リテラル・文字リテラル・コメントを空白で潰してある。
    /// 潰す範囲は文字境界で取るので UTF-8 のまま保たれる。
    pub masked: String,
    /// 潰した文字列リテラルの中身。
    pub literals: Vec<Literal>,
    /// 潰したコメント（`//` / `/* */` を含む全文）。
    pub comments: Vec<Comment>,
}

/// 1 つのコメント。`start` は先頭の `/` のバイト位置。`text` は区切り記号ごとの全文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub start: usize,
    pub text: String,
}

/// `r"..."` / `r#"..."#` / `br#"..."#` の開始なら `(先頭の `#` の個数, 中身の開始 index)`。
/// index は `chars` 上の位置。
fn raw_string_start(chars: &[(usize, char)], i: usize) -> Option<(usize, usize)> {
    // 直前が識別子の一部なら `r` は接頭辞ではない（`for` の `r` など）。
    if i > 0 {
        let prev = chars[i - 1].1;
        if prev.is_alphanumeric() || prev == '_' {
            return None;
        }
    }
    let mut j = i;
    if chars.get(j).map(|(_, c)| *c) == Some('b') {
        j += 1;
    }
    if chars.get(j).map(|(_, c)| *c) != Some('r') {
        return None;
    }
    j += 1;
    let hash_start = j;
    while chars.get(j).map(|(_, c)| *c) == Some('#') {
        j += 1;
    }
    if chars.get(j).map(|(_, c)| *c) != Some('"') {
        return None;
    }
    Some((j - hash_start, j + 1))
}

/// 文字列リテラル・文字リテラル・コメントを空白へ潰す。
///
/// 潰す理由は 2 つ。括弧の対応を数えるときに `"("` や `'('` を数え込まないためと、
/// コメント中の記述を実コードと誤認しないため（doc コメントに例として書いた HTML や
/// `AppError::` が違反として挙がってしまう）。
pub fn lex(src: &str) -> Lexed {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let n = chars.len();
    let mut bytes = src.as_bytes().to_vec();
    let mut literals = Vec::new();
    let mut comments = Vec::new();

    // chars 上の [from, to) を元ソースのバイト範囲へ直して空白で埋める。
    let byte_at =
        |idx: usize| -> usize { chars.get(idx).map(|(b, _)| *b).unwrap_or_else(|| src.len()) };

    let mut i = 0usize;
    while i < n {
        let c = chars[i].1;

        // 行コメント
        if c == '/' && chars.get(i + 1).map(|(_, c)| *c) == Some('/') {
            let start = i;
            while i < n && chars[i].1 != '\n' {
                i += 1;
            }
            comments.push(Comment {
                start: byte_at(start),
                text: src[byte_at(start)..byte_at(i)].to_string(),
            });
            bytes[byte_at(start)..byte_at(i)].fill(b' ');
            continue;
        }

        // ブロックコメント（Rust は入れ子にできる）
        if c == '/' && chars.get(i + 1).map(|(_, c)| *c) == Some('*') {
            let start = i;
            let mut depth = 0usize;
            while i < n {
                if chars[i].1 == '/' && chars.get(i + 1).map(|(_, c)| *c) == Some('*') {
                    depth += 1;
                    i += 2;
                    continue;
                }
                if chars[i].1 == '*' && chars.get(i + 1).map(|(_, c)| *c) == Some('/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                    continue;
                }
                i += 1;
            }
            comments.push(Comment {
                start: byte_at(start),
                text: src[byte_at(start)..byte_at(i)].to_string(),
            });
            bytes[byte_at(start)..byte_at(i)].fill(b' ');
            continue;
        }

        // raw 文字列
        if let Some((hashes, body)) = raw_string_start(&chars, i) {
            let mut j = body;
            let end = loop {
                if j >= n {
                    break n;
                }
                if chars[j].1 == '"'
                    && (1..=hashes).all(|k| chars.get(j + k).map(|(_, c)| *c) == Some('#'))
                {
                    break j;
                }
                j += 1;
            };
            literals.push(Literal {
                start: byte_at(body),
                value: chars[body..end].iter().map(|(_, c)| *c).collect(),
            });
            let after = (end + 1 + hashes).min(n);
            bytes[byte_at(i)..byte_at(after)].fill(b' ');
            i = after;
            continue;
        }

        // 通常の文字列リテラル（`b"..."` の `b` は直前のコード片に残るが無害）
        if c == '"' {
            let body = i + 1;
            let mut j = body;
            let mut value = String::new();
            while j < n {
                let ch = chars[j].1;
                if ch == '\\' {
                    value.push(ch);
                    if let Some((_, next)) = chars.get(j + 1) {
                        value.push(*next);
                    }
                    j += 2;
                    continue;
                }
                if ch == '"' {
                    break;
                }
                value.push(ch);
                j += 1;
            }
            literals.push(Literal {
                start: byte_at(body),
                value,
            });
            let after = (j + 1).min(n);
            bytes[byte_at(i)..byte_at(after)].fill(b' ');
            i = after;
            continue;
        }

        // 文字リテラル。ライフタイム（`'a`）とは形で見分ける——見分けないと `'a str|` から
        // 次の `'` までを丸ごと食い、その途中の `"` を見失う。
        if c == '\'' {
            if chars.get(i + 1).map(|(_, c)| *c) == Some('\\') {
                let mut j = i + 2;
                while j < n && chars[j].1 != '\'' {
                    j += 1;
                }
                let after = (j + 1).min(n);
                bytes[byte_at(i)..byte_at(after)].fill(b' ');
                i = after;
                continue;
            }
            if chars.get(i + 2).map(|(_, c)| *c) == Some('\'') {
                let after = i + 3;
                bytes[byte_at(i)..byte_at(after)].fill(b' ');
                i = after;
                continue;
            }
            // ライフタイム。1 文字だけ進める。
            i += 1;
            continue;
        }

        i += 1;
    }

    Lexed {
        masked: String::from_utf8(bytes).expect("空白で潰す範囲は文字境界なので UTF-8 のまま"),
        literals,
        comments,
    }
}
