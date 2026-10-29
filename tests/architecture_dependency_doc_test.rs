//! `docs/dev/architecture.md` 「Exceptions to Principle 2 (Intended Dependencies)」の一覧が、`src/application/` の
//! 実際の `crate::infrastructure` 参照と一致していることを検証する（#1544）。
//!
//! この一覧は Application 層にモジュールが増えるたび**黙ってずれる**。#1523 で見つかった
//! 3 点の乖離（`navigator/item_location.rs` の漏れ・S3 接続ホルダーの未反映・doc コメント
//! 除外注記の件数）は、いずれも別作業の副産物として人手で気付いたものだった。ここで
//! 集合として突き合わせておけば、次のずれは `cargo test` が落として教える。
//!
//! 同種の「リポジトリ内のファイルと実装の整合をテストで縛る」パターンとして、
//! `src/infrastructure/config_repository.rs` の `config.toml.example` 照合と、
//! `src/domain/overlay_state.rs` の i18n カタログ照合がある。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Application 層から Infrastructure 層を指す参照の目印。
const NEEDLE: &str = "crate::infrastructure";

/// 一覧が置かれている節の見出し。
const SECTION_HEADING: &str = "#### Exceptions to Principle 2 (Intended Dependencies)";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

// ---------------------------------------------------------------------------
// 実測側
// ---------------------------------------------------------------------------

/// `src/application/` 配下を走査して得た分類。パスは `src/application/` からの相対で、
/// 区切りは `/` に正規化する（文書側の表記に合わせるため）。
#[derive(Default)]
struct Measured {
    /// production code から `crate::infrastructure` を参照しているファイル。表と照合する集合。
    real: BTreeSet<String>,
    /// production 参照が無く、doc コメントのリンクとして出現するファイル。
    doc_only: BTreeSet<String>,
    /// production 参照が無く、`#[cfg(test)]` 配下に出現するファイル。**現状は空**で、
    /// 文書側にも受け皿が無い（`test_only_references_are_absent` を参照）。
    ///
    /// `doc_only` とは**排他ではない**。doc コメントを既に持つファイルへテスト専用の参照が
    /// 足されると、排他分類では `doc_only` 側へ吸収されて検出をすり抜ける（PR#1549 の指摘）。
    test_only: BTreeSet<String>,
    /// `*_test*` を含むパス（`job_manager_test/` 配下）。テストコードなので依存に数えない。
    test_code: BTreeSet<String>,
    /// `*_test*` 以外で `crate::infrastructure` が出現したファイル。件数の照合に使う。
    /// 上の 3 つは重なりうるので、数はこちらで数える。
    non_test_files: BTreeSet<String>,
}

impl Measured {
    /// `crate::infrastructure` が 1 度でも出現したファイルの総数。
    /// 文書側の「`grep -rl` は N ファイル返す」に対応する。
    fn total(&self) -> usize {
        self.non_test() + self.test_code.len()
    }

    /// `job_manager_test/` 配下を除いたファイル数。
    fn non_test(&self) -> usize {
        self.non_test_files.len()
    }
}

fn measure() -> Measured {
    let app_dir = repo_root().join("src").join("application");
    let mut files = Vec::new();
    collect_rs_files(&app_dir, &mut files);
    assert!(
        files.len() > 20,
        "`src/application/` の走査結果が {} ファイルしかない。走査に失敗している可能性がある",
        files.len()
    );

    let mut measured = Measured::default();
    for path in files {
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        if !text.contains(NEEDLE) {
            continue;
        }
        let rel = relative_to(&app_dir, &path);

        // `*_test*` を含むパスはテストコード。`job_manager_test/` 配下と `job_manager_test.rs`。
        if rel.contains("_test") {
            measured.test_code.insert(rel);
            continue;
        }

        measured.non_test_files.insert(rel.clone());

        let kinds = classify_lines(&text);
        // 振り分けから漏れた行の参照は、どの集合にも入らないまま素通りする。件数が合うことを
        // ファイルごとに確かめて、この漏れを構造的に起こせなくする（PR#1549 の指摘が
        // まさにこの形だった: `;` 終端の項目行が捨てられて `use` の参照が消えていた）。
        assert_eq!(
            kinds.production.len() + kinds.comment.len() + kinds.test_region.len(),
            text.lines().count(),
            "`{rel}` の行の振り分けに漏れがある。classify_lines がすべての行を \
             production / comment / test_region のいずれかへ入れているか確認する"
        );

        let hit = |lines: &[&str]| lines.iter().any(|l| l.contains(NEEDLE));
        if hit(&kinds.production) {
            measured.real.insert(rel);
            continue;
        }

        // production 参照が無いファイルでは、doc コメントとテスト専用領域を**独立に**記録する。
        // 消去法（コメントに出れば doc、出なければテスト）にすると、doc コメントを既に持つ
        // ファイルへテスト専用の参照が足されたときに doc 側へ吸収され、文書の
        // 「doc コメントのリンクだけ」という記述が黙って嘘になる。
        if hit(&kinds.comment) {
            measured.doc_only.insert(rel.clone());
        }
        if hit(&kinds.test_region) {
            measured.test_only.insert(rel);
        }
    }
    measured
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("{} を列挙できない: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("ディレクトリエントリの取得に失敗").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn relative_to(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// ファイルの各行を 3 つに振り分けた結果。**どの行も必ずいずれか 1 つに入る**
/// （振り分けから漏れた行の参照は、どのテストにも掛からず素通りするため）。
#[derive(Default)]
struct LineKinds<'a> {
    /// production code。ここの `crate::infrastructure` が実依存。
    production: Vec<&'a str>,
    /// 行頭（インデントを除く）が `//` の行。doc コメントのリンクと通常のコメント。
    comment: Vec<&'a str>,
    /// 列 0 の `#[cfg(test)]` が付いた項目の本体にある、コメントでない行。
    test_region: Vec<&'a str>,
}

/// 行を production / コメント / テスト専用領域へ振り分ける。
///
/// - **コメント行** — `//!` / `///` の doc コメントのリンクと、通常のコメント。
///   `crate::infrastructure` の型を doc リンクで指しているだけの箇所はコンパイル後の
///   依存にならないので、実依存に数えない。
/// - **テスト専用領域** — 列 0 の `#[cfg(test)]` が付いた項目の本体（`mod tests { … }` など）。
///
/// テスト専用領域の判定は**ヒューリスティック**で、次の 2 つの現状の慣習に依存している。
///
/// - `#[cfg(test)]` が付いたトップレベル項目の閉じ `}` は列 0 にある（rustfmt がそう整形する）
/// - テスト専用領域の中に、production code が混ざらない
///
/// 慣習が破れたときに何が起きるかは、`#[cfg(test)]` の**列**で分かれる。
///
/// - **列 0 に付いている場合**（`mod tests` / `impl` / `fn`）: 領域を丸ごと読み飛ばすため、
///   万一その中に production code の参照があっても見落とす（＝危険側）。ただし
///   `#[cfg(test)]` 配下は定義上テスト専用なので、この見落としは実害にならない。
/// - **列 0 より内側に付いている場合**（構造体フィールドやメソッド）: 領域の終端を
///   インデントから決められないため、**読み飛ばさない**。中の参照は実依存として数えられ、
///   表に無ければテストが落ちる（＝安全側の誤検出）。
///
/// 「最初の `#[cfg(test)]` 以降を一律で捨てる」という単純な規則は**採れない**。
/// `navigator/filesystem_router.rs` は 20 行目の構造体フィールドに `#[cfg(test)]` が付いており、
/// そこで打ち切ると 1100 行近い本体が丸ごと視界から消えて、後から足された実依存を
/// 恒久的に見落とす。
fn classify_lines(text: &str) -> LineKinds<'_> {
    let lines: Vec<&str> = text.lines().collect();
    let mut kinds = LineKinds::default();
    let is_comment = |l: &str| l.trim_start().starts_with("//");
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        if line.trim_end() == "#[cfg(test)]" {
            // 属性が連なることがある（`#[cfg(test)] #[path = "…"] mod tests;`）。
            let mut item = i + 1;
            while item < lines.len() && lines[item].starts_with('#') {
                item += 1;
            }
            let stop = if item >= lines.len() {
                lines.len()
            } else if lines[item].trim_end().ends_with(';') {
                // 本体を持たない項目（`use` / `type` / `#[path = "…"] mod tests;` など）。
                // その 1 行だけがテスト専用。`mod …;` を特別扱いはしない — 宣言行に
                // `crate::infrastructure` は現れないので、一緒に振り分けても害が無い。
                item + 1
            } else {
                // 列 0 の閉じ `}` までがテスト専用領域。見つからなければファイル末尾まで。
                let mut end = item + 1;
                while end < lines.len() && lines[end].trim_end() != "}" {
                    end += 1;
                }
                (end + 1).min(lines.len())
            };
            // 属性行も含めて `#[cfg(test)]` から領域末尾までを漏れなく振り分ける。範囲から外した
            // 行はどの集合にも入らず、そこに書かれた参照が黙って素通りする（PR#1549 の指摘）。
            for &l in &lines[i..stop] {
                // 領域の中でもコメントはコメントとして数える。テスト関数に付いた doc コメントの
                // リンクを「テスト専用の実参照」と誤って報告しないため。
                if is_comment(l) {
                    kinds.comment.push(l);
                } else {
                    kinds.test_region.push(l);
                }
            }
            i = stop;
            continue;
        }

        if is_comment(line) {
            kinds.comment.push(line);
        } else {
            kinds.production.push(line);
        }
        i += 1;
    }
    kinds
}

// ---------------------------------------------------------------------------
// 文書側
// ---------------------------------------------------------------------------

/// `docs/dev/architecture.md` から読み取った一覧。
struct Documented {
    /// 表の「依存元」列に挙がっているファイル。
    real: BTreeSet<String>,
    /// doc コメントのリンクだけ、と注記されているファイル。
    doc_only: BTreeSet<String>,
    /// 節の本文。件数の照合に使う。
    section: String,
}

fn read_document() -> Documented {
    let doc_path = repo_root().join("docs").join("dev").join("architecture.md");
    let text = fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("{} を読めない: {e}", doc_path.display()));

    let start = text.find(SECTION_HEADING).unwrap_or_else(|| {
        panic!("docs/dev/architecture.md に見出し `{SECTION_HEADING}` が無い");
    });
    let body = &text[start + SECTION_HEADING.len()..];
    let end = body.find("\n---").unwrap_or(body.len());
    let section = body[..end].to_string();

    // 表の「依存元」列（各行の最初のセル）。1 セルに 2 ファイル並ぶ行がある。
    let mut real = BTreeSet::new();
    for line in section.lines() {
        let line = line.trim();
        if !line.starts_with('|') {
            continue;
        }
        let first_cell = line.trim_start_matches('|').split('|').next().unwrap_or("");
        // 区切り行（`| ---- |`）と見出し行にはバッククォートが無いので自然に落ちる。
        real.extend(backticked(first_cell));
    }
    assert!(
        !real.is_empty(),
        "docs/dev/architecture.md の「意図された依存」表から 1 行も読み取れなかった。\
         表の書式が変わっていないか確認する"
    );

    // doc コメントのみと注記されたファイル（`**N files** (`a.rs` / `b.rs` …)` の括弧内）。
    let doc_only = backticked(between(&section, " files** (", ")").unwrap_or_else(|| {
        panic!(
            "docs/dev/architecture.md に doc コメントのみのファイルを列挙した \
             `**N files** (…)` が見つからない"
        )
    }));

    Documented {
        real,
        doc_only,
        section,
    }
}

/// バッククォートで囲まれた文字列をすべて取り出す。
fn backticked(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('`') else { break };
        let span = after[..close].trim();
        if !span.is_empty() {
            out.insert(span.to_string());
        }
        rest = &after[close + 1..];
    }
    out
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let len = text[start..].find(close)?;
    Some(&text[start..start + len])
}

/// 節の本文から `prefix` と `suffix` に挟まれた 10 進数を読む。
///
/// `prefix` は `suffix` の**直前にあるもの**を採る（` files**` のように節内で複数回現れる
/// 語があるため、前から順に探すと別の箇所を掴む）。
fn number_between(section: &str, prefix: &str, suffix: &str) -> usize {
    let missing = || -> ! {
        panic!(
            "docs/dev/architecture.md の「意図された依存」節に `{prefix}…{suffix}` の形の件数が無い。\
             文言を変えたなら tests/architecture_dependency_doc_test.rs も追随させる"
        )
    };
    let Some(suffix_at) = section.find(suffix) else {
        missing()
    };
    let head = &section[..suffix_at];
    let Some(prefix_at) = head.rfind(prefix) else {
        missing()
    };
    let span = head[prefix_at + prefix.len()..].trim();
    span.parse().unwrap_or_else(|_| {
        panic!("`{prefix}{span}{suffix}` の `{span}` が数値として読めない");
    })
}

// ---------------------------------------------------------------------------
// 照合
// ---------------------------------------------------------------------------

/// 集合の差を「どちらへ何を足すか」が分かる形に整形する。空なら `None`。
fn describe_diff(
    measured: &BTreeSet<String>,
    documented: &BTreeSet<String>,
    doc_hint: &str,
) -> Option<String> {
    let missing_in_doc: Vec<_> = measured.difference(documented).cloned().collect();
    let missing_in_code: Vec<_> = documented.difference(measured).cloned().collect();
    if missing_in_doc.is_empty() && missing_in_code.is_empty() {
        return None;
    }

    let mut msg = String::new();
    if !missing_in_doc.is_empty() {
        msg.push_str(&format!(
            "\n[実参照だが文書に無い] docs/dev/architecture.md の{doc_hint}へ追記する:\n"
        ));
        for f in &missing_in_doc {
            msg.push_str(&format!("  + `{f}`\n"));
        }
    }
    if !missing_in_code.is_empty() {
        msg.push_str(&format!(
            "\n[文書にあるが実参照なし] docs/dev/architecture.md の{doc_hint}から削除する\
             （または `src/application/` 側の参照が消えていないか確認する）:\n"
        ));
        for f in &missing_in_code {
            msg.push_str(&format!("  - `{f}`\n"));
        }
    }
    Some(msg)
}

/// 表の「依存元」列と、`src/application/` の実参照が一致していること。
#[test]
fn intended_dependency_table_matches_source() {
    let measured = measure();
    let documented = read_document();

    if let Some(diff) = describe_diff(&measured.real, &documented.real, "「意図された依存」の表")
    {
        panic!(
            "docs/dev/architecture.md の「意図された依存」一覧が `src/application/` の実態とずれている。\
             \n（パスは `src/application/` からの相対で書く）\n{diff}"
        );
    }
}

/// doc コメントのリンクだけ、と注記されたファイルの一覧が実態と一致していること。
///
/// 表と違い理由の記述が無い列挙なので、こちらは機械的に追随できる。
#[test]
fn doc_comment_only_list_matches_source() {
    let measured = measure();
    let documented = read_document();

    if let Some(diff) = describe_diff(
        &measured.doc_only,
        &documented.doc_only,
        "「doc コメントのリンクだけ」の列挙",
    ) {
        panic!(
            "docs/dev/architecture.md の「doc コメントのリンクだけ」の一覧が実態とずれている。\n{diff}"
        );
    }
}

/// production 参照を持たないまま `#[cfg(test)]` 配下で `crate::infrastructure` を参照する
/// ファイルが無いこと。
///
/// 文書側の分類は「doc コメントのリンクだけ」と「実依存」の 2 つしかなく、`19 = 3 + 6 + 10`
/// という内訳もそれを前提にしている。テスト専用の参照はどちらでもないので、現れたら
/// 文書の分類そのものを見直す必要がある。落とすのはその判断を人へ戻すため。
///
/// doc コメントを既に持つファイルも対象に含む。`doc_only` と排他にすると、そちらへ吸収されて
/// 「doc コメントのリンクだけ」という文書の記述が黙って嘘になる（PR#1549 の指摘）。
#[test]
fn test_only_references_are_absent() {
    let measured = measure();
    assert!(
        measured.test_only.is_empty(),
        "次のファイルは production code から `{NEEDLE}` を参照しないまま、`#[cfg(test)]` 配下で\
         参照している: {:?}\n\
         docs/dev/architecture.md の「意図された依存」節はこの分類を持たない。\
         実依存の表にも doc コメントの列挙にも入れず、節の内訳（`19 = 3 + 6 + 10` の形）へ\
         テスト専用の参照という区分を足したうえで、このテストも追随させる",
        measured.test_only
    );
}

/// 節の散文に書かれた件数が、実測から導出した値と一致していること。
///
/// 集合が一致していれば件数は自動的に決まるので、ここは文書内の数字の書き換え漏れを拾う。
#[test]
fn dependency_counts_match_source() {
    let measured = measure();
    let section = read_document().section;

    let expected: [(&str, &str, usize, &str); 6] = [
        (
            "**all ",
            " modules**",
            measured.real.len(),
            "実依存のモジュール数",
        ),
        (
            "returns **",
            " files**",
            measured.total(),
            "`crate::infrastructure` が出現するファイル総数",
        ),
        (
            "Of these, ",
            " are test code",
            measured.test_code.len(),
            "`job_manager_test/` 配下のテストコード",
        ),
        (
            "of the remaining ",
            " files, **",
            measured.non_test(),
            "テストコードを除いたファイル数",
        ),
        (
            "files, **",
            " files** (",
            measured.doc_only.len(),
            "doc コメントのリンクだけのファイル数",
        ),
        (
            "exactly the ",
            " modules in the table",
            measured.real.len(),
            "実依存のモジュール数（結びの再掲）",
        ),
    ];

    for (prefix, suffix, actual, what) in expected {
        let written = number_between(&section, prefix, suffix);
        assert_eq!(
            written, actual,
            "docs/dev/architecture.md の `{prefix}{written}{suffix}` が実態と合わない。\
             {what}は {actual} 件なので、この数字を {actual} に直す"
        );
    }
}

/// 表に挙がっているパスが実在すること。
///
/// 綴り違いや接頭辞の付け忘れ（`navigator/` の欠落など）は、集合比較では
/// 「実参照だが文書に無い」＋「文書にあるが実参照なし」の 2 件として出て原因が読み取りにくい。
/// ここで先に潰しておく。
#[test]
fn documented_paths_exist() {
    let app_dir = repo_root().join("src").join("application");
    let documented = read_document();

    for rel in documented.real.iter().chain(documented.doc_only.iter()) {
        let path = app_dir.join(rel);
        assert!(
            path.is_file(),
            "docs/dev/architecture.md が `{rel}` を挙げているが `src/application/{rel}` は存在しない。\
             `src/application/` からの相対パスで書く（例: `scheme_registry.rs` ではなく \
             `navigator/scheme_registry.rs`）"
        );
    }
}
