//! 公開に備えた不変条件（#1511）。
//!
//! 押さえるものが 3 つある。どれも「人が書いて人が古くする」種類の性質なので、機械で押さえる。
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
//! 3. **ランタイム依存が、許容的なライセンスだけで満たせること**（#1837） — GPL-3.0 の
//!    `noalloc` が `hadris-iso` → `hadris-common` の**2 段下**に入っており、MIT で配る
//!    バイナリーと両立しなかった。直接の依存だけ見ても出てこない位置なので、推移的な
//!    到達集合ぜんぶを数える。判定は [`PERMISSIVE_LICENSES`] の**許可リスト**で行い、
//!    表に無い識別子は失敗側へ倒す（下記「なぜ除外を持たないか」と同じ理屈）。
//!    あわせて [`THIRD-PARTY-NOTICES.md`] が申告しているクレート数が実際と一致することも
//!    見る——あの表は依存を足すたびに古くなり、古くなったことが誰にも見えない。
//!
//! [`THIRD-PARTY-NOTICES.md`]: ../THIRD-PARTY-NOTICES.md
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

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;

use nextfiler::third_party_licenses::{PERMISSIVE_LICENSES, read_license, runtime_dependencies};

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

// ---------------------------------------------------------------------------
// ランタイム依存のライセンス（#1837）
// ---------------------------------------------------------------------------

// SPDX の読み取り・許可リスト・依存の列挙は `src/third_party_licenses.rs` にある。
// リリース成果物のライセンス告知（#1513）が同じ判定を要るので、そちらへ寄せた——
// **同じ判定を 2 か所に持つと、片方を緩めたときにもう片方が黙って通る**。この
// ファイルは「コピーレフトが混じっていないこと」を、下の検査で読み取り器ごと押さえる。

/// ランタイム依存に、許容的な選択肢を持たないコピーレフトのクレートが無いこと。
#[test]
fn no_runtime_dependency_forces_a_copyleft_license() {
    let crates = runtime_dependencies(&common::repo_root())
        .unwrap_or_else(|why| panic!("ランタイム依存を数えられない: {why}"));
    // 走査が空回りしていたら（`dep_kinds` の綴りが変わった等）ここで落とす。0 件でも
    // 「違反なし」に見えてしまうのが、この手の検査のいちばん危ない壊れ方。
    assert!(
        crates.len() > 100,
        "ランタイム依存が {} 件しか取れていない。cargo metadata の走査が空回りしている",
        crates.len()
    );

    let mut violations = String::new();
    for item in &crates {
        let Some(expression) = &item.license else {
            writeln!(
                violations,
                "  {} {} — `license` の申告が無い（同梱物を目視で確かめるまで通さない）",
                item.name, item.version
            )
            .unwrap();
            continue;
        };
        match read_license(expression) {
            Ok(verdict) if verdict.permissive() => {}
            Ok(verdict) => writeln!(
                violations,
                "  {} {} :: {expression}\n      許可リストに無い識別子: {}",
                item.name,
                item.version,
                verdict.unknown.join(" / ")
            )
            .unwrap(),
            Err(why) => writeln!(
                violations,
                "  {} {} — ライセンス式を解釈できない（{expression}）: {why}",
                item.name, item.version
            )
            .unwrap(),
        }
    }

    assert!(
        violations.is_empty(),
        "許容的な選択肢を持たないクレートがランタイム依存に入っている。\n\
         このままバイナリーを配ると配布物全体がそのライセンスになり、`{LICENSE_ID}` と\n\
         食い違う可能性がある（#1837）:\n{violations}\n\
         挙がった識別子が実際には許容的なら、判断のうえ `PERMISSIVE_LICENSES` へ足すこと\n\
         （知らない綴りを黙って通さないために、この表は許可リストにしてある）。"
    );
}

/// 許可リスト自身が壊れていないこと。
///
/// 許可リスト方式の弱点は**表への書き足しが検査を素通しにする**ことなので、表の側を守る。
#[test]
fn the_permissive_allowlist_is_well_formed() {
    let mut seen = HashSet::new();
    for entry in PERMISSIVE_LICENSES {
        assert!(
            seen.insert(entry.to_ascii_lowercase()),
            "`{entry}` が PERMISSIVE_LICENSES に重複している"
        );
        assert!(!entry.is_empty(), "空の識別子が入っている");
        // コピーレフトの綴りが紛れ込んだら落とす。`MPL-2.0` は意図した受け入れなので、
        // ここで見るのは配布物全体へ伝播する GPL 系だけ。
        let upper = entry.to_ascii_uppercase();
        assert!(
            !upper.contains("GPL"),
            "`{entry}` は GPL 系。許可リストへ入れてはいけない"
        );
    }
}

/// `THIRD-PARTY-NOTICES.md` が申告しているクレート数が、実際のランタイム依存と一致すること。
#[test]
fn the_notices_agree_with_the_actual_dependency_count() {
    let actual = runtime_dependencies(&common::repo_root())
        .unwrap_or_else(|why| panic!("ランタイム依存を数えられない: {why}"))
        .len();
    let notices = fs::read_to_string(common::repo_root().join("THIRD-PARTY-NOTICES.md"))
        .expect("THIRD-PARTY-NOTICES.md を読めない");

    for (what, declared) in declared_crate_counts(&notices) {
        assert_eq!(
            declared, actual,
            "THIRD-PARTY-NOTICES.md の{what}が {declared} だが、実際のランタイム依存は \
             {actual} 件。依存を足したときに表を数え直していない"
        );
    }
}

/// `THIRD-PARTY-NOTICES.md` がクレート数を申告している 2 か所。
///
/// 表の合計だけを見ると、前文の「◯◯ クレートです」が古いまま通る。逆も同じなので両方見る。
fn declared_crate_counts(notices: &str) -> Vec<(&'static str, usize)> {
    vec![
        ("前文のクレート数", number_before(notices, " クレートです")),
        ("表の合計", number_after(notices, "**合計** | **")),
    ]
}

/// `marker` の直前にある数値。`marker` はちょうど 1 回だけ現れること。
fn number_before(text: &str, marker: &str) -> usize {
    let at = only_occurrence(text, marker);
    let digits: String = text[..at]
        .chars()
        .rev()
        .take_while(char::is_ascii_digit)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("`{marker}` の直前が数値でない"))
}

/// `marker` の直後にある数値。`marker` はちょうど 1 回だけ現れること。
fn number_after(text: &str, marker: &str) -> usize {
    let at = only_occurrence(text, marker) + marker.len();
    let digits: String = text[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("`{marker}` の直後が数値でない"))
}

/// `marker` がちょうど 1 回だけ現れることを確かめ、その位置を返す。
///
/// 2 か所に増えていたら、片方だけ数え直された状態を通してしまう。0 か所なら綴りが
/// 変わっていて、検査そのものが空回りしている。
fn only_occurrence(text: &str, marker: &str) -> usize {
    let hits: Vec<usize> = text.match_indices(marker).map(|(at, _)| at).collect();
    assert_eq!(
        hits.len(),
        1,
        "THIRD-PARTY-NOTICES.md の `{marker}` が {} か所ある（1 か所であること）",
        hits.len()
    );
    hits[0]
}

/// SPDX の読み取りが、ツリーに実在する綴りをそのとおりに扱うこと。
///
/// ここが緩むと、上の検査は「違反なし」の顔のまま何も見なくなる。
#[test]
fn the_spdx_reader_handles_the_expressions_actually_in_the_tree() {
    // 許容側を選べるもの。コメントは、その綴りを持つ実際のクレート。
    for expression in [
        "MIT",
        "Apache-2.0",
        "MIT OR Apache-2.0",
        "MIT/Apache-2.0",                                      // 旧記法。`/` は OR
        "Apache-2.0 / MIT",                                    // fnv
        "Apache-2.0 OR GPL-2.0-only",                          // self_cell
        "MIT OR Apache-2.0 OR LGPL-2.1-or-later",              // r-efi
        "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT", // rustix
        "(Apache-2.0 OR MIT) AND BSD-3-Clause",                // encoding_rs
        "(MIT OR Apache-2.0) AND Unicode-3.0",                 // unicode-ident
        "Apache-2.0 AND ISC",                                  // ring
        "CC0-1.0 OR MIT-0",                                    // ppmd-rust
        "bzip2-1.0.6",                                         // libbz2-rs-sys
        "Unlicense/MIT",                                       // walkdir
    ] {
        assert!(
            read_license(expression)
                .unwrap_or_else(|why| panic!("{expression}: {why}"))
                .permissive(),
            "`{expression}` は許容側を選べるはず"
        );
    }

    // 許容側の無いもの。`GPL-3.0` は #1837 で外した `noalloc 0.0.1` の綴りそのもの。
    for expression in [
        "GPL-3.0",
        "GPL-3.0-or-later",
        "GPL-2.0+",
        "AGPL-3.0",
        "LGPL-2.1-or-later",
        "GPL-2.0 WITH Classpath-exception-2.0", // 例外が付いてもコピーレフトのまま
        "MIT AND GPL-3.0",                      // AND は逃げ道にならない
        "(MIT OR Apache-2.0) AND GPL-3.0",
        // 表に無い識別子は通さない。拒否リスト方式ならここが全部素通りしていた
        // （PR#1841 のレビュー指摘）。
        "CECILL-2.1",
        "EPL-2.0",
        "CDDL-1.0",
        "SSPL-1.0",
        "MIT AND CECILL-2.1",
    ] {
        assert!(
            !read_license(expression)
                .unwrap_or_else(|why| panic!("{expression}: {why}"))
                .permissive(),
            "`{expression}` に許容側は無いはず"
        );
    }

    // 許可リストに無い識別子は、通った式でも記録される（違反メッセージに出すため）。
    let verdict = read_license("MIT OR CECILL-2.1").expect("読めるはず");
    assert!(verdict.permissive(), "MIT を選べるので通る");
    assert_eq!(
        verdict.unknown,
        vec!["CECILL-2.1".to_string()],
        "OR の右辺を短絡して読み飛ばしていないこと"
    );

    // 大小と `+` の揺れを吸収すること。
    for expression in ["mit", "APACHE-2.0", "MIT-0"] {
        assert!(
            read_license(expression)
                .unwrap_or_else(|why| panic!("{expression}: {why}"))
                .permissive(),
            "`{expression}` は許可リストに載っているはず"
        );
    }

    // 解釈できないものは Err。通してはいけない。
    for expression in ["", "MIT OR", "(MIT", "MIT)", "MIT Apache-2.0", "MIT WITH"] {
        assert!(
            read_license(expression).is_err(),
            "`{expression}` は解釈できないはず"
        );
    }
}
