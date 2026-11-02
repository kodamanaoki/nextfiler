//! Verifies that the category count and tree diagram of "3.1 Overall structure" and the table of
//! "3.2 Responsibilities of each panel" in `docs/dev/specs/operations/configuration.md` match
//! `CATEGORIES` of `settings_dialog/category.rs`, which is the single source of definition of the
//! settings dialog (#1594).
//!
//! These 2 sections **silently drift** every time a category is added or reordered. The drift found
//! at #1594 was "the row for migemo (#864) is missing, and every idx after it is off by one", while
//! section 1.10 of the same file described migemo correctly — that is, **only the section the
//! person who added it touched was updated, and the 2 distant sections were left behind**. If they
//! are matched as a set and an order, `cargo test` will fail and tell us about the next drift.
//!
//! Similar patterns of "binding the consistency between a file in the repository and the
//! implementation with a test" are `tests/architecture_dependency_doc_test.rs` (#1544), the
//! `config.toml.example` check of `src/infrastructure/config_repository.rs`, and the i18n catalog
//! check of `src/domain/overlay_state.rs`.
//!
//! **Display names are compared by strict equality with the values of the en catalog** (only en,
//! since the document is in English; switched from ja at #2857). That the `i18n_key` exists is
//! checked in both ja and en by `category_keys_exist_in_both_catalogs` of `category.rs`, and here
//! we look only at "whether the name written in the document is the name that actually appears in
//! the tree".

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use nextfiler::presentation::dialogs::settings_dialog::category::CATEGORIES;

const DOC_REL: &str = "docs/dev/specs/operations/configuration.md";
const CATALOG_REL: &str = "assets/i18n/en/nextfiler.ftl";
const CATEGORY_DIR_REL: &str = "src/presentation/dialogs/settings_dialog/category";
const CATEGORY_SRC_REL: &str = "src/presentation/dialogs/settings_dialog/category.rs";

/// The symbol written in the File column of a category that has no panel (`EmptyPanel`).
const NO_PANEL: &str = "—";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_repo_file(rel: &str) -> String {
    let path = repo_root().join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------
// The measured side (CATEGORIES + the en catalog)
// ---------------------------------------------------------------------------

/// One entry of `CATEGORIES`, reduced to a form that can be matched against the document.
struct Measured {
    /// The display name that appears in the tree (the `i18n_key` resolved in the en catalog).
    name: String,
    /// The order of `CATEGORIES` = the panel index = the `lParam` of the tree node.
    idx: usize,
    /// The number of ancestors (0 = root). In the tree diagram it steps down by this many levels.
    depth: usize,
    /// The file name of the right pane's panel. `None` is `make_panel: None` (`EmptyPanel`).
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
                    "the i18n key '{}' (id={}) is not in {CATALOG_REL}",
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

/// The number of ancestors of `id` (0 = root). It only follows the parents; cycles are forbidden
/// separately by `parent_ids_exist_and_precede_children` of `category.rs` (forward references are
/// not allowed, so a cycle cannot be made).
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
        assert!(
            depth <= CATEGORIES.len(),
            "the parent-child relations of `{id}` form a cycle"
        );
    }
    depth
}

/// Reads the `CATEGORIES` definition in `category.rs` and gets the (id, panel file name) of each
/// category.
///
/// **Which category opens which panel cannot be taken from the values of `CATEGORIES`** —
/// `make_panel` is a closure, and it cannot be derived from the `id` either, as in
/// `bookmarks` → `panel_bookmark.rs` / `cloud-general` → `panel_cloud.rs`. Yet writing the mapping
/// table by hand into this test would itself make "a second copy that goes stale just like the
/// document" (the same shape as what #1594 is fixing). So the `panel_xxx::create` in the source is
/// read as it is.
///
/// So that a broken reading does not silently loosen, the caller matches it against `CATEGORIES`
/// in count, `id` order, and presence of a panel ([`source_panel_mapping_matches_categories`]).
fn panel_files_in_source() -> Vec<(String, Option<String>)> {
    let text = read_repo_file(CATEGORY_SRC_REL);
    let start = text
        .find("pub const CATEGORIES")
        .unwrap_or_else(|| panic!("{CATEGORY_SRC_REL} has no `pub const CATEGORIES`"));
    let body = &text[start..];
    let end = body
        .find("\n];")
        .unwrap_or_else(|| panic!("the end `];` of `CATEGORIES` in {CATEGORY_SRC_REL} is missing"));

    let mut out = Vec::new();
    for chunk in body[..end].split("CategorySpec {").skip(1) {
        // `//` comments between entries are not read (so that a mention of `panel_xxx` is not
        // picked up).
        let code: String = chunk
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let id = between(&code, "id: \"", "\"")
            .unwrap_or_else(|| panic!("unreadable `id` in an entry of {CATEGORY_SRC_REL}:\n{code}"))
            .to_string();
        let file = code.contains("make_panel: Some(").then(|| {
            panel_module(&code).unwrap_or_else(|| {
                panic!(
                    "cannot read `panel_xxx::` from `{id}` in {CATEGORY_SRC_REL}. \
                     If the way the panel is called changed, make this test's reading follow"
                )
            })
        });
        out.push((id, file));
    }
    out
}

/// Returns the first `panel_xxx::` that appears in the code fragment as `panel_xxx.rs`.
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

/// Reads the `key = value` of the en catalog. The continuation lines of a value (multi-line
/// messages) are not used, so they are not looked at.
fn en_catalog() -> BTreeMap<String, String> {
    let text = read_repo_file(CATALOG_REL);
    let mut map = BTreeMap::new();
    for line in text.lines() {
        // Drop continuation lines, comments and blank lines. A key starts at column 0.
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
        "only {} could be read from {CATALOG_REL}. Check that the format has not changed",
        map.len()
    );
    map
}

/// The panel files that actually exist under `category/`.
fn panel_files_on_disk() -> BTreeSet<String> {
    let dir = repo_root().join(CATEGORY_DIR_REL);
    let entries =
        fs::read_dir(&dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
    let files: BTreeSet<String> = entries
        .map(|e| e.expect("failed to get a directory entry").file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| n.starts_with("panel_") && n.ends_with(".rs"))
        .collect();
    assert!(
        !files.is_empty(),
        "{CATEGORY_DIR_REL} has not a single panel_*.rs; the scan may have failed"
    );
    files
}

// ---------------------------------------------------------------------------
// The document side
// ---------------------------------------------------------------------------

/// One line of the tree diagram.
struct TreeLine {
    name: String,
    idx: usize,
    /// The depth of the level (0 = root). In the diagram, the number of `│` + 1 is the depth of a
    /// child line.
    depth: usize,
    /// The rule character of a child line (`├` or `└`). `None` for the root line.
    connector: Option<char>,
}

/// One row of the table of 3.2.
struct TableRow {
    name: String,
    idx: usize,
    /// The `panel_*.rs` written in the File column. `None` is a row with no panel (`—`).
    file: Option<String>,
    /// The raw text of the File column (for error messages).
    file_cell: String,
}

/// Cuts out from right after the heading `heading` up to just before the next `### ` heading.
fn section<'a>(text: &'a str, heading: &str) -> &'a str {
    let start = text
        .find(heading)
        .unwrap_or_else(|| panic!("{DOC_REL} has no heading `{heading}`"));
    let body = &text[start + heading.len()..];
    let end = body.find("\n### ").unwrap_or(body.len());
    &body[..end]
}

/// The N of "The tree in the left pane consists of N categories" in the prose of 3.1.
fn documented_category_count(section_31: &str) -> usize {
    const PREFIX: &str = "The tree in the left pane consists of ";
    const SUFFIX: &str = " categories";
    let missing = || -> ! {
        panic!(
            "{DOC_REL} 3.1 has no statement of the form `{PREFIX}N{SUFFIX}`. \
             If the wording was changed, make tests/settings_category_doc_test.rs follow"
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
        .unwrap_or_else(|_| panic!("`{PREFIX}{}{SUFFIX}`: unreadable number", &rest[..end]))
}

/// Reads the ```text block of 3.1 as tree lines.
fn documented_tree(section_31: &str) -> Vec<TreeLine> {
    let fence = section_31
        .find("```text")
        .unwrap_or_else(|| panic!("{DOC_REL} 3.1 has no ```text tree diagram"));
    let body = &section_31[fence + "```text".len()..];
    let end = body
        .find("```")
        .unwrap_or_else(|| panic!("the tree diagram of {DOC_REL} 3.1 is not closed"));

    let mut lines = Vec::new();
    for raw in body[..end].lines() {
        if raw.trim().is_empty() {
            continue;
        }
        // A child line starts with `  ├── ` / `  └── `, and **each further level down adds one
        // `│`** (`  │   ├── `). The root line has no indentation. The depth is decided only by
        // counting the rule characters, so it can be read even if the way whitespace is put in
        // varies a little.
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
            panic!("the tree line `{raw}` of {DOC_REL} 3.1 is not of the form `name (idx=N)`")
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
        "could not read a single line from the tree diagram of {DOC_REL} 3.1"
    );
    lines
}

/// Reads the "Category | File | …" table of 3.2.
///
/// The method table of `SettingsPanel` just before it does not have the form `name (N)` in the
/// first column (like `container()`, there is no space before the `(` and the contents of the
/// parentheses are not a number either), so it naturally drops out.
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
            "the File column of the row `{}` of {DOC_REL} 3.2 has {} .rs files",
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
        "could not read a single row from the panel table of {DOC_REL} 3.2. Check that the format has not changed"
    );
    rows
}

/// Splits a string of the form `name (N)` into (name, N). `None` if N cannot be read as a number.
fn split_suffix(text: &str, open: &str, close: &str) -> Option<(String, usize)> {
    let text = text.trim();
    let body = text.strip_suffix(close)?;
    let at = body.rfind(open)?;
    let idx = body[at + open.len()..].trim().parse().ok()?;
    Some((body[..at].trim().to_string(), idx))
}

/// Extracts every `*.rs` enclosed in backticks.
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
// Matching
// ---------------------------------------------------------------------------

/// Matches the rows one by one, and panics listing only the mismatched positions as "document /
/// implementation".
fn compare_rows(documented: &[String], measured: &[String], what: &str) {
    let mut msg = String::new();
    for i in 0..documented.len().max(measured.len()) {
        let doc = documented.get(i).map(String::as_str).unwrap_or("(no row)");
        let src = measured.get(i).map(String::as_str).unwrap_or("(no row)");
        if doc != src {
            msg.push_str(&format!(
                "  [{i}]\n    document: {doc}\n    source:   {src}\n"
            ));
        }
    }
    assert!(
        msg.is_empty(),
        "In {DOC_REL}, {what} has drifted from `CATEGORIES`. \
         When adding or reordering categories, fix the document side to the same order and the same idx:\n{msg}"
    );
}

/// The category count in the prose of 3.1 matches the number of entries in `CATEGORIES`.
#[test]
fn category_count_in_prose_matches_source() {
    let doc = read_repo_file(DOC_REL);
    let written = documented_category_count(section(&doc, "### 3.1 Overall structure"));
    assert_eq!(
        written,
        CATEGORIES.len(),
        "{DOC_REL} 3.1 says \"{written} categories\", but `CATEGORIES` has {} entries",
        CATEGORIES.len()
    );
}

/// The tree diagram of 3.1 matches the order, display names, idx and parent-child relations of
/// `CATEGORIES`.
#[test]
fn tree_diagram_matches_categories() {
    let doc = read_repo_file(DOC_REL);
    let tree = documented_tree(section(&doc, "### 3.1 Overall structure"));
    let measured = measure();

    // The tree diagram expresses parent-child only by "the order of lines and the depth of levels",
    // so first confirm the premise on which that expression holds. If it breaks, even when the
    // lines of the diagram and `CATEGORIES` correspond one to one, **the parent the diagram shows
    // differs from the implementation's parent** — the comparison would pass while only the
    // diagram becomes a lie, so fail before the comparison.
    //
    // Premise: children line up consecutively right after their parent (in the diagram they look
    // like they hang under the nearest line "one level shallower" above). Any number of levels is
    // fine (a 3rd level was needed at #1484), so note the nearest line of each level and match
    // against it.
    let mut last_at_depth: Vec<&str> = Vec::new();
    for (i, c) in CATEGORIES.iter().enumerate() {
        let depth = category_depth(c.id);
        if let Some(parent) = c.parent {
            assert_eq!(
                Some(parent),
                last_at_depth.get(depth - 1).copied(),
                "the parent of `{}` (idx={i}) is `{parent}`, but in the diagram it looks like a child of the preceding `{}`. \
                 Line children up consecutively right after their parent (the order of `CATEGORIES` is the display order of the tree as it is)",
                c.id,
                last_at_depth.get(depth - 1).copied().unwrap_or("(none)")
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
        "the tree diagram of 3.1",
    );

    // The rule characters are a matter closed within the document (they do not appear in the
    // implementation). Only the last child gets `└`, the others get `├`.
    for (i, line) in tree.iter().enumerate() {
        let Some(connector) = line.connector else {
            continue;
        };
        // If no sibling of the same level follows, it is the last child. **It still counts as
        // "following" even with grandchildren in between**, so lines deeper than itself are
        // skipped, and it is decided by the first line of "the same level or shallower" that
        // appears.
        let is_last_child = tree[i + 1..]
            .iter()
            .find(|next| next.depth <= line.depth)
            .is_none_or(|next| next.depth < line.depth);
        let expected = if is_last_child { '└' } else { '├' };
        assert_eq!(
            connector, expected,
            "in the tree diagram of {DOC_REL} 3.1 the rule character of `{}` is `{connector}`. \
             Only the last child of a parent gets `└`, the others get `├`",
            line.name
        );
    }
}

/// The (id, panel file) read from `category.rs` corresponds to the substance of `CATEGORIES`.
///
/// The check against the document rides on this reading, so if the parser silently idles,
/// **the comparison itself loosens** (e.g. if the way `panel_xxx::create` is called changes, every
/// category looks like "no panel", and there are combinations where that, far from mismatching the
/// document side, happens to match it). The count, the `id` order, the presence of a panel, and
/// the existence of the file are pinned here.
#[test]
fn source_panel_mapping_matches_categories() {
    let parsed = panel_files_in_source();
    let on_disk = panel_files_on_disk();

    assert_eq!(
        parsed.len(),
        CATEGORIES.len(),
        "{} entries could be read from {CATEGORY_SRC_REL}, which does not match the {} of `CATEGORIES`. \
         Check that the format of `CategorySpec {{` has not changed",
        parsed.len(),
        CATEGORIES.len()
    );
    for (i, (c, (id, file))) in CATEGORIES.iter().zip(parsed.iter()).enumerate() {
        assert_eq!(
            c.id, id,
            "the id of the {i}th entry read from {CATEGORY_SRC_REL} does not match `CATEGORIES`"
        );
        assert_eq!(
            c.make_panel.is_some(),
            file.is_some(),
            "the presence of a panel for `{id}` differs between the value of `CATEGORIES` and the reading result"
        );
        if let Some(file) = file {
            assert!(
                on_disk.contains(file),
                "the `{file}` that `{id}` calls is not in {CATEGORY_DIR_REL}"
            );
        }
    }
}

/// The table of 3.2 matches the order, display names, numbers and panel file names of
/// `CATEGORIES`.
///
/// File names are matched **row by row**. If only the presence were looked at and the names were
/// checked as a set, swapping the file names of 2 rows of the document would pass as "both exist
/// and the sets match", and it would stay green with rows and implementation mismatched (the
/// review finding of PR#1597).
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
        "the panel table of 3.2",
    );

    for row in &rows {
        match &row.file {
            Some(file) => assert!(
                on_disk.contains(file),
                "{DOC_REL} 3.2 lists `{file}` for `{}`, but {CATEGORY_DIR_REL}/{file} \
                 does not exist",
                row.name
            ),
            // The row of a grouping category. Aligned with the `EmptyPanel` note.
            None => assert!(
                row.file_cell.starts_with(NO_PANEL),
                "`{}` in {DOC_REL} 3.2 is a row with no panel, so the File column should be of the \
                 form `{NO_PANEL} (`EmptyPanel`)` (currently: `{}`)",
                row.name,
                row.file_cell
            ),
        }
    }
}

/// The `panel_*.rs` files under `category/` all appear in the table of 3.2, without omission or
/// duplication.
///
/// The drift of #1594 (`panel_migemo.rs` exists but is not in the table) gets in in this shape.
/// The test above, which looks only at the order of rows, would not notice a different file name
/// being written **as long as the count** of categories with panels matches, so the set of file
/// names is pinned here independently.
#[test]
fn documented_panel_files_cover_category_directory() {
    let doc = read_repo_file(DOC_REL);
    let rows = documented_table(section(&doc, "### 3.2 Responsibilities of each panel"));

    let mut documented = BTreeSet::new();
    for file in rows.iter().filter_map(|r| r.file.clone()) {
        assert!(
            documented.insert(file.clone()),
            "{DOC_REL} 3.2 has 2 rows for `{file}`"
        );
    }

    let on_disk = panel_files_on_disk();
    let missing: Vec<_> = on_disk.difference(&documented).cloned().collect();
    let extra: Vec<_> = documented.difference(&on_disk).cloned().collect();
    let mut msg = String::new();
    for f in &missing {
        msg.push_str(&format!("  + `{f}` (exists but is not in the table)\n"));
    }
    for f in &extra {
        msg.push_str(&format!("  - `{f}` (is in the table but does not exist)\n"));
    }
    assert!(
        msg.is_empty(),
        "the table of {DOC_REL} 3.2 and the panel_*.rs of {CATEGORY_DIR_REL} disagree:\n{msg}"
    );
}

/// **Control ids of settings panels are unique across panels** (#1885).
///
/// The controls of all panels exist at the same time as descendants of the one settings dialog.
/// Even if the side declaring ids believes it follows the convention of "separate a band per
/// panel", **the width of a band is not 100 but may in fact be adjacent in steps of 10** (Google
/// Drive is 800, Box is 810). Simply adding to the continuation of one's own band overlaps the id
/// of the neighboring panel.
///
/// Even when they overlap, each panel does `GetDlgItem` against its own container, so it normally
/// does not show — it was noticed at #1885 when `EnumChildWindows` was run during verification on
/// a real machine, and **a `STATIC` and a `COMBOBOX` with the same id were lined up in one
/// dialog**. From a tool that looks up descendants by id (automation, accessibility, a future scan
/// of the whole dialog), which one is hit depends on the enumeration order.
///
/// It counts the declarations themselves, so **it works as is on the next band that is added**.
#[test]
fn panel_control_ids_are_unique_across_panels() {
    let mut owners: BTreeMap<i32, Vec<String>> = BTreeMap::new();
    let dir = repo_root().join(CATEGORY_DIR_REL);
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()))
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "{CATEGORY_DIR_REL} has no .rs");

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
        "settings panel control ids are duplicated (they coexist as descendants of the same dialog):\n{msg}\
         \nMove them to a free band."
    );
}

/// Picks up declarations of `pub const ID_...: i32 = 123;` as `(constant name, value)`.
///
/// **It matches including the type annotation.** By narrowing to `i32`, layout constants
/// (`pub const XXX: (i32, i32, i32, i32) = ...`) and the `u32` of styles are not counted as ids.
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
