//! `AppError` の payload に、開発者が書いた日本語の文言が直書きされていないことを担保する
//! （#1652）。
//!
//! # なぜ機械で押さえるか
//!
//! `AppError` の payload は `message_args()` を通ってカタログの `{$message}` へ**素のまま**
//! 差し込まれる（`error-authentication = 認証エラー: {$message}`。
//! `error-search-unsupported = {$message}` に至っては本文まるごとが payload）。そこへ日本語の
//! リテラルを置くと、**en ロケールでも `Authentication error: ブラウザーの起動に失敗しました`**
//! と日本語が出る。
//!
//! 既存の検査はどれもここへ届かない——`all_locales_have_identical_message_keys` はキー集合しか
//! 見ず、`ja_catalog_uses_consistent_terminology` は ftl の値しか読まず、
//! `markdown_uses_consistent_terminology` は `.md` しか読まない。#1636 で
//! `oauth_token_provider.rs` の `"ブラウザーの起動に失敗しました"` を手で直したのがそれで、
//! `JA_TERMS` の doc にもこの穴が記録されていた。
//!
//! # 縛りの形
//!
//! **`AppError::<バリアント>` に続く括弧の中に、日本語文字を含む文字列リテラルが無いこと。**
//! OS／外部由来のメッセージ（`e.to_string()`、API のエラー JSON）は文字列リテラルではないので
//! 自然に対象外になり、開発者が書いた文言だけが引っかかる。
//!
//! **バリアントで区別しない（一律）。** payload が散文の `{$message}` 系だけを見る精密版も
//! 検討したが、それには `error.rs` の `message_args()` を機械解析する層が要り、そこが黙って
//! 外れると検出漏れ＝危険側へ倒れる。一律なら誤検出は「うるさく落ちる」安全側で、テストに
//! 日本語のファイル名を置きたくなったときの回避も自明（変数に束縛して渡す・ASCII にする）。
//!
//! # 除外を書かない
//!
//! `#[cfg(test)]` を飛ばす除外も置かない。`mod tests` 以外の形（分離した `tests.rs`、
//! `#[cfg(test)] fn`）で漏れるうえ、除外は*捨てる*操作なので間違えると黙って通る（#1544 /
//! #1607 の教訓）。テスト内にあった 5 か所は英語へ寄せてある。
//!
//! # 空回り防止
//!
//! 走査器が壊れると「日本語リテラル 0 件」で緑のまま倒れる。そこで
//!
//! - 走査したファイル数・見つけた `AppError::` の span 数・span 内で拾った文字列リテラル数に
//!   下限を置き、
//! - **走査器そのものを fixture で固定する**（実コードだけを相手にすると、走査器が
//!   `AppError::` を 1 つも見つけられなくなっても検出できない）。

use std::fs;
use std::path::{Path, PathBuf};

// 日本語かどうかの判定は `i18n.rs` と共有する。en カタログの `error-detail-*` を見る
// `error_detail_messages_are_translated_in_the_reference_locale` が同じ表を読むので、
// 符号位置の範囲を片方だけ足して素通しが生まれるのを防ぐ（符号位置ごとの固定テストも
// そちらにある）。
use nextfiler::infrastructure::i18n::contains_japanese;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// 走査に入れないディレクトリ。ビルド成果物と、リポジトリに含まれない入れ子の作業領域だけ。
const SKIPPED_DIRS: &[&str] = &["target", ".git", ".claude", "node_modules"];

/// 走査対象。`AppError` を構築しうる Rust ソースは実装（`src/`）と結合テスト（`tests/`）に
/// しか無い。
const SCANNED_ROOTS: &[&str] = &["src", "tests"];

// ---------------------------------------------------------------------------
// 字句解析
// ---------------------------------------------------------------------------

/// 1 つの文字列リテラル。`start` は**中身**の先頭バイト位置（引用符の次）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Literal {
    start: usize,
    value: String,
}

/// ソースを、括弧の対応を数えられる形へ均した結果。
#[derive(Debug)]
struct Lexed {
    /// 元ソースと**同じバイト長**。文字列リテラル・文字リテラル・コメントを空白で潰してある。
    /// 潰す範囲は文字境界で取るので UTF-8 のまま保たれる。
    masked: String,
    /// 潰した文字列リテラルの中身。
    literals: Vec<Literal>,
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
/// コメント中の `AppError::` を構築箇所と誤認しないため。
fn lex(src: &str) -> Lexed {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let n = chars.len();
    let mut bytes = src.as_bytes().to_vec();
    let mut literals = Vec::new();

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
    }
}

// ---------------------------------------------------------------------------
// `AppError::<バリアント>( … )` の切り出し
// ---------------------------------------------------------------------------

/// `AppError::Variant` に続く括弧の中身（バイト範囲は開き括弧の次〜閉じ括弧の手前）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct ErrorSpan {
    variant: String,
    /// `AppError::` の先頭バイト位置（メッセージ用）。
    at: usize,
    start: usize,
    end: usize,
}

fn closing_of(open: char) -> char {
    match open {
        '(' => ')',
        '[' => ']',
        '{' => '}',
        other => panic!("開き括弧ではない: {other}"),
    }
}

/// `masked` の `open` 位置から対応する閉じ括弧を探し、その位置を返す。
fn match_bracket(masked: &str, open: usize) -> Option<usize> {
    let bytes = masked.as_bytes();
    let mut stack: Vec<char> = Vec::new();
    for (i, &b) in bytes.iter().enumerate().skip(open) {
        let c = b as char;
        match c {
            '(' | '[' | '{' => stack.push(c),
            ')' | ']' | '}' => {
                let expected = stack.pop().map(closing_of)?;
                if expected != c {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// 走査する接頭辞。
///
/// `AppError::` だけでは足りない——payload が [`ErrorDetail`] になった今、詳細文は
/// `ErrorDetail::Raw("…")` の形でも書ける。それを `AppError::` の外側のヘルパー関数
/// （`smb_filesystem/connection.rs` の `detail()` が実例）へ置かれると素通りする。
///
/// [`ErrorDetail`]: nextfiler::domain::error::ErrorDetail
const MARKERS: &[&str] = &["AppError::", "ErrorDetail::"];

fn error_spans(lexed: &Lexed) -> Vec<ErrorSpan> {
    let masked = &lexed.masked;
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    for marker in MARKERS {
        let mut from = 0usize;
        while let Some(rel) = masked[from..].find(marker) {
            let at = from + rel;
            from = at + marker.len();
            let mut i = from;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let variant = format!("{marker}{}", &masked[from..i]);
            if variant == *marker {
                continue;
            }
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || !matches!(bytes[i], b'(' | b'{') {
                // 引数を取らないもの（`AppError::Unauthorized`、型注釈の `ErrorDetail`）。
                continue;
            }
            let Some(close) = match_bracket(masked, i) else {
                panic!("`{variant}` の括弧が閉じていない（走査器の不具合の可能性）");
            };
            out.push(ErrorSpan {
                variant,
                at,
                start: i + 1,
                end: close,
            });
        }
    }
    out.sort_by_key(|s| s.at);
    out
}

// ---------------------------------------------------------------------------
// リポジトリ走査
// ---------------------------------------------------------------------------

fn rust_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for root in SCANNED_ROOTS {
        collect(&repo_root().join(root), &mut out);
    }
    out.sort();
    assert!(
        !out.is_empty(),
        "Rust ソースが 1 つも見つからない。走査の起点かスキップ規則が壊れている"
    );
    out
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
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
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn rel(path: &Path) -> String {
    path.strip_prefix(repo_root())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn line_of(src: &str, byte: usize) -> usize {
    src[..byte.min(src.len())].matches('\n').count() + 1
}

/// 走査の集計。下限ガード（空回り防止）にも使う。
#[derive(Debug, Default)]
struct Tally {
    files: usize,
    spans: usize,
    literals_in_spans: usize,
}

/// 1 ファイルぶんの違反を集める。
fn violations_in(src: &str, tally: &mut Tally) -> Vec<(usize, String, String)> {
    let lexed = lex(src);
    let mut out = Vec::new();
    for span in error_spans(&lexed) {
        tally.spans += 1;
        for literal in &lexed.literals {
            if literal.start < span.start || literal.start >= span.end {
                continue;
            }
            tally.literals_in_spans += 1;
            if contains_japanese(&literal.value) {
                out.push((
                    line_of(src, span.at),
                    span.variant.clone(),
                    literal.value.clone(),
                ));
            }
        }
    }
    out
}

/// 生成時にロケールを固定してしまう呼び出し。`AppError::…` / `ErrorDetail::…` の括弧の中に
/// これがあると、詳細文が**作った時点の言語**で焼き付く（#1652 / PR #1655 のレビュー指摘）。
const EAGER_RESOLVERS: &[&str] = &["crate::fl!", "i18n::tr(", "i18n::tr_args("];

/// 1 ファイルぶんの「生成時解決」を集める。
fn eager_resolutions_in(src: &str) -> Vec<(usize, String, String)> {
    let lexed = lex(src);
    let mut out = Vec::new();
    for span in error_spans(&lexed) {
        // `masked` は文字列・コメントを潰してあるので、コメント中の例示には反応しない。
        let body = &lexed.masked[span.start..span.end];
        for call in EAGER_RESOLVERS {
            if body.contains(call) {
                out.push((
                    line_of(src, span.at),
                    span.variant.clone(),
                    (*call).to_string(),
                ));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 1. 本題: リポジトリに違反が無いこと
// ---------------------------------------------------------------------------

#[test]
fn app_error_payloads_carry_no_japanese_literals() {
    let mut tally = Tally::default();
    let mut report = String::new();
    let mut count = 0usize;

    for path in rust_files() {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        tally.files += 1;
        for (line, variant, value) in violations_in(&src, &mut tally) {
            count += 1;
            report.push_str(&format!(
                "  {}:{}  {}  {:?}\n",
                rel(&path),
                line,
                variant,
                value
            ));
        }
    }

    assert!(
        count == 0,
        "AppError の payload に日本語リテラルが {count} 件ある。カタログのキー\n\
         （`error-detail-*`）を足して `ErrorDetail::key(\"…\")` を渡すこと。\n\
         payload は本文へ素のまま差し込まれるので、直書きすると en ロケールでも日本語が出る:\n{report}"
    );

    // 空回り防止。走査器が壊れて 1 件も見つけられなくなっても、上の assert は通ってしまう。
    // 下限は #1652 の実測（ファイル 598 / span 893 / span 内リテラル 311）から取った、通常の
    // 増減では割らない値。
    assert!(
        tally.files >= 400,
        "走査した .rs が {} 件しかない。走査の起点が壊れている",
        tally.files
    );
    assert!(
        tally.spans >= 600,
        "`AppError::…` の span が {} 件しか見つからない。走査器が壊れている",
        tally.spans
    );
    assert!(
        tally.literals_in_spans >= 150,
        "span 内の文字列リテラルが {} 件しか取れていない。リテラル抽出が壊れている",
        tally.literals_in_spans
    );
}

/// 詳細文を**生成時に解決していない**こと（#1652 / PR #1655 のレビュー指摘）。
///
/// `tests/error_locale_deferral_test.rs` は仕組み（`ErrorDetail` を運んで表示時に解決する）を
/// 固定するが、**本番の構築箇所がその仕組みを使っているか**までは見ない——`ErrorDetail` を
/// 直接組み立てて確かめているので、`AppError::…(crate::fl!("…"))` と書いた箇所が 1 つ増えても
/// 緑のままになる。ここが実コード側の等式で、両方そろって初めて「生成時に固定しない」が守れる。
#[test]
fn app_error_payloads_are_not_resolved_at_construction_time() {
    let mut report = String::new();
    let mut count = 0usize;
    let mut files = 0usize;

    for path in rust_files() {
        let src = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        files += 1;
        for (line, variant, call) in eager_resolutions_in(&src) {
            count += 1;
            report.push_str(&format!(
                "  {}:{}  {}  {}\n",
                rel(&path),
                line,
                variant,
                call
            ));
        }
    }

    assert!(files >= 400, "走査した .rs が {files} 件しかない");
    assert!(
        count == 0,
        "生成時にロケールを固定している箇所が {count} 件ある。`ErrorDetail::key` /\n\
         `key_with` でキーと引数のまま運び、解決は `ErrorPresenter::localize` に任せること\n\
         （生成と表示の間に言語が変わると、外側だけが新しい言語になって混在する）:\n{report}"
    );
}

// ---------------------------------------------------------------------------
// 2. 走査器そのものの固定
// ---------------------------------------------------------------------------
//
// 実コードだけを相手にすると、走査器が何も見つけられなくなった状態と「違反が無い」状態を
// 区別できない。ここは合成ソースで、拾うべきものを拾い・拾ってはいけないものを拾わないことを
// 直接固定する。

/// 合成ソースを走査して `(バリアント, リテラル)` の並びを返す。
fn violations(src: &str) -> Vec<(String, String)> {
    let mut tally = Tally::default();
    violations_in(src, &mut tally)
        .into_iter()
        .map(|(_, variant, value)| (variant, value))
        .collect()
}

// fixture は raw 文字列に入れてある。走査器から見ると**外側のリテラル 1 つ**なので、
// 中の `AppError::` はコードとして解釈されない——このファイル自身が上の
// `app_error_payloads_carry_no_japanese_literals` に引っかかることはない。

#[test]
fn scanner_flags_a_plain_literal() {
    let src = r#"fn f() { Err(AppError::Unknown("失敗".to_string().into())) }"#;
    assert_eq!(
        violations(src),
        vec![("AppError::Unknown".to_string(), "失敗".to_string())]
    );
}

#[test]
fn scanner_flags_a_literal_inside_format() {
    // #1652 の起票時の計測は `AppError::…(` 直後のリテラルしか見ておらず、この形を数え落として
    // いた。span 全体を見るのはこれを拾うため。
    let src = r#"AppError::ArchiveError(format!("展開に失敗: {e}").into())"#;
    assert_eq!(
        violations(src),
        vec![(
            "AppError::ArchiveError".to_string(),
            "展開に失敗: {e}".to_string()
        )]
    );
}

#[test]
fn scanner_flags_a_literal_in_a_struct_variant() {
    // 起票時に漏れていた 6 件（`smb_filesystem/connection.rs`）はこの形。`AppError::…(` を
    // 探す測り方では `{` で始まるバリアントに届かない。
    let src = r#"AppError::SmbConnectionError { message: "共有名が見つかりません".into(), win32_code: None }"#;
    assert_eq!(
        violations(src),
        vec![(
            "AppError::SmbConnectionError".to_string(),
            "共有名が見つかりません".to_string()
        )]
    );
}

#[test]
fn scanner_flags_a_raw_string_literal() {
    let src = r##"AppError::Unknown(r#"失敗"#.to_string().into())"##;
    assert_eq!(
        violations(src),
        vec![("AppError::Unknown".to_string(), "失敗".to_string())]
    );
}

#[test]
fn scanner_ignores_japanese_outside_the_span() {
    // コメント・doc コメント・span の外のリテラルは対象外。画面に出るのは payload だけで、
    // ここまで縛ると `src/` の 4800 件超の日本語リテラル（テストの assert 文言など）が
    // 巻き添えになる。
    let src = r#"
// 失敗
/// 失敗
/* 失敗 */
let msg = "失敗";
assert!(x, "失敗した");
AppError::Unknown(msg)
"#;
    assert_eq!(violations(src), Vec::new());
}

#[test]
fn scanner_ignores_ascii_payloads() {
    let src = r#"AppError::InternalError("I18N LOADER lock poisoned".into())"#;
    assert_eq!(violations(src), Vec::new());
}

#[test]
fn scanner_does_not_treat_a_lifetime_as_a_char_literal() {
    // `'a` を文字リテラルとして食うと、次の `'` までの間にある `"` を見失い、span 内の
    // リテラルを取りこぼす。
    let src = r#"fn f<'a>(s: &'a str) { AppError::Unknown("失敗".into()); }"#;
    assert_eq!(
        violations(src),
        vec![("AppError::Unknown".to_string(), "失敗".to_string())]
    );
}

#[test]
fn scanner_does_not_count_brackets_inside_literals() {
    // `'('` や `"("` を数え込むと括弧の対応がずれ、span が本来より長く（または短く）なる。
    // ここで span が伸びると、後ろの `"失敗"` を payload と誤認する。
    let src =
        r#"AppError::Unknown(s.split('(').next().unwrap_or("(").to_string()); let t = "失敗";"#;
    assert_eq!(violations(src), Vec::new());
}

#[test]
fn scanner_handles_nested_error_construction() {
    let src = r#"AppError::Unknown(format!("{}", AppError::Unknown("失敗".into())).into())"#;
    // 外側と内側で 2 回数える（同じリテラルが両方の span に入る）。取りこぼさないことが要件で、
    // 重複して報告されるのは実害が無い。
    assert_eq!(
        violations(src),
        vec![
            ("AppError::Unknown".to_string(), "失敗".to_string()),
            ("AppError::Unknown".to_string(), "失敗".to_string()),
        ]
    );
}

// `contains_japanese` そのものの固定テスト（どの字種を拾うか）は、関数の在り処である
// `i18n.rs` の `contains_japanese_covers_the_scripts_that_reach_the_screen` にある。
