//! 書庫を読む側は素の `File::open` へ戻らない——`ArchiveSource::open` だけを読み口にする（#2122）。
//!
//! # なぜ機械で押さえるか
//!
//! `ArchiveSource`（`src/infrastructure/local_filesystem/archive_source.rs`）は NAS の一過性
//! エラーからの再開・取り消し・開き直したハンドルの同一性照合を 1 か所で持つ読み口で、閲覧側の
//! provider も作成側の圧縮元も展開側の書庫もこの 1 つに乗せてある（#2074 / #2082 / #2088 / #2089）。
//! 規則は `docs/dev/development/archive_providers.md` の「Reading archive files (ArchiveSource)」に書いたが
//! （#2091）、**規則を破っても何も起きない**。#2088 まで素の `File::open` は 14 か所あり、Issue が
//! 13 と数えて 1 か所（`iso_provider/udf.rs`）を漏らした。人手の grep は数え漏らす。
//!
//! 破ったときの症状は「NAS の瞬断で一覧が『書庫が壊れている』に化ける」「切断の検出が再開しない」で、
//! どれも通常のテストでは赤にならない。だから「今そう書かれていないこと」ではなく
//! **「そう書ける場所が無いこと」**を検査にする。`tests/temp_file_ownership_test.rs`（#1708）と
//! 同じ、入口ではなく出口で塞ぐ型。
//!
//! # 縛りの形
//!
//! 走査対象は**列挙せず導出する**（#2088 の数え漏れの再発を防ぐ）:
//!
//! - `src/infrastructure/` 直下の `*_provider.rs` と、その子モジュール `*_provider/` 配下
//!   （`iso_provider/udf.rs` がその形。`mod.rs` を使わない分割規約に合わせる）
//! - `src/infrastructure/local_filesystem/archive.rs`（作成側・展開側）と `archive/` 配下
//! - `src/infrastructure/` 直下の `*_edit.rs` と、その子モジュール `*_edit/` 配下（ZIP の編集合成器
//!   `zip_edit.rs` のような書庫編集の実装。次に `tar_edit.rs` などを足しても自動で入る。#2710）。
//!   `src/infrastructure/` 直下の `*_edit` という名前は書庫編集の実装に使う。子のうち `tests.rs`
//!   だけは外し、それが親の `#[cfg(test)]` の後ろで宣言されたテスト専用モジュールであることを
//!   [`excluded_edit_test_modules_are_test_only`] が別に見る
//!
//! 各ファイルの**非テスト行**（列 0 の `#[cfg(test)]` より前）に、ファイルを読みで開く素の形を
//! 1 件も許さない。`File::open(` だけを禁じると `OpenOptions::new().read(true).open(` や
//! `fs::read(`、`.map(File::open)` で同じことが書けるので、読み口を自前で作れる関数のパスを
//! 識別子境界で塞ぐ。
//!
//! # 対象にしないもの
//!
//! - **テスト専用領域。** fixture を素の `File` で読むのは規則の外（`#[cfg(test)]` の後ろ）。
//! - **`File::create(`。** 書庫を書き出す側で、読み口ではない。
//! - **`ArchiveSource::open(`。** 許す側そのもの。`archive_source.rs` は集約先なので対象に入れず、
//!   代わりに [`the_sanctioned_entry_is_alive`] が生きていることを別に見る。
//! - **コメントと文字列リテラル。** 字句解析で潰す（`tests/common/mod.rs`）。潰さないと
//!   禁じた形を文章で説明できなくなる。
//!
//! # この走査が保証しないこと
//!
//! 走査対象の外（`archive_filesystem.rs` / `extract_output.rs` / `settings_archive.rs` など）は
//! 見ない。対象は「書庫の形式を実装するファイル」で、そこへ新しい形式を足したとき自動で
//! 走査に入ることを優先している。

mod common;
use common::{lex, line_of, rel, rust_files};
use std::path::PathBuf;

/// 禁じる形。どれも「パスから読み口を自分で作る」関数のパス。
///
/// 開き括弧まで含めない。`.map(File::open)` のように**関数値として渡す**形も同じ読み口を作るので、
/// 境界は識別子文字で取る: 直前が識別子の一部なら別の型（`TempFile::open`）、直後が識別子の
/// 一部なら別の関数（`fs::read_dir`）として通す。
const BANNED: &[&str] = &[
    "File::open",
    "File::options",
    "OpenOptions::new",
    "fs::read",
    "fs::read_to_string",
];

/// 集約先。ここが空振りしていないことは [`the_sanctioned_entry_is_alive`] が別に見る。
const OWNER: &str = "src/infrastructure/local_filesystem/archive_source.rs";

/// #2088 で手数えが漏らした 1 本。導出した集合がこれを含まなければ glob が壊れている。
const MISSED_ONCE: &str = "src/infrastructure/iso_provider/udf.rs";

/// 走査対象か。パスの形だけで決め、ファイル名を列挙しない。
///
/// このリポジトリは `mod.rs` を使わず `foo.rs` + `foo/` でモジュールを分割する（`iso_provider.rs` と
/// `iso_provider/udf.rs` がその形）。したがって `*_provider.rs` と対になる `*_provider/` 配下、
/// `local_filesystem/archive.rs` と対になる `local_filesystem/archive/` 配下も対象に入れる。
/// `iso_provider/` を名指しにすると、次に分割された provider の子モジュールが黙って走査の外へ落ちる。
fn is_target(rel: &str) -> bool {
    const INFRA: &str = "src/infrastructure/";
    let Some(under_infra) = rel.strip_prefix(INFRA) else {
        return false;
    };
    let (head, _) = under_infra.split_once('/').unwrap_or((under_infra, ""));
    let provider_at_top = under_infra.ends_with("_provider.rs") && !under_infra.contains('/');
    let provider_submodule = head.ends_with("_provider") && under_infra.contains('/');
    let edit_at_top = under_infra.ends_with("_edit.rs") && !under_infra.contains('/');
    let edit_submodule =
        head.ends_with("_edit") && under_infra.contains('/') && !is_edit_test_module(under_infra);
    provider_at_top
        || provider_submodule
        || edit_at_top
        || edit_submodule
        || under_infra == "local_filesystem/archive.rs"
        || under_infra.starts_with("local_filesystem/archive/")
}

/// `*_edit/tests.rs`（`src/infrastructure/` からの相対）か。走査から外すのはこの形だけ。
fn is_edit_test_module(under_infra: &str) -> bool {
    under_infra
        .split_once('/')
        .is_some_and(|(head, rest)| head.ends_with("_edit") && rest == "tests.rs")
}

fn target_files() -> Vec<PathBuf> {
    rust_files()
        .into_iter()
        .filter(|path| is_target(&rel(path)))
        .collect()
}

/// 非テスト行だけを切り出す（列 0 の `#[cfg(test)]` より前）。
///
/// 切り出しは「テスト専用領域はファイル末尾の `mod tests` 1 つ」という現状の慣習に依存する。
/// 慣習が崩れて `#[cfg(test)]` の後ろに本番コードが続くと、そこは走査の外へ落ちて**黙って盲目に
/// なる**ので、前提のほうを検査にする: 列 0 の `#[cfg(test)]` は高々 1 個で、付く項目は `mod`、
/// その閉じ `}`（列 0 の `}` だけの行）が在って、より後ろに空行以外が無いこと。
/// 外部宣言 `mod tests;`（`;` で終わる 1 行）のときは閉じ `}` が無いので、その行より後ろに空行以外が
/// 無いことを要求して受け入れる（`zip_edit.rs` のようにテストを `zip_edit/tests.rs` へ出す形）。崩したときはこの関数を領域単位の判定へ広げる
/// （`tests/architecture_dependency_doc_test.rs` の `classify_lines` がその形）。
fn production_region<'a>(src: &'a str, name: &str) -> &'a str {
    let (cut, markers) = first_top_level_cfg_test(src);
    assert!(
        markers <= 1,
        "{name}: 列 0 の `#[cfg(test)]` が {markers} 個ある。走査は最初の 1 個より前しか見ないので、\
         2 個目以降の間にある本番コードが盲点になる。テスト専用領域は末尾の `mod tests` 1 つにまとめるか、\
         この走査を領域単位の判定へ広げること"
    );
    let Some(cut) = cut else {
        return src;
    };

    // 付く項目が `mod` で、その閉じ `}`（列 0）より後ろに本番コードが続いていないこと。
    // `#[cfg(test)] use …;` に付けて本番の関数が 1 つ続く形は、2 個目の目印も閉じ `}` の後続も
    // 無いので、項目の種類を見ないと黙って通る。
    let tail = &src[cut..];
    let mut lines = tail.lines();
    lines.next(); // `#[cfg(test)]` 自身
    let item = lines
        .clone()
        .find(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .unwrap_or("");
    assert!(
        item.starts_with("mod ")
            || item.starts_with("pub(crate) mod ")
            || item.starts_with("pub mod "),
        "{name}: 列 0 の `#[cfg(test)]` が `{item}` に付いている。走査はここより後ろを見ないので、\
         テスト専用領域は `mod tests` 1 つにまとめること"
    );
    // 外部宣言（`mod tests;` / `pub(crate) mod tests;`）: 宣言行より後ろが空行だけであること。
    if item.trim_end().ends_with(';') {
        let mut seen_item = false;
        for line in lines {
            if !seen_item {
                seen_item = line == item;
            } else {
                assert!(
                    line.trim().is_empty(),
                    "{name}: 外部宣言 `{item}` の後ろに `{line}` が続いている。走査の外へ落ちるので、\
                     本番コードは `#[cfg(test)]` より前へ置くこと"
                );
            }
        }
        return &src[..cut];
    }
    let mut closed = false;
    for line in lines {
        if closed {
            assert!(
                line.trim().is_empty(),
                "{name}: `#[cfg(test)]` の項目を閉じた後に `{line}` が続いている。走査の外へ落ちるので、\
                 本番コードは `#[cfg(test)]` より前へ置くこと"
            );
        } else if line.trim_end() == "}" {
            closed = true;
        }
    }
    // 閉じが見つからない形（`} // tests` のような閉じ行）は、上の後続検査が
    // 1 行も見ないまま通るので、閉じ自体を必須にする（PR#2172 レビュー P2）。
    assert!(
        closed,
        "{name}: `#[cfg(test)]` の項目の閉じ `}}`（列 0 の `}}` だけの行）が見つからない。\
         `}} // …` のような閉じ行では、以降の本番コードを走査が見られない。\
         テスト専用領域は `mod tests {{ … }}` か外部宣言 `mod tests;` にすること"
    );
    &src[..cut]
}

/// 最初の列 0 `#[cfg(test)]` のバイト位置と、列 0 `#[cfg(test)]` の個数。
fn first_top_level_cfg_test(src: &str) -> (Option<usize>, usize) {
    let mut cut = None;
    let mut markers = 0;
    let mut offset = 0;
    for line in src.split_inclusive('\n') {
        if line.trim_end() == "#[cfg(test)]" {
            markers += 1;
            cut.get_or_insert(offset);
        }
        offset += line.len();
    }
    (cut, markers)
}

fn is_ident_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// 非テスト行を字句解析したうえで、禁じた形が現れる行番号を返す。
fn offending_lines(src: &str, name: &str) -> Vec<(usize, &'static str)> {
    let region = production_region(src, name);
    let masked = lex(region).masked;
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    for needle in BANNED {
        for (at, _) in masked.match_indices(needle) {
            let end = at + needle.len();
            if at > 0 && is_ident_char(bytes[at - 1]) {
                continue;
            }
            if end < bytes.len() && is_ident_char(bytes[end]) {
                continue;
            }
            // 行番号は元ソースで数える。`lex` は文字列リテラルやブロックコメントの中の改行も
            // 空白へ潰すので、`masked` で数えると `format!` の行継続の分だけ小さく出る。
            out.push((line_of(region, at), *needle));
        }
    }
    out.sort();
    out
}

/// 書庫を実装するファイルの非テスト行に、読み口を自前で作る形が無いこと。
#[test]
fn archives_are_never_opened_with_a_raw_file_handle() {
    let mut offenders = Vec::new();
    for path in target_files() {
        let name = rel(&path);
        let src =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{name} を読めない: {e}"));
        for (line, needle) in offending_lines(&src, &name) {
            offenders.push(format!("  {name}:{line}  `{needle}`"));
        }
    }

    assert!(
        offenders.is_empty(),
        "書庫を素の読み口で開いている（#2122）:\n{}\n\
         `ArchiveSource::open(archive_path, cancel)` で開くこと（`Read + Seek` なので `File` と同じように\
         復号器へ渡せる）。素の `File` だと NAS の瞬断からの再開・取り消し・開き直しの同一性照合が\
         黙って抜ける。docs/dev/development/archive_providers.md「Reading archive files (ArchiveSource)」を参照。",
        offenders.join("\n")
    );
}

/// 導出した対象集合が空振りしていないこと。
///
/// 上の検査は「違反ゼロ」しか言わないので、ディレクトリの移動やパターンの綴り違いで集合が
/// 空になっても緑のまま通る。#2088 で漏れた `iso_provider/udf.rs` と、最も古い provider の
/// 2 本を錨にし、各ファイルの非テスト本文が空でないことも見る。
#[test]
fn the_scan_targets_are_derived_not_enumerated() {
    let targets: Vec<String> = target_files().iter().map(|p| rel(p)).collect();
    for anchor in [
        MISSED_ONCE,
        "src/infrastructure/zip_provider.rs",
        "src/infrastructure/zip_edit.rs",
    ] {
        assert!(
            targets.iter().any(|t| t == anchor),
            "{anchor} が走査対象に入っていない。ファイルが移動したなら is_target を追随させること。対象: {targets:?}"
        );
    }
    assert!(
        !targets.iter().any(|t| t == OWNER),
        "集約先 {OWNER} が走査対象に入っている（集約先は素の File::open を持つ側）"
    );
    for path in target_files() {
        let name = rel(&path);
        let src = std::fs::read_to_string(&path).expect("対象を読めない");
        let code = lex(production_region(&src, &name)).masked;
        assert!(
            !code.trim().is_empty(),
            "{name}: 非テスト本文が空。切り出しが本番コードごと捨てている"
        );
    }
}

/// 走査から外した `*_edit/tests.rs` が、本当にテスト専用モジュールであること（#2710）。
///
/// 外す根拠はファイル名だけなので、親（`*_edit.rs`）の非テスト本文が `mod tests` を宣言して
/// いれば——`#[cfg(test)]` を外して本番のモジュールにしたら——その中身は誰にも見られなくなる。
/// 該当が 1 件も無いと何も見ずに緑で通るので、件数も見る。
#[test]
fn excluded_edit_test_modules_are_test_only() {
    let mut seen = 0;
    for path in rust_files() {
        let name = rel(&path);
        let Some(under_infra) = name.strip_prefix("src/infrastructure/") else {
            continue;
        };
        if !is_edit_test_module(under_infra) {
            continue;
        }
        seen += 1;
        assert!(!is_target(&name), "{name} が走査対象に入っている");
        let (head, _) = under_infra.split_once('/').expect("子モジュール");
        let parent = format!("src/infrastructure/{head}.rs");
        let src = std::fs::read_to_string(&parent)
            .unwrap_or_else(|e| panic!("{name} の親 {parent} を読めない: {e}"));
        let full = lex(&src).masked;
        let production = lex(production_region(&src, &parent)).masked;
        assert!(
            full.contains("mod tests;"),
            "{parent} が `mod tests;` を宣言していない（{name} の親でない）"
        );
        assert!(
            !production.contains("mod tests"),
            "{parent} の非テスト本文が `mod tests` を宣言している。{name} は本番のモジュールなので走査から外せない"
        );
    }
    assert!(
        seen >= 1,
        "`*_edit/tests.rs` が 1 件も無い（zip_edit/tests.rs が移動したなら追随させること）"
    );
}

/// 集約先が生きていること。
///
/// 判定は**コメントを潰した本文**で行う。素の本文を検索すると、doc コメントが自分の名前を
/// 含むせいで、中身を空にしても緑のまま通る。
#[test]
fn the_sanctioned_entry_is_alive() {
    let owner = rust_files()
        .into_iter()
        .find(|path| rel(path) == OWNER)
        .unwrap_or_else(|| panic!("{OWNER} が無い。集約先が移動したなら OWNER を更新すること"));
    let src = std::fs::read_to_string(&owner).expect("集約先を読めない");
    // 集約先はテスト用の `pub(crate) mod testing` と `mod tests` の 2 領域を持つので、走査対象の
    // 前提（列 0 の `#[cfg(test)]` は高々 1 個）は課さず、最初の 1 個より前を本文とする。
    let (cut, _) = first_top_level_cfg_test(&src);
    let code = lex(&src[..cut.unwrap_or(src.len())]).masked;
    for name in [
        "pub fn open(",
        "Read for ArchiveSource",
        "Seek for ArchiveSource",
    ] {
        assert!(
            code.contains(name),
            "{OWNER} の実装に `{name}` が見当たらない。集約先が空振りしている"
        );
    }
    // 集約先だけが素の `File::open` を持つ。ここが 0 件なら読み口は別の何かで開いている。
    assert!(
        BANNED.iter().any(|needle| code.contains(needle)),
        "{OWNER} の非テスト本文に禁じた形が 1 件も無い。読み口の実体が別の場所へ移ったなら OWNER を更新すること"
    );
}

/// 走査器の固定テスト。
///
/// 走査本体は「違反ゼロ」を主張するだけなので、目印の作り方を壊しても緑のまま通る
/// （#1662 で実際に、単語境界の変異が走査本体を緑のまま通した）。**禁じた形を検出すること**と
/// **許す形を検出しないこと**の両方を、組み立てた入力で固定する。
#[test]
fn the_scanner_separates_the_banned_form_from_the_allowed_ones() {
    let cases: [(&str, &str, usize); 15] = [
        ("素の File::open", "let f = File::open(path)?;", 1),
        (
            "関数値として渡す File::open",
            "paths.iter().map(File::open)",
            1,
        ),
        (
            "関数値として渡す fs::read",
            "candidates.into_iter().find_map(|p| std::fs::read(p).ok())",
            1,
        ),
        ("別の関数 fs::read_dir", "for e in fs::read_dir(dir)? {}", 0),
        (
            "完全修飾の File::open",
            "let f = std::fs::File::open(path)?;",
            1,
        ),
        (
            "fs:: 経由の File::open",
            "let f = fs::File::open(&path).map_err(AppError::Io)?;",
            1,
        ),
        (
            "OpenOptions",
            "let f = OpenOptions::new().read(true).open(path)?;",
            1,
        ),
        (
            "File::options",
            "let f = File::options().read(true).open(path)?;",
            1,
        ),
        ("fs::read", "let bytes = std::fs::read(path)?;", 1),
        (
            "ArchiveSource::open",
            "let s = ArchiveSource::open(path, cancel).map_err(AppError::Io)?;",
            0,
        ),
        (
            "書き出し側の File::create",
            "let f = File::create(dest).map_err(AppError::Io)?;",
            0,
        ),
        ("別の型の open", "let f = TempFile::open(path)?;", 0),
        ("行コメント中の言及", "// File::open(path) は使わない", 0),
        (
            "doc コメント中の言及",
            "/// [`std::fs::File::open`](x) ではなく `ArchiveSource::open(`",
            0,
        ),
        (
            "文字列リテラル中の言及",
            "let msg = \"File::open(path)\";",
            0,
        ),
    ];

    for (name, src, expected) in cases {
        assert_eq!(
            offending_lines(src, name).len(),
            expected,
            "{name}: 走査結果が期待と違う（入力: {src}）"
        );
    }

    // `#[cfg(test)]` より後ろは対象外。前にある違反は行番号付きで全部挙げる（1 件で打ち切らない）。
    // 行番号は元ソースのもの——文字列リテラルの中の改行（2〜3 行目にまたがる `"…\n…"`）を
    // 潰した後で数えると `fs::read` が 3 行目に見える。
    let with_tests = "let a = File::open(a)?;\nlet m = \"two\nlines\";\nlet b = fs::read(b)?;\n#[cfg(test)]\nmod tests {\n    let c = File::open(c);\n}\n";
    assert_eq!(
        offending_lines(with_tests, "with_tests"),
        vec![(1, "File::open"), (4, "fs::read")]
    );
}

/// 切り出しの前提が崩れたとき黙らないこと。
#[test]
#[should_panic(expected = "2 個ある")]
fn a_second_top_level_cfg_test_is_rejected() {
    let src = "#[cfg(test)]\nuse x;\nfn prod() {}\n#[cfg(test)]\nmod tests {}\n";
    production_region(src, "two_markers");
}

#[test]
#[should_panic(expected = "に付いている")]
fn a_cfg_test_on_a_non_module_item_is_rejected() {
    let src = "fn prod() {}\n#[cfg(test)]\nuse x;\nfn late() {}\n";
    production_region(src, "use_item");
}

#[test]
#[should_panic(expected = "外部宣言")]
fn an_external_test_module_declaration_followed_by_production_code_is_rejected() {
    let src = "fn prod() {}\n#[cfg(test)]\nmod tests;\nfn late() {}\n";
    production_region(src, "external_mod");
}

#[test]
fn an_external_test_module_declaration_at_the_end_is_accepted() {
    for src in [
        "fn prod() {}\n#[cfg(test)]\nmod tests;\n",
        "fn prod() {}\n#[cfg(test)]\npub(crate) mod tests;\n\n",
    ] {
        assert_eq!(production_region(src, "external_ok"), "fn prod() {}\n");
    }
}

#[test]
#[should_panic(expected = "が見つからない")]
fn a_test_module_closed_with_a_trailing_comment_is_rejected() {
    let src = "fn prod() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n} // tests\nfn late() {}\n";
    production_region(src, "commented_close");
}

#[test]
#[should_panic(expected = "閉じた後に")]
fn production_code_after_the_test_module_is_rejected() {
    let src = "fn prod() {}\n#[cfg(test)]\nmod tests {\n    fn t() {}\n}\nfn late() {}\n";
    production_region(src, "late_code");
}
