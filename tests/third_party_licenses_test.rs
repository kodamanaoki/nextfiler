//! リリース成果物へ同梱するライセンス告知が、実際の依存を網羅していること（#1513）。
//!
//! 告知は `packaging/package_release.ps1` がリリースのたびに生成する。**生成が壊れたことに
//! 気付ける場所はリリースの瞬間しかない**ので、生成の材料（`cargo metadata` と各クレートの
//! ソースに置かれたライセンスファイル）が揃っているかを、ここで PR のたびに測る。
//!
//! # 何が壊れると危ないか
//!
//! - **本文が 1 つも取れないクレートが増える。** 依存を足しただけで起きうる。告知が
//!   欠けたバイナリーを配ると、MIT / BSD / ISC / Zlib が求める「著作権表示を複製物に
//!   含めること」を満たさない。
//! - **選ばなかったライセンスの本文が混じる。** `self_cell` は `Apache-2.0 OR
//!   GPL-2.0-only` で、ソースに GPL の全文も入っている。それを載せて配ると、何に従って
//!   配っているのかが読めなくなる。
//! - **`AND` の片方だけが埋まる。** `encoding_rs`（`(Apache-2.0 OR MIT) AND
//!   BSD-3-Clause`）は `LICENSE-MIT` が当たった時点で `LICENSE-WHATWG` が落ちていた。
//!   実装を書いた当日に踏んだので、そのまま固定してある。

use std::collections::BTreeSet;
use std::path::PathBuf;

use nextfiler::third_party_licenses::{
    PERMISSIVE_LICENSES, PREFERRED_LICENSES, collect, license_id_from_file_name, read_license,
    render,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

// ---------------------------------------------------------------------------
// 選び方（純粋な部分）
// ---------------------------------------------------------------------------

/// `OR` で選べるとき、どれに従うかが決まっていること。
///
/// 揺れると、依存を足しただけで無関係なクレートの本文が入れ替わる。
#[test]
fn the_chosen_license_is_settled_for_the_expressions_in_the_tree() {
    // コメントは、その綴りを持つ実際のクレート。
    for (expression, want) in [
        ("MIT", vec!["MIT"]),
        ("Apache-2.0", vec!["Apache-2.0"]),
        ("MIT OR Apache-2.0", vec!["MIT"]),
        ("Apache-2.0 OR MIT", vec!["MIT"]),
        ("MIT/Apache-2.0", vec!["MIT"]),   // 旧記法。`/` は OR
        ("Apache-2.0 / MIT", vec!["MIT"]), // fnv
        ("Unlicense OR MIT", vec!["MIT"]), // aho-corasick
        ("0BSD OR MIT OR Apache-2.0", vec!["MIT"]), // adler2
        ("Apache-2.0 OR GPL-2.0-only", vec!["Apache-2.0"]), // self_cell
        ("MIT OR Apache-2.0 OR LGPL-2.1-or-later", vec!["MIT"]), // r-efi
        (
            "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
            vec!["MIT"],
        ), // rustix
        (
            "(Apache-2.0 OR MIT) AND BSD-3-Clause",
            vec!["MIT", "BSD-3-Clause"],
        ), // encoding_rs
        (
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            vec!["MIT", "Unicode-3.0"],
        ), // unicode-ident
        ("Apache-2.0 AND ISC", vec!["Apache-2.0", "ISC"]), // ring
        ("CC0-1.0 OR MIT-0", vec!["MIT-0"]), // ppmd-rust
        ("bzip2-1.0.6", vec!["bzip2-1.0.6"]), // libbz2-rs-sys
        ("MPL-2.0", vec!["MPL-2.0"]),      // option-ext
        ("CDLA-Permissive-2.0", vec!["CDLA-Permissive-2.0"]), // webpki-root-certs
    ] {
        let verdict = read_license(expression).unwrap_or_else(|why| panic!("{expression}: {why}"));
        assert_eq!(
            verdict.chosen,
            Some(want.clone()),
            "`{expression}` の選び方が変わっている"
        );
    }

    // 許容側が無ければ、選びようが無い。
    for expression in ["GPL-3.0", "MIT AND GPL-3.0", "CECILL-2.1"] {
        let verdict = read_license(expression).unwrap_or_else(|why| panic!("{expression}: {why}"));
        assert_eq!(verdict.chosen, None, "`{expression}` に選べる腕は無いはず");
    }
}

/// 優先順の表が、許可リストに載っている綴りでできていること。
///
/// `PREFERRED_LICENSES` に `Apache2.0` のような綴り違いを書いても、選び方が静かに
/// 「優先なし」へ倒れるだけで何も落ちない。
#[test]
fn the_preference_table_uses_spellings_from_the_allowlist() {
    for preferred in PREFERRED_LICENSES {
        assert!(
            PERMISSIVE_LICENSES.contains(preferred),
            "`{preferred}` が PERMISSIVE_LICENSES に無い。優先しても選択肢にならない"
        );
    }
}

/// ファイル名からライセンスを読み取る規則。
///
/// 表の**並び順**が答えを変えるので、短い綴りに食われる組み合わせを固定する。
#[test]
fn license_ids_are_read_from_file_names() {
    for (name, want) in [
        ("LICENSE-MIT", Some("MIT")),
        ("LICENSE-APACHE", Some("Apache-2.0")),
        ("license-apache-2.0", Some("Apache-2.0")),
        ("LICENSE-Apache-2.0_WITH_LLVM-exception", Some("Apache-2.0")),
        ("LICENSE.Mit", Some("MIT")),
        ("LICENSE-MIT.md", Some("MIT")),
        // 短いほうに食われてはいけない組み合わせ。
        ("LICENSE-MIT-0.md", Some("MIT-0")),
        ("LICENSE-MIT0", Some("MIT-0")),
        ("LICENSE-0BSD", Some("0BSD")),
        ("LICENSE-BSD", Some("BSD")),
        // 選ばなかった本文を落とすために要る綴り。
        ("LICENSE-GPLv2", Some("GPL")),
        ("COPYING.LESSER-LGPL", Some("LGPL")),
        ("LICENSES/MIT.txt", Some("MIT")),
        // どのライセンスか名前からは分からないもの。捨てずに載せる側へ回る。
        ("LICENSE", None),
        ("LICENSE.txt", None),
        ("COPYING", None),
        ("LICENSE-WHATWG", None),
        ("LICENSE-BoringSSL", None),
        ("LICENSE-other-bits", None),
        ("LICENSE-THIRD-PARTY", None),
    ] {
        assert_eq!(
            license_id_from_file_name(name),
            want,
            "`{name}` の読み取りが変わっている"
        );
    }
}

// ---------------------------------------------------------------------------
// 実際の依存に対して（材料が揃っているか）
// ---------------------------------------------------------------------------

/// ランタイム依存が 1 つ残らず本文を持つこと。
#[test]
fn every_runtime_dependency_has_a_license_text() {
    let notices = collect(&repo_root()).unwrap_or_else(|why| panic!("告知を集められない: {why}"));

    // 走査が空回りしていたら（`dep_kinds` の綴りが変わった等）ここで落とす。0 件でも
    // 「違反なし」に見えてしまうのが、この手の検査のいちばん危ない壊れ方。
    assert!(
        notices.len() > 100,
        "ランタイム依存が {} 件しか取れていない",
        notices.len()
    );

    for notice in &notices {
        let who = format!("{} {}", notice.package.name, notice.package.version);
        assert!(!notice.texts.is_empty(), "{who} の本文が 1 つも無い");
        assert!(!notice.chosen.is_empty(), "{who} の適用ライセンスが空");
        for text in &notice.texts {
            assert!(
                text.body.trim().len() > 200,
                "{who} の本文 `{}` が短すぎる（{} バイト）。中身の無いファイルを拾っている",
                text.label,
                text.body.trim().len()
            );
        }
    }
}

/// `AND` で結ばれた識別子が、両方とも本文で埋まること。
///
/// `encoding_rs` は `LICENSE-MIT` が当たると `LICENSE-WHATWG`（BSD-3-Clause の本文）が
/// 落ちていた。**「本文が 1 つでも取れたか」で打ち切ると、残りが黙って消える。**
#[test]
fn licenses_joined_by_and_each_get_a_text() {
    let notices = collect(&repo_root()).unwrap_or_else(|why| panic!("告知を集められない: {why}"));

    let mut checked = 0usize;
    for notice in &notices {
        if notice.chosen.len() < 2 {
            continue;
        }
        checked += 1;
        assert!(
            notice.texts.len() >= notice.chosen.len(),
            "{} {} は {} 個のライセンスに従うのに本文が {} 個しか無い（{}）",
            notice.package.name,
            notice.package.version,
            notice.chosen.len(),
            notice.texts.len(),
            notice
                .texts
                .iter()
                .map(|t| t.label.as_str())
                .collect::<Vec<_>>()
                .join(" / ")
        );
    }
    assert!(
        checked > 0,
        "`AND` で 2 つ以上に従うクレートが 1 つも無い。ツリーが変わったか、走査が空回りしている"
    );
}

/// 選ばなかったコピーレフトの本文が混じらないこと。
///
/// `self_cell` のソースには GPL の全文が入っている。Apache-2.0 を選んだのにそれを載せると、
/// 何に従って配っているのかが読めなくなる。**出力ぜんぶを 1 つの綴りで測れる**ので、
/// クレートを名指しせずに済む。
#[test]
fn no_copyleft_text_reaches_the_output() {
    let notices = collect(&repo_root()).unwrap_or_else(|why| panic!("告知を集められない: {why}"));
    let rendered =
        render(&notices, "NextFiler", "0.0.0").unwrap_or_else(|why| panic!("組めない: {why}"));

    for marker in [
        "GNU GENERAL PUBLIC LICENSE",
        "GNU LESSER GENERAL PUBLIC LICENSE",
        "GNU AFFERO GENERAL PUBLIC LICENSE",
    ] {
        assert!(
            !rendered.contains(marker),
            "選ばなかったはずの `{marker}` が告知に入っている"
        );
    }

    // 空回りガード。`self_cell` が GPL の本文を同梱しているうちは、上の検査に意味がある。
    let self_cell = notices
        .iter()
        .find(|n| n.package.name == "self_cell")
        .expect("self_cell がランタイム依存に無い。上の検査が空回りしている");
    assert_eq!(
        self_cell.chosen,
        vec!["Apache-2.0"],
        "self_cell の選択が変わっている"
    );
}

/// 組み上がった Markdown が、クレートを 1 つも取りこぼしていないこと。
#[test]
fn the_rendered_notice_lists_every_crate() {
    let notices = collect(&repo_root()).unwrap_or_else(|why| panic!("告知を集められない: {why}"));
    let rendered =
        render(&notices, "NextFiler", "0.0.0").unwrap_or_else(|why| panic!("組めない: {why}"));

    let mut names = BTreeSet::new();
    for notice in &notices {
        let row = format!("| `{}` | {} |", notice.package.name, notice.package.version);
        assert!(
            rendered.contains(&row),
            "{} {} の行が一覧に無い",
            notice.package.name,
            notice.package.version
        );
        names.insert(notice.package.name.clone());
    }
    assert!(names.len() > 100, "クレート名が {} 件しか無い", names.len());

    // 本文は内容が同じものを畳む。畳めていないと Apache-2.0 だけで 3 MB に届く
    // （263 クレートが同じ 10 KB の本文を同梱している）。**「◯個より少ない」という
    // 目安ではなく、「異なる本文の数とちょうど同じ」という等式で測る**——目安は、
    // 依存が増えただけで意味を失う。
    let distinct: BTreeSet<&str> = notices
        .iter()
        .flat_map(|n| n.texts.iter().map(|t| t.body.as_str()))
        .collect();
    let sections = rendered.matches("### Text ").count();
    assert_eq!(
        sections,
        distinct.len(),
        "本文の節が {sections} 個、異なる本文は {} 種。重複を畳めていないか、畳みすぎている",
        distinct.len()
    );
    let total: usize = notices.iter().map(|n| n.texts.len()).sum();
    assert!(
        distinct.len() < total,
        "本文 {total} 個がすべて異なる。同じ本文を配っているクレートが 1 組も無いのは不自然"
    );
}

/// 一覧の本文リンクが、すべて本文の見出しへ着地すること。
///
/// リンクのアンカーと見出しは `render` の別々の行が組むので、片方の綴りだけを変えると
/// （#2594 で見出しを英訳したときのように）リンクが黙って行き先を失う。GitHub の
/// スラッグ規則どおり「`### Text 3` → `#text-3`」で突き合わせ、どちらかに余りがあれば落とす。
/// 配布 zip の利用者向け文書なので、`render` 自身が書く文に日本語が混じらないこと（#2593 の
/// 方針）もここで見る。クレートから来る値（ライセンス本文・表の行・`Source:` / `Used by:` の
/// 後ろ）は外す——依存が日本語の著作権者名を持ち込んだだけで赤になると、翻訳と無関係に落ちる。
#[test]
fn the_rendered_index_links_land_on_text_headings() {
    let notices = collect(&repo_root()).unwrap_or_else(|why| panic!("告知を集められない: {why}"));
    let rendered =
        render(&notices, "NextFiler", "0.0.0").unwrap_or_else(|why| panic!("組めない: {why}"));

    let headings: BTreeSet<String> = rendered
        .lines()
        .filter_map(|line| line.strip_prefix("### "))
        .map(|title| title.to_lowercase().replace(' ', "-"))
        .collect();
    let mut targets = BTreeSet::new();
    for piece in rendered.split("](#").skip(1) {
        let end = piece.find(')').expect("リンクが閉じていない");
        targets.insert(piece[..end].to_string());
    }
    assert!(
        targets.len() > 100,
        "本文リンクが {} 種しか無い。走査が空回りしている",
        targets.len()
    );
    assert_eq!(
        targets, headings,
        "一覧のリンク先と本文の見出しが食い違っている（左: リンク先、右: 見出しのスラッグ）"
    );

    let lines: Vec<&str> = rendered.lines().collect();
    let mut own_text = Vec::new();
    let mut in_fence = false;
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("````") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        if line.starts_with('|') {
            // 表は見出し行（直後が区切り行）だけが `render` の文。
            if lines
                .get(i + 1)
                .is_some_and(|next| next.starts_with("| ---"))
            {
                own_text.push(*line);
            }
            continue;
        }
        match line.split_once(": ") {
            Some((label @ ("Source" | "Used by"), _)) => own_text.push(label),
            _ => own_text.push(line),
        }
    }
    assert!(
        own_text.iter().any(|line| line.starts_with("| Crate |")),
        "表の見出し行を拾えていない。走査が空回りしている"
    );
    let japanese: Vec<&str> = own_text
        .into_iter()
        .filter(|line| nextfiler::infrastructure::i18n::contains_japanese(line))
        .take(5)
        .collect();
    assert!(
        japanese.is_empty(),
        "生成した告知に日本語が残っている:\n{}",
        japanese.join("\n")
    );
}
