//! Guarantees that `docs/user/` stays user-facing, and that the Markdown links of the whole
//! repository resolve (#1512).
//! The check of the notation of display terms (#1607) was removed at #2858 (see the doc of
//! `JA_TERMS`).
//!
//! All of these are properties of the kind that "a person writes and a person makes stale", so
//! they are pinned by machine.
//!
//! **The policy is not to write exclusions.** Tests of this kind easily turn into a heap of
//! exclusion rules, and an exclusion is an operation that *throws away*, so getting it wrong falls
//! to the side of missed detection (= the dangerous side where it silently passes; the lesson of
//! #1544). So "the number of lines scanned == the total number of lines of the files" and "the
//! number classified == the total number of links found" are checked with equations, so that the
//! test fails even if someone later adds a `continue`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Directories kept out of the scan. Only build artifacts and nested work areas that are not part
/// of the repository.
const SKIPPED_DIRS: &[&str] = &["target", ".git", ".claude", "node_modules"];

/// Collects every `.md` in the repository.
fn markdown_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect(&repo_root(), &mut out);
    out.sort();
    assert!(
        !out.is_empty(),
        "not a single Markdown file was found; the starting point of the scan or the skip rule is broken"
    );
    out
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("unreadable {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("cannot read a directory entry").path();
        if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if SKIPPED_DIRS.contains(&name) {
                continue;
            }
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "md") {
            out.push(path);
        }
    }
}

fn rel(path: &Path) -> String {
    path.strip_prefix(repo_root())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

// ---------------------------------------------------------------------------
// 1. Do not bring developer vocabulary into `docs/user/`
// ---------------------------------------------------------------------------

/// Strings judged to be developer-facing if contained as they are.
const FORBIDDEN_SUBSTRINGS: &[(&str, &str)] = &[
    ("src/", "implementation directory"),
    (".rs", "implementation file name"),
    ("docs/dev/", "path of the developer documentation"),
];

/// Words that fail the test if contained as a word (layer names).
const FORBIDDEN_WORDS: &[&str] = &["domain", "application", "infrastructure", "presentation"];

/// Names of internal types, traits and constants. There is no reason for them to appear in
/// user-facing prose.
///
/// Add to this when you want to keep a new type out of the prose. It is not exhaustive; it lines
/// up those that actually appear frequently in the specifications and easily slip into the
/// user-facing documents.
const FORBIDDEN_TYPES: &[&str] = &[
    "AppConfig",
    "AppError",
    "AppMessage",
    "ArchiveProvider",
    "AuthService",
    "BINDINGS",
    "ConfigStore",
    "FileSystem",
    "JobManager",
    "MockFileSystem",
    "OverlayProvider",
    "RegisteredFolder",
    "SettingsPanel",
    "ViewProperties",
    "VirtualPath",
    "WritableFileSystem",
];

/// Whether something is an Issue reference like `#1512`.
///
/// So as not to confuse it with a color (`#B3261E`) or an anchor to a heading (`#設定`), the
/// alphanumerics following the `#` are cut out as one token, and only "all digits, 2 or more
/// digits" is picked up.
///
/// **A number of exactly 6 digits is excluded as a color.** A color containing letters
/// (`#B3261E`) already drops out under the condition "all digits", but a **color whose digits are
/// all numeric**, like `#353535` (the default of the alternating row color of #1430), slips
/// through that and is falsely detected as an Issue reference. The split is made by the digit
/// count of exactly 6 only because this sequence number (currently 4 digits) will not reach 6
/// digits — revisit this premise if it does.
fn issue_refs(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    let bytes: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != '#' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
            end += 1;
        }
        let token: String = bytes[start..end].iter().collect();
        let looks_like_a_color = token.len() == 6;
        if token.len() >= 2 && !looks_like_a_color && token.chars().all(|c| c.is_ascii_digit()) {
            found.push(format!("#{token}"));
        }
        i = end.max(start);
    }
    found
}

/// `issue_refs` does not confuse an Issue reference with a color.
///
/// Unless the detector itself is measured, we cannot notice when an exclusion is widened too far
/// (= **the dangerous side where it silently passes**). The scan equation
/// (`scanned_lines == total_lines`) only looks at "whether lines were skipped", and cannot catch
/// the judgment of a line's contents getting loose.
#[test]
fn issue_refs_tell_issue_numbers_from_colors() {
    let refs = |line: &str| issue_refs(line);

    assert_eq!(refs("詳細は #1430 を参照"), vec!["#1430"]);
    assert_eq!(refs("#43 と #1512 の 2 件"), vec!["#43", "#1512"]);

    // Colors are not picked up. Those with letters drop out under the condition "all digits", and
    // those whose digits are all numeric drop out by digit count.
    assert!(refs(r##"executable = "#B3261E""##).is_empty());
    assert!(
        refs(r##"alternating_row_dark = "#353535""##).is_empty(),
        "a color of all-numeric digits is being picked up as an Issue reference (the hole hit at #1430)"
    );
    assert!(refs("#F0F0F0 と #353535").is_empty());

    // Anchors to headings, and 1 digit, are not picked up (as before).
    assert!(refs("[設定](#設定)").is_empty());
    assert!(refs("#1").is_empty());

    // The exclusion is limited to "exactly 6 digits". Pulling in the neighboring digit counts too
    // tends to spread in the direction where a 4-digit Issue reference can no longer be picked up.
    assert_eq!(
        refs("#999999"),
        Vec::<String>::new(),
        "6 digits are excluded as a color"
    );
    assert_eq!(
        refs("#12345"),
        vec!["#12345"],
        "5 digits stay an Issue reference"
    );
    assert_eq!(
        refs("#1234567"),
        vec!["#1234567"],
        "7 digits stay an Issue reference"
    );
}

fn contains_word(line: &str, word: &str) -> bool {
    let mut from = 0;
    while let Some(at) = line[from..].find(word) {
        let start = from + at;
        let end = start + word.len();
        let before_ok = line[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        let after_ok = line[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

#[test]
fn user_docs_avoid_developer_vocabulary() {
    let user_dir = repo_root().join("docs").join("user");
    let files: Vec<PathBuf> = markdown_files()
        .into_iter()
        .filter(|p| p.starts_with(&user_dir))
        .collect();
    assert!(
        files.len() >= 7,
        "docs/user/ has only {} Markdown files. Check whether some dropped out of the scan by a move or deletion",
        files.len()
    );

    let mut total_lines = 0usize;
    let mut scanned_lines = 0usize;
    // Increase this when adding an exclusion. The 2 asserts below are the gate that makes the
    // numbers match.
    let skipped_lines = 0usize;
    let mut hits = String::new();

    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("unreadable {}: {e}", rel(path)));
        for (no, line) in text.lines().enumerate() {
            total_lines += 1;
            // It has no exclusions at all (if it had, increase skipped_lines and make the numbers
            // match with the equation below).
            scanned_lines += 1;

            for (needle, why) in FORBIDDEN_SUBSTRINGS {
                if line.contains(needle) {
                    let _ = writeln!(hits, "{}:{}: {why} `{needle}` — {line}", rel(path), no + 1);
                }
            }
            for word in FORBIDDEN_WORDS {
                if contains_word(line, word) {
                    let _ = writeln!(
                        hits,
                        "{}:{}: layer name `{word}` — {line}",
                        rel(path),
                        no + 1
                    );
                }
            }
            for ty in FORBIDDEN_TYPES {
                if line.contains(ty) {
                    let _ = writeln!(
                        hits,
                        "{}:{}: internal name `{ty}` — {line}",
                        rel(path),
                        no + 1
                    );
                }
            }
            for issue in issue_refs(line) {
                let _ = writeln!(
                    hits,
                    "{}:{}: Issue reference `{issue}` — {line}",
                    rel(path),
                    no + 1
                );
            }
        }
    }

    assert_eq!(
        scanned_lines + skipped_lines,
        total_lines,
        "there are lines left out of the scan. When adding an exclusion, count it in skipped_lines"
    );
    assert_eq!(
        skipped_lines, 0,
        "this test is designed to have no exclusions. If you add one, spell it out together with its classification"
    );
    assert!(
        hits.is_empty(),
        "docs/user/ is documentation for users, so do not write implementation vocabulary in it.\n\
         If you want to explain an implementation detail, write it on the docs/dev/ side, and leave\n\
         here only the behavior visible to the user.\n\n{hits}"
    );
}

// ---------------------------------------------------------------------------
// 2. Markdown relative links resolve, down to the heading anchor
// ---------------------------------------------------------------------------

/// The classification of one link. It is checked that the sum matches "the total number of links
/// found".
#[derive(Default)]
struct LinkTally {
    external: usize,
    /// The target exists, and there is no heading anchor to match against (a link without an
    /// anchor, or a line-number anchor like `foo.rs#L10` to something other than Markdown).
    resolved: usize,
    /// The target exists, and the heading anchor matched too.
    resolved_anchor: usize,
    /// The target (file) is not found.
    broken: usize,
    /// The target exists, but the anchor does not land on any of its headings (#1608).
    broken_anchor: usize,
}

impl LinkTally {
    fn total(&self) -> usize {
        self.external + self.resolved + self.resolved_anchor + self.broken + self.broken_anchor
    }
}

/// Skips a sequence that starts with `open` up to the matching `close` and returns the rest.
/// `None` if it is not closed.
///
/// There are 2 things to count. Nesting — CommonMark allows balanced parentheses in the link
/// destination, so cutting at the first `)` would leave the `.md)` of
/// `[設定](configuration(v2).md)` on the body side. And escaping with `\` — the `\)` of
/// `[設定](foo\)bar)` is a parenthesis of the body, not a close, so counting it would cut midway
/// and leave `bar)`.
///
/// Both the delimiters and `\` are ASCII, so it is fine to run by bytes. A byte in the middle of a
/// multibyte character never matches these in UTF-8, and only the position right after a
/// delimiter is cut out, so it does not split a character boundary either.
fn skip_balanced(text: &str, open: u8, close: u8) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            // An escaped character is not counted as a delimiter.
            b'\\' => {
                i += 2;
                continue;
            }
            b if b == open => depth += 1,
            b if b == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[i + 1..]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Flattens the links in a heading down to only their display text.
///
/// GitHub builds the anchor from the **display text after rendering**, so the characters of the
/// link destination do not go in. Unlike `` ` `` and `*`, a link destination contains
/// alphanumerics, so the character filter of [`heading_slug`] does not remove it —
/// `## [設定](configuration.md)` would become `設定configurationmd`, turning the correct `#設定`
/// red while letting through `#設定configurationmd`, which does not land on GitHub. The reference
/// form `[設定][ref]` is the same, and the label `ref` remains.
///
/// What it drops is only the link destination that follows right after `]` — `(…)` and `[…]`. The
/// square brackets of `[display text]` themselves, `` ` `` and `*` vanish on the character filter
/// side, so they are not touched (no preprocessing that pulls in `_` is placed at all). GitHub
/// does not make a label with no definition into a link and shows it as body text, but that is a
/// defect on the document side, so it is not distinguished here.
fn strip_link_destinations(heading: &str) -> String {
    let mut out = String::new();
    let mut rest = heading;
    while let Some(at) = rest.find(']') {
        // Up to the `]` is the display text side, so keep it.
        let (text, tail) = rest.split_at(at + 1);
        out.push_str(text);
        // If a `(` or `[` follows right after, it is a link destination. Otherwise it is just a
        // square bracket that appeared in the body.
        rest = match tail.as_bytes().first() {
            Some(b'(') => skip_balanced(tail, b'(', b')').unwrap_or(tail),
            Some(b'[') => skip_balanced(tail, b'[', b']').unwrap_or(tail),
            _ => tail,
        };
    }
    out.push_str(rest);
    out
}

/// The spelling of the anchor (`id`) that GitHub assigns to a heading.
///
/// The rule is "flatten links to their display text → drop surrounding whitespace → lowercase →
/// discard everything except alphanumerics, `-` and `_` → turn whitespace into `-`".
///
/// **The preprocessing that strips decoration is narrowed to link destinations only.** `` ` ``,
/// `*`, `[` and `]` all drop out at the final character filter, so there is no need to touch
/// them, and only the accident of mixing `_` into the stripping pattern and breaking a heading
/// like `zip_filename_encoding` goes away (in the investigation of #1598, this was the cause of
/// falsely detecting 4 correct anchors as "broken". Mutating to an implementation that drops `_`
/// turns 13 red in the current documents). `_` remains as it is on the GitHub side too.
fn heading_slug(heading: &str) -> String {
    let mut out = String::new();
    for c in strip_link_destinations(heading)
        .trim()
        .chars()
        .flat_map(char::to_lowercase)
    {
        if c.is_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else if c == ' ' {
            out.push('-');
        }
    }
    out
}

/// Collects the heading anchors of one file.
///
/// A `# ...` inside a code block is not a heading (such as the shell example in `release.md`), so
/// it is not counted. When the same spelling appears twice, GitHub appends `-1`, `-2` to the
/// second and later ones, so that is reproduced too.
fn heading_slugs(text: &str, path: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    // Remember the mark that opened it. If a ~~~ written as an example inside a ``` block were
    // taken as closing it, every heading from there on would be lost sight of.
    let mut fence: Option<&str> = None;

    for line in text.lines() {
        let line = line.trim_start();
        let marker = ["```", "~~~"].into_iter().find(|m| line.starts_with(m));
        match (fence, marker) {
            (None, Some(m)) => {
                fence = Some(m);
                continue;
            }
            (Some(open), Some(m)) if open == m => {
                fence = None;
                continue;
            }
            _ => {}
        }
        if fence.is_some() {
            continue;
        }
        let hashes = line.chars().take_while(|c| *c == '#').count();
        if hashes == 0 || hashes > 6 {
            continue;
        }
        let Some(body) = line[hashes..].strip_prefix([' ', '\t']) else {
            continue;
        };
        // A closing `#` (`## 見出し ##`) is not body text.
        let body = body.trim_end().trim_end_matches('#').trim_end();

        // The numbering "advances until it hits a spelling that is not yet used". If it were
        // decided by the per-base count alone, the 3rd of `# foo` `# foo-1` `# foo` would collide
        // with the existing `foo-1` and vanish (GitHub assigns `foo` `foo-1` `foo-2`).
        let base = heading_slug(body);
        let n = seen.entry(base.clone()).or_insert(0);
        let mut slug = base.clone();
        while out.contains(&slug) {
            *n += 1;
            let index = *n;
            slug = format!("{base}-{index}");
        }
        out.insert(slug);
    }

    // If there is a code block that was never closed, the headings from there on are not counted at
    // all, and the anchor check lines up off-target breaks. That the counting is broken is itself
    // made to fail here.
    assert!(
        fence.is_none(),
        "{path}: a code block is not closed (the still-open {})",
        fence.unwrap_or_default()
    );
    out
}

/// Collects both the inline links of the form `](path)` and the reference definitions of the form
/// `[label]: path`.
///
/// **Looking at both is the point.** If only the reference definitions are missed, the relinking
/// left undone for them passes with the face of "0 broken links" when docs are moved (actually hit
/// at #1512).
fn link_targets(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (no, line) in text.lines().enumerate() {
        // Inline: ](...)
        let mut from = 0;
        while let Some(at) = line[from..].find("](") {
            let start = from + at + 2;
            match line[start..].find(')') {
                Some(len) => {
                    let target = &line[start..start + len];
                    if !target.contains(char::is_whitespace) {
                        out.push((no + 1, target.to_string()));
                    }
                    from = start + len;
                }
                None => break,
            }
        }
        // Reference definition: [label]: path
        if line.starts_with('[')
            && let Some(close) = line.find("]: ")
        {
            let target = line[close + 3..].trim();
            if !target.is_empty() && !target.contains(char::is_whitespace) {
                out.push((no + 1, target.to_string()));
            }
        }
    }
    out
}

fn is_external(target: &str) -> bool {
    target.starts_with("http://") || target.starts_with("https://") || target.starts_with("mailto:")
}

/// Checks not only the target (file) but also the anchor of `file.md#heading` (#1608).
///
/// Without looking at anchors, relinking left undone on the referencing side passes with the face
/// of "0 broken links" even if a heading is renamed. When 336 links were checked by hand as 2
/// headings were renamed at #1598, **one unrelated existing break turned up** (only the section
/// number in `commands.md` → `properties.md` was still 2.1).
///
/// `](#heading)` pointing within the same file is checked likewise. References from a table of
/// contents to the body are in this form, so what breaks first on a heading rename is rather this
/// side.
#[test]
fn markdown_links_resolve() {
    let files = markdown_files();

    // So as not to re-read the referenced files many times, the headings are gathered up front.
    // The key is the canonicalized path (links are written in a relative form containing `../`).
    let mut headings: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("unreadable {}: {e}", rel(path)));
        let key = path
            .canonicalize()
            .unwrap_or_else(|e| panic!("cannot follow {}: {e}", rel(path)));
        headings.insert(key, heading_slugs(&text, &rel(path)));
    }

    let mut tally = LinkTally::default();
    let mut broken = String::new();
    let mut broken_anchors = String::new();
    // The total found by the scan. That the sum of the classification matches this is the real
    // guard of this test.
    let mut found = 0usize;

    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("unreadable {}: {e}", rel(path)));
        let dir = path
            .parent()
            .expect("a Markdown file has no parent directory");
        for (no, target) in link_targets(&text) {
            found += 1;
            if is_external(&target) {
                tally.external += 1;
                continue;
            }
            let (file_part, anchor) = match target.split_once('#') {
                Some((file, anchor)) => (file, Some(anchor)),
                None => (target.as_str(), None),
            };
            // A link that is only `#heading` points at the file's own heading.
            let entity = if file_part.is_empty() {
                path.clone()
            } else {
                dir.join(file_part)
            };
            if !entity.exists() {
                tally.broken += 1;
                let _ = writeln!(broken, "{}:{no}: {target}", rel(path));
                continue;
            }
            let Some(anchor) = anchor.filter(|a| !a.is_empty()) else {
                tally.resolved += 1;
                continue;
            };
            let key = entity
                .canonicalize()
                .unwrap_or_else(|e| panic!("{}:{no}: cannot follow {target}: {e}", rel(path)));
            match headings.get(&key) {
                // Outside Markdown there is no notion of headings (`foo.rs#L10` and the like). It
                // is enough that the target exists.
                None => tally.resolved += 1,
                Some(slugs) if slugs.contains(anchor) => tally.resolved_anchor += 1,
                Some(_) => {
                    tally.broken_anchor += 1;
                    let _ = writeln!(broken_anchors, "{}:{no}: {target}", rel(path));
                }
            }
        }
    }

    assert_eq!(
        tally.total(),
        found,
        "only {} of the {found} links found were classified. If there is a route that bypasses the classification \
         (a forgotten `continue`), the broken links for it silently pass",
        tally.total()
    );
    assert!(
        tally.resolved > 0,
        "0 relative links resolved. The scan itself is broken"
    );
    // If links with anchors vanish from the documents, it turns green with 0 breaks. A vacuous
    // run is made to fail here.
    assert!(
        tally.resolved_anchor > 0,
        "not a single heading anchor was matched. The scan or the slug rule is broken"
    );
    assert!(
        broken.is_empty(),
        "there are Markdown links that cannot be resolved ({} of them). When docs are moved, relink not only the inline \
         `](...)` but also the reference definitions `[label]: ...`.\n\n{broken}",
        tally.broken
    );
    assert!(
        broken_anchors.is_empty(),
        "the target file exists, but its heading does not ({} of them). When a heading is renamed, relink the anchor on the\n\
         referencing side too. The spelling of an anchor is \"lowercase → discard everything except alphanumerics, `-` and `_`\n\
         → whitespace to `-`\"; `_` remains as it is, and `.`, `（）` and `` ` `` vanish. Write Japanese as the\n\
         heading's own characters, not in the `%E3%81%82` form copied from a GitHub URL.\n\n\
         {broken_anchors}",
        tally.broken_anchor
    );
}

/// Pins the slug rule itself with real examples.
///
/// As long as the document side is all written correctly, [`markdown_links_resolve`] stays green,
/// so even if the rule is mistaken and loosened (= tipped toward missing breaks), we cannot notice.
/// A pair of a real heading and a real link pointing at that heading is placed here directly.
#[test]
fn heading_slug_follows_github_rules() {
    // The site of the break of #1608 (commands.md → properties.md). The `.` and the full-width
    // parentheses vanish, and whitespace becomes `-`.
    assert_eq!(
        heading_slug("2.2 どの FS で開くか（入口ごと）"),
        "22-どの-fs-で開くか入口ごと"
    );
    // `_` remains. If it were stripped as decoration, an anchor that really exists would be falsely
    // detected as broken (`configuration.md#13-zip_filename_encoding-の初回確定`, before the English
    // translation at #2857, was this form. `#13-initial-determination-of-zip_filename_encoding`
    // after the translation also keeps the `_`).
    assert_eq!(
        heading_slug("1.3 `zip_filename_encoding` の初回確定"),
        "13-zip_filename_encoding-の初回確定"
    );
    assert_eq!(
        heading_slug("1.4 更新チェック（update_check）"),
        "14-更新チェックupdate_check"
    );
    // The long vowel mark U+30FC is Lm (a letter), so it remains. The spelling unified at #1598
    // also shows in the anchor.
    assert_eq!(heading_slug("フォルダー比較"), "フォルダー比較");
    // For a link only the display text remains. The destination is alphanumeric, so the character
    // filter does not remove it.
    assert_eq!(heading_slug("[設定](configuration.md)"), "設定");
    assert_eq!(
        heading_slug("3. [仮想パス](../architecture/virtual_path.md#形) の扱い"),
        "3-仮想パス-の扱い"
    );
    // The parentheses of the destination are counted in pairs. Cutting at the first `)` would
    // leave the `.md)` on the body side.
    assert_eq!(heading_slug("[設定](configuration(v2).md)"), "設定");
    // A parenthesis escaped with `\` is not a delimiter. Counting it would cut midway.
    assert_eq!(heading_slug(r"[設定](foo\)bar)"), "設定");
    assert_eq!(heading_slug(r"[設定](foo\(bar)"), "設定");
    // In the reference form too the label does not show in the display (the same for an escape
    // inside the label).
    assert_eq!(heading_slug("[設定][config-ref]"), "設定");
    assert_eq!(heading_slug("[設定][]"), "設定");
    assert_eq!(heading_slug(r"[設定][re\]f]"), "設定");
    // A square bracket not followed by a destination is part of the display text. A destination
    // that is not closed is also left as body text.
    assert_eq!(
        heading_slug("ユニットテスト (`src/` 内 `#[cfg(test)]`)"),
        "ユニットテスト-src-内-cfgtest"
    );
    assert_eq!(heading_slug("壊れた](リンク"), "壊れたリンク");
    assert_eq!(heading_slug("壊れた][リンク"), "壊れたリンク");
    // Surrounding whitespace is dropped, and whitespace in between becomes that many `-`.
    assert_eq!(heading_slug("  a  b  "), "a--b");
}

/// Pins how headings are counted (code blocks, a `#` that is not a heading, and numbering of
/// duplicates).
#[test]
fn heading_slugs_ignore_code_blocks_and_number_duplicates() {
    let text = r#"# 見出し
```sh
~~~
# これはシェルのコメント
```
#空白が無いので見出しではない
####### 7 個は見出しではない
## 同じ名前
### 同じ名前
"#;
    let slugs = heading_slugs(text, "<test>");

    assert!(slugs.contains("見出し"));
    assert!(
        !slugs.contains("これはシェルのコメント"),
        "a `#` inside a code block is being counted as a heading. \
         Is a ~~~ written inside a ``` block being taken as closing it?"
    );
    assert!(!slugs.contains("空白が無いので見出しではない"));
    assert!(!slugs.contains("7-個は見出しではない"));
    assert!(slugs.contains("同じ名前"));
    assert!(
        slugs.contains("同じ名前-1"),
        "`-1` was not assigned to the second heading of the same name"
    );
    assert_eq!(slugs.len(), 3, "headings counted: {slugs:?}");
}

/// The numbering does not collide with a heading that already ends in `-1`.
///
/// GitHub advances the number against the whole set of generated anchors until it is unused, so
/// `foo` / `foo-1` / `foo` becomes `foo` / `foo-1` / `foo-2`. If it were decided by the per-base
/// count alone, the 3rd would also make `foo-1`, vanish in the set, and `#foo-2` would be judged
/// broken.
#[test]
fn heading_slugs_skip_numbers_that_are_already_taken() {
    let text = "# foo\n# foo-1\n# foo\n# foo\n";
    let slugs = heading_slugs(text, "<test>");

    assert_eq!(
        slugs,
        ["foo", "foo-1", "foo-2", "foo-3"]
            .into_iter()
            .map(str::to_string)
            .collect::<BTreeSet<_>>(),
        "headings counted: {slugs:?}"
    );
}

#[test]
fn user_docs_do_not_link_outside_their_folder() {
    let user_dir = repo_root().join("docs").join("user");
    let mut escapes = BTreeSet::new();
    let mut checked = 0usize;

    for path in markdown_files() {
        if !path.starts_with(&user_dir) {
            continue;
        }
        let text =
            fs::read_to_string(&path).unwrap_or_else(|e| panic!("unreadable {}: {e}", rel(&path)));
        let dir = path
            .parent()
            .expect("a Markdown file has no parent directory");
        for (no, target) in link_targets(&text) {
            if is_external(&target) || target.starts_with('#') {
                continue;
            }
            let without_anchor = target.split('#').next().unwrap_or(&target);
            if without_anchor.is_empty() {
                continue;
            }
            checked += 1;
            let resolved = dir.join(without_anchor);
            let canonical = resolved
                .canonicalize()
                .unwrap_or_else(|e| panic!("{}:{no}: cannot follow {target}: {e}", rel(&path)));
            if !canonical.starts_with(user_dir.canonicalize().expect("cannot follow docs/user")) {
                escapes.insert(format!("{}:{no}: {target}", rel(&path)));
            }
        }
    }

    assert!(
        checked > 0,
        "docs/user/ has 0 relative links. The scan is broken"
    );
    assert!(
        escapes.is_empty(),
        "docs/user/ is kept in a state where it alone can be bundled into the distribution. A relative link that leaves the folder\n\
         must be written with a repository URL (https://github.com/...).\n\n{}",
        escapes.into_iter().collect::<Vec<_>>().join("\n")
    );
}

// ---------------------------------------------------------------------------
// 5. The index of the developer documentation has no omissions (#2591)
// ---------------------------------------------------------------------------

/// Every document under `docs/dev/` can be reached from the index of `docs/dev/README.md`.
///
/// The index is added to by hand by whoever adds a document, so even if it is forgotten nothing
/// breaks and it silently goes stale. The audit of #2591 found 3 omitted: `home_view.md` /
/// `popup_menu.md` / `accessibility.md`. **Whether a link resolves** is looked at by
/// [`markdown_links_resolve`], so here only **whether it is listed** is looked at.
#[test]
fn dev_readme_lists_every_dev_doc() {
    let dev = repo_root().join("docs").join("dev");
    let readme = dev.join("README.md");
    let text =
        fs::read_to_string(&readme).unwrap_or_else(|e| panic!("unreadable {}: {e}", rel(&readme)));

    let listed: BTreeSet<PathBuf> = link_targets(&text)
        .into_iter()
        .filter(|(_, target)| !is_external(target))
        .filter_map(|(_, target)| {
            let file = target.split_once('#').map_or(target.as_str(), |(f, _)| f);
            if file.is_empty() {
                return None;
            }
            dev.join(file).canonicalize().ok()
        })
        .collect();

    let mut docs = Vec::new();
    collect(&dev, &mut docs);
    assert!(
        docs.len() > 1,
        "only the README was found as Markdown in docs/dev. The starting point of the scan is broken"
    );

    let readme_key = readme
        .canonicalize()
        .unwrap_or_else(|e| panic!("cannot follow {}: {e}", rel(&readme)));
    let missing: Vec<String> = docs
        .iter()
        .filter(|path| {
            let key = path
                .canonicalize()
                .unwrap_or_else(|e| panic!("cannot follow {}: {e}", rel(path)));
            key != readme_key && !listed.contains(&key)
        })
        .map(|path| rel(path))
        .collect();

    assert!(
        missing.is_empty(),
        "there are documents not listed in the index of docs/dev/README.md ({} of them). When a document is added to docs/dev,\n\
         add one row to the table of the relevant section of the README.\n\n{}",
        missing.len(),
        missing.join("\n")
    );
}
