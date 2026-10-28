//! リリース成果物へ同梱するサードパーティーのライセンス告知（#1513）。
//!
//! **アプリ本体は使わない。** リリースの梱包（`packaging/package_release.ps1`）が
//! [`gen_third_party_licenses`] を通して呼び、`THIRD-PARTY-LICENSES.md` を書き出す。
//! ライブラリーに置いてあるのは、同じ判定を `tests/publishing_test.rs`（#1837 の
//! コピーレフト検査）と `tests/third_party_licenses_test.rs`（本文の網羅）が引くため——
//! **SPDX の読み取りと許可リストを 2 か所に持つと、片方を緩めたときにもう片方が黙って
//! 通る**（#1625 と同じ形）。
//!
//! [`gen_third_party_licenses`]: ../../src/bin/gen_third_party_licenses.rs
//!
//! # なぜ告知が要るか
//!
//! MIT / BSD / ISC / Zlib はいずれも「著作権表示と許諾表示を複製物に含めること」を求める。
//! ソースを公開しているかどうかとは無関係で、**バイナリーを配る側の義務**になる。
//! 独自条項を持つもの（UnRAR）と全文掲載が要るものは [`THIRD-PARTY-NOTICES.md`] が
//! 手で扱い、**クレートごとの著作権表示はここが機械生成する**。
//!
//! [`THIRD-PARTY-NOTICES.md`]: ../../THIRD-PARTY-NOTICES.md
//!
//! # 本文をどこから取るか
//!
//! クレートのソース（`cargo metadata` の `manifest_path` の隣）に置かれた `LICENSE*` /
//! `COPYING*` / `NOTICE*` を読む。**2026-08-24 時点で 437 クレート中 25 個はライセンス
//! ファイルを同梱していない**ので、その分だけ SPDX の正文（[`SPDX_TEXTS`]）で埋め、
//! 埋めたことを一覧の冒頭に出す——黙って埋めると「著作権者が誰か分からないまま配った」
//! ことが誰にも見えなくなる。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

// ---------------------------------------------------------------------------
// SPDX の読み取り
// ---------------------------------------------------------------------------

/// バイナリーを配っても**配布物全体へコピーレフトが伝播しない**と判断した SPDX 識別子。
///
/// # なぜ許可リストなのか（拒否リストにしない）
///
/// 「コピーレフトの綴りを並べて、それ以外を通す」形にすると、**表に無い識別子が黙って
/// 通る**——`CECILL-2.1` のような強いコピーレフトを引いても緑のままになる。表から漏れる
/// ことは必ず起きるので、漏れたときにどちらへ倒れるかで形を選ぶ。**知らないものは失敗側**
/// へ倒す（#1544 の教訓）。
///
/// 未知の識別子に出会ったら、それが何かを判断してこの表に足す（または足さずに依存を
/// 見送る）。**判断を人がしたことが差分に残る**のが、この形のもう 1 つの狙い。
///
/// `MPL-2.0` を入れているのは意図的な受け入れ。ファイル単位のコピーレフトで、当該ファイル
/// 自体を改変しない限りリンクしただけの成果物へは伝播しない（`option-ext` が該当し、
/// [`THIRD-PARTY-NOTICES.md`] で告知している）。**同じ理屈が通りそうな `EPL` / `CDDL` は
/// あえて入れていない**——実際に引いたときに人が判断すればよく、先回りして通すと
/// 「判断が差分に残る」性質が消える。
///
/// [`THIRD-PARTY-NOTICES.md`]: ../../THIRD-PARTY-NOTICES.md
pub const PERMISSIVE_LICENSES: &[&str] = &[
    // 現にランタイム依存に出てくるもの。
    "0BSD",
    "Apache-2.0",
    "BSD-1-Clause",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "MIT",
    "MIT-0",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
    "bzip2-1.0.6",
    // ファイル単位のコピーレフト。上の doc コメントのとおり意図して受け入れている。
    "MPL-2.0",
];

/// `OR` で選べるときに、どれを選ぶか。前にあるものほど優先する。
///
/// [`THIRD-PARTY-NOTICES.md`] の「複数のライセンスから選べるものは、いずれも MIT または
/// Apache-2.0 を選択します」がここの綴り。**MIT を先に置いている**のは、MIT の本文が
/// 著作権者ごとに違うため、選ぶと一覧に著作権者が並ぶから——Apache-2.0 を選ぶと本文は
/// 1 つに畳まれる代わりに、誰の著作物かが一覧から消える。
///
/// `MIT-0` が入っているのは [`THIRD-PARTY-NOTICES.md`] が `ppmd-rust`
/// （`CC0-1.0 OR MIT-0`）について「MIT-0 を選択」と書いているため。**あの表とここが
/// 食い違うと、告知の文書と告知そのものが別のことを言う。**
///
/// [`THIRD-PARTY-NOTICES.md`]: ../../THIRD-PARTY-NOTICES.md
pub const PREFERRED_LICENSES: &[&str] = &["MIT", "MIT-0", "Apache-2.0"];

/// 選択肢が組み合わせ爆発していないことの上限。
///
/// `AND` は直積になるので、理屈のうえでは式の長さに対して指数で増える。実在する式は
/// 最大 4 通り（`Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` など）なので、
/// これを超えたら式のほうが異常——黙って重い計算に入るより落ちるほうがよい。
const MAX_ALTERNATIVES: usize = 64;

/// SPDX のライセンス式に現れる要素。
#[derive(Debug, PartialEq)]
enum Token {
    Or,
    And,
    /// `<ライセンス> WITH <例外>`。例外側は伝播の有無を変えないので、後段で捨てる。
    With,
    Open,
    Close,
    Id(String),
}

/// SPDX 式を字句へ割る。`/` は旧記法の OR（`MIT/Apache-2.0` がツリーに 17 件ある）。
fn tokenize(expression: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let mut word = String::new();

    fn flush(word: &mut String, tokens: &mut Vec<Token>) {
        if word.is_empty() {
            return;
        }
        let taken = std::mem::take(word);
        match taken.to_ascii_uppercase().as_str() {
            "OR" => tokens.push(Token::Or),
            "AND" => tokens.push(Token::And),
            "WITH" => tokens.push(Token::With),
            _ => tokens.push(Token::Id(taken)),
        }
    }

    for ch in expression.chars() {
        match ch {
            '(' => {
                flush(&mut word, &mut tokens);
                tokens.push(Token::Open);
            }
            ')' => {
                flush(&mut word, &mut tokens);
                tokens.push(Token::Close);
            }
            '/' => {
                flush(&mut word, &mut tokens);
                tokens.push(Token::Or);
            }
            c if c.is_whitespace() => flush(&mut word, &mut tokens),
            c if c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '+' => word.push(c),
            other => return Err(format!("読めない文字 `{other}`")),
        }
    }
    flush(&mut word, &mut tokens);

    // `WITH <例外>` を畳む。`GPL-2.0 WITH Classpath-exception-2.0` は例外が付いても
    // コピーレフトのままなので、例外側を落として左辺だけを残す（安全側）。
    let mut folded = Vec::with_capacity(tokens.len());
    let mut rest = tokens.into_iter();
    while let Some(token) = rest.next() {
        if token == Token::With {
            match rest.next() {
                Some(Token::Id(_)) => continue,
                _ => return Err("`WITH` の後ろに例外の名前が無い".to_string()),
            }
        }
        folded.push(token);
    }
    Ok(folded)
}

/// 1 つの SPDX 識別子が許可リストに載っていれば、**表の綴り**を返す。
///
/// 大小は無視する（`Unlicense` と `UNLICENSE` を別物にしない）。`GPL-2.0+` のような旧い
/// 「以降」表記の `+` は落として比べる——落とさないと表に載らず、`+` 付きだけが未知として
/// 挙がる。どのみち許可リストに `GPL` 系は無いので、判定は変わらない。
///
/// 返すのが表の綴りなのは、後段（本文の割り当て）が識別子で突き合わせるため。`mit` と
/// `MIT` が別のキーになると、同じライセンスの本文が 2 通りに分かれる。
fn permissive_spelling(id: &str) -> Option<&'static str> {
    let id = id.strip_suffix('+').unwrap_or(id);
    PERMISSIVE_LICENSES
        .iter()
        .copied()
        .find(|known| known.eq_ignore_ascii_case(id))
}

/// SPDX 式を読んだ結果。
pub struct LicenseVerdict {
    /// 許可リストだけで満たせる選択肢のうち、[`PREFERRED_LICENSES`] で最も優先されるもの。
    /// 綴りは [`PERMISSIVE_LICENSES`] のものへ揃えてある。無ければ `None`。
    pub chosen: Option<Vec<&'static str>>,
    /// 式の中に出てきた、許可リストに無い識別子。`chosen` があっても入りうる
    /// （`MIT OR CECILL-2.1` は MIT を選べるので通るが、見慣れない綴りは記録する）。
    pub unknown: Vec<String>,
}

impl LicenseVerdict {
    /// 許可リストだけで満たせる選択肢が 1 つ以上あるか。
    pub fn permissive(&self) -> bool {
        self.chosen.is_some()
    }
}

/// 1 つの選択肢（`AND` で結ばれた識別子の組）。
///
/// `None` が 1 つでも混じっていれば、その選択肢は許可リストだけでは満たせない。
type Alternative = Vec<Option<&'static str>>;

/// SPDX 式を読み、**どの選択肢に従うか**を決める。
///
/// `OR` は選べるので、片方が許容的なら義務は生じない（`self_cell` の
/// `Apache-2.0 OR GPL-2.0-only` がこれ）。`AND` は両方に従う必要があるので逃げ道に
/// ならない。解釈できない式は `Err` を返す——**読めなかったものを黙って通すと、検査は
/// 危険側へ倒れる**。
pub fn read_license(expression: &str) -> Result<LicenseVerdict, String> {
    let tokens = tokenize(expression)?;
    let mut position = 0;
    let mut unknown = Vec::new();
    let alternatives = parse_or(&tokens, &mut position, &mut unknown)?;
    if position != tokens.len() {
        return Err(format!("{position} 番目より後ろが余っている"));
    }
    Ok(LicenseVerdict {
        chosen: choose(&alternatives),
        unknown,
    })
}

/// 許容的な選択肢のうち、[`PREFERRED_LICENSES`] で最も優先されるものを選ぶ。
///
/// 優先度が並んだら**式に現れた順**で決める。どちらでもよいときに順序が揺れると、
/// 依存を足しただけで無関係なクレートの本文が入れ替わる。
fn choose(alternatives: &[Alternative]) -> Option<Vec<&'static str>> {
    alternatives
        .iter()
        .enumerate()
        .filter_map(|(index, alternative)| {
            let ids: Option<Vec<&'static str>> = alternative.iter().copied().collect();
            ids.map(|ids| (rank(&ids), index, ids))
        })
        .min_by_key(|(rank, index, _)| (*rank, *index))
        .map(|(_, _, ids)| ids)
}

/// 選択肢の優先度。小さいほど優先する。
fn rank(ids: &[&'static str]) -> usize {
    ids.iter()
        .filter_map(|id| PREFERRED_LICENSES.iter().position(|p| p == id))
        .min()
        .unwrap_or(PREFERRED_LICENSES.len())
}

fn parse_or(
    tokens: &[Token],
    position: &mut usize,
    unknown: &mut Vec<String>,
) -> Result<Vec<Alternative>, String> {
    let mut value = parse_and(tokens, position, unknown)?;
    while tokens.get(*position) == Some(&Token::Or) {
        *position += 1;
        // 右辺も必ず読む——短絡すると右辺の未知の識別子を記録し損ねる。
        let right = parse_and(tokens, position, unknown)?;
        value.extend(right);
        limit(&value)?;
    }
    Ok(value)
}

fn parse_and(
    tokens: &[Token],
    position: &mut usize,
    unknown: &mut Vec<String>,
) -> Result<Vec<Alternative>, String> {
    let mut value = parse_atom(tokens, position, unknown)?;
    while tokens.get(*position) == Some(&Token::And) {
        *position += 1;
        let right = parse_atom(tokens, position, unknown)?;
        // `AND` は直積。`(A OR B) AND C` は `A AND C` / `B AND C` の 2 通りになる。
        value = value
            .iter()
            .flat_map(|left| {
                right.iter().map(move |extra| {
                    let mut combined = left.clone();
                    combined.extend(extra.iter().copied());
                    combined
                })
            })
            .collect();
        limit(&value)?;
    }
    Ok(value)
}

fn parse_atom(
    tokens: &[Token],
    position: &mut usize,
    unknown: &mut Vec<String>,
) -> Result<Vec<Alternative>, String> {
    match tokens.get(*position) {
        Some(Token::Open) => {
            *position += 1;
            let value = parse_or(tokens, position, unknown)?;
            if tokens.get(*position) != Some(&Token::Close) {
                return Err("閉じ括弧が無い".to_string());
            }
            *position += 1;
            Ok(value)
        }
        Some(Token::Id(id)) => {
            let known = permissive_spelling(id);
            if known.is_none() {
                unknown.push(id.clone());
            }
            *position += 1;
            Ok(vec![vec![known]])
        }
        Some(other) => Err(format!("ライセンス名のあるべき位置に {other:?} がある")),
        None => Err("式が途中で終わっている".to_string()),
    }
}

fn limit(alternatives: &[Alternative]) -> Result<(), String> {
    if alternatives.len() > MAX_ALTERNATIVES {
        return Err(format!(
            "選択肢が {} 通りある（上限 {MAX_ALTERNATIVES}）",
            alternatives.len()
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ランタイム依存の列挙
// ---------------------------------------------------------------------------

/// ランタイム依存 1 件。
#[derive(Clone)]
pub struct RuntimeCrate {
    pub name: String,
    pub version: String,
    /// `Cargo.toml` の `license`。無いものは**通さない**（`tests/publishing_test.rs`）。
    pub license: Option<String>,
    /// `Cargo.toml` の `authors`。ライセンスファイルを同梱していないクレートで、
    /// 著作権者の代わりに出す唯一の手がかりになる。
    pub authors: Vec<String>,
    pub repository: Option<String>,
    /// `Cargo.toml` のあるディレクトリ。ライセンスファイルはこの直下にある。
    pub source_dir: PathBuf,
}

/// `cargo metadata` を起動し、ランタイム依存（`dev-dependencies` と
/// `build-dependencies` を除いた到達集合）を返す。
///
/// # なぜ `Cargo.lock` を直接読まないか
///
/// `Cargo.lock` には**依存の種別が入っていない**。dev / build がまざったまま数えると、
/// 配布物に入らないクレート（`mockito` など）のライセンスで赤になる。`cargo metadata`
/// の `resolve.nodes[].deps[].dep_kinds` だけが種別を持つ。`kind` が `null` の項が
/// 1 つでもあれば通常依存——ターゲット限定の通常依存もここに入る。
///
/// 入れ子の `cargo` 起動になるが、`cargo metadata` はビルドを伴わずロックも取り合わない
/// （実測 265ms）。`--locked` を付けるのは、この呼び出しが `Cargo.lock` を書き換えない
/// ため。
pub fn runtime_dependencies(repo_root: &Path) -> Result<Vec<RuntimeCrate>, String> {
    // `CARGO` はこのクレートを cargo がコンパイルしたときにだけ入る。生成器は必ず cargo
    // 経由で作られるので実際には常に入っているが、無くても PATH の cargo で動かす。
    let cargo = option_env!("CARGO").unwrap_or("cargo");
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--locked"])
        .current_dir(repo_root)
        .output()
        .map_err(|why| format!("cargo metadata を起動できない: {why}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata が失敗した（{}）:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|why| format!("cargo metadata の出力を解釈できない: {why}"))?;

    let packages: HashMap<&str, &serde_json::Value> = metadata["packages"]
        .as_array()
        .ok_or("packages が配列でない")?
        .iter()
        .map(|package| (package["id"].as_str().unwrap_or_default(), package))
        .collect();
    let nodes: HashMap<&str, &serde_json::Value> = metadata["resolve"]["nodes"]
        .as_array()
        .ok_or("resolve.nodes が配列でない")?
        .iter()
        .map(|node| (node["id"].as_str().unwrap_or_default(), node))
        .collect();
    let root = metadata["resolve"]["root"]
        .as_str()
        .ok_or("resolve.root が無い（ワークスペースのルートを取れない）")?;

    let mut seen = HashSet::new();
    let mut stack = vec![root];
    while let Some(current) = stack.pop() {
        if !seen.insert(current) {
            continue;
        }
        let node = nodes.get(current).ok_or("resolve.nodes に無い id がある")?;
        for dep in node["deps"].as_array().ok_or("deps が配列でない")? {
            let normal = dep["dep_kinds"]
                .as_array()
                .ok_or("dep_kinds が配列でない")?
                .iter()
                .any(|kind| kind["kind"].is_null());
            if normal {
                stack.push(dep["pkg"].as_str().ok_or("pkg が無い")?);
            }
        }
    }
    seen.remove(root);

    let mut crates: Vec<RuntimeCrate> = seen
        .into_iter()
        .map(|id| {
            let package = packages[id];
            RuntimeCrate {
                name: package["name"].as_str().unwrap_or(id).to_string(),
                version: package["version"].as_str().unwrap_or_default().to_string(),
                license: package["license"].as_str().map(str::to_string),
                authors: package["authors"]
                    .as_array()
                    .map(|authors| {
                        authors
                            .iter()
                            .filter_map(|a| a.as_str())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                repository: package["repository"].as_str().map(str::to_string),
                source_dir: PathBuf::from(package["manifest_path"].as_str().unwrap_or_default())
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default(),
            }
        })
        .collect();
    crates.sort_by(|a, b| (&a.name, &a.version).cmp(&(&b.name, &b.version)));
    Ok(crates)
}

// ---------------------------------------------------------------------------
// ライセンス本文の割り当て
// ---------------------------------------------------------------------------

/// ライセンス本文が置かれたファイルの名前（大小と区切りを無視して見る）。
const LICENSE_FILE_PREFIXES: &[&str] = &["LICENCE", "LICENSE", "COPYING", "NOTICE", "UNLICENSE"];

/// ファイル名から読み取れるライセンス識別子。**長い綴りを先に**置く。
///
/// `MIT0` を `MIT` より前に、`0BSD` を `BSD` より前に置かないと、短いほうが先に当たって
/// 別のライセンスとして数えられる。ここに載っていない名前（`LICENSE` / `LICENSE-WHATWG`
/// など）は「どのライセンスの本文か名前からは分からない」として扱い、捨てずに載せる。
///
/// コピーレフトの綴り（`GPL` / `LGPL`）を持っているのは、**それらを「名前から分からない
/// ファイル」に落とさない**ため。`self_cell` は `LICENSE-APACHE` と `LICENSE-GPLv2` を
/// 同梱していて、今は前者が選択と一致するので後者は使われない。だが将来 `LICENSE-APACHE`
/// が `LICENSE` へ改名されると、選んだ Apache-2.0 に一致するファイルが無くなり
/// [`texts_for`] は「名前から分からないファイル」を全部載せる側へ回る——そこに GPL の
/// 全文が混じると、何に従って配っているのかが読めなくなる。
///
/// この行が効いているかは `tests/third_party_licenses_test.rs` の
/// `license_ids_are_read_from_file_names` が直に測る（今のツリーでは
/// `no_copyleft_text_reaches_the_output` のほうは、消しても緑のままになる）。
const FILE_NAME_LICENSES: &[(&str, &str)] = &[
    ("APACHE", "Apache-2.0"),
    ("MIT0", "MIT-0"),
    ("MIT", "MIT"),
    ("LGPL", "LGPL"),
    ("GPL", "GPL"),
    ("ISC", "ISC"),
    ("ZLIB", "Zlib"),
    ("UNICODE", "Unicode-3.0"),
    ("MPL", "MPL-2.0"),
    ("MOZILLA", "MPL-2.0"),
    ("0BSD", "0BSD"),
    ("BSD", "BSD"),
    ("CC0", "CC0-1.0"),
    // `Unlicense` はここに要らない。ファイル名が `UNLICENSE` そのもので、下の
    // 「接頭辞を消してから探す」で残りが空になるため、この表では当たらない——当たらない
    // ものを載せると、効いているつもりの行が黙って増える。`Unlicense` を選んだクレートは
    // 「名前から分からないファイル」として本文を拾う。
    ("BSL", "BSL-1.0"),
    ("BOOST", "BSL-1.0"),
    ("BZIP2", "bzip2-1.0.6"),
    ("CDLA", "CDLA-Permissive-2.0"),
];

/// ライセンスファイルを 1 つも同梱していないクレートのために持っている SPDX の正文。
///
/// **ここに無い識別子が要るようになったら生成は失敗する。** 黙って本文抜きで配るより、
/// リリースを止めて正文を足すほうがよい。
const SPDX_TEXTS: &[(&str, &str)] = &[
    ("MIT", include_str!("../packaging/spdx/MIT.txt")),
    (
        "Apache-2.0",
        include_str!("../packaging/spdx/Apache-2.0.txt"),
    ),
];

/// [`SPDX_TEXTS`] の `MIT` にある差し替え対象。ここを著作権者で置き換える。
const MIT_COPYRIGHT_PLACEHOLDER: &str = "Copyright (c) [year] [fullname]";

/// 1 つのライセンス本文。
#[derive(Clone, PartialEq, Eq)]
pub struct LicenseText {
    /// 由来（ファイル名、または SPDX の識別子）。
    pub label: String,
    pub body: String,
    /// クレートが同梱していた本文ではなく、[`SPDX_TEXTS`] で埋めたものか。
    pub synthesized: bool,
}

/// 1 クレートぶんの告知。
pub struct CrateNotice {
    pub package: RuntimeCrate,
    /// 申告された SPDX 式のうち、実際に従う識別子。
    pub chosen: Vec<&'static str>,
    pub texts: Vec<LicenseText>,
}

impl CrateNotice {
    /// 本文をクレートが同梱しておらず、SPDX の正文で埋めたか。
    pub fn synthesized(&self) -> bool {
        self.texts.iter().any(|text| text.synthesized)
    }
}

/// ファイル名がライセンス本文のものか。
fn is_license_file_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    LICENSE_FILE_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

/// ファイル名から読み取れるライセンス識別子。読み取れなければ `None`。
pub fn license_id_from_file_name(name: &str) -> Option<&'static str> {
    let squashed: String = name
        .to_ascii_uppercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    // 接頭辞そのもの（`LICENSE` / `COPYING`）を消してから探す。消さないと、`LICENSE` の
    // `IS` のような部分列で当たりうる綴りを足したときに黙って誤判定へ倒れる。
    let stem = LICENSE_FILE_PREFIXES
        .iter()
        .find(|prefix| squashed.starts_with(*prefix))
        .map(|prefix| &squashed[prefix.len()..])
        .unwrap_or(&squashed);
    FILE_NAME_LICENSES
        .iter()
        .find(|(needle, _)| stem.contains(needle))
        .map(|(_, id)| *id)
}

/// クレートのソースに置かれたライセンスファイルを、名前順で集める。
///
/// `LICENSES/` のようなディレクトリは 1 段だけ降りる（`crc-catalog` が REUSE 方式で
/// `LICENSES/MIT.txt` を置いている）。
fn license_files(source_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(source_dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !is_license_file_name(&name) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if let Ok(inner) = fs::read_dir(&path) {
                for child in inner.flatten() {
                    if child.path().is_file() {
                        let child_name = child.file_name().to_string_lossy().to_string();
                        found.push((format!("{name}/{child_name}"), child.path()));
                    }
                }
            }
        } else {
            found.push((name, path));
        }
    }
    found.sort();
    found
}

/// 1 クレートぶんの本文を決める。
///
/// # 割り当ての規則
///
/// 1. 選んだ識別子と**名前が一致する**ファイルがあれば、それを使う。
/// 2. 名前の一致しない識別子が 1 つでも残ったら、**どのライセンスか名前からは分からない**
///    ファイル（`LICENSE` / `LICENSE-WHATWG` など）を全部足す。`ring` の `LICENSE` /
///    `LICENSE-BoringSSL` / `LICENSE-other-bits` がこれで、3 つとも要る。
/// 3. 名前の分からないファイルも無ければ [`SPDX_TEXTS`] で埋める（25 クレートが該当）。
///
/// **判定は「残った識別子があるか」で行う。**「本文が 1 つでも取れたか」で切ると、
/// `AND` の片方だけ名前が一致したときに残りが黙って落ちる——`encoding_rs`
/// （`(Apache-2.0 OR MIT) AND BSD-3-Clause`）は `LICENSE-MIT` が当たった時点で
/// `LICENSE-WHATWG`（BSD-3-Clause の本文）が消えていた。
///
/// **選ばなかった識別子のファイルは落とす。** `self_cell` の `LICENSE-GPLv2` を配ると、
/// Apache-2.0 を選んだという判断が読めなくなる。
fn texts_for(package: &RuntimeCrate, chosen: &[&'static str]) -> Result<Vec<LicenseText>, String> {
    let files = license_files(&package.source_dir);
    let mut texts = Vec::new();
    let mut uncovered: Vec<&'static str> = Vec::new();

    for id in chosen {
        let mut matched = false;
        for (name, path) in &files {
            if license_id_from_file_name(name) == Some(*id) {
                texts.push(LicenseText {
                    label: name.clone(),
                    body: read_text(path)?,
                    synthesized: false,
                });
                matched = true;
            }
        }
        if !matched {
            uncovered.push(id);
        }
    }

    if !uncovered.is_empty() {
        let unlabeled: Vec<&(String, PathBuf)> = files
            .iter()
            .filter(|(name, _)| license_id_from_file_name(name).is_none())
            .collect();
        if unlabeled.is_empty() {
            for id in &uncovered {
                let text = SPDX_TEXTS
                    .iter()
                    .find(|(known, _)| known == id)
                    .map(|(_, text)| *text)
                    .ok_or_else(|| {
                        format!(
                            "{} {} は `{id}` の本文を同梱しておらず、SPDX の正文も持っていない。\
                             `packaging/spdx/{id}.txt` を足して SPDX_TEXTS へ登録すること",
                            package.name, package.version
                        )
                    })?;
                texts.push(LicenseText {
                    label: (*id).to_string(),
                    body: fill_copyright(id, text, package)?,
                    synthesized: true,
                });
            }
        } else {
            for (name, path) in unlabeled {
                texts.push(LicenseText {
                    label: name.clone(),
                    body: read_text(path)?,
                    synthesized: false,
                });
            }
        }
    }

    if texts.is_empty() {
        return Err(format!(
            "{} {} の本文が 1 つも決まらなかった（選択: {}）",
            package.name,
            package.version,
            chosen.join(" AND ")
        ));
    }
    Ok(texts)
}

/// SPDX の正文にある著作権表示のプレースホルダーを、クレートの `authors` で埋める。
///
/// 埋められたことを確かめてから返す——プレースホルダーの綴りが変わると、`[year]
/// [fullname]` のままの本文を配ることになる。
fn fill_copyright(id: &str, text: &str, package: &RuntimeCrate) -> Result<String, String> {
    if id != "MIT" {
        return Ok(text.to_string());
    }
    if !text.contains(MIT_COPYRIGHT_PLACEHOLDER) {
        return Err(format!(
            "packaging/spdx/MIT.txt に `{MIT_COPYRIGHT_PLACEHOLDER}` が無い。\
             著作権表示を埋められない"
        ));
    }
    // 差し込む先は英文の許諾条項なので、埋める側も英語にする。`authors` すら無いクレートが
    // 5 件あり、そこは「著作権者が分からない」ことをそのまま書く——空欄で配ると、
    // 著作権表示が無いのか埋め忘れたのかが読めない。
    let holder = if package.authors.is_empty() {
        format!(
            "the authors of {} (the crate declares no copyright holder)",
            package.name
        )
    } else {
        package.authors.join(", ")
    };
    Ok(text.replace(
        MIT_COPYRIGHT_PLACEHOLDER,
        &format!("Copyright (c) {holder}"),
    ))
}

fn read_text(path: &Path) -> Result<String, String> {
    let raw = fs::read(path).map_err(|why| format!("{} を読めない: {why}", path.display()))?;
    // ライセンス本文は ASCII が基本だが、著作権者の名前に非 ASCII が入ることがある。
    // 読めないバイトで止めるより、置換して載せるほうが告知としては正しい。
    Ok(String::from_utf8_lossy(&raw).replace("\r\n", "\n"))
}

/// ランタイム依存ぜんぶの告知を組む。
pub fn collect(repo_root: &Path) -> Result<Vec<CrateNotice>, String> {
    let mut notices = Vec::new();
    for package in runtime_dependencies(repo_root)? {
        let expression = package.license.clone().ok_or_else(|| {
            format!(
                "{} {} は `license` を申告していない。同梱物を目視で確かめること",
                package.name, package.version
            )
        })?;
        let verdict = read_license(&expression).map_err(|why| {
            format!(
                "{} {} のライセンス式を解釈できない（{expression}）: {why}",
                package.name, package.version
            )
        })?;
        let chosen = verdict.chosen.ok_or_else(|| {
            format!(
                "{} {} :: {expression} に許容的な選択肢が無い（#1837）",
                package.name, package.version
            )
        })?;
        let texts = texts_for(&package, &chosen)?;
        notices.push(CrateNotice {
            package,
            chosen,
            texts,
        });
    }
    Ok(notices)
}

// ---------------------------------------------------------------------------
// 出力
// ---------------------------------------------------------------------------

/// 本文を囲む柵。ライセンス本文に ``` が現れても壊れないよう 4 本にする。
const FENCE: &str = "````";

/// 告知を Markdown へ組む。
///
/// 本文は**内容が同じものを 1 つに畳む**。Apache-2.0 は 263 クレートが同じ 11 KB の
/// 本文を同梱しているので、畳まないと出力が 4 MB に届く。
pub fn render(notices: &[CrateNotice], product: &str, version: &str) -> Result<String, String> {
    // 本文 → 使っているクレート。挿入順を保つため、鍵は本文の通し番号にする。
    // 引き当ては本文そのものをハッシュで引く——線形に舐めると 437 クレート × 239 種の
    // 全文比較になり、入力が増えるほど二乗で効いてくる。
    let mut order: BTreeMap<usize, (LicenseText, BTreeSet<String>)> = BTreeMap::new();
    let mut index_of: HashMap<String, usize> = HashMap::new();

    let mut assign = |text: &LicenseText, who: &str| -> usize {
        let next = index_of.len() + 1;
        let index = *index_of.entry(text.body.clone()).or_insert(next);
        if index == next {
            order.insert(index, (text.clone(), BTreeSet::new()));
        }
        order
            .get_mut(&index)
            .expect("直前に入れた項目が無い")
            .1
            .insert(who.to_string());
        index
    };

    let mut rows = String::new();
    let mut synthesized_rows = String::new();
    let mut synthesized_count = 0usize;
    for notice in notices {
        let who = format!("{} {}", notice.package.name, notice.package.version);
        let mut links = Vec::new();
        for text in &notice.texts {
            let index = assign(text, &who);
            links.push(format!("[{index}](#text-{index})"));
        }
        writeln!(
            rows,
            "| `{}` | {} | {} | {} | {} |",
            notice.package.name,
            notice.package.version,
            escape_cell(notice.package.license.as_deref().unwrap_or("")),
            escape_cell(&notice.chosen.join(" AND ")),
            links.join(" / ")
        )
        .map_err(|why| why.to_string())?;

        if notice.synthesized() {
            synthesized_count += 1;
            writeln!(
                synthesized_rows,
                "| `{}` | {} | {} | {} |",
                notice.package.name,
                notice.package.version,
                escape_cell(&notice.chosen.join(" AND ")),
                escape_cell(&notice.package.authors.join(", "))
            )
            .map_err(|why| why.to_string())?;
        }
    }

    let mut out = String::new();
    writeln!(out, "# {product} {version} Third-Party Licenses").map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    writeln!(
        out,
        "The {product} executable contains the following {} third-party crates. Their copyright\n\
         notices and license terms are reproduced below. This document is generated from the\n\
         runtime dependencies reported by `cargo metadata`.",
        notices.len()
    )
    .map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    writeln!(
        out,
        "Components with terms of their own (UnRAR) and those whose full text must be reproduced\n\
         are covered in `THIRD-PARTY-NOTICES.md`. Where a crate offers a choice of licenses\n\
         (`OR`), MIT or Apache-2.0 is chosen."
    )
    .map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;

    writeln!(out, "## Crates that do not ship a license text").map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    if synthesized_count == 0 {
        writeln!(out, "None.").map_err(|why| why.to_string())?;
    } else {
        writeln!(
            out,
            "The following {synthesized_count} crates do not include a license file in their\n\
             published source. The canonical text of the declared SPDX identifier is reproduced,\n\
             and the copyright holders are taken from `authors` in `Cargo.toml`."
        )
        .map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
        writeln!(out, "| Crate | Version | Applied | authors |").map_err(|why| why.to_string())?;
        writeln!(out, "| --- | --- | --- | --- |").map_err(|why| why.to_string())?;
        out.push_str(&synthesized_rows);
    }
    writeln!(out).map_err(|why| why.to_string())?;

    writeln!(out, "## Crates").map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    writeln!(out, "| Crate | Version | Declared | Applied | Text |")
        .map_err(|why| why.to_string())?;
    writeln!(out, "| --- | --- | --- | --- | --- |").map_err(|why| why.to_string())?;
    out.push_str(&rows);
    writeln!(out).map_err(|why| why.to_string())?;

    writeln!(out, "## License texts").map_err(|why| why.to_string())?;
    writeln!(out).map_err(|why| why.to_string())?;
    for (index, (text, users)) in &order {
        writeln!(out, "### Text {index}").map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
        writeln!(
            out,
            "Source: {}{}",
            text.label,
            if text.synthesized {
                " (canonical SPDX text)"
            } else {
                ""
            }
        )
        .map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
        writeln!(
            out,
            "Used by: {}",
            users
                .iter()
                .map(|who| format!("`{who}`"))
                .collect::<Vec<_>>()
                .join(" / ")
        )
        .map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
        if text.body.contains(FENCE) {
            return Err(format!(
                "本文 {index}（{}）に ```` が含まれる。柵が閉じられない",
                text.label
            ));
        }
        writeln!(out, "{FENCE}text").map_err(|why| why.to_string())?;
        writeln!(out, "{}", text.body.trim_end()).map_err(|why| why.to_string())?;
        writeln!(out, "{FENCE}").map_err(|why| why.to_string())?;
        writeln!(out).map_err(|why| why.to_string())?;
    }

    Ok(out)
}

/// 表のセルへ入れる文字列。`|` が入ると列が割れる。
fn escape_cell(value: &str) -> String {
    value.replace('|', "\\|")
}
