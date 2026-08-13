//! `docs/user/` がユーザー向けであり続けることと、リポジトリ全体の Markdown のリンクが
//! 解決すること・表示用語の表記が揃っていること（#1607）を担保する（#1512）。
//!
//! どれも「人が書いて人が古くする」種類の性質なので、機械で押さえる。
//!
//! **除外は書かない方針**にしてある。この手のテストは除外ルールの塊になりやすく、除外は
//! *捨てる*操作なので、間違えると検出漏れ（＝黙って通る危険側）へ倒れる（#1544 の教訓）。
//! そこで「走査した行数 == ファイルの総行数」「分類した件数 == 見つけたリンクの総数」を
//! 等式で確かめ、後から誰かが `continue` を足しても落ちるようにしている。

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use nextfiler::infrastructure::i18n::{JA_TERMS, term_usage};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// 走査に入れないディレクトリ。ビルド成果物と、リポジトリに含まれない入れ子の作業領域だけ。
const SKIPPED_DIRS: &[&str] = &["target", ".git", ".claude", "node_modules"];

/// リポジトリ内の `.md` を全部集める。
fn markdown_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    collect(&repo_root(), &mut out);
    out.sort();
    assert!(
        !out.is_empty(),
        "Markdown が 1 つも見つからない。走査の起点かスキップ規則が壊れている"
    );
    out
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{} を読めない: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("ディレクトリエントリを読めない").path();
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
// 1. `docs/user/` に開発者向けの語彙を持ち込まない
// ---------------------------------------------------------------------------

/// そのまま含まれていたら開発者向けと判断する文字列。
const FORBIDDEN_SUBSTRINGS: &[(&str, &str)] = &[
    ("src/", "実装のディレクトリ"),
    (".rs", "実装ファイル名"),
    ("docs/dev/", "開発者向けドキュメントのパス"),
];

/// 単語として含まれていたら落とす語（レイヤー名）。
const FORBIDDEN_WORDS: &[&str] = &["domain", "application", "infrastructure", "presentation"];

/// 内部の型・トレイト・定数の名前。ユーザー向けの文章に出る理由が無い。
///
/// 新しい型を文章へ持ち込ませたくないときはここへ足す。網羅ではなく、実際に仕様書へ
/// 頻出してユーザー向けへ紛れ込みやすいものを並べてある。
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

/// `#1512` のような Issue 参照か。
///
/// 色（`#B3261E`）や見出しへのアンカー（`#設定`）と取り違えないよう、`#` に続く
/// 英数字を 1 つのトークンとして切り出してから「全部が数字で 2 桁以上」だけを拾う。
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
        if token.len() >= 2 && token.chars().all(|c| c.is_ascii_digit()) {
            found.push(format!("#{token}"));
        }
        i = end.max(start);
    }
    found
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
        files.len() >= 6,
        "docs/user/ の Markdown が {} 件しか無い。移動や削除で走査から外れていないか",
        files.len()
    );

    let mut total_lines = 0usize;
    let mut scanned_lines = 0usize;
    // 除外を足すときはここを増やす。下の 2 つの assert が数を合わせる門になる。
    let skipped_lines = 0usize;
    let mut hits = String::new();

    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("{} を読めない: {e}", rel(path)));
        for (no, line) in text.lines().enumerate() {
            total_lines += 1;
            // 除外は 1 つも持たない（持つなら skipped_lines を増やし、下の等式で数を合わせる）。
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
                        "{}:{}: レイヤー名 `{word}` — {line}",
                        rel(path),
                        no + 1
                    );
                }
            }
            for ty in FORBIDDEN_TYPES {
                if line.contains(ty) {
                    let _ = writeln!(hits, "{}:{}: 内部の名前 `{ty}` — {line}", rel(path), no + 1);
                }
            }
            for issue in issue_refs(line) {
                let _ = writeln!(
                    hits,
                    "{}:{}: Issue 参照 `{issue}` — {line}",
                    rel(path),
                    no + 1
                );
            }
        }
    }

    assert_eq!(
        scanned_lines + skipped_lines,
        total_lines,
        "走査から外れた行がある。除外を足すときは skipped_lines を数えること"
    );
    assert_eq!(
        skipped_lines, 0,
        "このテストは除外を持たない設計。除外を足すなら、その分類ごと明示すること"
    );
    assert!(
        hits.is_empty(),
        "docs/user/ は利用者向けの文書なので、実装の語彙を書かない。\n\
         実装の都合を説明したくなったら docs/dev/ 側へ書き、ここには利用者から見える\n\
         振る舞いだけを残すこと。\n\n{hits}"
    );
}

// ---------------------------------------------------------------------------
// 2. Markdown の相対リンクがすべて解決する
// ---------------------------------------------------------------------------

/// 1 本のリンクの分類。合計が「見つけたリンクの総数」と一致することを確かめる。
#[derive(Default)]
struct LinkTally {
    external: usize,
    anchor_only: usize,
    resolved: usize,
    broken: usize,
}

impl LinkTally {
    fn total(&self) -> usize {
        self.external + self.anchor_only + self.resolved + self.broken
    }
}

/// `](path)` 形式のインラインリンクと `[label]: path` 形式の参照定義の両方を集める。
///
/// **両方を見るのが要点。** 参照定義だけを取りこぼすと、docs を動かしたときにその分の
/// 張り替え漏れが「リンク切れ 0 件」の顔をして通る（#1512 で実際に踏んだ）。
fn link_targets(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (no, line) in text.lines().enumerate() {
        // インライン: ](...)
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
        // 参照定義: [label]: path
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

#[test]
fn markdown_links_resolve() {
    let mut tally = LinkTally::default();
    let mut broken = String::new();
    // 走査で見つけた総数。分類の合計とこれが一致することが、このテストの本当のガード。
    let mut found = 0usize;

    for path in markdown_files() {
        let text =
            fs::read_to_string(&path).unwrap_or_else(|e| panic!("{} を読めない: {e}", rel(&path)));
        let dir = path.parent().expect("Markdown に親ディレクトリが無い");
        for (no, target) in link_targets(&text) {
            found += 1;
            if is_external(&target) {
                tally.external += 1;
                continue;
            }
            if target.starts_with('#') {
                tally.anchor_only += 1;
                continue;
            }
            // アンカーは落として実体だけを見る（見出しの一致までは見ない）。
            let without_anchor = target.split('#').next().unwrap_or(&target);
            if without_anchor.is_empty() {
                tally.anchor_only += 1;
                continue;
            }
            if dir.join(without_anchor).exists() {
                tally.resolved += 1;
            } else {
                tally.broken += 1;
                let _ = writeln!(broken, "{}:{no}: {target}", rel(&path));
            }
        }
    }

    assert_eq!(
        tally.total(),
        found,
        "見つけたリンク {found} 本のうち {} 本しか分類されていない。分類を素通りする経路\
         （`continue` の足し忘れ）があると、その分のリンク切れが黙って通る",
        tally.total()
    );
    assert!(
        tally.resolved > 0,
        "解決した相対リンクが 0 件。走査そのものが壊れている"
    );
    assert!(
        broken.is_empty(),
        "解決できない Markdown リンクがある（{} 件）。docs を動かしたら、インライン \
         `](...)` だけでなく参照定義 `[label]: ...` も張り替えること。\n\n{broken}",
        tally.broken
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
            fs::read_to_string(&path).unwrap_or_else(|e| panic!("{} を読めない: {e}", rel(&path)));
        let dir = path.parent().expect("Markdown に親ディレクトリが無い");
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
                .unwrap_or_else(|e| panic!("{}:{no} の {target} を辿れない: {e}", rel(&path)));
            if !canonical.starts_with(user_dir.canonicalize().expect("docs/user を辿れない")) {
                escapes.insert(format!("{}:{no}: {target}", rel(&path)));
            }
        }
    }

    assert!(
        checked > 0,
        "docs/user/ の相対リンクが 0 件。走査が壊れている"
    );
    assert!(
        escapes.is_empty(),
        "docs/user/ はそれだけを配布物へ同梱できる状態に保つ。フォルダーの外へ出る相対リンクは\n\
         リポジトリの URL（https://github.com/...）で書くこと。\n\n{}",
        escapes.into_iter().collect::<Vec<_>>().join("\n")
    );
}

// ---------------------------------------------------------------------------
// 3. 表示用語の表記が ja カタログと揃っている
// ---------------------------------------------------------------------------

/// リポジトリ内のすべての Markdown が [`JA_TERMS`] の表記で書かれていること（#1607）。
///
/// ja カタログ側は `i18n.rs` の `ja_catalog_uses_consistent_terminology` が同じ表で見ている
/// が、**あれが読むのはカタログだけ**なので、文書は野放しだった。#1607 の起票時点で
/// 「新規フォルダ作成」（`keyboard.md`）と「新規フォルダー作成」（`commands.md`・カタログの
/// `toolbar-mkdir`）が食い違っていた——#1595 / #1598 と同じ「同じものを指す文言が場所ごとに
/// 割れる」形で、**割れていること自体は誰も気付けない**。
///
/// 判定は [`term_usage`] に任せる。表の書き間違い（誤形が正形の真の接頭辞になっていない）は
/// その中で落ちるので、こちらとカタログ側で別々に書かなくてよい。
///
/// 除外は 1 つも持たない。「コードブロックは飛ばす」形の除外は一見安全だが、**文書が画面の
/// 表示文字列を `` ` `` で引用したときにこそ効かなくなる**——それは #1595 / #1598 が実際に
/// 踏んだ穴そのものなので、逆に例示データのほうを正しい表記へ寄せてある
/// （`box.md` などの `フォルダー1`）。
#[test]
fn markdown_uses_consistent_terminology() {
    let files = markdown_files();
    let mut total_lines = 0usize;
    let mut scanned_lines = 0usize;
    // 除外を足すときはここを増やす。下の 2 つの assert が数を合わせる門になる。
    let skipped_lines = 0usize;
    // 用語ごとの出現数（正しく書けている箇所も含む）。0 のまま終わると検査が空回りしている。
    let mut occurrences = vec![0usize; JA_TERMS.len()];
    let mut hits = String::new();

    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("{} を読めない: {e}", rel(path)));
        for (no, line) in text.lines().enumerate() {
            total_lines += 1;
            scanned_lines += 1;
            for (i, (canonical, prefix)) in JA_TERMS.iter().enumerate() {
                let (found, wrong) = term_usage(line, canonical, prefix);
                occurrences[i] += found;
                if wrong > 0 {
                    let _ = writeln!(
                        hits,
                        "{}:{}: `{prefix}` は `{canonical}` と書く（{wrong} 件） — {line}",
                        rel(path),
                        no + 1
                    );
                }
            }
        }
    }

    assert_eq!(
        scanned_lines + skipped_lines,
        total_lines,
        "走査から外れた行がある。除外を足すときは skipped_lines を数えること"
    );
    assert_eq!(
        skipped_lines, 0,
        "このテストは除外を持たない設計。除外を足すなら、その分類ごと明示すること"
    );
    // 用語が文書から消えると違反 0 件で緑になる。空回りはここで落とす。
    for (i, (_, prefix)) in JA_TERMS.iter().enumerate() {
        assert!(
            occurrences[i] > 0,
            "`{prefix}` が Markdown に 1 件も無い。用語を変えたなら JA_TERMS も追随させる"
        );
    }
    assert!(
        hits.is_empty(),
        "文書の表示用語がゆれている。ja カタログ（assets/i18n/ja/nextfiler.ftl）と同じ表記へ\n\
         揃えること。表は src/infrastructure/i18n.rs の JA_TERMS にある。\n\n{hits}"
    );
}
