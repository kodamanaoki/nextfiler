//! `docs/dev/specs/operations/configuration.md` の「3.1 Overall structure」のカテゴリ数・ツリー図と
//! 「3.2 Responsibilities of each panel」の表が、設定ダイアログの唯一の定義ソースである
//! `settings_dialog/category.rs` の `CATEGORIES` と一致していることを検証する（#1594）。
//!
//! この 2 節はカテゴリの追加・並べ替えのたびに**黙ってずれる**。#1594 で見つかったずれは
//! 「migemo（#864）の行が無く、それより後ろの idx が全て 1 ずつずれている」というもので、
//! 同じファイルの 1.10 節は migemo を正しく書いていた——つまり**追加した本人が
//! 触った節だけが更新され、離れた 2 節が取り残された**。集合と順序として突き合わせておけば、
//! 次のずれは `cargo test` が落として教える。
//!
//! 同種の「リポジトリ内のファイルと実装の整合をテストで縛る」パターンとして、
//! `tests/architecture_dependency_doc_test.rs`（#1544）・`src/infrastructure/config_repository.rs`
//! の `config.toml.example` 照合・`src/domain/overlay_state.rs` の i18n カタログ照合がある。
//!
//! **表示名は en カタログの値と厳密一致で比べる**（文書が英語なので en のみ。#2857 で ja から切り替えた）。`i18n_key` の
//! 実在は `category.rs` の `category_keys_exist_in_both_catalogs` が ja/en 両方で見ており、
//! ここは「文書に書かれた名前が実際にツリーへ出る名前か」だけを見る。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use nextfiler::presentation::dialogs::settings_dialog::category::CATEGORIES;

const DOC_REL: &str = "docs/dev/specs/operations/configuration.md";
const CATALOG_REL: &str = "assets/i18n/en/nextfiler.ftl";
const CATEGORY_DIR_REL: &str = "src/presentation/dialogs/settings_dialog/category";
const CATEGORY_SRC_REL: &str = "src/presentation/dialogs/settings_dialog/category.rs";

/// パネルを持たないカテゴリ（`EmptyPanel`）のファイル列に書く記号。
const NO_PANEL: &str = "—";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_repo_file(rel: &str) -> String {
    let path = repo_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()))
}

// ---------------------------------------------------------------------------
// 実測側（CATEGORIES + en カタログ）
// ---------------------------------------------------------------------------

/// `CATEGORIES` の 1 件を、文書と突き合わせられる形に落としたもの。
struct Measured {
    /// ツリーに出る表示名（`i18n_key` を en カタログで解決したもの）。
    name: String,
    /// `CATEGORIES` の並び順 ＝ パネル index ＝ ツリーノードの `lParam`。
    idx: usize,
    /// 祖先の数（0 = ルート）。ツリー図ではこの数だけ段が下がる。
    depth: usize,
    /// 右ペインのパネルのファイル名。`None` は `make_panel: None`（`EmptyPanel`）。
    panel_file: Option<String>,
}

fn measure() -> Vec<Measured> {
    let catalog = en_catalog();
    let panels = panel_files_in_source();
    CATEGORIES
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            let name = catalog.get(c.i18n_key).cloned().unwrap_or_else(|| {
                panic!(
                    "i18n キー '{}'（id={}）が {CATALOG_REL} に無い",
                    c.i18n_key, c.id
                )
            });
            Measured {
                name,
                idx,
                depth: category_depth(c.id),
                panel_file: panels[idx].1.clone(),
            }
        })
        .collect()
}

/// `id` の祖先の数（0 = ルート）。親を辿るだけで、循環は `category.rs` の
/// `parent_ids_exist_and_precede_children` が別に禁じている（前方参照を許さないので循環は作れない）。
fn category_depth(id: &str) -> usize {
    let mut depth = 0;
    let mut current = id;
    while let Some(parent) = CATEGORIES
        .iter()
        .find(|c| c.id == current)
        .and_then(|c| c.parent)
    {
        depth += 1;
        current = parent;
        assert!(depth <= CATEGORIES.len(), "`{id}` の親子関係が循環している");
    }
    depth
}

/// `category.rs` の `CATEGORIES` 定義を読んで、カテゴリごとの (id, パネルファイル名) を得る。
///
/// **どのカテゴリがどのパネルを開くかは `CATEGORIES` の値からは取れない**——`make_panel` は
/// クロージャで、`bookmarks` → `panel_bookmark.rs` / `cloud-general` → `panel_cloud.rs` のように
/// `id` からも導けない。だからといって対応表をこのテストに手書きすると、それ自体が
/// 「文書と同じように古くなる 2 つ目の写し」になる（#1594 が直しているものと同じ形）。
/// ソースの `panel_xxx::create` をそのまま読む。
///
/// 読み取りが壊れたら黙って緩まないよう、呼び出し側で `CATEGORIES` と件数・`id` の並び・
/// パネルの有無を突き合わせる（[`source_panel_mapping_matches_categories`]）。
fn panel_files_in_source() -> Vec<(String, Option<String>)> {
    let text = read_repo_file(CATEGORY_SRC_REL);
    let start = text
        .find("pub const CATEGORIES")
        .unwrap_or_else(|| panic!("{CATEGORY_SRC_REL} に `pub const CATEGORIES` が無い"));
    let body = &text[start..];
    let end = body
        .find("\n];")
        .unwrap_or_else(|| panic!("{CATEGORY_SRC_REL} の `CATEGORIES` の終端 `];` が見つからない"));

    let mut out = Vec::new();
    for chunk in body[..end].split("CategorySpec {").skip(1) {
        // 項目に挟まる `//` コメントは読まない（`panel_xxx` に言及していても拾わないため）。
        let code: String = chunk
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let id = between(&code, "id: \"", "\"")
            .unwrap_or_else(|| panic!("{CATEGORY_SRC_REL} の項目から `id` を読めない:\n{code}"))
            .to_string();
        let file = code.contains("make_panel: Some(").then(|| {
            panel_module(&code).unwrap_or_else(|| {
                panic!(
                    "{CATEGORY_SRC_REL} の `{id}` から `panel_xxx::` を読めない。\
                     パネルの呼び出し方を変えたならこのテストの読み取りも追随させる"
                )
            })
        });
        out.push((id, file));
    }
    out
}

/// コード片に最初に現れる `panel_xxx::` を `panel_xxx.rs` として返す。
fn panel_module(code: &str) -> Option<String> {
    let at = code.find("panel_")?;
    let rest = &code[at..];
    let end = rest.find("::")?;
    let name = &rest[..end];
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
        .then(|| format!("{name}.rs"))
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = text.find(open)? + open.len();
    let len = text[start..].find(close)?;
    Some(&text[start..start + len])
}

/// en カタログの `key = value` を読む。値の後続行（複数行メッセージ）は使わないので見ない。
fn en_catalog() -> BTreeMap<String, String> {
    let text = read_repo_file(CATALOG_REL);
    let mut map = BTreeMap::new();
    for line in text.lines() {
        // 継続行・コメント・空行を落とす。キーは列 0 から始まる。
        if line.starts_with([' ', '\t', '#']) || line.trim().is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        map.insert(key.trim().to_string(), value.trim().to_string());
    }
    assert!(
        map.len() > 100,
        "{CATALOG_REL} から {} 件しか読めなかった。書式が変わっていないか確認する",
        map.len()
    );
    map
}

/// `category/` 配下に実在するパネルファイル。
fn panel_files_on_disk() -> BTreeSet<String> {
    let dir = repo_root().join(CATEGORY_DIR_REL);
    let entries =
        fs::read_dir(&dir).unwrap_or_else(|e| panic!("{} を列挙できない: {e}", dir.display()));
    let files: BTreeSet<String> = entries
        .map(|e| e.expect("ディレクトリエントリの取得に失敗").file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| n.starts_with("panel_") && n.ends_with(".rs"))
        .collect();
    assert!(
        !files.is_empty(),
        "{CATEGORY_DIR_REL} に panel_*.rs が 1 つも無い。走査に失敗している可能性がある"
    );
    files
}

// ---------------------------------------------------------------------------
// 文書側
// ---------------------------------------------------------------------------

/// ツリー図の 1 行。
struct TreeLine {
    name: String,
    idx: usize,
    /// 段の深さ（0 = ルート）。図では `│` の数 + 1 が子行の深さになる。
    depth: usize,
    /// 子行の罫線（`├` または `└`）。ルート行は `None`。
    connector: Option<char>,
}

/// 3.2 の表の 1 行。
struct TableRow {
    name: String,
    idx: usize,
    /// ファイル列に書かれた `panel_*.rs`。`None` はパネル無し（`—`）の行。
    file: Option<String>,
    /// ファイル列の生テキスト（エラーメッセージ用）。
    file_cell: String,
}

/// 見出し `heading` の直後から、次の `### ` 見出しの手前までを切り出す。
fn section<'a>(text: &'a str, heading: &str) -> &'a str {
    let start = text
        .find(heading)
        .unwrap_or_else(|| panic!("{DOC_REL} に見出し `{heading}` が無い"));
    let body = &text[start + heading.len()..];
    let end = body.find("\n### ").unwrap_or(body.len());
    &body[..end]
}

/// 3.1 の散文にある「The tree in the left pane consists of N categories」の N。
fn documented_category_count(section_31: &str) -> usize {
    const PREFIX: &str = "The tree in the left pane consists of ";
    const SUFFIX: &str = " categories";
    let missing = || -> ! {
        panic!(
            "{DOC_REL} の 3.1 に `{PREFIX}N{SUFFIX}` の形の記述が無い。\
             文言を変えたなら tests/settings_category_doc_test.rs も追随させる"
        )
    };
    let Some(at) = section_31.find(PREFIX) else {
        missing()
    };
    let rest = &section_31[at + PREFIX.len()..];
    let Some(end) = rest.find(SUFFIX) else {
        missing()
    };
    rest[..end]
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("`{PREFIX}{}{SUFFIX}` の数字が読めない", &rest[..end]))
}

/// 3.1 の ```text ブロックをツリー行として読む。
fn documented_tree(section_31: &str) -> Vec<TreeLine> {
    let fence = section_31
        .find("```text")
        .unwrap_or_else(|| panic!("{DOC_REL} の 3.1 に ```text のツリー図が無い"));
    let body = &section_31[fence + "```text".len()..];
    let end = body
        .find("```")
        .unwrap_or_else(|| panic!("{DOC_REL} の 3.1 のツリー図が閉じていない"));

    let mut lines = Vec::new();
    for raw in body[..end].lines() {
        if raw.trim().is_empty() {
            continue;
        }
        // 子行は `  ├── ` / `  └── ` で始まり、**さらに 1 段下がるごとに `│` が 1 本増える**
        // （`  │   ├── `）。ルート行はインデント無し。深さは罫線の数え上げだけで決まるので、
        // 空白の入れ方が多少ぶれても読み取れる。
        let trimmed = raw.trim_start();
        let bars = trimmed.chars().filter(|c| *c == '│').count();
        let head = trimmed.trim_start_matches(['│', ' ']);
        let (rest, depth, connector) = match head.chars().next() {
            Some(c @ ('├' | '└')) => (
                head.trim_start_matches(['├', '└', '─']).trim_start(),
                bars + 1,
                Some(c),
            ),
            _ => (raw.trim(), 0, None),
        };
        let (name, idx) = split_suffix(rest, " (idx=", ")").unwrap_or_else(|| {
            panic!("{DOC_REL} の 3.1 のツリー行 `{raw}` が `名前 (idx=N)` の形になっていない")
        });
        lines.push(TreeLine {
            name,
            idx,
            depth,
            connector,
        });
    }
    assert!(
        !lines.is_empty(),
        "{DOC_REL} の 3.1 のツリー図から 1 行も読み取れなかった"
    );
    lines
}

/// 3.2 の「カテゴリ | ファイル | …」表を読む。
///
/// 直前にある `SettingsPanel` のメソッド表は、1 列目が `名前 (N)` の形にならない
/// （`container()` のように `(` の前に空白が無く、括弧の中も数字ではない）ので自然に落ちる。
fn documented_table(section_32: &str) -> Vec<TableRow> {
    let mut rows = Vec::new();
    for line in section_32.lines() {
        let line = line.trim();
        if !line.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() < 2 {
            continue;
        }
        let Some((name, idx)) = split_suffix(cells[0], " (", ")") else {
            continue;
        };
        let file_cell = cells[1].to_string();
        let files = backticked_rs_files(&file_cell);
        assert!(
            files.len() <= 1,
            "{DOC_REL} の 3.2 の行 `{}` のファイル列に .rs が {} 個ある",
            cells[0],
            files.len()
        );
        rows.push(TableRow {
            name,
            idx,
            file: files.into_iter().next(),
            file_cell,
        });
    }
    assert!(
        !rows.is_empty(),
        "{DOC_REL} の 3.2 のパネル表から 1 行も読み取れなかった。書式が変わっていないか確認する"
    );
    rows
}

/// `名前 (N)` 形の文字列を (名前, N) に割る。数字として読めなければ `None`。
fn split_suffix(text: &str, open: &str, close: &str) -> Option<(String, usize)> {
    let text = text.trim();
    let body = text.strip_suffix(close)?;
    let at = body.rfind(open)?;
    let idx = body[at + open.len()..].trim().parse().ok()?;
    Some((body[..at].trim().to_string(), idx))
}

/// バッククォートで囲まれた `*.rs` をすべて取り出す。
fn backticked_rs_files(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('`') else { break };
        let span = after[..close].trim();
        if span.ends_with(".rs") {
            out.push(span.to_string());
        }
        rest = &after[close + 1..];
    }
    out
}

// ---------------------------------------------------------------------------
// 照合
// ---------------------------------------------------------------------------

/// 行を 1 行ずつ突き合わせ、食い違った位置だけを「文書 / 実装」で並べて panic する。
fn compare_rows(documented: &[String], measured: &[String], what: &str) {
    let mut msg = String::new();
    for i in 0..documented.len().max(measured.len()) {
        let doc = documented
            .get(i)
            .map(String::as_str)
            .unwrap_or("（行なし）");
        let src = measured.get(i).map(String::as_str).unwrap_or("（行なし）");
        if doc != src {
            msg.push_str(&format!("  [{i}]\n    文書: {doc}\n    実装: {src}\n"));
        }
    }
    assert!(
        msg.is_empty(),
        "{DOC_REL} の {what}が `CATEGORIES` とずれている。\
         カテゴリを足す・並べ替えるときは文書側も同じ順序・同じ idx へ直す:\n{msg}"
    );
}

/// 3.1 の散文のカテゴリ数が `CATEGORIES` の件数と一致すること。
#[test]
fn category_count_in_prose_matches_source() {
    let doc = read_repo_file(DOC_REL);
    let written = documented_category_count(section(&doc, "### 3.1 Overall structure"));
    assert_eq!(
        written,
        CATEGORIES.len(),
        "{DOC_REL} の 3.1 が「{written} カテゴリ」と書いているが、`CATEGORIES` は {} 件",
        CATEGORIES.len()
    );
}

/// 3.1 のツリー図が `CATEGORIES` の並び順・表示名・idx・親子と一致すること。
#[test]
fn tree_diagram_matches_categories() {
    let doc = read_repo_file(DOC_REL);
    let tree = documented_tree(section(&doc, "### 3.1 Overall structure"));
    let measured = measure();

    // ツリー図は「行の並びと段の深さ」だけで親子を表すので、その表現が成り立つ前提を先に
    // 確かめる。崩れると、図と `CATEGORIES` の行が 1 対 1 で対応していても**図が示す親が
    // 実装の親と違う**——比較が通ったまま図だけ嘘になるので、比較の前に落とす。
    //
    // 前提: 子は親の直後に連続して並ぶ（図では直前の「1 段浅い行」の下にぶら下がって見える）。
    // 深さは何段でもよい（#1484 で 3 段目が要った）ので、段ごとに直近の行を控えて突き合わせる。
    let mut last_at_depth: Vec<&str> = Vec::new();
    for (i, c) in CATEGORIES.iter().enumerate() {
        let depth = category_depth(c.id);
        if let Some(parent) = c.parent {
            assert_eq!(
                Some(parent),
                last_at_depth.get(depth - 1).copied(),
                "`{}`（idx={i}）の親は `{parent}` だが、図の上では直前の `{}` の子に見える。\
                 子は親の直後に連続して並べる（`CATEGORIES` の並び順がそのままツリーの表示順）",
                c.id,
                last_at_depth.get(depth - 1).copied().unwrap_or("（無し）")
            );
        }
        last_at_depth.truncate(depth);
        last_at_depth.push(c.id);
    }

    let fmt = |name: &str, idx: usize, depth: usize| {
        format!("{}{name} (idx={idx})", "  └ ".repeat(depth))
    };
    compare_rows(
        &tree
            .iter()
            .map(|l| fmt(&l.name, l.idx, l.depth))
            .collect::<Vec<_>>(),
        &measured
            .iter()
            .map(|m| fmt(&m.name, m.idx, m.depth))
            .collect::<Vec<_>>(),
        "3.1 のツリー図",
    );

    // 罫線は文書内で閉じた話（実装には現れない）。最後の子だけ `└`、それ以外は `├`。
    for (i, line) in tree.iter().enumerate() {
        let Some(connector) = line.connector else {
            continue;
        };
        // 同じ段の兄弟が後ろに続いていなければ最後の子。**孫を挟んでも「続いている」**ので、
        // 自分より深い行は読み飛ばし、最初に現れた「同じ段以下」の行で決める。
        let is_last_child = tree[i + 1..]
            .iter()
            .find(|next| next.depth <= line.depth)
            .is_none_or(|next| next.depth < line.depth);
        let expected = if is_last_child { '└' } else { '├' };
        assert_eq!(
            connector, expected,
            "{DOC_REL} の 3.1 のツリー図で `{}` の罫線が `{connector}` になっている。\
             親の最後の子だけ `└`、それ以外は `├` にする",
            line.name
        );
    }
}

/// `category.rs` から読んだ (id, パネルファイル) が `CATEGORIES` の実体と対応していること。
///
/// 文書との照合はこの読み取りに乗っているので、パーサが黙って空振りすると
/// **比較そのものが緩む**（例: `panel_xxx::create` の呼び方を変えると全カテゴリが
/// 「パネルなし」に見え、文書側と一致しなくなるどころか一致してしまう組み合わせもある）。
/// 件数・`id` の並び・パネルの有無・ファイルの実在をここで押さえる。
#[test]
fn source_panel_mapping_matches_categories() {
    let parsed = panel_files_in_source();
    let on_disk = panel_files_on_disk();

    assert_eq!(
        parsed.len(),
        CATEGORIES.len(),
        "{CATEGORY_SRC_REL} から読めた項目が {} 件で、`CATEGORIES` の {} 件と合わない。\
         `CategorySpec {{` の書式が変わっていないか確認する",
        parsed.len(),
        CATEGORIES.len()
    );
    for (i, (c, (id, file))) in CATEGORIES.iter().zip(parsed.iter()).enumerate() {
        assert_eq!(
            c.id, id,
            "{CATEGORY_SRC_REL} の読み取り {i} 件目の id が `CATEGORIES` と合わない"
        );
        assert_eq!(
            c.make_panel.is_some(),
            file.is_some(),
            "`{id}` のパネルの有無が `CATEGORIES` の値と読み取り結果で食い違う"
        );
        if let Some(file) = file {
            assert!(
                on_disk.contains(file),
                "`{id}` が呼ぶ `{file}` が {CATEGORY_DIR_REL} に無い"
            );
        }
    }
}

/// 3.2 の表が `CATEGORIES` の並び順・表示名・番号・パネルファイル名と一致すること。
///
/// ファイル名は**行ごとに**突き合わせる。有無だけを見て名前は集合で照合する形にすると、
/// 文書の 2 行でファイル名を入れ替えても「どちらも実在し集合も一致」で通ってしまい、
/// 行と実装が食い違ったまま緑になる（PR#1597 のレビュー指摘）。
#[test]
fn panel_table_matches_categories() {
    let doc = read_repo_file(DOC_REL);
    let rows = documented_table(section(&doc, "### 3.2 Responsibilities of each panel"));
    let measured = measure();
    let on_disk = panel_files_on_disk();

    let cell = |file: Option<&String>| file.map(String::as_str).unwrap_or(NO_PANEL).to_string();
    let fmt_doc = |r: &TableRow| format!("{} ({}) — {}", r.name, r.idx, cell(r.file.as_ref()));
    let fmt_src =
        |m: &Measured| format!("{} ({}) — {}", m.name, m.idx, cell(m.panel_file.as_ref()));
    compare_rows(
        &rows.iter().map(fmt_doc).collect::<Vec<_>>(),
        &measured.iter().map(fmt_src).collect::<Vec<_>>(),
        "3.2 のパネル表",
    );

    for row in &rows {
        match &row.file {
            Some(file) => assert!(
                on_disk.contains(file),
                "{DOC_REL} の 3.2 が `{}` に `{file}` を挙げているが {CATEGORY_DIR_REL}/{file} \
                 は存在しない",
                row.name
            ),
            // グルーピング用カテゴリの行。`EmptyPanel` の注記と揃える。
            None => assert!(
                row.file_cell.starts_with(NO_PANEL),
                "{DOC_REL} の 3.2 の `{}` はパネルを持たない行なので、ファイル列は \
                 `{NO_PANEL} （`EmptyPanel`）` の形にする（現在: `{}`）",
                row.name,
                row.file_cell
            ),
        }
    }
}

/// `category/` 配下の `panel_*.rs` が漏れなく・重複なく 3.2 の表に出ていること。
///
/// #1594 のずれ（`panel_migemo.rs` は在るのに表に無い）はこの形で入る。行の並びだけを見る
/// 上のテストは、パネル付きカテゴリの**件数が合っていれば**別のファイル名が書かれていても
/// 気付けないので、ファイル名の集合はここで独立に押さえる。
#[test]
fn documented_panel_files_cover_category_directory() {
    let doc = read_repo_file(DOC_REL);
    let rows = documented_table(section(&doc, "### 3.2 Responsibilities of each panel"));

    let mut documented = BTreeSet::new();
    for file in rows.iter().filter_map(|r| r.file.clone()) {
        assert!(
            documented.insert(file.clone()),
            "{DOC_REL} の 3.2 に `{file}` の行が 2 つある"
        );
    }

    let on_disk = panel_files_on_disk();
    let missing: Vec<_> = on_disk.difference(&documented).cloned().collect();
    let extra: Vec<_> = documented.difference(&on_disk).cloned().collect();
    let mut msg = String::new();
    for f in &missing {
        msg.push_str(&format!("  + `{f}`（実在するが表に無い）\n"));
    }
    for f in &extra {
        msg.push_str(&format!("  - `{f}`（表にあるが実在しない）\n"));
    }
    assert!(
        msg.is_empty(),
        "{DOC_REL} の 3.2 の表と {CATEGORY_DIR_REL} の panel_*.rs が食い違っている:\n{msg}"
    );
}

/// **設定パネルのコントロール id は、パネルをまたいで一意**（#1885）。
///
/// 全パネルのコントロールは設定ダイアログ 1 つの子孫として同時に存在する。id を宣言する側は
/// 「パネルごとに帯を分ける」規約に従っているつもりでも、**帯の幅は 100 番ではなく実際には
/// 10 番刻みで隣り合っている**ことがある（Google Drive が 800、Box が 810）。自分の帯の続きへ
/// 素直に足すと、隣のパネルの id に重なる。
///
/// 重なっても各パネルは自分のコンテナへ `GetDlgItem` するので普段は表に出ない——気付いたのは
/// #1885 の実機検証で `EnumChildWindows` を回したときで、**同じ id の `STATIC` と `COMBOBOX` が
/// 1 つのダイアログに並んでいた**。id で子孫を引く道具（自動化・アクセシビリティ・将来の
/// ダイアログ全体の走査）から見ると、どちらが当たるかは列挙順しだいになる。
///
/// 宣言そのものを数えるので、**次に足す帯にもそのまま効く**。
#[test]
fn panel_control_ids_are_unique_across_panels() {
    let mut owners: BTreeMap<i32, Vec<String>> = BTreeMap::new();
    let dir = repo_root().join(CATEGORY_DIR_REL);
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{} を読めない: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "{CATEGORY_DIR_REL} に .rs が無い");

    for path in &files {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        for (konst, value) in declared_control_ids(&fs::read_to_string(path).unwrap_or_default()) {
            owners
                .entry(value)
                .or_default()
                .push(format!("{name}::{konst}"));
        }
    }

    let mut msg = String::new();
    for (value, decls) in owners.iter().filter(|(_, d)| d.len() > 1) {
        msg.push_str(&format!("  id={value}: {}\n", decls.join(" / ")));
    }
    assert!(
        msg.is_empty(),
        "設定パネルのコントロール id が重複している（同じダイアログの子孫として同居する）:\n{msg}\
         \n空いている帯へ移すこと。"
    );
}

/// `pub const ID_...: i32 = 123;` の宣言を `(定数名, 値)` で拾う。
///
/// **型注釈まで含めて一致させる。** `i32` に絞ることで、レイアウト定数
/// （`pub const XXX: (i32, i32, i32, i32) = ...`）やスタイルの `u32` を id と数えない。
fn declared_control_ids(code: &str) -> Vec<(String, i32)> {
    const DECL: &str = ": i32 = ";
    let mut out = Vec::new();
    for line in code.lines() {
        let Some(rest) = line.trim().strip_prefix("pub const ID_") else {
            continue;
        };
        let Some((name, tail)) = rest.split_once(DECL) else {
            continue;
        };
        let Ok(value) = tail.trim().trim_end_matches(';').trim().parse::<i32>() else {
            continue;
        };
        out.push((format!("ID_{name}"), value));
    }
    out
}
