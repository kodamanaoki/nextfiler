//! 公開に備えた不変条件（#1511）。
//!
//! 押さえるものが 2 つある。どちらも「人が書いて人が古くする」種類の性質なので、機械で押さえる。
//!
//! 1. **ライセンスの綴りが 1 か所にしか無いこと** — `Cargo.toml` の `license` /
//!    `LICENSE` の見出し / `README.md` のライセンス節は、同じ 1 つの事実を 3 通りに書く。
//!    #1511 の起票時点では 3 つとも空（`README.md` は `[Your License]` のまま・`LICENSE` は
//!    不在・`Cargo.toml` に `license` フィールドが無い）で、そのせいで**バージョン情報
//!    ダイアログ（#1838）と migemo 辞書の同梱（#864）が判断できない**という波及があった。
//!    一度揃えたあと片方だけ書き換えられると、同じ形の波及が黙って戻る。
//! 2. **開発者個人を指す値がツリーに無いこと** — #1511 の起票時点では、実在の検証用
//!    Microsoft 365 テナント・開発機の Windows ユーザー名・開発機の NAS のホスト名が、
//!    テストの入力値と doc コメントに合わせて 20 か所あった。**Issue が挙げていたのは
//!    そのうち 11 か所だけ**で、残りは同じ値が別のファイルへ写っていたもの。目視で数え
//!    直す限り同じ取りこぼしが起きるので、値のほうを検査に持たせる。
//!
//! # なぜ除外を持たないか
//!
//! [`FORBIDDEN`] の語はソースへ直書きせず**断片から組み立てる**。直書きすると、この検査
//! ファイル自身が違反になり、「自分だけは見ない」という除外が要る——除外は *捨てる* 操作
//! なので、間違えると検出漏れ＝黙って通る危険側へ倒れる（#1544 の教訓）。組み立てれば
//! 除外は 1 つも要らない。同じ手は `tests/product_name_test.rs` が誤形を組み立てるのに
//! 使っている。
//!
//! # なぜ「リポジトリーに載るファイル」だけを見るか
//!
//! 走査の母集合は [`common::tracked_files`]（`git ls-files --cached --others
//! --exclude-standard`）で、**ディスクを素直に舐めない**。`.gitignore` されているものは
//! 公開されないうえ、`config.toml`（利用者ごとの実データ）や `.agent/` は**個人の値が
//! 入っているのが正当**なので、混ぜると検査が「正しい状態」で赤になる。この PR 自身が
//! 「`config.toml` は追跡されていない」を根拠のひとつにしている以上、検査の側もその線で
//! 母集合を切る。
//!
//! 追跡済みだけに絞らないのは、`git add` 前の新しいファイルを落とさないため。
//!
//! 「含んでよい、より長い語」は 2 つある——GitHub のアカウント名（更新チェックの通信先
//! `kodamanaoki/nextfiler` は実装上必要）と、著作権者の姓（`LICENSE` と `README.md` の
//! 著作権表示）。**ユーザー名はこの 2 つの真部分文字列**なので、素朴に探すと著作権表示が
//! 違反として挙がる。どちらも断片から組み立て、**長いほうから順に消してから探す**。
//! 消し方が空回りしていないことは、その語がツリーに 1 件以上あることで確かめる。

mod common;

use std::fmt::Write as _;
use std::fs;

/// `Cargo.toml` の `license`。ビルド時に焼き付くので、ここが唯一の出どころになる。
const LICENSE_ID: &str = env!("CARGO_PKG_LICENSE");

/// ツリーに現れてはいけない値。
struct Forbidden {
    /// 探す語の断片。連結したものを**大小を無視して**探す。
    parts: &'static [&'static str],
    /// この語を含んでよい、より長い語の断片。探す前に、**長いほうから順に**消す。
    /// 短いほうを先に消すと長いほうが崩れ、その行の空回りガードが落ちる。
    allowed_within: &'static [&'static [&'static str]],
    /// 何を指す値か（違反メッセージに出す）。
    what: &'static str,
}

const FORBIDDEN: &[Forbidden] = &[
    Forbidden {
        parts: &["kod", "am"],
        allowed_within: &[
            // 更新チェック（#803）の通信先 `kodamanaoki/nextfiler`。実装上必要なので残す。
            &["kod", "amanaoki"],
            // 著作権者の姓。`LICENSE` と `README.md` の著作権表示に出る。
            &["kod", "ama"],
        ],
        what: "開発機の Windows ユーザー名",
    },
    Forbidden {
        parts: &["nkod", "amatest"],
        allowed_within: &[],
        what: "検証用の Microsoft 365 テナント",
    },
    Forbidden {
        parts: &["LS710", "D8F2"],
        allowed_within: &[],
        what: "開発機の NAS のホスト名",
    },
];

/// テキストとして読めないファイルが置かれてよい唯一の場所（`tests/product_name_test.rs` と同じ）。
const BINARY_ROOT: &str = "tests/fixtures/";

fn joined(parts: &[&str]) -> String {
    parts.concat().to_ascii_lowercase()
}

/// `haystack` 内の `needle` を同じ長さの空白へ潰し、潰した数を返す。
fn blank_out(haystack: &mut String, needle: &str) -> usize {
    let mut count = 0;
    while let Some(at) = haystack.find(needle) {
        haystack.replace_range(at..at + needle.len(), &" ".repeat(needle.len()));
        count += 1;
    }
    count
}

/// 開発者個人を指す値がツリーに残っていないこと。
#[test]
fn no_personal_identifiers_remain_in_the_tree() {
    // 表の書き間違いはここで落とす。「含んでよい語」が探す語を含んでいなければ、消しても
    // 何も起きず、その行は黙って無意味になる。
    for entry in FORBIDDEN {
        let needle = joined(entry.parts);
        assert!(!needle.is_empty(), "探す語が空（{}）", entry.what);
        let mut previous = usize::MAX;
        for allowed in entry.allowed_within {
            let allowed = joined(allowed);
            assert!(
                allowed.contains(&needle) && allowed != needle,
                "`{allowed}` は `{needle}`（{}）を含むより長い語になっていない",
                entry.what
            );
            assert!(
                allowed.len() < previous,
                "allowed_within は長いほうから並べること（`{allowed}` の位置が逆）"
            );
            previous = allowed.len();
        }
    }

    let files = common::tracked_files();
    let mut scanned = 0usize;
    let mut skipped = Vec::new();
    // 「含んでよい語」ごとの出現数。0 のまま終わったら、その用途が消えたのに表が残っている。
    let mut allowed_hits = vec![0usize; FORBIDDEN.iter().map(|f| f.allowed_within.len()).sum()];
    let mut violations = String::new();

    for path in &files {
        let bytes =
            fs::read(path).unwrap_or_else(|e| panic!("{} を読めない: {e}", common::rel(path)));
        // NUL を含むものは書庫やディスクイメージ。拡張子ではなく中身で切り分ける。
        let text = match String::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text,
            _ => {
                skipped.push(common::rel(path));
                continue;
            }
        };
        scanned += 1;

        let mut hit_slot = 0usize;
        for entry in FORBIDDEN {
            let mut lowered = text.to_ascii_lowercase();
            for allowed in entry.allowed_within {
                allowed_hits[hit_slot] += blank_out(&mut lowered, &joined(allowed));
                hit_slot += 1;
            }
            let needle = joined(entry.parts);
            let mut from = 0usize;
            while let Some(at) = lowered[from..].find(&needle) {
                let at = from + at;
                let _ = writeln!(
                    violations,
                    "  {}:{}: {}",
                    common::rel(path),
                    common::line_of(&text, at),
                    entry.what
                );
                from = at + needle.len();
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

    let mut hit_slot = 0usize;
    for entry in FORBIDDEN {
        for allowed in entry.allowed_within {
            assert!(
                allowed_hits[hit_slot] > 0,
                "`{}` がツリーに 1 件も無い。その用途が消えたなら allowed_within からも消すこと",
                joined(allowed)
            );
            hit_slot += 1;
        }
    }
    assert!(
        violations.is_empty(),
        "開発者個人を指す値がツリーに残っている（公開できない）:\n{violations}"
    );
}

/// ライセンスの綴りが `Cargo.toml` / `LICENSE` / `README.md` で一致すること。
#[test]
fn the_license_is_spelled_the_same_in_all_three_places() {
    assert!(
        !LICENSE_ID.is_empty(),
        "Cargo.toml に `license` が無い。公開リポジトリでは必須（#1511）"
    );

    let root = common::repo_root();
    let license = fs::read_to_string(root.join("LICENSE")).expect("LICENSE を読めない");
    let first = license.lines().next().unwrap_or_default().trim();
    assert_eq!(
        first,
        format!("{LICENSE_ID} License"),
        "LICENSE の 1 行目が Cargo.toml の `license = \"{LICENSE_ID}\"` と食い違う"
    );
    assert!(
        license.contains("Copyright (c)"),
        "LICENSE に著作権表示が無い"
    );

    let readme = fs::read_to_string(root.join("README.md")).expect("README.md を読めない");
    let section = license_section(&readme);
    assert!(
        section.contains(LICENSE_ID),
        "README.md のライセンス節に `{LICENSE_ID}` が出てこない:\n{section}"
    );
    assert!(
        section.contains("(LICENSE)"),
        "README.md のライセンス節から LICENSE へリンクしていない:\n{section}"
    );
}

/// README の「## ライセンス」節の本文（次の `## ` まで）。
fn license_section(readme: &str) -> String {
    const HEADING: &str = "## ライセンス";
    let start = readme
        .find(HEADING)
        .unwrap_or_else(|| panic!("README.md に `{HEADING}` が無い"));
    let body = &readme[start + HEADING.len()..];
    match body.find("\n## ") {
        Some(end) => body[..end].to_string(),
        None => body.to_string(),
    }
}

/// 節の切り出しが、次の見出しで止まること。
///
/// 止まらないと README の末尾全部が節の中身になり、`LICENSE` の綴りがどこか別の節に
/// あるだけで通ってしまう。
#[test]
fn the_license_section_stops_at_the_next_heading() {
    let readme = "# T\n\n## ライセンス\n\nMIT です。\n\n## 次\n\nここは入らない\n";
    let section = license_section(readme);
    assert!(section.contains("MIT です。"));
    assert!(!section.contains("ここは入らない"), "{section}");
}
