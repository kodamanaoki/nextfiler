//! `docs/user/` がユーザー向けであり続けることと、リポジトリ全体の Markdown のリンクが
//! 解決すること・表示用語の表記が揃っていること（#1607）を担保する（#1512）。
//!
//! どれも「人が書いて人が古くする」種類の性質なので、機械で押さえる。
//!
//! **除外は書かない方針**にしてある。この手のテストは除外ルールの塊になりやすく、除外は
//! *捨てる*操作なので、間違えると検出漏れ（＝黙って通る危険側）へ倒れる（#1544 の教訓）。
//! そこで「走査した行数 == ファイルの総行数」「分類した件数 == 見つけたリンクの総数」を
//! 等式で確かめ、後から誰かが `continue` を足しても落ちるようにしている。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use nextfiler::infrastructure::i18n::{JA_DOC_TERMS, JA_TERMS, term_usage};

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
///
/// **ちょうど 6 桁の数字は色として除く。** 英字を含む色（`#B3261E`）は「全部が数字」の条件で
/// 既に落ちているが、`#353535`（交互行色 #1430 の既定色）のような**全桁が数字の色**はそれを
/// すり抜けて Issue 参照として誤検出される。6 桁ちょうどという桁数だけで分けているのは、
/// この追番（現在 4 桁）が 6 桁へ達しないため——達したらこの前提を見直すこと。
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

/// `issue_refs` が Issue 参照と色を取り違えないこと。
///
/// 検出器そのものを測っておかないと、除外を広げすぎたとき（＝**黙って通る危険側**）に
/// 気付けない。走査の等式（`scanned_lines == total_lines`）は「行を飛ばしていないか」しか
/// 見ておらず、行の中身の判定がゆるむのは捕まえられない。
#[test]
fn issue_refs_tell_issue_numbers_from_colors() {
    let refs = |line: &str| issue_refs(line);

    assert_eq!(refs("詳細は #1430 を参照"), vec!["#1430"]);
    assert_eq!(refs("#43 と #1512 の 2 件"), vec!["#43", "#1512"]);

    // 色は拾わない。英字を含むものは「全部が数字」の条件で、全桁が数字のものは桁数で落ちる。
    assert!(refs(r##"executable = "#B3261E""##).is_empty());
    assert!(
        refs(r##"alternating_row_dark = "#353535""##).is_empty(),
        "全桁が数字の色を Issue 参照として拾っている（#1430 で踏んだ穴）"
    );
    assert!(refs("#F0F0F0 と #353535").is_empty());

    // 見出しへのアンカーと、1 桁は拾わない（従来どおり）。
    assert!(refs("[設定](#設定)").is_empty());
    assert!(refs("#1").is_empty());

    // 除外は「6 桁ちょうど」に限る。前後の桁数まで巻き込むと、4 桁の Issue 参照が
    // 拾えなくなる方向へ広がりやすい。
    assert_eq!(refs("#999999"), Vec::<String>::new(), "6 桁は色として除く");
    assert_eq!(refs("#12345"), vec!["#12345"], "5 桁は Issue 参照のまま");
    assert_eq!(
        refs("#1234567"),
        vec!["#1234567"],
        "7 桁は Issue 参照のまま"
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
// 2. Markdown の相対リンクが、見出しアンカーまで含めて解決する
// ---------------------------------------------------------------------------

/// 1 本のリンクの分類。合計が「見つけたリンクの総数」と一致することを確かめる。
#[derive(Default)]
struct LinkTally {
    external: usize,
    /// 実体が在り、突き合わせる見出しアンカーは無い（アンカー無しのリンク、または
    /// Markdown 以外への `foo.rs#L10` のような行番号アンカー）。
    resolved: usize,
    /// 実体が在り、見出しアンカーも一致した。
    resolved_anchor: usize,
    /// 実体（ファイル）が見つからない。
    broken: usize,
    /// 実体は在るが、その見出しにアンカーが着地しない（#1608）。
    broken_anchor: usize,
}

impl LinkTally {
    fn total(&self) -> usize {
        self.external + self.resolved + self.resolved_anchor + self.broken + self.broken_anchor
    }
}

/// `open` で始まる並びを、対応する `close` まで読み飛ばして残りを返す。閉じなければ `None`。
///
/// 数えるのは 2 つ。入れ子——CommonMark はリンク先の括弧の対応を許すので、最初の `)` で
/// 切ると `[設定](configuration(v2).md)` の `.md)` が本文側に残る。そして `\` による
/// 打ち消し——`[設定](foo\)bar)` の `\)` は閉じではなく本文の括弧なので、数に入れると
/// 途中で切れて `bar)` が残る。
///
/// 区切りも `\` も ASCII なので、バイトで走ってよい。多バイト文字の途中のバイトが
/// これらと一致することは UTF-8 では起きず、切り出すのは区切りの直後だけなので
/// 文字境界も割らない。
fn skip_balanced(text: &str, open: u8, close: u8) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            // 打ち消された 1 文字は区切りとして数えない。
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

/// 見出しのリンクを、表示テキストだけに均す。
///
/// GitHub は**描画後の表示テキスト**からアンカーを作るので、リンク先の文字は入らない。
/// `` ` `` や `*` と違ってリンク先は英数字を含むため、[`heading_slug`] の文字フィルターでは
/// 消えない——`## [設定](configuration.md)` が `設定configurationmd` になってしまい、
/// 正しい `#設定` を赤にする一方で、GitHub では着地しない `#設定configurationmd` を
/// 通してしまう。参照形の `[設定][ref]` も同じで、ラベルの `ref` が残る。
///
/// 落とすのは `]` の直後に続くリンク先——`(…)` と `[…]`——だけ。`[表示テキスト]` の角括弧
/// そのものや `` ` `` `*` は文字フィルター側で消えるので触らない（`_` を巻き込む前処理は一切
/// 置かない）。定義の無いラベルを GitHub はリンクにせず本文のまま出すが、それは文書側の
/// 不具合なのでここでは区別しない。
fn strip_link_destinations(heading: &str) -> String {
    let mut out = String::new();
    let mut rest = heading;
    while let Some(at) = rest.find(']') {
        // `]` までは表示テキスト側なので残す。
        let (text, tail) = rest.split_at(at + 1);
        out.push_str(text);
        // 直後が `(` か `[` ならリンク先。それ以外は本文に出てきただけの角括弧。
        rest = match tail.as_bytes().first() {
            Some(b'(') => skip_balanced(tail, b'(', b')').unwrap_or(tail),
            Some(b'[') => skip_balanced(tail, b'[', b']').unwrap_or(tail),
            _ => tail,
        };
    }
    out.push_str(rest);
    out
}

/// GitHub が見出しへ振るアンカー（`id`）の綴り。
///
/// 規則は「リンクを表示テキストへ均す → 前後の空白を落とす → 小文字化 → 英数字と
/// `-` `_` 以外を捨てる → 空白を `-` へ」。
///
/// **装飾を剥がす前処理はリンク先だけに絞る。** `` ` `` `*` `[` `]` はどれも最後の文字
/// フィルターで落ちるので触る必要が無く、剥がし用のパターンに `_` を混ぜて
/// `zip_filename_encoding` のような見出しを壊す事故だけが無くなる（#1598 の調査で、
/// 正しいアンカー 4 本を「壊れている」と誤検出した原因がこれだった。`_` を落とす実装へ
/// 変異させると、今の文書では 13 本が赤になる）。`_` は GitHub 側でもそのまま残る。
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

/// 1 ファイル分の見出しアンカーを集める。
///
/// コードブロックの中の `# ...` は見出しではない（`release.md` のシェル例など）ので数えない。
/// 同じ綴りが 2 度出たら GitHub は 2 つ目以降へ `-1` `-2` を足すので、それも再現する。
fn heading_slugs(text: &str, path: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    // 開いた印を覚えておく。``` のブロックの中に例として書かれた ~~~ で閉じたことにすると、
    // そこから先の見出しを丸ごと見失う。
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
        // 閉じの `#`（`## 見出し ##`）は本文ではない。
        let body = body.trim_end().trim_end_matches('#').trim_end();

        // 採番は「まだ使われていない綴りに当たるまで進める」。base ごとの回数だけで決めると、
        // `# foo` `# foo-1` `# foo` の 3 つ目が既にある `foo-1` と衝突して消える
        // （GitHub は `foo` `foo-1` `foo-2` を振る）。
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

    // 閉じ忘れたコードブロックがあると、そこから先の見出しが丸ごと数えられず、
    // アンカー検査が的外れな切れを並べる。数え方が壊れていること自体をここで落とす。
    assert!(
        fence.is_none(),
        "{path}: コードブロックが閉じていない（開いたままの {}）",
        fence.unwrap_or_default()
    );
    out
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

/// 実体（ファイル）だけでなく `file.md#見出し` のアンカーまで確かめる（#1608）。
///
/// アンカーを見ないと、見出しを改名しても参照側の張り替え漏れが「リンク切れ 0 件」の顔で
/// 通る。#1598 で見出しを 2 本改名したときに手で 336 本を照合したところ、**無関係な既存の
/// 切れが 1 本出てきた**（`commands.md` → `properties.md` の節番号だけ 2.1 のまま）。
///
/// 同じファイル内を指す `](#見出し)` も同様に確かめる。目次から本文への参照はこの形なので、
/// 見出しの改名で最初に切れるのはむしろこちら側になる。
#[test]
fn markdown_links_resolve() {
    let files = markdown_files();

    // 参照される側のファイルを何度も読み直さないよう、見出しは先にまとめて集める。
    // 鍵は canonicalize 済みのパス（リンクは `../` を含む相対形で書かれる）。
    let mut headings: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();
    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("{} を読めない: {e}", rel(path)));
        let key = path
            .canonicalize()
            .unwrap_or_else(|e| panic!("{} を辿れない: {e}", rel(path)));
        headings.insert(key, heading_slugs(&text, &rel(path)));
    }

    let mut tally = LinkTally::default();
    let mut broken = String::new();
    let mut broken_anchors = String::new();
    // 走査で見つけた総数。分類の合計とこれが一致することが、このテストの本当のガード。
    let mut found = 0usize;

    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("{} を読めない: {e}", rel(path)));
        let dir = path.parent().expect("Markdown に親ディレクトリが無い");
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
            // `#見出し` だけのリンクは、自分自身の見出しを指す。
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
                .unwrap_or_else(|e| panic!("{}:{no} の {target} を辿れない: {e}", rel(path)));
            match headings.get(&key) {
                // Markdown 以外に見出しの概念は無い（`foo.rs#L10` など）。実体が在れば足りる。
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
        "見つけたリンク {found} 本のうち {} 本しか分類されていない。分類を素通りする経路\
         （`continue` の足し忘れ）があると、その分のリンク切れが黙って通る",
        tally.total()
    );
    assert!(
        tally.resolved > 0,
        "解決した相対リンクが 0 件。走査そのものが壊れている"
    );
    // アンカー付きのリンクが文書から消えると、切れ 0 件で緑になる。空回りはここで落とす。
    assert!(
        tally.resolved_anchor > 0,
        "見出しアンカーを 1 本も突き合わせていない。走査かスラッグ規則が壊れている"
    );
    assert!(
        broken.is_empty(),
        "解決できない Markdown リンクがある（{} 件）。docs を動かしたら、インライン \
         `](...)` だけでなく参照定義 `[label]: ...` も張り替えること。\n\n{broken}",
        tally.broken
    );
    assert!(
        broken_anchors.is_empty(),
        "リンク先のファイルは在るが、その見出しが無い（{} 件）。見出しを改名したら参照側の\n\
         アンカーも張り替えること。アンカーの綴りは「小文字化 → 英数字と `-` `_` 以外を捨てる\n\
         → 空白を `-` へ」で、`_` はそのまま残り、`.` `（）` `` ` `` は消える。日本語は\n\
         GitHub の URL からコピーした `%E3%81%82` 形ではなく、見出しの文字のまま書く。\n\n\
         {broken_anchors}",
        tally.broken_anchor
    );
}

/// スラッグ規則そのものを実例で固定する。
///
/// 文書側が全部正しく書けている限り [`markdown_links_resolve`] は緑のままなので、規則を
/// 取り違えて緩めても（＝切れを見逃す側へ倒しても）気付けない。実在の見出しと、その見出しを
/// 指している実在のリンクの組をここへ直接置く。
#[test]
fn heading_slug_follows_github_rules() {
    // #1608 の切れの現場（commands.md → properties.md）。`.` と全角括弧は消え、空白は `-` へ。
    assert_eq!(
        heading_slug("2.2 どの FS で開くか（入口ごと）"),
        "22-どの-fs-で開くか入口ごと"
    );
    // `_` は残る。ここを装飾扱いで剥がすと、実在するアンカーを壊れていると誤検出する
    // （#2857 で英訳する前の configuration.md#13-zip_filename_encoding-の初回確定 がこの形。
    // 英訳後の #13-initial-determination-of-zip_filename_encoding も `_` を残す）。
    assert_eq!(
        heading_slug("1.3 `zip_filename_encoding` の初回確定"),
        "13-zip_filename_encoding-の初回確定"
    );
    assert_eq!(
        heading_slug("1.4 更新チェック（update_check）"),
        "14-更新チェックupdate_check"
    );
    // 長音符 U+30FC は Lm（文字）なので残る。#1598 で揃えた表記がアンカーにも出る。
    assert_eq!(heading_slug("フォルダー比較"), "フォルダー比較");
    // リンクは表示テキストだけが残る。リンク先は英数字なので、文字フィルターでは消えない。
    assert_eq!(heading_slug("[設定](configuration.md)"), "設定");
    assert_eq!(
        heading_slug("3. [仮想パス](../architecture/virtual_path.md#形) の扱い"),
        "3-仮想パス-の扱い"
    );
    // リンク先の括弧は対応を数える。最初の `)` で切ると `.md)` が本文側に残る。
    assert_eq!(heading_slug("[設定](configuration(v2).md)"), "設定");
    // `\` で打ち消された括弧は区切りではない。数に入れると途中で切れる。
    assert_eq!(heading_slug(r"[設定](foo\)bar)"), "設定");
    assert_eq!(heading_slug(r"[設定](foo\(bar)"), "設定");
    // 参照形もラベルは表示に出ない（ラベル内の打ち消しも同じ）。
    assert_eq!(heading_slug("[設定][config-ref]"), "設定");
    assert_eq!(heading_slug("[設定][]"), "設定");
    assert_eq!(heading_slug(r"[設定][re\]f]"), "設定");
    // リンク先が続かない角括弧は表示テキストの一部。閉じないリンク先も本文として残す。
    assert_eq!(
        heading_slug("ユニットテスト (`src/` 内 `#[cfg(test)]`)"),
        "ユニットテスト-src-内-cfgtest"
    );
    assert_eq!(heading_slug("壊れた](リンク"), "壊れたリンク");
    assert_eq!(heading_slug("壊れた][リンク"), "壊れたリンク");
    // 前後の空白は落ち、間の空白はその数だけ `-` になる。
    assert_eq!(heading_slug("  a  b  "), "a--b");
}

/// 見出しの数え方（コードブロック・見出しでない `#`・重複の採番）を固定する。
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
        "コードブロックの中の `#` を見出しに数えている。\
         ``` のブロックの中に書かれた ~~~ で閉じたことにしていないか"
    );
    assert!(!slugs.contains("空白が無いので見出しではない"));
    assert!(!slugs.contains("7-個は見出しではない"));
    assert!(slugs.contains("同じ名前"));
    assert!(
        slugs.contains("同じ名前-1"),
        "2 つ目の同名見出しへ `-1` が振られていない"
    );
    assert_eq!(slugs.len(), 3, "数えた見出し: {slugs:?}");
}

/// 採番が、既に `-1` で終わっている見出しとぶつからないこと。
///
/// GitHub は生成済みのアンカー全体に対して未使用になるまで番号を進めるので、
/// `foo` / `foo-1` / `foo` は `foo` / `foo-1` / `foo-2` になる。base ごとの回数だけで
/// 決めると 3 つ目も `foo-1` を作り、集合の上で消えて `#foo-2` を切れと判定してしまう。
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
        "数えた見出し: {slugs:?}"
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
///
/// 読む表は 2 つ（#1637）。[`JA_TERMS`] は画面にも出る語、[`JA_DOC_TERMS`] は文書とコードの
/// 中だけの語で、**文書から見れば区別は無いので両方を同じように走査する**。分かれているのは
/// カタログ側の空回りガードの都合で、こちらは行ごとに同じガードを掛ける。
#[test]
fn markdown_uses_consistent_terminology() {
    // 表の名前も持ち回る。どちらの表に足せばよいかは、失敗メッセージだけを見て分かる
    // 必要がある——「JA_TERMS へ足す」と読んで従うと、カタログ検査が空回りガードで赤になる。
    let terms: Vec<(&str, &str, &str)> = JA_TERMS
        .iter()
        .map(|&(canonical, prefix)| (canonical, prefix, "JA_TERMS"))
        .chain(
            JA_DOC_TERMS
                .iter()
                .map(|&(canonical, prefix)| (canonical, prefix, "JA_DOC_TERMS")),
        )
        .collect();
    let files = markdown_files();
    let mut total_lines = 0usize;
    let mut scanned_lines = 0usize;
    // 除外を足すときはここを増やす。下の 2 つの assert が数を合わせる門になる。
    let skipped_lines = 0usize;
    // 用語ごとの出現数（正しく書けている箇所も含む）。0 のまま終わると検査が空回りしている。
    let mut occurrences = vec![0usize; terms.len()];
    let mut hits = String::new();

    for path in &files {
        let text =
            fs::read_to_string(path).unwrap_or_else(|e| panic!("{} を読めない: {e}", rel(path)));
        for (no, line) in text.lines().enumerate() {
            total_lines += 1;
            scanned_lines += 1;
            for (i, (canonical, prefix, _)) in terms.iter().enumerate() {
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
    for (i, (_, prefix, table)) in terms.iter().enumerate() {
        assert!(
            occurrences[i] > 0,
            "`{prefix}` が Markdown に 1 件も無い。用語を変えたなら {table} も追随させる"
        );
    }
    assert!(
        hits.is_empty(),
        "文書の用語がゆれている。表は src/infrastructure/i18n.rs の JA_TERMS（画面にも出る語。\n\
         ja カタログ assets/i18n/ja/nextfiler.ftl と同じ表記へ揃える）と JA_DOC_TERMS\n\
         （文書とコードの中だけの語）にある。\n\n{hits}"
    );
}

// ---------------------------------------------------------------------------
// 5. 開発者向けドキュメントの索引が漏れない（#2591）
// ---------------------------------------------------------------------------

/// `docs/dev/` 配下の文書は、すべて `docs/dev/README.md` の索引から辿れる。
///
/// 索引は文書を足した人が手で書き足すので、足し忘れても何も壊れずに黙って古くなる。
/// #2591 の監査では `home_view.md` / `popup_menu.md` / `accessibility.md` の 3 本が漏れていた。
/// リンクが**解決するか**は [`markdown_links_resolve`] が見るので、ここでは**載っているか**だけを見る。
#[test]
fn dev_readme_lists_every_dev_doc() {
    let dev = repo_root().join("docs").join("dev");
    let readme = dev.join("README.md");
    let text =
        fs::read_to_string(&readme).unwrap_or_else(|e| panic!("{} を読めない: {e}", rel(&readme)));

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
        "docs/dev に Markdown が README しか見つからない。走査の起点が壊れている"
    );

    let readme_key = readme
        .canonicalize()
        .unwrap_or_else(|e| panic!("{} を辿れない: {e}", rel(&readme)));
    let missing: Vec<String> = docs
        .iter()
        .filter(|path| {
            let key = path
                .canonicalize()
                .unwrap_or_else(|e| panic!("{} を辿れない: {e}", rel(path)));
            key != readme_key && !listed.contains(&key)
        })
        .map(|path| rel(path))
        .collect();

    assert!(
        missing.is_empty(),
        "docs/dev/README.md の索引に載っていない文書がある（{} 件）。docs/dev に文書を足したら、\n\
         README の該当する節の表へ 1 行足すこと。\n\n{}",
        missing.len(),
        missing.join("\n")
    );
}
