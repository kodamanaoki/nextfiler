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
//! # 掃き出しは選べないこと（#1929）
//!
//! 上の規則が縛れるのは「テストが自分で書いたごみ箱送り」だけで、**被テストの内部**で起きる
//! ごみ箱送り（FS 跨ぎ move の出所削除）には届かない。そちらは `recycle_bin::temp_dir` の
//! 掃き出しが受け持つが、#1920 ではそれを**別の関数で opt-in**にしていた——素の一時
//! ディレクトリを選んだテストは掃き出されず、走査も下の
//! [`the_sanctioned_guard_is_alive`] も反応しないまま残骸が単調に増える。#1920 自身が
//! その形で 149 件まで進んでいた。
//!
//! いま集約先が配る入口は 1 つで、返るのは常に掃き出す型である。**その状態を機械で保つ**のが
//! [`the_sanctioned_guard_is_alive`] の後半で、集約先が「掃き出さない一時ディレクトリ」を
//! 公開していないことを見る。名前で 1 つずつ数えるのではなく、**外から選べる入口を全部集めて**
//! 戻り値の綴りを検査するので、`temp_dir` を素の型へ戻しても・素の型を返す 2 本目を足しても、
//! どちらも赤くなる。可視性は `syn` の AST で見る——字句で `pub fn` を探す形は `pub(crate)` の
//! 2 本目を素通しした（#1916 が同じ理由で踏んだ穴）。型の別名も辿るが、**地図の鍵には
//! モジュール経路が要る**：識別子だけを鍵にすると別スコープの同名が上書きし合い、`mod tests`
//! の `type D = SweptTempDir;` が top-level の `type D = tempfile::TempDir;` を消して門番が
//! 緑になる（実測。どちらも PR#1931 のレビュー指摘）。
//!
//! **縛れているのは集約先が配る入口だけ**である。素の `tempfile::tempdir()` を呼ぶ経路には
//! 届かない（`src/tests/recycle_bin.rs` の「それでも残る穴」）。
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
use std::collections::{BTreeMap, BTreeSet};
use syn::visit::Visit;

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

/// 掃き出しを持つ一時ディレクトリの型名。
const SWEPT_TYPE: &str = "SweptTempDir";

/// 一時ディレクトリの型を名乗る目印。`SWEPT_TYPE` もこれを含む。
const TEMP_DIR_TYPE: &str = "TempDir";

/// 型に現れる識別子を `::` でつないだ綴り（`tempfile::TempDir` → `tempfile::TempDir`）。
///
/// `syn` の `printing` は `quote` を要求するので、**識別子だけを拾って組み直す**。参照や
/// ジェネリクスに包まれた形は綴りが崩れるが、崩れるのは既に違反の側だけである。
fn type_spelling(ty: &syn::Type) -> String {
    struct Idents(Vec<String>);
    impl<'ast> Visit<'ast> for Idents {
        fn visit_ident(&mut self, node: &'ast syn::Ident) {
            self.0.push(node.to_string());
        }
    }
    let mut idents = Idents(Vec::new());
    idents.visit_type(ty);
    idents.0.join("::")
}

/// モジュールの経路。ファイル直下は空。
type Scope = Vec<String>;

/// `scope` に居るコードが書いた経路 `segments` が指しうるモジュールを、確からしい順に並べる。
///
/// **経路は現在位置からの相対で書かれる**（レビュー P2）。`super::D` を root からの
/// `["super"]` として引くと当たらず、掃き出さない公開の入口が門番を通り抜ける。
///
/// - `crate::…` — **走査が見ているのは 1 ファイルだけ**なので、クレートの根からの経路は
///   このファイルの外を通る（`crate::tests::recycle_bin::inner::D`）。先頭から順に切り詰めて、
///   このファイルの中のモジュールに当たるところを長い方から探す
/// - `self::…` — 現在位置の下
/// - `super::…` — `super` の数だけ外へ出た位置の下。根を越えたら候補なし
/// - それ以外 — 現在位置の下から外へ 1 段ずつ、最後は根から。`mod inner` が自分の下にあっても
///   兄弟の位置にあっても同じ 1 つで拾える
fn relative_scopes(scope: &[String], segments: &[String]) -> Vec<Scope> {
    match segments.first().map(String::as_str) {
        Some("crate") => {
            let rest = &segments[1..];
            (0..=rest.len()).map(|skip| rest[skip..].to_vec()).collect()
        }
        Some("self") => {
            let mut at = scope.to_vec();
            at.extend_from_slice(&segments[1..]);
            vec![at]
        }
        Some("super") => {
            let ups = segments.iter().take_while(|s| *s == "super").count();
            if ups > scope.len() {
                return Vec::new();
            }
            let mut at = scope[..scope.len() - ups].to_vec();
            at.extend_from_slice(&segments[ups..]);
            vec![at]
        }
        _ => {
            let mut candidates = Vec::new();
            let mut base = scope.to_vec();
            loop {
                let mut candidate = base.clone();
                candidate.extend_from_slice(segments);
                candidates.push(candidate);
                if base.is_empty() {
                    break;
                }
                base.pop();
            }
            candidates
        }
    }
}

/// 型に付いた別名（(モジュール経路, 別名) → 1 段解決した綴り）。
///
/// **別名を挟めば綴りの検査は素通しできる。** 許可リストを名前の形で書くと入口が 1 つ増える
/// たびに黙る（#1663）ので、別名は辿って**解決後の綴り**に直す。逆向き
/// （`type X = SweptTempDir;`）も同じ経路で解けるので、正当な別名を違反に挙げることもない。
///
/// # 集めるのは 3 種類、絞り込みはしない
///
/// - `type PlainDir = tempfile::TempDir;`（`ItemType`）
/// - `use tempfile::TempDir as PlainDir;`（`ItemUse` の `Rename`。**`ItemType` では拾えない**）
/// - `use inner::D;`（`Name`。別名を作らないが、**別のモジュールで定義した別名の持ち込み**に
///   なるので経路つきで控える）
///
/// **「一時ディレクトリを指すものだけ」に絞ってはいけない。** 絞ると多段の別名
/// （`type Plain = tempfile::TempDir; type Indirect = Plain;`）の 2 段目が地図に入らず、
/// `Indirect` を返す入口が丸ごと消える（PR#1931 レビュー P2）。
///
/// # 鍵にモジュール経路が要る
///
/// 識別子だけを鍵にすると、**別スコープの同名が上書きし合う**。top-level の
/// `type D = tempfile::TempDir;` を `mod tests` の `type D = SweptTempDir;` が置き換えると、
/// `D` を返す公開の入口が「掃き出す型を返している」と誤認されて門番が緑になる（同じくレビュー
/// P2）。**「多めに拾う側の誤りは赤くなるだけ」はスコープを潰した地図では成り立たない**
/// ——潰した時点で、少なく拾う側へ倒れる経路ができている。
///
/// [解決](TypeAliases::resolve)は入口と同じスコープから外側へ辿る。
#[derive(Default)]
struct TypeAliases {
    by_scope: BTreeMap<(Scope, String), String>,
    /// 収集中の位置。
    scope: Scope,
}

impl TypeAliases {
    /// `scope` から見た `spelled` を、別名を辿り切った綴りに直す。
    ///
    /// **輪を踏んでも止まる**（`type A = B; type B = A;`）。訪れた綴りを覚えて、2 度目で抜ける。
    fn resolve(&self, scope: &[String], spelled: &str) -> String {
        self.resolve_guarded(scope, spelled, &mut BTreeSet::new())
    }

    /// [`resolve`](TypeAliases::resolve) の本体。
    ///
    /// `visiting` は[最後の手](TypeAliases::any_temp_dir)がいま解決中の名前。**その手の中から
    /// ここへ戻ってくる**ので再入を止める必要があるが、**一律に止めてはいけない**——多段の
    /// 別名の途中が glob 由来だと、そこで解決が止まって素の型の候補が脱落する（レビュー P2）。
    /// 止めるのは**同じ名前への**再入だけにする。
    fn resolve_guarded(
        &self,
        scope: &[String],
        spelled: &str,
        visiting: &mut BTreeSet<String>,
    ) -> String {
        let mut current = spelled.to_string();
        let mut seen = BTreeSet::new();
        while seen.insert(current.clone()) {
            match self.lookup_guarded(scope, &current, visiting) {
                Some(next) => current = next,
                None => break,
            }
        }
        current
    }

    /// `scope` から見える `name` の中身。
    ///
    /// **経路の無い名前**は、自分のスコープから外側へ 1 段ずつ辿る（Rust の見え方に一番近い）。
    /// **経路つきの名前**は[現在位置から正規化](relative_scopes)して引く。
    ///
    /// どちらも外したときだけ、最後の手として「どこかのスコープにある同名のうち一時
    /// ディレクトリを指すもの」へ倒す。`use inner::*;` のように綴りから経路が決まらない形と、
    /// このファイルの外を指す `crate::…` のためのもので、**赤くなる側へ倒す**（掃き出す型を
    /// 返せと言われるだけ）。スコープで解けた回はここまで来ないので、別スコープの同名を
    /// 取り違えることはない（レビュー P2）。
    fn lookup_guarded(
        &self,
        scope: &[String],
        name: &str,
        visiting: &mut BTreeSet<String>,
    ) -> Option<String> {
        let Some((path, ident)) = name.rsplit_once("::") else {
            let mut at = scope.to_vec();
            loop {
                if let Some(found) = self.by_scope.get(&(at.clone(), name.to_string())) {
                    return Some(found.clone());
                }
                if at.is_empty() {
                    break;
                }
                at.pop();
            }
            return self.any_temp_dir(name, visiting);
        };

        let segments: Scope = path.split("::").map(str::to_string).collect();
        for candidate in relative_scopes(scope, &segments) {
            if let Some(found) = self.by_scope.get(&(candidate, ident.to_string())) {
                return Some(found.clone());
            }
        }
        self.any_temp_dir(ident, visiting)
    }

    /// スコープを問わず `name` を名乗る別名のうち、一時ディレクトリを指すもの。
    ///
    /// **候補は「その別名が書かれたスコープから」辿り切ってから見る。** 右辺の綴りだけで
    /// 絞ると多段の別名が候補から落ちる——`mod b { type Plain = tempfile::TempDir;
    /// type D = Plain; }` の `D` は右辺が `Plain` なので `TempDir` を含まず、同名の
    /// `mod a { type D = SweptTempDir; }` だけが残って入口を安全と誤認する（レビュー P2）。
    ///
    /// **掃き出さない候補があればそちらを返す。** 最初に見つかった 1 件で済ませると、同じ名前で
    /// 掃き出す型と素の型が並んだときに `BTreeMap` の順で安全な方を拾う。**「最後の手は
    /// 赤くなる側へ倒す」は、候補を 1 件だけ選んだ時点で成り立たない**（同じくレビュー P2）。
    ///
    /// **再入は「同じ名前へ」だけ止める。** 候補の解決からここへ戻ってくるので止める必要は
    /// あるが、`last_resort` のような一律の無効化にすると、多段の別名の途中が glob 由来の
    /// ときに解決が止まり、素の型の候補がまた脱落する（レビュー P2）。`visiting` に名前を
    /// 積んで、その名前だけを外す。
    fn any_temp_dir(&self, name: &str, visiting: &mut BTreeSet<String>) -> Option<String> {
        if !visiting.insert(name.to_string()) {
            return None;
        }
        // 走査中に `self` を借りたまま解決へ入らないよう、先に控えを取る。
        let entries: Vec<(Scope, String)> = self
            .by_scope
            .iter()
            .filter(|((_, key), _)| key == name)
            .map(|((scope, _), value)| (scope.clone(), value.clone()))
            .collect();
        let candidates: Vec<String> = entries
            .into_iter()
            .map(|(scope, value)| self.resolve_guarded(&scope, &value, visiting))
            .filter(|resolved| resolved.contains(TEMP_DIR_TYPE))
            .collect();
        visiting.remove(name);

        candidates
            .iter()
            .find(|resolved| !resolved.contains(SWEPT_TYPE))
            .or(candidates.first())
            .cloned()
    }

    /// `use` の木を辿る。`prefix` はここまでの経路。
    fn collect_use(&mut self, tree: &syn::UseTree, prefix: &[String]) {
        match tree {
            syn::UseTree::Path(path) => {
                let mut next = prefix.to_vec();
                next.push(path.ident.to_string());
                self.collect_use(&path.tree, &next);
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    self.collect_use(item, prefix);
                }
            }
            syn::UseTree::Rename(rename) => {
                let mut full = prefix.to_vec();
                full.push(rename.ident.to_string());
                self.record(rename.rename.to_string(), full.join("::"));
            }
            syn::UseTree::Name(name) => {
                let mut full = prefix.to_vec();
                full.push(name.ident.to_string());
                self.record(name.ident.to_string(), full.join("::"));
            }
            // `*` は何が入ってくるか綴りから決まらない。`lookup` の 3 つ目が受け持つ。
            syn::UseTree::Glob(_) => {}
        }
    }

    fn record(&mut self, name: String, spelled: String) {
        // 自分自身へ解決する形（`use tempfile::TempDir;` の `TempDir`）は輪になるだけなので
        // 入れない。`resolve` は輪でも止まるが、地図に置く意味が無い。
        if name != spelled {
            self.by_scope.insert((self.scope.clone(), name), spelled);
        }
    }
}

impl<'ast> Visit<'ast> for TypeAliases {
    fn visit_item_type(&mut self, node: &'ast syn::ItemType) {
        self.record(node.ident.to_string(), type_spelling(&node.ty));
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        self.collect_use(&node.tree, &[]);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        // 非公開モジュールの中も集める。入口として数えないだけで、**そこに在る別名は
        // 別スコープの同名として区別しておく**必要がある（区別しないと上書きし合う）。
        self.scope.push(node.ident.to_string());
        syn::visit::visit_item_mod(self, node);
        self.scope.pop();
    }

    fn visit_block(&mut self, _node: &'ast syn::Block) {
        // 関数の中の `type` / `use` は署名からは使えない。拾うと、同じモジュールの別名を
        // 上書きする側にしかならない。
    }
}

/// 集約先が**外から選べる形で**配っている一時ディレクトリの、戻り値の綴り。
///
/// **名前で 1 つずつ数えない。** 「`temp_dir` が掃き出す型を返すこと」だけを見ると、素の型を
/// 返す 2 本目の入口を足された回に黙る——それは #1929 で外した opt-in がそのまま戻る形である。
/// 配る入口を全部集めて綴りを検査すれば、どちらの戻り方も同じ 1 つで拾える。
///
/// # 「外から選べる」の判定（#1916 と同じ 2 つの罠）
///
/// 字句で `pub fn` を探す形は狭すぎる。**少なく拾う側の誤りは黙って緩む**ので、実際の AST の
/// 可視性で見る:
///
/// - `Visibility::Public` だけだと `pub(crate)` / `pub(super)` / `pub(in …)` が漏れる。
///   `temp_dir()` の呼び出しは 1 か所を除いて同じクレートの中なので、`pub(crate)` の 2 本目は
///   **ほぼ全部の呼び出し側から普通に選べる完全な opt-in の入口**になる。
/// - `Visibility::Inherited` を一律 private と見なすと、**trait impl のメソッドが漏れる**。
///   trait impl に可視性修飾は構文として書けず常に `Inherited` になるが、公開 trait の実装なら
///   trait が見えるところから呼べる。
///
/// 非公開モジュールの中は辿らない。外のファイルからは選べないので入口ではない
/// （集約先の `#[cfg(test)] mod tests` がこれに当たる）。
fn public_temp_dir_returns(code: &str) -> Vec<String> {
    let ast = syn::parse_file(code).expect("集約先を Rust として解析できること");
    let mut aliases = TypeAliases::default();
    aliases.visit_file(&ast);
    let mut factories = TempDirFactories {
        aliases,
        returns: Vec::new(),
        in_trait_impl: false,
        scope: Scope::new(),
    };
    factories.visit_file(&ast);
    factories.returns
}

struct TempDirFactories {
    /// このファイルに現れる型の別名。
    aliases: TypeAliases,
    returns: Vec<String>,
    /// いま辿っている `impl` が trait impl か。
    in_trait_impl: bool,
    /// いま辿っているモジュールの経路。別名を**この位置から**解決する。
    scope: Scope,
}

impl TempDirFactories {
    /// 戻り値が一時ディレクトリなら、**別名を辿り切った**綴りを控える。
    fn record(&mut self, output: &syn::ReturnType) {
        let syn::ReturnType::Type(_, ty) = output else {
            return;
        };
        let resolved = self.aliases.resolve(&self.scope, &type_spelling(ty));
        if resolved.contains(TEMP_DIR_TYPE) {
            self.returns.push(resolved);
        }
    }
}

impl<'ast> Visit<'ast> for TempDirFactories {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        syn::visit::visit_item_fn(self, node);
        if matches!(node.vis, syn::Visibility::Inherited) {
            return;
        }
        self.record(&node.sig.output);
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        // 入れ子の `impl`（関数本体の中など）から戻れるよう、退避して復元する。
        let outer = self.in_trait_impl;
        self.in_trait_impl = node.trait_.is_some();
        syn::visit::visit_item_impl(self, node);
        self.in_trait_impl = outer;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        syn::visit::visit_impl_item_fn(self, node);
        if matches!(node.vis, syn::Visibility::Inherited) && !self.in_trait_impl {
            return;
        }
        self.record(&node.sig.output);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if matches!(node.vis, syn::Visibility::Inherited) {
            return;
        }
        self.scope.push(node.ident.to_string());
        syn::visit::visit_item_mod(self, node);
        self.scope.pop();
    }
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
    // 「送る入口」「drop で回収する」「回収を実際に呼ぶ」の 3 つが揃って初めて機構になる。
    //
    // 掃き出し（#1920）も同じ 3 つで見る。あちらは**テストが送っていない**項目を相手にする
    // ので、中身を空にしても「送った項目が残っていない」型の検査には掛からない——
    // `SweptTempDir` を持つテストが緑のまま、実ごみ箱に残骸が戻る。
    //
    // 3 つ目の綴りは #1922 で変わった。回収は `undelete` verb（`restore_items`）ではなく
    // `$R`/`$I` の直接削除で、掃き出しは選ぶ側（`items_deleted_under`）と消す側
    // （`purge_recycled`）に分かれている。**両方を名指しする**——選ぶだけで消さない実装は、
    // 「送った項目が残っていない」型の検査を素通りしないが、掃き出しの側は緑のまま通る。
    //
    // 4 つ目に「素で数える側」（`paired_metadata_names`）が要る（#1953）。シェルの列挙は
    // `$I` を掴まれた項目を**丸ごと落とす**ので、選ぶ側だけでは「掃くものが無かった」と
    // 区別が付かず、目印の一時ディレクトリごと撤去してしまう——そうなっても上の 3 つは
    // 揃ったままで、ここまでの検査は全部緑で通る。
    //
    // 5 つ目は「消せなかった `$I` を書き留めて拾い直す側」（`purge_and_note` /
    // `retry_noted_metadata`）である（#1969）。孤立した `$I` は**どの列挙にも出ない**ので、
    // 書き留める側を落としても上の 4 つは揃ったまま——ごみ箱に「開いても戻せない項目」が
    // 恒久的に残り、検査は全部緑で通る。**書く側と読む側の両方を名指しする**（片方だけだと、
    // 書くが読まない／読むが書かない実装が素通りする）。
    for name in [
        "struct Recycled",
        "impl Drop for Recycled",
        "purge_recycled(",
        "struct SweptTempDir",
        "impl Drop for SweptTempDir",
        "items_deleted_under(",
        "paired_metadata_names(",
        "purge_and_note(",
        "retry_noted_metadata(",
    ] {
        assert!(
            code.contains(name),
            "{OWNER} の実装に `{name}` が見当たらない。集約先が空振りしている"
        );
    }

    // **書き留めを迂回できないこと**（#1969）。孤立した `$I` は**どの列挙にも出ない**ので、
    // `purge_recycled` を直に呼んで残存を書き留めそこねると二度と拾えない。しかも掃き出し側
    // （`sweep_bin_complaint`）の呼び出しは**テストで縛れない**——`$I` を掴むとシェルが項目
    // ごと隠すため、失敗を注入できるのは `Recycled` の経路だけである。**そこだけ本数で縛る。**
    //
    // 数えるのは `mod tests` より前だけ。テストは `purge_recycled` の契約（戻り値が `$I` へ
    // 移ること）を直に測るので、あちらの呼び出しは正しい形である。
    let production = &code[..code.find("mod tests {").unwrap_or(code.len())];
    for (name, want, why) in [
        (
            "purge_recycled(",
            2,
            "定義と `purge_and_note` からの 1 回だけのはず。増えていれば書き留めを迂回する経路が生えている",
        ),
        (
            "purge_and_note(",
            3,
            "定義と `Recycled::drop` / `sweep_bin_complaint` の 2 か所のはず。減っていればどちらかが書き留めなくなっている",
        ),
        // **掃除役の `Once` へ関門の外から入れないこと**（#1980）。`Once` を握ったまま
        // `ENUM_GATE` を待つ経路が 1 本でも生えると、`write` を握って `Once` を待つ側と
        // 噛み合って `temp_dir()` が全部止まる——落ちた回の残骸が `%TEMP%` に在るときだけ
        // 出るので、普段は緑のまま通る。`once_behind_the_gate` が関門の内側で走らせる
        // ことは `the_reaper_runs_behind_the_shared_gate` が見ているが、**あちらを迂回して
        // 直に `call_once` する経路**は本数でしか縛れない。
        //
        // 上の `contains` の表には足さない——あちらは `mod tests` まで含めて見るので、
        // 試験の側の呼び出し 1 本で名前が生き残る（製品側から消えても緑）。**製品側の
        // スライスで数える**ことで「在ること」と「迂回が無いこと」を同時に固定する。
        (
            "once_behind_the_gate(",
            2,
            "定義と `reap_orphans_once` からの 1 回だけのはず。0 なら関門の内側で走らせる段が消えている",
        ),
        (
            "call_once(",
            1,
            "`once_behind_the_gate` の 1 か所だけのはず。増えていれば関門の外から `Once` へ入る経路が生えている",
        ),
    ] {
        assert_eq!(
            production.matches(name).count(),
            want,
            "{OWNER} の `{name}` の本数が変わっている（{why}）"
        );
    }

    // **掃き出しを opt-in へ戻せないこと**（#1929）。集約先が配る一時ディレクトリは全部が
    // 掃き出す型でなければならない——素の型を返す入口が 1 本でも在れば、それを選んだテストの
    // 残骸は誰にも拾われず、ここまでの検査は全部緑のまま通る。
    //
    // **こちらは `masked` ではなく素の本文を渡す。** `syn` は自分でコメントと文字列を扱うので、
    // 空白へ潰した本文を渡すと解析そのものが壊れる。
    let returns = public_temp_dir_returns(&src);
    assert!(
        !returns.is_empty(),
        "{OWNER} が一時ディレクトリを配っていない。入口が移動したならこの検査を更新すること"
    );
    let plain: Vec<&String> = returns.iter().filter(|r| !r.contains(SWEPT_TYPE)).collect();
    assert!(
        plain.is_empty(),
        "{OWNER} が掃き出さない一時ディレクトリを公開している（#1929 の opt-in が戻っている）: \
         {plain:?}\n\
         被テストの内部で起きるごみ箱送りは走査で縛れないので、選べる形にすると\
         選び損ねた回が黙って残骸を増やす。"
    );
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

/// 「掃き出さない入口が無い」を見る側の固定テスト（#1929）。
///
/// この検査も「違反ゼロ」を主張するだけなので、集め方を壊しても本体は緑のまま通る。
/// **拾うべき形を拾うこと**と**拾ってはいけない形を拾わないこと**の両方を組み立てた入力で
/// 固定する。とくに `pub` でない入口を拾ってしまうと、集約先の中だけで使う素の
/// `marked_temp_dir` が違反に化けて、検査が使い物にならなくなる。
///
/// **可視性の 3 形と別名を並べる。** 一度は字句で `pub fn` を探していたが、それだと
/// `pub(crate)` の 2 本目を素通しした（PR レビューの指摘）。**少なく拾う側の誤りは黙って
/// 緩む**ので、漏れた形をここへ入れて固定する。
#[test]
fn the_factory_check_separates_the_swept_type_from_the_plain_one() {
    let swept = SWEPT_TYPE.to_string();
    let plain = format!("{}{}", "tempfile::", "TempDir");

    let cases: [(&str, String, Vec<String>); 29] = [
        (
            "掃き出す型を返す公開の入口",
            format!("pub fn temp_dir() -> {swept} {{\n    todo!()\n}}"),
            vec![swept.clone()],
        ),
        (
            "素の型へ戻された公開の入口（#1929 の opt-in の復活）",
            format!("pub fn temp_dir() -> {plain} {{\n    todo!()\n}}"),
            vec![plain.clone()],
        ),
        (
            "素の型を返す 2 本目を足した形（名前で数えると見落とす）",
            format!(
                "pub fn temp_dir() -> {swept} {{\n    todo!()\n}}\n\
                 pub fn plain_temp_dir() -> {plain} {{\n    todo!()\n}}"
            ),
            vec![swept.clone(), plain.clone()],
        ),
        (
            "`pub(crate)` の 2 本目（呼び出し側はほぼ全部同じクレートの中にある）",
            format!("pub(crate) fn plain_temp_dir() -> {plain} {{\n    todo!()\n}}"),
            vec![plain.clone()],
        ),
        (
            "`pub(super)` の 2 本目",
            format!("pub(super) fn plain_temp_dir() -> {plain} {{\n    todo!()\n}}"),
            vec![plain.clone()],
        ),
        (
            "trait impl のメソッド（可視性修飾を構文として書けず常に Inherited）",
            format!(
                "impl MakeDir for Factory {{\n    fn make(&self) -> {plain} {{\n        todo!()\n    }}\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "inherent impl の非公開メソッド",
            format!(
                "impl Factory {{\n    fn make(&self) -> {plain} {{\n        todo!()\n    }}\n}}"
            ),
            Vec::new(),
        ),
        (
            "型エイリアスで綴りを隠した形",
            format!(
                "pub type PlainDir = {plain};\n\
                 pub fn plain_temp_dir() -> PlainDir {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "`use … as` で綴りを隠した形（`ItemType` では拾えない。レビュー P2）",
            format!(
                "use {plain} as PlainDir;\n\
                 pub fn plain_temp_dir() -> PlainDir {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "`use` のグループの中の別名",
            format!(
                "use tempfile::{{Builder, {} as PlainDir}};\n\
                 pub fn plain_temp_dir() -> PlainDir {{\n    todo!()\n}}",
                TEMP_DIR_TYPE
            ),
            vec![plain.clone()],
        ),
        (
            "多段の別名（1 段目で絞ると 2 段目が地図から落ちる。レビュー P2）",
            format!(
                "type Plain = {plain};\n\
                 type Indirect = Plain;\n\
                 pub fn plain_temp_dir() -> Indirect {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "輪になった別名（解決が止まること）",
            "type A = B;\ntype B = A;\npub fn f() -> A {\n    todo!()\n}".to_string(),
            Vec::new(),
        ),
        (
            "非公開モジュールの同名の別名が外側を上書きしない（レビュー P2）",
            format!(
                "type D = {plain};\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}\n\
                 mod tests {{\n    type D = {swept};\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "外側の別名が内側からも見える（スコープを外へ辿る）",
            format!(
                "type D = {plain};\n\
                 pub mod inner {{\n    pub fn plain_temp_dir() -> D {{\n        todo!()\n    }}\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "別のモジュールの別名を `use` で持ち込む形（経路つきで引く）",
            format!(
                "mod inner {{\n    pub type D = {plain};\n}}\n\
                 use inner::D;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "`use inner::*;`（経路が辿れないので赤くなる側へ倒す）",
            format!(
                "mod inner {{\n    pub type D = {plain};\n}}\n\
                 use inner::*;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "`super::` の相対経路（root からの `[\"super\"]` として引くと当たらない）",
            format!(
                "pub type D = {plain};\n\
                 pub mod inner {{\n    pub fn plain_temp_dir() -> super::D {{\n        todo!()\n    }}\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "`super::super::` で 2 段外へ",
            format!(
                "pub type D = {plain};\n\
                 pub mod a {{\n    pub mod b {{\n        pub fn plain_temp_dir() -> super::super::D {{\n            todo!()\n        }}\n    }}\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "`self::` の相対経路",
            format!(
                "pub type D = {plain};\n\
                 pub fn plain_temp_dir() -> self::D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "このファイルの外を指す `crate::` 経路（先頭を切り詰めて中のモジュールに当てる）",
            format!(
                "pub type D = {swept};\n\
                 pub mod inner {{\n    pub type D = {plain};\n}}\n\
                 pub fn plain_temp_dir() -> crate::tests::recycle_bin::inner::D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "スコープで解けず、同名に掃き出す型と素の型が並ぶ形（素の型へ倒す）",
            format!(
                "mod a {{\n    pub type D = {swept};\n}}\n\
                 mod b {{\n    pub type D = {plain};\n}}\n\
                 use b::*;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "同じ形で素の型側が多段の別名（候補も辿り切ってから見る）",
            format!(
                "mod a {{\n    pub type D = {swept};\n}}\n\
                 mod b {{\n    pub type Plain = {plain};\n    pub type D = Plain;\n}}\n\
                 use b::*;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "同じ形で多段の途中が glob 由来（再入を一律に止めると候補が脱落する）",
            format!(
                "mod a {{\n    pub type D = {swept};\n}}\n\
                 mod c {{\n    pub type Plain = {plain};\n}}\n\
                 mod b {{\n    use super::c::*;\n    pub type D = Plain;\n}}\n\
                 use b::*;\n\
                 pub fn plain_temp_dir() -> D {{\n    todo!()\n}}"
            ),
            vec![plain.clone()],
        ),
        (
            "関数の中の別名は署名から使えないので集めない",
            format!(
                "type D = {swept};\n\
                 pub fn temp_dir() -> D {{\n    type D = {plain};\n    todo!()\n}}"
            ),
            vec![swept.clone()],
        ),
        (
            "掃き出す型の別名（正当な形を違反に挙げない）",
            format!(
                "pub type Swept = {swept};\n\
                 pub fn temp_dir() -> Swept {{\n    todo!()\n}}"
            ),
            vec![swept.clone()],
        ),
        (
            "公開していない入口（集約先の中だけで使う素の一時ディレクトリ）",
            format!("fn marked_temp_dir() -> {plain} {{\n    todo!()\n}}"),
            Vec::new(),
        ),
        (
            "非公開モジュールの中（外のファイルからは選べない）",
            format!(
                "mod tests {{\n    pub fn plain_temp_dir() -> {plain} {{\n        todo!()\n    }}\n}}"
            ),
            Vec::new(),
        ),
        (
            "一時ディレクトリを返さない公開関数",
            "impl Factory {\n    pub fn path(&self) -> &Path {\n        self.temp.path()\n    }\n}"
                .to_string(),
            Vec::new(),
        ),
        (
            "コメントと文字列リテラル中の言及（`syn` が構文として除く）",
            format!(
                "// pub fn plain_temp_dir() -> {plain} {{}}\n\
                 pub fn describe() -> &'static str {{\n    \
                 \"pub fn plain_temp_dir() -> {plain}\"\n}}"
            ),
            Vec::new(),
        ),
    ];

    for (name, src, expected) in cases {
        assert_eq!(
            public_temp_dir_returns(&src),
            expected,
            "{name}: 集めた戻り値が期待と違う（入力: {src}）"
        );
    }
}
