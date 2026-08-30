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
//! 判別は**呼び出しの受け手**に置く（実 FS へ束縛された名前 / 呼び出しと同じ文が型名に触れる形）。
//! 最初は「そのファイルが実 FS を作るか」で書いたが、それだと実 FS を別のテストで作っている
//! だけの `sftp_filesystem::server_test` の SFTP 削除 2 件と、`fn test_delete_items()` という
//! **関数名**まで違反に挙がった。**門番が偽陽性を出すなら、検査を賢くする前に判別対象を
//! 置く場所を変える**（#1682）——受け手で見ればどちらも構造的に消える。
//!
//! モック FS の `delete_items`（`job_manager_test` の各ファイル）は実 FS へ束縛された名前を
//! 持たないので、この形なら分けるための除外が要らない。
//!
//! # 追うのは構築形ではなく型名
//!
//! 受け手を集める目印は **`LocalFileSystem` という型名そのもの**で、`new()` / `default()` の
//! ような構築形は列挙しない。列挙は一度やって穴が空いた——公開の入口には
//! `with_zip_encoding(...)` と `with_zip_code_page(...)` もあり、後者は doc に「テスト用の近道」
//! と書いてある。**許可リストを名前の形で書くと素通しする**（#1663）。型名を追えば、
//! 構築形が増えても・`let fs: LocalFileSystem = Default::default();` のように構築式に型名が
//! 出なくても、束縛は結び付く。
//!
//! # 届かないところ
//!
//! 字句だけで見ているので、**受け手の型を関数の戻り値から辿ることはできない**——
//! `fn make_fs() -> LocalFileSystem` を用意して `make_fs().delete_items(…)` と書けばすり抜ける。
//! そこまで塞ぐには型解決が要る。**この検査は「うっかり素で書いた」を止めるためのもの**で、
//! 迂回を防ぐものではない。迂回路を作るなら、その時点でこの規則を意識しているはずである。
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

/// 実 FS の**型名**。
///
/// **構築形は列挙しない。** 一度は `new()` / `default()` の 2 つを並べたが、公開の入口は
/// それだけではなかった——`with_zip_encoding(...)` と `with_zip_code_page(...)` があり、
/// 後者は doc に「テスト用の近道」と書いてある。**許可リストを名前の形で書くと素通しする**
/// （#1663 と同じ失敗）。入口が 1 つ増えるたびに検査が黙るので、追うのは型名そのものにする。
///
/// **目印はソースに書かず実行時に組み立てる。** 書くとこの検査自身のファイルが違反として
/// 挙がり、自分を守るための除外が要る（`tests/temp_file_ownership_test.rs` と同じ理由）。
fn real_fs_type() -> String {
    format!("{}{}", "Local", "FileSystem")
}

/// 禁じる呼び出しの目印。開き括弧まで含めるので `_permanently(` とは重ならない。
fn banned_calls() -> [String; 2] {
    [
        format!("{}{}", "delete_items", "("),
        format!("{}{}", "delete_items_partial", "("),
    ]
}

/// `hay` の中で `word` が**独立した語**として現れる位置。
///
/// 前後が識別子の文字なら別の語（`LocalFileSystemMock` を実 FS と読まない）。`::` の後ろは
/// 語の始まりなので、`local_filesystem::LocalFileSystem` は拾う。
fn word_positions(hay: &str, word: &str) -> Vec<usize> {
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    hay.match_indices(word)
        .filter(|(at, _)| {
            let before_ok = hay[..*at].chars().next_back().is_none_or(|c| !ident(c));
            let after_ok = hay[at + word.len()..]
                .chars()
                .next()
                .is_none_or(|c| !ident(c));
            before_ok && after_ok
        })
        .map(|(at, _)| at)
        .collect()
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
/// - `let NAME … LocalFileSystem …`（構築形・`mut`・型注釈・`Arc::new` 包みを問わない）
/// - `fn f(NAME: &LocalFileSystem)`（集約先がこの形。引数で受けても実 FS は実 FS）
///
/// **どちらも行では見ない。** `let fs =` と構築式が別の行に割れた形（整形で普通に起きる）を
/// 取りこぼし、素のごみ箱送りを足しても緑のまま通る（レビュー P2）。
fn real_fs_names(masked: &str) -> Vec<String> {
    let ty = real_fs_type();
    let mut names = Vec::new();
    for at in word_positions(masked, &ty) {
        if let Some(name) = binding_name_before(masked, at) {
            names.push(name);
        }
        if let Some(name) = param_name_before(masked, at) {
            names.push(name);
        }
    }
    names.sort();
    names.dedup();
    names
}

/// `at` の型名を受けている `let` の束縛名。**行ではなく文で見る。**
///
/// 直前の `let` と型名の間に `;` があれば、その `let` は**別の文**のもの——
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

/// `at` の型名が引数の型注釈なら、その引数名（`NAME: [&][mut ]LocalFileSystem`）。
///
/// `::` で終わる経路名（`local_filesystem::LocalFileSystem`）は `:` を剥がしても識別子に
/// ならないので落ちる。
fn param_name_before(masked: &str, at: usize) -> Option<String> {
    let head = masked[..at].trim_end();
    let head = head.strip_suffix("mut").map(str::trim_end).unwrap_or(head);
    let head = head.strip_suffix('&').map(str::trim_end).unwrap_or(head);
    let head = head.strip_suffix(':')?;
    ident_before(head, head.len())
}

/// `at` の直前にある識別子。
fn ident_before(src: &str, at: usize) -> Option<String> {
    let head = &src[..at];
    let mut name: Vec<char> = head
        .chars()
        .rev()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    name.reverse();
    (!name.is_empty()).then(|| name.into_iter().collect())
}

/// `at` を含む文の本文（直前の `;` / `{` / `}` から `at` まで）。
fn statement_before(masked: &str, at: usize) -> &str {
    let head = &masked[..at];
    let start = head.rfind([';', '{', '}']).map_or(0, |i| i + 1);
    &head[start..]
}

/// 字句解析したうえで、実 FS へのごみ箱送りが現れる行番号を返す。
///
/// 違反の条件は 2 つ（どちらかで足りる）:
///
/// 1. 受け手の名前が実 FS を指している（`fs.delete_items(`）
/// 2. 呼び出しと**同じ文**が型名に触れている（`LocalFileSystem::new().delete_items(` や
///    `Arc::new(LocalFileSystem::with_zip_code_page(cp)).delete_items(`）
///
/// 2 を「構築式の直後に `.` が来るか」で見ないのは、構築の引数に `.` を含められるため
/// （`with_zip_encoding(enc.clone())`）。文で見れば括弧の対応を数えずに済む。
fn offending_lines(src: &str) -> Vec<usize> {
    let masked = lex(src).masked;
    let names = real_fs_names(&masked);
    let ty = real_fs_type();
    let mut lines = Vec::new();

    for call in banned_calls() {
        let needle = format!(".{call}");
        for (dot, _) in masked.match_indices(needle.as_str()) {
            // 受け手の名前は**空白を飛ばして**取る。整形は長い連鎖を
            // `configured\n    .delete_items(…)` の形へ割るので、`.` の直前だけ見ると外れる。
            let head = masked[..dot].trim_end();
            let by_name = ident_before(head, head.len()).is_some_and(|n| names.contains(&n));
            let by_statement = !word_positions(statement_before(&masked, dot), &ty).is_empty();
            if by_name || by_statement {
                lines.push(line_of(&masked, dot));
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
    //
    // 掃き出し（#1920）も同じ 3 つで見る。あちらは**テストが送っていない**項目を相手にする
    // ので、中身を空にしても「送った項目が残っていない」型の検査には掛からない——
    // `SweptTempDir` を持つテストが緑のまま、実ごみ箱に残骸が戻る。
    for name in [
        "struct Recycled",
        "impl Drop for Recycled",
        "restore_items(",
        "struct SweptTempDir",
        "impl Drop for SweptTempDir",
        "restore_items_deleted_under(",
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
    let ty = real_fs_type();
    let [trash, partial] = banned_calls();
    let permanent = format!("{}{}", "delete_items_permanently", "(");
    // 公開の構築形を**全部**並べる。1 つでも落とすと、その入口だけ検査が黙る。
    let new = format!("{ty}::new()");
    let default = format!("{ty}::default()");
    let with_encoding = format!("{ty}::with_zip_encoding(enc.clone())");
    let with_code_page = format!("{ty}::with_zip_code_page(65001)");

    let cases: [(&str, String, usize); 19] = [
        (
            "`new()` による構築",
            format!("let fs = {new};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "`default()` による構築",
            format!("let fs = {default};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "`with_zip_encoding(...)` による構築（レビュー再指摘）",
            format!("let fs = {with_encoding};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "`with_zip_code_page(...)` による構築（レビュー再指摘）",
            format!("let configured = {with_code_page};\nconfigured.{trash}&[p], None);"),
            1,
        ),
        (
            "型注釈だけで構築形に型名が出ない形（`Default::default()`）",
            format!("let fs: {ty} = Default::default();\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "行をまたいだ束縛（整形で普通に起きる形）",
            format!("let fs =\n    {new};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "受け手が改行で呼び出しと分かれる形（整形で普通に起きる形）",
            format!("let configured = {with_code_page};\nconfigured\n    .{trash}&[p], None);"),
            1,
        ),
        (
            "実 FS の部分削除",
            format!("let fs = {new};\nfs.{partial}&[p], None);"),
            1,
        ),
        (
            "`mut` と型注釈つきの束縛",
            format!("let mut fs: {ty} = {new};\nfs.{trash}&[p], None);"),
            1,
        ),
        (
            "束縛せず次の行へつなぐ形",
            format!("let t = {new}\n    .{trash}&[p], None);"),
            1,
        ),
        (
            "`Arc::new` に包んでつなぐ形",
            format!("Arc::new({with_encoding}).{trash}&[p], None);"),
            1,
        ),
        (
            "引数で実 FS を受け取る形（集約先と同じ）",
            format!("fn send(fs: &{ty}, p: &[PathBuf]) {{\n    fs.{trash}p, None);\n}}"),
            1,
        ),
        (
            "引数で実 FS を値で受け取る形",
            format!("fn send(fs: {ty}, p: &[PathBuf]) {{\n    fs.{trash}p, None);\n}}"),
            1,
        ),
        (
            "別の文の `let` を実 FS と取り違えない",
            format!("let other = 1;\nsend({new});\nother.{trash}&[p], None);"),
            0,
        ),
        (
            "型名を接頭辞に持つ別の型（語の境界）",
            format!("let fs = {ty}Mock::new();\nfs.{trash}&[p], None);"),
            0,
        ),
        (
            "実 FS の恒久削除",
            format!("let fs = {new};\nfs.{permanent}&[p], None);"),
            0,
        ),
        (
            "別の FS への削除（同じファイルが実 FS を作っていても巻き込まない）",
            format!("let fs = SftpFileSystem::new();\nlet local = {new};\nfs.{trash}&[p], None);"),
            0,
        ),
        (
            "コメント中の言及",
            format!("let fs = {new};\n// fs.{trash});"),
            0,
        ),
        (
            "文字列リテラル中の言及",
            format!("let fs = {new};\nlet msg = \"fs.{trash})\";"),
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
    let two = format!("let fs = {new};\nfs.{trash}a);\nfs.{trash}b);\n");
    assert_eq!(offending_lines(&two), vec![2, 3]);
}
