//! ソースと文書に C0 制御文字が混ざっていないこと（#2388）。
//!
//! # なぜ機械で押さえるか
//!
//! Bash や JSON を経由してファイルを書くと、raw 文字列の中の `\a` `\b` `\f` `\t` がエスケープ
//! として解釈され、BEL(0x07)・BS(0x08)・FF(0x0C)・TAB の 1 バイトに化けて入ることがある。
//! 端末ではこれらが**見えない**（`r"C:\alpha.txt"` が `r"C:lpha.txt"` と欠けて見える）うえ、
//! テストはパスの形まで見ないので緑のまま残る。PR#2387 は 8 ファイル 20 か所をこれで直した。
//! 書き手の注意では防げない（化けた瞬間に見えなくなる）ので、出口で押さえる。
//!
//! # 縛りの形
//!
//! - **TAB・LF・CR 以外の C0（0x00–0x08・0x0B・0x0C・0x0E–0x1F）は全テキストで禁止。**
//!   正当な用途が 1 件も無いので許可リストを持たない。
//! - **TAB は [`TAB_ALLOWED`] のファイルにだけ許す。** Rust は rustfmt が空白で揃え、文書も
//!   空白で字下げしているので、生の TAB は `\t` が化けたものとみなせる。許可したファイルから
//!   TAB が消えたら赤にする——許可リストの行が空回りしたまま残らないように。
//! - **CR は直後が LF でないものだけを見る。** `\r` も JSON や `printf` で化け、行頭へ戻るので
//!   端末では見えない。一方で改行の正規化は `.gitattributes` の `eol=lf` と
//!   `tests/source_reading_eol_test.rs`（#2039）の担当で、宣言前に checkout した作業ツリーには
//!   CRLF が残りうる。CRLF の CR まで見ると、その機械でだけ赤になる。
//! - **`\n` の化けは捕まえられない。** LF そのものと区別できないため。
//!
//! # 走査の外へ落ちないこと
//!
//! 母集合は [`common::tracked_files`]（`git add` 前の新しいファイルも入る）。拡張子では絞らず、
//! テキストとして読めなかったファイルだけを外し、その全部が [`common::BINARY_PLACES`] の下に
//! あることと、走査数 + 除外数 == 総数を確かめる（`tests/product_name_test.rs` と同じ型）。
//! NUL を含むファイルはここでバイナリ扱いになるので、ソースへ NUL が混ざった場合は
//! 「`BINARY_PLACES` の外にバイナリがある」として落ちる。

mod common;

use std::fmt::Write as _;
use std::fs;

/// 生の TAB を含んでよいファイル（リポジトリ相対パス）と、その理由。
const TAB_ALLOWED: &[(&str, &str)] = &[
    (
        "docs/dev/development/migemo_dictionary.md",
        "辞書形式（TSV）の説明。TAB 区切りの例そのものが本文",
    ),
    (
        "nextfiler.code-workspace",
        "VS Code が書き出す JSON。字下げが TAB",
    ),
];

/// C0 の略号。失敗メッセージで、見えない文字を名前で示すのに使う。
const C0_NAMES: [&str; 32] = [
    "NUL", "SOH", "STX", "ETX", "EOT", "ENQ", "ACK", "BEL", "BS", "TAB", "LF", "VT", "FF", "CR",
    "SO", "SI", "DLE", "DC1", "DC2", "DC3", "DC4", "NAK", "SYN", "ETB", "CAN", "EM", "SUB", "ESC",
    "FS", "GS", "RS", "US",
];

/// 化けた元として疑わしいエスケープ。該当しない文字は `None`。
fn likely_escape(c: char) -> Option<&'static str> {
    match c {
        '\u{07}' => Some(r"\a"),
        '\u{08}' => Some(r"\b"),
        '\t' => Some(r"\t"),
        '\r' => Some(r"\r"),
        '\u{0B}' => Some(r"\v"),
        '\u{0C}' => Some(r"\f"),
        '\u{1B}' => Some(r"\e"),
        _ => None,
    }
}

/// 1 か所の違反。`line` / `column` は 1 始まりで、`column` は文字単位。
#[derive(Debug, PartialEq, Eq)]
struct Finding {
    line: usize,
    column: usize,
    ch: char,
}

/// `text` の中で、許されない C0 文字の位置を返す。`allow_tab` が偽なら TAB も違反に数える。
/// CR は CRLF の一部（行末）なら通し、それ以外の位置にあれば違反に数える。
fn control_chars(text: &str, allow_tab: bool) -> Vec<Finding> {
    let mut out = Vec::new();
    let final_line = text.matches('\n').count();
    for (i, line) in text.split('\n').enumerate() {
        let last = line.chars().count().saturating_sub(1);
        for (j, ch) in line.chars().enumerate() {
            let forbidden = match ch {
                // 行末の CR は CRLF。ただし最終行（後ろに LF が無い）の CR は孤立。
                '\r' => j != last || i == final_line,
                '\t' => !allow_tab,
                c => c.is_ascii_control() && (c as u32) < 0x20,
            };
            if forbidden {
                out.push(Finding {
                    line: i + 1,
                    column: j + 1,
                    ch,
                });
            }
        }
    }
    out
}

fn describe(f: &Finding) -> String {
    let code = f.ch as u32;
    let name = C0_NAMES[code as usize];
    match likely_escape(f.ch) {
        Some(esc) => format!("U+{code:04X} {name}（`{esc}` が化けた疑い）"),
        None => format!("U+{code:04X} {name}"),
    }
}

/// リポジトリに載るテキストに、許されない C0 制御文字が無いこと。
#[test]
fn no_control_characters_in_text_files() {
    let files = common::tracked_files();
    let mut scanned = 0usize;
    let mut skipped = Vec::new();
    // 許可した各ファイルが実際に TAB を含んでいたか。
    let mut tab_seen = vec![false; TAB_ALLOWED.len()];
    let mut report = String::new();

    for path in &files {
        let rel = common::rel(path);
        let bytes = fs::read(path).unwrap_or_else(|e| panic!("{rel} を読めない: {e}"));
        // NUL を含む UTF-8 は書庫やディスクイメージ。拡張子ではなく中身で切り分ける。
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => {
                skipped.push(rel);
                continue;
            }
        };
        scanned += 1;

        let allowed = TAB_ALLOWED.iter().position(|(p, _)| *p == rel);
        if let Some(i) = allowed {
            tab_seen[i] |= text.contains('\t');
        }
        for f in control_chars(&text, allowed.is_some()) {
            let _ = writeln!(report, "  {rel}:{}:{}: {}", f.line, f.column, describe(&f));
        }
    }

    assert_eq!(
        scanned + skipped.len(),
        files.len(),
        "走査から外れたファイルを数え損ねている"
    );
    let stray: Vec<&String> = skipped
        .iter()
        .filter(|rel| !common::is_allowed_binary(rel))
        .collect();
    assert!(
        stray.is_empty(),
        "テキストとして読めない（または NUL を含む）ファイルが {:?} の外にある。\
         ソースへ NUL が混ざっていないか、走査しなくてよいものかを確かめること:\n{stray:#?}",
        common::BINARY_PLACES
    );
    for (i, (rel, why)) in TAB_ALLOWED.iter().enumerate() {
        assert!(
            tab_seen[i],
            "TAB_ALLOWED の `{rel}`（{why}）に TAB が無い（またはファイルが無い）。\
             用途が消えたなら TAB_ALLOWED からも消すこと"
        );
    }
    assert!(
        report.is_empty(),
        "制御文字が混ざっている。Bash や JSON を経由した書き込みで、raw 文字列の中の \
         `\\a` `\\b` `\\f` `\\r` `\\t` などがエスケープとして解釈された可能性が高い（PR#2387）。\
         生の TAB が正当なファイルなら TAB_ALLOWED へ理由つきで足すこと:\n{report}"
    );
}

/// 走査器の固定テスト。落とす形と通す形を両方押さえる——落とす側だけだと、判定を
/// 「常に空」にしても緑になる。
#[test]
fn the_scan_finds_garbled_escapes_and_spares_line_breaks() {
    // `r"C:\alpha.txt"` の `\a` が BEL に化けた形。位置は文字単位で数える。
    let bel = "let p = r\"C:\u{07}lpha.txt\";";
    assert_eq!(
        control_chars(bel, false),
        vec![Finding {
            line: 1,
            column: 13,
            ch: '\u{07}'
        }]
    );

    // BS・FF・VT・ESC と、2 行目以降の行番号。
    let mixed = "a\n\u{08}\nb\u{0C}\n\u{0B}\u{1B}";
    let found: Vec<(usize, usize, char)> = control_chars(mixed, false)
        .into_iter()
        .map(|f| (f.line, f.column, f.ch))
        .collect();
    assert_eq!(
        found,
        vec![
            (2, 1, '\u{08}'),
            (3, 2, '\u{0C}'),
            (4, 1, '\u{0B}'),
            (4, 2, '\u{1B}')
        ]
    );

    // 多バイト文字の後ろでも列は文字単位。
    assert_eq!(control_chars("日本\u{07}", false)[0].column, 3);

    // TAB は許可の有無で分かれる。許可したファイルでも TAB 以外は落とす。
    assert_eq!(control_chars("a\tb", false).len(), 1);
    assert!(control_chars("a\tb", true).is_empty());
    let in_allowed: Vec<char> = control_chars("a\t\u{07}", true)
        .into_iter()
        .map(|f| f.ch)
        .collect();
    assert_eq!(in_allowed, vec!['\u{07}']);

    // `r"C:\repo"` の `\r` が CR に化けた形（行の途中）と、LF の続かない末尾の CR は落とす。
    let cr = control_chars("let p = r\"C:\repo\";\n", false);
    assert_eq!((cr.len(), cr[0].line, cr[0].column), (1, 1, 13));
    assert_eq!(control_chars("a\r", false).len(), 1);
    assert_eq!(control_chars("a\r\rb\r\n", false).len(), 2);

    // 改行（LF / CRLF）とエスケープの綴りそのもの（バックスラッシュ + 英字）は通す。
    assert!(control_chars("a\nb\r\nc\n", false).is_empty());
    assert!(control_chars("a\r\n\r\n", false).is_empty());
    assert!(control_chars(r#"let s = "\t\x07";"#, false).is_empty());

    // DEL は C0 ではないので対象外。
    assert!(control_chars("\u{7F}", false).is_empty());

    // 名前と疑わしいエスケープの表示。
    let f = &control_chars("\u{07}", false)[0];
    assert_eq!(describe(f), "U+0007 BEL（`\\a` が化けた疑い）");
}
