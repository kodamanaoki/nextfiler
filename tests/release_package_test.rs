//! リリース zip の同梱物が、リポジトリーの実態とずれていないこと（#1513）。
//!
//! zip を組むのは `packaging/package_release.ps1` で、実際に走るのはタグを打った
//! ときだけ。**そこで初めて落ちると、直せるのは配ったあと**になる。ここでは zip を作らず、
//! 「何が入るか」を決めている `packaging/contents.txt` を読んで、材料の側を測る。
//!
//! # 何が壊れると危ないか
//!
//! - **同梱物のもとが動く。** #1512 で `docs/` を丸ごと組み替えたときは、リンクの綴りが
//!   7 + 6 か所で古いまま「リンク切れ 0 件」の顔をして通っていた。パスを書き写した
//!   ものは、書き写した先が全部ずれる。
//! - **利用者向けドキュメントを足したのに zip へ入らない。** `docs/user/` に 1 本足す
//!   だけで起きる。zip の中身は誰も見ないので、気付く機会が無い。
//! - **配布 README が、同梱していないファイルを案内する。** あの README には Markdown の
//!   リンクが無い（zip の中でメモ帳で開く前提）ので、既存のリンク検査が 1 つも効かない。

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

/// 同梱物 1 件。`packaging/contents.txt` の 1 行。
struct Entry {
    /// リポジトリー相対のもと。ビルド成果物と生成物は `(build)` / `(generated)`。
    from: String,
    /// zip 内の位置。`/` 区切り。
    to: String,
}

/// リポジトリーに無いことが正しいもと。
const NOT_IN_REPO: &[&str] = &["(build)", "(generated)"];

/// 配布物に入ってはいけないものの綴り。**もとと行き先の両方**に当てる。
///
/// `packaging/` はここに入れない——配布 README のもとが `packaging/README.dist.md` だから。
/// 代わりに「`packaging/` から詰めてよいのはあれ 1 つだけ」を名指しで見る。
const DEVELOPER_ONLY: &[&str] = &[
    "docs/dev",
    ".claude",
    "CLAUDE.md",
    ".github",
    "src/",
    "tests/",
    ".rs",
    "Cargo.toml",
    "Cargo.lock",
];

/// `packaging/` から同梱してよい唯一のファイル。ほかは梱包の道具であって配布物ではない。
const PACKAGING_PAYLOAD: &str = "packaging/README.dist.md";

/// 配布 README が名前を出してよい、zip に入らないファイル。
///
/// **1 件だけの許可リスト**なので、増えるときは差分に出る。`config.toml` は初回起動時に
/// アプリが作るもので、同梱しないのが正しい（同梱すると利用者の設定を上書きする）。
const CREATED_AT_RUNTIME: &[&str] = &["config.toml"];

fn manifest_path() -> PathBuf {
    common::repo_root().join("packaging").join("contents.txt")
}

/// `packaging/contents.txt` を読む。`packaging/package_release.ps1` と同じ規則。
fn manifest() -> Vec<Entry> {
    let text = fs::read_to_string(manifest_path()).expect("packaging/contents.txt を読めない");
    let mut entries = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (from, to) = line
            .split_once(" -> ")
            .unwrap_or_else(|| panic!("contents.txt の行を読めない: {raw}"));
        entries.push(Entry {
            from: from.trim().to_string(),
            to: to.trim().to_string(),
        });
    }
    assert!(
        !entries.is_empty(),
        "contents.txt に同梱物が 1 つも書かれていない。走査が空回りしている"
    );
    entries
}

/// zip の中身（zip 内ルートからの相対、`/` 区切り）。**畳まずに**着地順で返す。
///
/// 集合にしてから見ると、2 つのもとが同じ場所へ着地しても 1 件に畳まれて気付けない。
/// 重複そのものを見たい検査があるので、畳むのは呼ぶ側の仕事にしてある。
fn zip_destinations() -> Vec<String> {
    let mut destinations = Vec::new();
    for entry in manifest() {
        if entry.from.ends_with('/') {
            let source = common::repo_root().join(entry.from.trim_end_matches('/'));
            let prefix = entry.to.trim_end_matches('/');
            for file in files_under(&source) {
                destinations.push(format!("{prefix}/{file}"));
            }
        } else {
            destinations.push(entry.to.clone());
        }
    }
    destinations
}

/// zip の中身（zip 内ルートからの相対、`/` 区切り）。
fn zip_layout() -> BTreeSet<String> {
    zip_destinations().into_iter().collect()
}

/// 2 回以上現れる着地点。名前順・重複なしで返す。
fn collisions(destinations: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut twice = BTreeSet::new();
    for path in destinations {
        if !seen.insert(path.clone()) {
            twice.insert(path.clone());
        }
    }
    twice.into_iter().collect()
}

/// ディレクトリ以下のファイルを、そのディレクトリからの相対（`/` 区切り）で集める。
fn files_under(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(dir).unwrap_or_else(|why| panic!("{} を読めない: {why}", dir.display()));
    for entry in entries {
        let path = entry.expect("ディレクトリエントリを読めない").path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .expect("ファイル名を読めない")
            .to_string();
        if path.is_dir() {
            for child in files_under(&path) {
                out.push(format!("{name}/{child}"));
            }
        } else {
            out.push(name);
        }
    }
    out.sort();
    out
}

/// 同梱物のもとが実在すること。
#[test]
fn every_source_in_the_manifest_exists() {
    for entry in manifest() {
        if NOT_IN_REPO.contains(&entry.from.as_str()) {
            continue;
        }
        let source = common::repo_root().join(entry.from.trim_end_matches('/'));
        if entry.from.ends_with('/') {
            assert!(
                source.is_dir(),
                "同梱するディレクトリが無い: {}（contents.txt）",
                entry.from
            );
            assert!(
                !files_under(&source).is_empty(),
                "{} が空。同梱しても何も入らない",
                entry.from
            );
        } else {
            assert!(
                source.is_file(),
                "同梱するファイルが無い: {}（contents.txt）",
                entry.from
            );
        }
    }
}

/// 2 つのもとが zip の同じ場所へ着地しないこと。
///
/// 着地が衝突すると**後から詰めたほうが前を上書きする**。それでも梱包スクリプトの
/// 突き合わせは包含で見るので（同じ文字列が 2 つあっても「入っている」）通り、
/// [`zip_layout`] も集合なので畳んで通る——**contents.txt に宣言した同梱物が、
/// リリースから黙って消える**（PR#1851 レビュー P2）。
#[test]
fn no_two_sources_land_on_the_same_path() {
    let destinations = zip_destinations();
    let found = collisions(&destinations);
    assert!(
        found.is_empty(),
        "zip 内の同じ場所へ 2 つ以上のもとが着地する: {found:?}（contents.txt）"
    );
    assert!(
        destinations.len() > 5,
        "着地点が {} 件しか無い。走査が空回りしている",
        destinations.len()
    );
}

/// 衝突の検出そのものが働くこと。
///
/// 上の検査は「衝突が無い」ことしか言わないので、検出器が壊れても緑のままになる。
#[test]
fn collisions_are_actually_detected() {
    let same = vec![
        "LICENSE".to_string(),
        "docs/README.md".to_string(),
        "LICENSE".to_string(),
    ];
    assert_eq!(collisions(&same), vec!["LICENSE".to_string()]);
    assert!(collisions(&["a".to_string(), "b".to_string()]).is_empty());
    // 3 回現れても 1 件として挙げる（同じ名前を何度も出さない）。
    let thrice = vec!["x".to_string(), "x".to_string(), "x".to_string()];
    assert_eq!(collisions(&thrice), vec!["x".to_string()]);
}

/// 開発者向けのものを、**もとの側で**同梱物にできないこと。
///
/// # なぜ行き先だけ見ても足りないか
///
/// 最初はこの検査を zip 内の位置（行き先）だけで書いていた。`docs/dev/ -> docs-dev/` を
/// contents.txt へ足す変異を入れたところ**素通りした**——行き先の綴りを変えれば、
/// 開発者向けドキュメント 56 本がそのまま配布物へ入る。**混ざってはいけないのは中身で、
/// 中身を決めるのはもとのほう。**
#[test]
fn no_developer_material_can_be_named_as_a_source() {
    let mut checked = 0usize;
    for entry in manifest() {
        if NOT_IN_REPO.contains(&entry.from.as_str()) {
            continue;
        }
        checked += 1;
        // `docs/` から詰めてよいのは利用者向けだけ。
        if entry.from.starts_with("docs/") {
            assert!(
                entry.from.starts_with("docs/user/"),
                "`{}` は利用者向けではない。zip に入れられるのは docs/user/ だけ",
                entry.from
            );
        }
        if entry.from.starts_with("packaging/") {
            assert_eq!(
                entry.from, PACKAGING_PAYLOAD,
                "`{}` は梱包の道具であって配布物ではない",
                entry.from
            );
        }
        for forbidden in DEVELOPER_ONLY {
            assert!(
                !entry.from.contains(forbidden),
                "開発者向けのものを同梱しようとしている: {}（`{forbidden}`）",
                entry.from
            );
        }
    }
    assert!(
        checked > 0,
        "リポジトリー内のもとが 1 つも無い。走査が空回りしている"
    );
}

/// 利用者向けドキュメントが 1 本残らず入り、zip の形が崩れていないこと。
///
/// 等式（`docs/user/` の全ファイルが層にある）と否定（行き先に開発者向けの綴りが無い・
/// `docs/` 以外のフォルダーができていない）の両方を見る。等式だけだと余計なものが増えても
/// 気付けず、否定だけだと利用者向けが丸ごと落ちても気付けない。
#[test]
fn the_zip_holds_every_user_doc_and_keeps_its_shape() {
    let layout = zip_layout();

    let user_docs = files_under(&common::repo_root().join("docs").join("user"));
    assert!(
        user_docs.len() >= 5,
        "docs/user/ が {} 件しか無い。走査が空回りしている",
        user_docs.len()
    );
    for doc in &user_docs {
        assert!(
            layout.contains(&format!("docs/{doc}")),
            "docs/user/{doc} が zip に入らない"
        );
    }
    let in_zip = layout.iter().filter(|p| p.starts_with("docs/")).count();
    assert_eq!(
        in_zip,
        user_docs.len(),
        "zip の docs/ が {in_zip} 件、docs/user/ が {} 件で食い違う",
        user_docs.len()
    );

    for path in &layout {
        // zip の中にフォルダーは `docs/` 1 つだけ。行き先の名前を変えて別の場所から
        // 詰めても、ここで形が崩れる。
        if let Some((folder, _)) = path.split_once('/') {
            assert_eq!(
                folder, "docs",
                "zip に `docs/` 以外のフォルダーができる: {path}"
            );
        }
        for forbidden in DEVELOPER_ONLY {
            assert!(
                !path.contains(forbidden),
                "開発者向けのものが zip に入る: {path}（`{forbidden}`）"
            );
        }
    }
}

/// 配布 README が名前を出すファイルが、実際に zip に入ること。
///
/// あの README は Markdown のリンクを持たない（zip の中でメモ帳から開く前提で、
/// リンクの相対位置が意味を持たない）ので、`tests/user_docs_test.rs` のリンク解決が
/// 1 つも効かない。代わりにコードスパンを見る。
///
/// **すべてのコードスパンをどれか 1 つの分類へ入れ、合計が一致することを確かめる**——
/// 「パスらしく見えるものだけ見る」にすると、綴りを間違えた瞬間に「パスらしくない」側へ
/// 落ちて黙って通る。
#[test]
fn the_distributed_readme_names_files_that_ship() {
    let layout = zip_layout();
    let readme = fs::read_to_string(common::repo_root().join("packaging").join("README.dist.md"))
        .expect("packaging/README.dist.md を読めない");

    let spans = code_spans(&readme);
    assert!(
        spans.len() > 5,
        "コードスパンが {} 個しか無い。走査が空回りしている",
        spans.len()
    );

    let (mut shipped, mut runtime, mut outside, mut not_a_path) = (0, 0, 0, 0);
    let mut missing = Vec::new();
    for span in &spans {
        let normalized = span.replace('\\', "/");
        if !looks_like_a_path(span) {
            not_a_path += 1;
        } else if span.len() > 1 && span.as_bytes()[1] == b':' {
            // `C:\Program Files` のような絶対パス。zip の中の話ではない。
            outside += 1;
        } else if CREATED_AT_RUNTIME.contains(&normalized.as_str()) {
            runtime += 1;
        } else if layout.contains(&normalized) {
            shipped += 1;
        } else {
            missing.push(span.clone());
        }
    }

    assert!(
        missing.is_empty(),
        "配布 README が、zip に入らないファイルを案内している: {missing:?}\n\
         同梱物の一覧は packaging/contents.txt"
    );
    assert_eq!(
        shipped + runtime + outside + not_a_path,
        spans.len(),
        "分類から漏れたコードスパンがある"
    );
    assert!(
        shipped >= 5,
        "同梱物を指すコードスパンが {shipped} 個しか無い。README が案内をやめている"
    );
}

/// バッククォートで囲まれた部分。
fn code_spans(text: &str) -> Vec<String> {
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('`') else {
            break;
        };
        spans.push(after[..close].to_string());
        rest = &after[close + 1..];
    }
    spans
}

/// ファイルの位置を指していそうな綴りか。
///
/// 区切りを含むか、同梱物に現れる拡張子で終わるもの。`F1` や `Esc` はここで落ちる。
fn looks_like_a_path(span: &str) -> bool {
    span.contains('\\')
        || span.contains('/')
        || [".exe", ".md", ".toml", ".example"]
            .iter()
            .any(|extension| span.ends_with(extension))
}

/// zip の名前を、ワークフローと梱包スクリプトが同じ綴りで持っていること。
///
/// 食い違うと、ワークフローは「できたはずの zip」を探して失敗する——あるいは
/// `fail_on_unmatched_files` を外した誰かの手で、exe だけのリリースに静かに戻る。
#[test]
fn the_workflow_and_the_script_agree_on_the_zip_name() {
    let root = common::repo_root();
    let workflow = fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect("release.yml を読めない");
    let script = fs::read_to_string(root.join("packaging/package_release.ps1"))
        .expect("package_release.ps1 を読めない");

    assert!(
        workflow.contains("packaging/package_release.ps1"),
        "release.yml が梱包スクリプトを呼んでいない"
    );
    assert!(
        workflow.contains("nextfiler-${{ github.ref_name }}-x64.zip"),
        "release.yml が添付する zip の名前が変わっている"
    );
    assert!(
        script.contains("\"nextfiler-$Version-x64\""),
        "package_release.ps1 が作る zip の名前が変わっている"
    );
    assert!(
        workflow.contains("target/release/nextfiler.exe"),
        "release.yml が exe 単体の添付をやめている。\
         既存の利用者は exe を差し替える運用（docs/user/installation.md）"
    );
    assert!(
        script.contains("contents.txt"),
        "package_release.ps1 が contents.txt を読んでいない。\
         同梱物の一覧が 2 か所に分かれている"
    );
}
