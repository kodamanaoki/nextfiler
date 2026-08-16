//! テストが被テストへ渡す一時ファイルは、**兄弟ごと回収できる形**でしか作らない（#1708）。
//!
//! # なぜ機械で押さえるか
//!
//! `ConfigRepository` は設定ファイルのパスへ文字列として suffix を足した兄弟を作る
//! （`<path>.bak` / `<path>.bak.tmp` / `<path>.invalid`）。テストがそこへ渡していたのが
//! `tempfile::NamedTempFile::new()` の作るファイルで、その `Drop` が消すのは**自分 1 個だけ**。
//! 兄弟は誰の所有でもないまま `%TEMP%` 直下に残り、`cargo test` 1 回につき 6 個ずつ単調に
//! 増えていた（気付いた時点で 4,613 個）。
//!
//! **この欠陥はテストを赤くしない。** 緑を何回回しても検出できないので、実行のたびに増える
//! ことに人が気付くまで何か月でも進行する。だから「残骸が出ていないこと」ではなく
//! **「残骸が出る書き方が無いこと」**を検査にする。
//!
//! # 縛りの形
//!
//! **引数なしの `NamedTempFile::new()` を 1 件も許さない。** 置き場所を自分で決めるこの形は
//! `%TEMP%` 直下へファイルを 1 個だけ置き、その周りは誰の持ち物でもない。代わりに
//! `nextfiler::tests::temp_files` の [`TempFile`] / [`TempConfig`] を使う——一時
//! **ディレクトリ**ごと所有するので、被テストが兄弟を書いても `Drop` が丸ごと片付ける。
//!
//! 規則そのものは「渡す先が何を書くかは渡す側からは見えない」なので、いま兄弟を作らない
//! 被テスト（migemo の辞書ローダーなど）も同じ形で書く。**除外を 1 件も持たない**のはこの
//! ためで、「ここは兄弟を作らないから素の `NamedTempFile` でよい」を許すと、被テストが
//! あとから兄弟を作り始めたときに検査が黙る。
//!
//! # 対象にしないもの
//!
//! - **`NamedTempFile::new_in(dir)`。** 置き場所を呼び出し側が決めるので `%TEMP%` 直下には
//!   出ない。本番コードの原子的な書き込み（`settings_archive` / `tag_repository`）はこの形で、
//!   一時ファイルは置き換え先と同じディレクトリに要る（別ボリュームだと `rename` が
//!   コピーに化けて原子性が崩れる）。
//! - **コメントと文字列リテラル。** 字句解析で潰す（`tests/common/mod.rs`）。潰さないと
//!   **禁じた形を文章で説明できなくなる**——この検査自身の doc コメントも含めて。

mod common;
use common::{lex, line_of, rel, rust_files};

/// 禁じる呼び出しの目印（`NamedTempFile` の引数なしコンストラクタ）。
///
/// **目印はソースに書かず実行時に組み立てる。** 書くとこの検査自身のファイルが違反として
/// 挙がり、自分を守るための除外が要る（`tests/com_initialization_test.rs` と同じ理由）。
/// 一度この形で自分を検出させて、組み立て方が効いていることは確かめてある。
///
/// 開き括弧まで含めるので `new_in(` とは重ならない。
fn banned_call() -> String {
    format!("{}{}", "NamedTempFile::new", "(")
}

/// 集約先。ここが空振りしていないことは [`the_sanctioned_helper_is_alive`] が別に見る。
const OWNER: &str = "src/tests/temp_files.rs";

/// `src` を字句解析したうえで、禁じた形が現れる行番号を返す。
fn offending_lines(src: &str) -> Vec<usize> {
    let needle = banned_call();
    let masked = lex(src).masked;
    masked
        .match_indices(&needle)
        .map(|(at, _)| line_of(&masked, at))
        .collect()
}

/// リポジトリのどこにも引数なしの `NamedTempFile::new()` が無いこと。
#[test]
fn temp_files_are_never_created_loose_in_the_system_temp_dir() {
    let mut offenders = Vec::new();
    for path in rust_files() {
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        for line in offending_lines(&src) {
            offenders.push(format!("  {}:{line}", rel(&path)));
        }
    }

    assert!(
        offenders.is_empty(),
        "一時ファイルを `%TEMP%` 直下へ単独で置いている（#1708）:\n{}\n\
         `nextfiler::tests::temp_files` の `TempFile::with_contents` / `TempConfig::new` を使う。\n\
         一時ディレクトリごと所有しないと、被テストが作る兄弟（`.bak` など）が残り続ける。",
        offenders.join("\n")
    );
}

/// 集約先が生きていること。
///
/// 上の検査は「禁じた形が無い」しか言わないので、`temp_files.rs` を消しても緑になる。
/// **何も守らないまま緑**にならないよう、代わりの形が在ることを別に確かめる。
///
/// 判定は**コメントを潰した本文**で行う。素の本文を検索すると、この節を説明している
/// doc コメントが自分の名前を含むせいで、中身を空にしても緑のまま通る。
#[test]
fn the_sanctioned_helper_is_alive() {
    let owner = rust_files()
        .into_iter()
        .find(|path| rel(path) == OWNER)
        .unwrap_or_else(|| panic!("{OWNER} が無い。集約先が移動したなら OWNER を更新すること"));
    let src = std::fs::read_to_string(&owner).expect("集約先を読めない");
    let code = lex(&src).masked;
    for name in ["struct TempFile", "struct TempConfig", "tempdir("] {
        assert!(
            code.contains(name),
            "{OWNER} の実装に `{name}` が見当たらない。集約先が空振りしている"
        );
    }
}

/// 走査器の固定テスト。
///
/// 走査本体は「違反ゼロ」を主張するだけなので、目印の作り方を壊しても緑のまま通る
/// （#1662 で実際に、単語境界の変異が走査本体を緑のまま通した）。**禁じた形を検出すること**と
/// **許す形を検出しないこと**の両方を、組み立てた入力で固定する。
#[test]
fn the_scanner_separates_the_banned_form_from_the_allowed_ones() {
    let banned = banned_call();
    let allowed_in = format!("{}{}", "NamedTempFile::new", "_in(");

    let cases: [(&str, String, usize); 5] = [
        ("引数なしの生成", format!("let f = tempfile::{banned});"), 1),
        (
            "ディレクトリ指定の生成",
            format!("let f = tempfile::{allowed_in}dir)?;"),
            0,
        ),
        ("行コメント中の言及", format!("// {banned})"), 0),
        (
            "doc コメント中の言及",
            format!("/// [`tempfile::{banned})`] は使わない"),
            0,
        ),
        (
            "文字列リテラル中の言及",
            format!("let msg = \"tempfile::{banned})\";"),
            0,
        ),
    ];

    for (name, src, expected) in cases {
        assert_eq!(
            offending_lines(&src).len(),
            expected,
            "{name}: 走査結果が期待と違う（入力: {src}）"
        );
    }

    // 同じファイルに複数あれば全部を行番号付きで挙げること（1 件で打ち切らない）。
    let two = format!("let a = tempfile::{banned});\nlet b = tempfile::{banned});\n");
    assert_eq!(offending_lines(&two), vec![1, 2]);
}
