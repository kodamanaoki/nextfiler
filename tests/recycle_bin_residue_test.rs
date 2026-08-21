//! テストが**実ごみ箱**へ送った項目は、回収できる形でしか送らない（#1786）。
//!
//! # なぜ機械で押さえるか
//!
//! ごみ箱送りは実 API でしか確かめられないので、テストは開発者の実ごみ箱を使う。送った項目を
//! 戻さないと、実行のたびに 1 件ずつ残る。実際に 9 か所が戻しておらず、掃除の時点で
//! 9 種 × 10 件が溜まっていた——`cargo test` 1 回につき 9 件の単調増加。
//!
//! **この欠陥はテストを赤くしない。** 緑を何回回しても検出できないので、人が実ごみ箱を覗くまで
//! 進行し続ける。だから「残骸が出ていないこと」ではなく**「残骸が出る書き方が無いこと」**を
//! 検査にする（#1708 と同じ形）。
//!
//! # 縛りの形
//!
//! **実 `LocalFileSystem` に対して素の `delete_items` / `delete_items_partial` を呼ばない。**
//! 代わりに `nextfiler::tests::recycle_bin` の `Recycled` を通す——後始末が `Drop` で走るので、
//! 途中の `assert!` で落ちても・早期に返っても片付く。
//!
//! 判別は**呼び出しの受け手**に置く（実 FS へ束縛された名前 / 実 FS を作る式に直接つないだ形）。
//! 最初は「そのファイルが実 FS を作るか」で書いたが、それだと実 FS を別のテストで作っている
//! だけの `sftp_filesystem::server_test` の SFTP 削除 2 件と、`fn test_delete_items()` という
//! **関数名**まで違反に挙がった。**門番が偽陽性を出すなら、検査を賢くする前に判別対象を
//! 置く場所を変える**（#1682）——受け手で見ればどちらも構造的に消える。
//!
//! モック FS の `delete_items`（`job_manager_test` の各ファイル）は実 FS へ束縛された名前を
//! 持たないので、この形なら分けるための除外が要らない。
//!
//! # 除外は集約先の 1 つだけ
//!
//! 「ここはごみ箱に入らないから素のままでよい」は許さない。異常名のテスト
//! （`trashing_an_abnormal_name_fails_instead_of_deleting_permanently`）は現状ごみ箱送りが
//! 弾かれるので残骸を作らないが、**実装が「弾かず送る」に変われば残骸を作る側になる**。
//! 例外を置くとその変化に検査が黙る。
//!
//! # 対象にしないもの
//!
//! - **恒久削除**（`delete_items_permanently` / `..._permanently_partial`）。ごみ箱を経由しないので
//!   残骸を作らない。開き括弧まで含めた目印なので `delete_items(` とは重ならない。
//! - **コメントと文字列リテラル。** 字句解析で潰す（`tests/common/mod.rs`）。潰さないと
//!   **禁じた形を文章で説明できなくなる**——この検査自身の doc コメントも含めて。

mod common;
use common::{lex, line_of, rel, rust_files};

/// 集約先。ここだけは素の呼び出しを持つ（持たないと何もできない）。
const OWNER: &str = "src/tests/recycle_bin.rs";

/// 実 FS を作る式の目印。
///
/// `new()` と `default()` の両方を見る。`LocalFileSystem` は `Default` を実装していて
/// （`local_filesystem.rs`、中身は `Self::new()`）、**片方だけ見ると同義の構築形で素通しする**。
///
/// **目印はソースに書かず実行時に組み立てる。** 書くとこの検査自身のファイルが違反として
/// 挙がり、自分を守るための除外が要る（`tests/temp_file_ownership_test.rs` と同じ理由）。
fn real_fs_markers() -> [String; 2] {
    [
        format!("{}{}", "LocalFileSystem", "::new()"),
        format!("{}{}", "LocalFileSystem", "::default()"),
    ]
}

/// `masked` の中で実 FS を作っている位置（構築形は問わない）。
fn marker_positions(masked: &str) -> Vec<usize> {
    let mut out: Vec<usize> = real_fs_markers()
        .iter()
        .flat_map(|m| {
            masked
                .match_indices(m.as_str())
                .map(|(at, _)| at)
                .collect::<Vec<_>>()
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// 実 FS を引数で受け取る形の目印（`fs: &LocalFileSystem` / `fs: LocalFileSystem`）。
///
/// 参照ありを先に見る。`: &…` は `: …` を含まないので、2 つは重ならない。
fn real_fs_param_forms() -> [String; 2] {
    [
        format!("{}{}", ": &", "LocalFileSystem"),
        format!("{}{}", ": ", "LocalFileSystem"),
    ]
}

/// 禁じる呼び出しの目印。開き括弧まで含めるので `_permanently(` とは重ならない。
fn banned_calls() -> [String; 2] {
    [
        format!("{}{}", "delete_items", "("),
        format!("{}{}", "delete_items_partial", "("),
    ]
}

/// 実 FS を指している名前を集める。
///
/// **判別は「そのファイルが実 FS を作るか」ではなく「呼び出しの受け手が実 FS か」に置く。**
/// ファイル単位にすると、実 FS を別のテストで作っているだけの `sftp_filesystem::server_test`
/// の SFTP 削除まで違反に挙がる（実測 2 件。ごみ箱とは無関係）。受け手で見れば、その取り違えは
/// 構造的に起きない——ついでに `fn test_delete_items()` のような**関数名**も巻き込まなくなる。
///
/// 拾う形は 2 つ:
///
/// - `let NAME = …LocalFileSystem::new()…`（`mut`・型注釈・`Arc::new` 包みを含む）
/// - `fn f(NAME: &LocalFileSystem)`（集約先がこの形。引数で受けても実 FS は実 FS）
///
/// **束縛は行で見ない。** `let fs =` と構築式が別の行に割れた形（整形で普通に起きる）を
/// 取りこぼし、素のごみ箱送りを足しても緑のまま通る（レビュー P2）。
fn real_fs_names(masked: &str) -> Vec<String> {
    let mut names = Vec::new();
    for at in marker_positions(masked) {
        if let Some(name) = binding_name_before(masked, at) {
            names.push(name);
        }
    }
    for line in masked.lines() {
        for form in real_fs_param_forms() {
            for (at, _) in line.match_indices(form.as_str()) {
                if let Some(name) = ident_before(line, at) {
                    names.push(name);
                }
            }
        }
    }
    names.sort();
    names.dedup();
    names
}

/// `at` の構築式を受けている `let` の束縛名。**行ではなく文で見る。**
///
/// 直前の `let` と構築式の間に `;` があれば、その `let` は**別の文**のもの——
/// `let other = 1;\nsend(LocalFileSystem::new());` で `other` を実 FS と誤認しない。
fn binding_name_before(masked: &str, at: usize) -> Option<String> {
    let head = &masked[..at];
    let let_at = head.rfind("let ")?;
    if head[let_at..].contains(';') {
        return None;
    }
    binding_name(&head[let_at..])
}

/// `let [mut] NAME[: T] = …` の `NAME`。改行をまたいでよい。
fn binding_name(src: &str) -> Option<String> {
    let at = src.find("let ")?;
    let rest = src[at + 4..].trim_start();
    let rest = rest.strip_prefix("mut ").unwrap_or(rest).trim_start();
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// `at` の直前にある識別子。
fn ident_before(line: &str, at: usize) -> Option<String> {
    let head = &line[..at];
    let mut name: Vec<char> = head
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    name.reverse();
    (!name.is_empty()).then(|| name.into_iter().collect())
}

/// 字句解析したうえで、実 FS へのごみ箱送りが現れる行番号を返す。
fn offending_lines(src: &str) -> Vec<usize> {
    let masked = lex(src).masked;
    let banned = banned_calls();
    let mut lines = Vec::new();

    // 1. 名前を経由する形（`fs.delete_items(`）。
    for name in real_fs_names(&masked) {
        for call in &banned {
            let needle = format!("{name}.{call}");
            lines.extend(
                masked
                    .match_indices(needle.as_str())
                    .map(|(at, _)| line_of(&masked, at)),
            );
        }
    }

    // 2. 束縛せずそのままつなぐ形（構築式の直後に `.delete_items(`）。
    //    空白と閉じ括弧を読み飛ばす——呼び出しは次の行へ折り返されることが多く、
    //    `Arc::new(LocalFileSystem::new()).delete_items(` の形もここで拾う。
    for marker in real_fs_markers() {
        for (at, _) in masked.match_indices(marker.as_str()) {
            let tail = masked[at + marker.len()..].trim_start_matches([' ', '\t', '\r', '\n', ')']);
            if let Some(rest) = tail.strip_prefix('.')
                && banned.iter().any(|call| rest.starts_with(call.as_str()))
            {
                // 行番号は式の先頭で出す（呼び出しが次の行にあることがある）。
                lines.push(line_of(&masked, at));
            }
        }
    }

    lines.sort_unstable();
    lines.dedup();
    lines
}

/// 実 FS を使うテストが、素のごみ箱送りを 1 件も持たないこと。
#[test]
fn tests_never_send_to_the_real_recycle_bin_without_a_guard() {
    let mut offenders = Vec::new();
    for path in rust_files() {
        if rel(&path) == OWNER {
            continue;
        }
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        for line in offending_lines(&src) {
            offenders.push(format!("  {}:{line}", rel(&path)));
        }
    }

    assert!(
        offenders.is_empty(),
        "実ごみ箱へ回収できない形で送っている（#1786）:\n{}\n\
         `nextfiler::tests::recycle_bin` の `Recycled::send` / `send_partial` を使う。\n\
         後始末を戻り値の側に置くと、途中の assert で落ちた回が実ごみ箱に残り続ける。",
        offenders.join("\n")
    );
}

/// 集約先が生きていること。
///
/// 上の検査は「禁じた形が無い」しか言わないので、`recycle_bin.rs` を消しても緑になる。
/// **何も守らないまま緑**にならないよう、代わりの形が在ることを別に確かめる。
///
/// 判定は**コメントを潰した本文**で行う。素の本文を検索すると、この節を説明している
/// doc コメントが自分の名前を含むせいで、中身を空にしても緑のまま通る。
#[test]
fn the_sanctioned_guard_is_alive() {
    let owner = rust_files()
        .into_iter()
        .find(|path| rel(path) == OWNER)
        .unwrap_or_else(|| panic!("{OWNER} が無い。集約先が移動したなら OWNER を更新すること"));
    let src = std::fs::read_to_string(&owner).expect("集約先を読めない");
    let code = lex(&src).masked;
    // 「送る入口」「drop で回収する」「復元を実際に呼ぶ」の 3 つが揃って初めて機構になる。
    for name in [
        "struct Recycled",
        "impl Drop for Recycled",
        "restore_items(",
    ] {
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
    let [real_fs, real_fs_default] = real_fs_markers();
    let [by_ref, by_value] = real_fs_param_forms();
    let [trash, partial] = banned_calls();
    let permanent = format!("{}{}", "delete_items_permanently", "(");

    let cases: [(&str, String, usize); 15] = [
        (
            "行をまたいだ束縛（整形で普通に起きる形。レビュー P2）",
            format!("let fs =\n    {real_fs};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "`default()` による構築（`new()` と同義）",
            format!("let fs = {real_fs_default};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "別の文の `let` を実 FS と取り違えない",
            format!("let other = 1;\nsend({real_fs});\nother.{trash}&[p], None);"),
            0,
        ),
        (
            "実 FS のごみ箱送り",
            format!("let fs = {real_fs};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "実 FS の部分削除",
            format!("let fs = {real_fs};\nfs.{partial}&[p], None);"),
            1,
        ),
        (
            "`mut` と型注釈つきの束縛",
            format!("let mut fs: Local = {real_fs};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "束縛せず次の行へつなぐ形",
            format!("let t = {real_fs}\n    .{trash}&[p], None);"),
            1,
        ),
        (
            "`Arc::new` に包んでつなぐ形",
            format!("Arc::new({real_fs}).{trash}&[p], None);"),
            1,
        ),
        (
            "引数で実 FS を受け取る形（集約先と同じ）",
            format!("fn send(fs{by_ref}, p: &[PathBuf]) {{\n    fs.{trash}p, None);\n}}"),
            1,
        ),
        (
            "引数で実 FS を値で受け取る形",
            format!("fn send(fs{by_value}, p: &[PathBuf]) {{\n    fs.{trash}p, None);\n}}"),
            1,
        ),
        (
            "実 FS の恒久削除",
            format!("let fs = {real_fs};\nfs.{permanent}&[p], None);"),
            0,
        ),
        (
            "別の FS への削除（同じファイルが実 FS を作っていても巻き込まない）",
            format!(
                "let fs = SftpFileSystem::new();\nlet local = {real_fs};\nfs.{trash}&[p], None);"
            ),
            0,
        ),
        (
            "同じ綴りを含む関数名",
            format!("let fs = {real_fs};\nfn test_{trash});"),
            0,
        ),
        (
            "コメント中の言及",
            format!("let fs = {real_fs};\n// fs.{trash});"),
            0,
        ),
        (
            "文字列リテラル中の言及",
            format!("let fs = {real_fs};\nlet msg = \"fs.{trash})\";"),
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
    let two = format!("let fs = {real_fs};\nfs.{trash}a);\nfs.{trash}b);\n");
    assert_eq!(offending_lines(&two), vec![2, 3]);
}
