//! 製品名の綴りがリポジトリ全体で揃っていること（#1662）。
//!
//! # なぜ機械で押さえるか
//!
//! 製品名は固有名詞なので訳さず、コードにも文書にも**値として直書きする**しかない。書ける
//! ということは間違って書けるということで、#1662 の起票時点では f が小文字の綴りが 92 か所
//! あった——うち 6 件はウィンドウクラス名、1 件は自己ドラッグ判定に使うクリップボード形式名で、
//! 残りは doc コメントと文書の地の文。**割れていること自体は誰も気付けない**（#1595 / #1607 /
//! #1637 が押さえてきた形と同じ）。
//!
//! # なぜ除外を持たないか
//!
//! この語には**大小が違う 3 つの正しい姿**があり、どれも文脈ではなく形で決まる（[`ALLOWED`]）。
//! 3 つを認めてしまえば残りは全部間違いなので、許可リストは 1 件も要らない。#1662 は
//! 「登録済みの識別子だから触らない」という選択も検討したうえで**識別子ごと `NextFiler` へ
//! 揃えた**——据え置くと誤形が正当な用途として残り、この検査が個別の許可リストを持つことに
//! なるためで、**許可リストへ入れた項目はそのあと黙って壊せる**（#1666 の教訓）。
//!
//! # 走査の外へ落ちないこと
//!
//! 対象は拡張子で絞らない。テキストとして読めなかったファイルだけを外し、その全部が
//! [`BINARY_ROOT`] の下にあることと、走査数 + 除外数 == 総数を等式で確かめる（#1544 の教訓。
//! 除外は *捨てる* 操作なので、間違えると検出漏れ＝黙って通る危険側へ倒れる）。

mod common;

use std::fmt::Write as _;
use std::fs;

use nextfiler::infrastructure::i18n::{APP_NAME, spellings_of};

/// 正しい綴りと、その姿が要る理由。
///
/// 3 つとも [`APP_NAME`] の大小違いで、**用途が重ならない**：
///
/// - `NextFiler` — 製品名そのもの（画面・文書の地の文）と、その接頭辞を持つ識別子
///   （`NextFilerMainWindow` などのウィンドウクラス名 40 件・`NextFilerVirtualSource`）
/// - `nextfiler` — クレート名 `nextfiler::`・`nextfiler.exe`・`%APPDATA%\nextfiler\`・
///   GitHub の URL。小文字が正しい場所で `NextFiler` と書くと**動かなくなる**
/// - `NEXTFILER` — 環境変数名の接頭辞（`NEXTFILER_WEBDAV_HOST` など検証用）
const ALLOWED: &[(&str, &str)] = &[
    (
        APP_NAME,
        "製品名そのもの。ウィンドウクラス名・クリップボード形式名の接頭辞もこれ",
    ),
    (
        "nextfiler",
        "クレート名・実行ファイル名・設定フォルダー名・GitHub の URL",
    ),
    (
        "NEXTFILER",
        "環境変数名の接頭辞（NEXTFILER_WEBDAV_HOST など）",
    ),
];

/// テキストとして読めないファイルが置かれてよい唯一の場所。
///
/// 書庫の展開を検証するためのデータ（`.zip` / `.7z` / `.iso` ほか 11 件）。ここ以外に現れたら、
/// それが本当に走査しなくてよいものか人が決める必要がある。
const BINARY_ROOT: &str = "tests/fixtures/";

/// リポジトリ内の製品名が [`ALLOWED`] の 3 つのどれかで書かれていること。
#[test]
fn the_product_name_is_spelled_one_of_three_ways() {
    // 表の書き間違いはここで落とす。大小違いでない語を足すと、その語は「正しい綴り」として
    // 素通りしてしまう（呼び出し側では気付けない）。
    for (spelling, why) in ALLOWED {
        assert!(
            spelling.eq_ignore_ascii_case(APP_NAME),
            "ALLOWED の `{spelling}`（{why}）が `{APP_NAME}` の大小違いになっていない"
        );
    }

    let files = common::all_files();
    let mut scanned = 0usize;
    let mut skipped = Vec::new();
    // 綴りごとの出現数。0 のまま終わる姿があれば、その行はもう要らないか検査が空回りしている。
    let mut occurrences = vec![0usize; ALLOWED.len()];
    let mut wrong = String::new();

    for path in &files {
        let bytes =
            fs::read(path).unwrap_or_else(|e| panic!("{} を読めない: {e}", common::rel(path)));
        // NUL を含む UTF-8 は書庫やディスクイメージ。拡張子ではなく中身で切り分ける。
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => {
                skipped.push(common::rel(path));
                continue;
            }
        };
        scanned += 1;
        for (at, found) in spellings_of(&text, APP_NAME) {
            match ALLOWED.iter().position(|(spelling, _)| *spelling == found) {
                Some(i) => occurrences[i] += 1,
                None => {
                    let _ = writeln!(
                        wrong,
                        "  {}:{}: {found}",
                        common::rel(path),
                        common::line_of(&text, at)
                    );
                }
            }
        }
    }

    assert_eq!(
        scanned + skipped.len(),
        files.len(),
        "走査から外れたファイルを数え損ねている"
    );
    let stray: Vec<&String> = skipped
        .iter()
        .filter(|rel| !rel.starts_with(BINARY_ROOT))
        .collect();
    assert!(
        stray.is_empty(),
        "テキストとして読めないファイルが {BINARY_ROOT} の外にある。\
         走査しなくてよいものか確かめること:\n{stray:#?}"
    );
    for (i, (spelling, why)) in ALLOWED.iter().enumerate() {
        assert!(
            occurrences[i] > 0,
            "`{spelling}`（{why}）がリポジトリに 1 件も無い。\
             その用途が消えたなら ALLOWED からも消すこと"
        );
    }
    assert!(
        wrong.is_empty(),
        "製品名の綴りが揃っていない。正しいのは次の 3 つだけ:\n{}\n\n{wrong}",
        ALLOWED
            .iter()
            .map(|(spelling, why)| format!("  {spelling} — {why}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// 走査器（[`spellings_of`]）が、語の途中に埋まった綴りも位置つきで拾えること。
///
/// 実際の違反はほとんどが識別子の一部（ウィンドウクラス名の接頭辞）か文中の 1 語なので、
/// 単語境界で切る実装に変えると**本番の違反だけ静かに落ちる**。固定テストで留める。
#[test]
fn the_reader_finds_the_name_inside_identifiers_and_sentences() {
    // 誤形は組み立てる。ソースへ直書きすると、このファイル自身が
    // `the_product_name_is_spelled_one_of_three_ways` の違反になる。
    let odd = format!("{}{}", APP_NAME[..5].to_uppercase(), &APP_NAME[5..]);
    let text = format!("ここは {APP_NAME} です\nconst C: &str = \"{odd}_BAR\";\n");

    let found = spellings_of(&text, APP_NAME);
    let spellings: Vec<&str> = found.iter().map(|(_, s)| *s).collect();
    assert_eq!(spellings, vec![APP_NAME, odd.as_str()]);
    assert_eq!(common::line_of(&text, found[0].0), 1);
    assert_eq!(common::line_of(&text, found[1].0), 2);
}
