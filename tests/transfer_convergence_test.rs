//! 転送ジョブを**投入する場所**を数え、合流点を通らない経路の一覧を固定する（#1916）。
//!
//! 操作前の確認（#1484）・無人モード（#1448）・タグ追従（#1319）・完了一覧（#1904）は、
//! どれも転送の合流点 `FileOperationController::submit_transfer_with_policy` に置いてある。
//! 「入口ごとに置くと入口を足すたびに取りこぼしが再発する」（#1672）を避けるための形で、
//! メニュー / キー・内部 / 外部 D&D・貼り付け・登録フォルダー・#1412・#1904 の再試行は
//! 全部そこへ合流する。
//!
//! **ところが「合流点は 1 つ」ではなかった。** #1484 は同期（#940）が通らないことを docs に
//! 書いて済ませたが、#1916 で投入地点を数え直すと**通らない経路は 3 本**あり、うち複製は
//! docs にも書かれていなかった（→ #1924）。合流点に次の門番を足す人が、その 3 本を見ないまま
//! 足すと、同じ設定が経路ごとに違う意味を持つ。
//!
//! だからここでは**例外の集合そのものを固定する**。4 本目が生えたらテストが赤くなるので、
//! 「一覧へ足す」か「合流点へ寄せる」かを決めてからでないと通らない。決めた理由は
//! `submit_transfer_with_policy` の doc（一覧の表）と、各例外の投入地点のコメントにある。
//!
//! # なぜ実際の Rust パーサーを使うか
//!
//! `grep` だと doc コメントの中の `request_copy_items` まで数えてしまい、逆に呼び出しが
//! 複数行へ折れた形は「関数名を持つ行」と「呼び出しの行」がずれる。囲っている関数を知る
//! 必要もある——例外は「このファイル」ではなく「この関数」の粒度で決めているからで、同じ
//! ファイルの別の関数から直に投げられたら赤にしたい。`syn` の AST なら両方が同時に取れる
//! （#1763 と同じ判断。あちらは行ベースが複数行ヘッダーで空振りした）。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// 検査対象。`JobManager` の `request_*` を呼ぶ場所はすべてこの下にある。
const SRC_DIR: &str = "src";

/// 「転送を投入する」と見なす `JobManager` のメソッド。
///
/// **新しい場所へ実体を作る（＝出所と別の宛先を持つ）ものだけ**を載せる。載せる / 載せないは
/// 合流点の主張が及ぶ範囲そのものなので、足すときは理由をここへ書くこと。
///
/// - `request_restore_items` / `request_restore_all_items`（ごみ箱からの復元）は載せない。
///   宛先は「元あった場所」で、利用者が選ぶ新しい宛先を持たない。運ぶ先を訊く意味が無いので
///   「転送の合流点」の主張がそもそも及ばない。
/// - `request_compress_items` / `request_extract_items` も載せない。どちらも実行前に宛先入力
///   ダイアログが必ず出て、それが承認を兼ねる（`configuration.md` 1.19 の扱い）。
const TRANSFER_REQUESTS: [&str; 4] = [
    "request_copy_items",
    "request_move_items",
    "request_duplicate_items",
    "request_sync_apply",
];

/// 転送を投入してよい `(ファイル, 囲っている関数, メソッド)` の全体。
///
/// 先頭の 2 行が**合流点**で、残りが**合流点を通らない例外**。理由は各投入地点のコメントに
/// 書いてあるので、ここには置かない（2 か所に書くと片方だけ古くなる）。
const ALLOWED_SUBMISSIONS: [(&str, &str, &str); 8] = [
    // 合流点（#1484）。利用者が起こすコピー / 移動はすべてここへ来る。
    (
        "src/presentation/windows/window_state/file_operation_controller/operations.rs",
        "submit_transfer_with_policy",
        "request_copy_items",
    ),
    (
        "src/presentation/windows/window_state/file_operation_controller/operations.rs",
        "submit_transfer_with_policy",
        "request_move_items",
    ),
    // 例外 1: 複製（#1427）。宛先がカレント固定の別コマンド。未決（#1924）。
    (
        "src/presentation/windows/window_state/file_operation_controller/operations.rs",
        "handle_duplicate_name_resolved",
        "request_duplicate_items",
    ),
    // 例外 2: フォルダーの同期（#940）。恒久的な例外と決めた（#1916）。
    (
        "src/presentation/windows/window_state/folder_sync_controller.rs",
        "on_scan_complete",
        "request_sync_apply",
    ),
    // 例外 3: Undo / Redo（#560）。利用者が既に一度答えた操作の巻き戻し。
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_reverse",
        "request_move_items",
    ),
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_forward",
        "request_copy_items",
    ),
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_forward",
        "request_duplicate_items",
    ),
    (
        "src/presentation/windows/window_state/undo_controller.rs",
        "submit_forward",
        "request_move_items",
    ),
];

/// 転送ジョブの投入地点が、合流点と**書き出した例外**だけであること。
#[test]
fn every_transfer_submission_is_the_convergence_point_or_a_written_exception() {
    let found = collect_submissions();
    let allowed: BTreeSet<Submission> = ALLOWED_SUBMISSIONS
        .iter()
        .map(|(file, function, method)| Submission {
            file: (*file).into(),
            function: (*function).into(),
            method: (*method).into(),
        })
        .collect();

    let unexpected: Vec<String> = found.difference(&allowed).map(Submission::render).collect();
    let missing: Vec<String> = allowed.difference(&found).map(Submission::render).collect();

    assert!(
        unexpected.is_empty(),
        "転送ジョブを直に投入する経路が増えている（#1916）。\n\
         合流点 `submit_transfer_with_policy` へ寄せるか、寄せられないなら\n\
         (1) その投入地点に理由を書き、(2) `submit_transfer_with_policy` の doc の一覧へ足し、\n\
         (3) `ALLOWED_SUBMISSIONS` へ足すこと。**合流点に置いた門番が効かない経路が増える**ので、\n\
         既存の門番（操作前の確認 #1484 / 無人モード #1448 / タグ追従 #1319 / 完了一覧 #1904）が\n\
         それぞれ要るかどうかも判断すること。\n{}",
        unexpected.join("\n")
    );
    assert!(
        missing.is_empty(),
        "`ALLOWED_SUBMISSIONS` に載っている投入地点が見つからない（#1916）。\n\
         関数名を変えた・経路を畳んだなら、`submit_transfer_with_policy` の doc の一覧と\n\
         投入地点のコメントも一緒に直すこと——**一覧だけが古くなると、次に門番を足す人が\n\
         存在しない経路を数える**。\n{}",
        missing.join("\n")
    );
}

/// 合流点が**実ツリーに実在して 1 つ**であること（#1663 の「常に真」を作らないための対）。
///
/// 上のテストは集合の一致しか見ないので、収集が 1 件も拾えていない状態でも
/// 「`ALLOWED_SUBMISSIONS` が全部 missing」という**経路が消えたように見える**赤になる。
/// ここが受け持つのはその切り分けで、拾えていなければ `left: {}` が出る。
///
/// メソッド名の綴りずれは、下の見本テスト（固定のサンプルを食わせる）が直に落ちる——実測で
/// `TRANSFER_REQUESTS` を 4 つとも誤記にすると見本が `left: []` で落ちた。ここが単独で赤に
/// なるのは、見本は通るのに**実ツリーから取りこぼしている**とき（`rust_sources` の除外条件や
/// パスの正規化が実コードを外した場合）で、それは見本では測れない。
#[test]
fn the_convergence_point_is_the_only_place_that_submits_a_plain_transfer() {
    let submitters: BTreeSet<String> = collect_submissions()
        .into_iter()
        .filter(|s| s.method == "request_copy_items" || s.method == "request_move_items")
        .filter(|s| !s.file.ends_with("undo_controller.rs"))
        .map(|s| s.function)
        .collect();

    assert_eq!(
        submitters,
        BTreeSet::from(["submit_transfer_with_policy".to_string()]),
        "素のコピー / 移動を投入するのは合流点 1 つだけ（Undo の戻し転送を除く）"
    );
}

/// **書き方の揺れで見落とさない**ことを、書き方を並べた見本で直に測る。
///
/// 実ツリーに今その形が無くても、次に足された 1 件を落とさないためにここで固定する。行ベース
/// の実装なら、複数行に折れた呼び出しか、doc コメントの偽陽性の少なくとも 1 つで落ちる。
#[test]
fn the_parser_finds_calls_regardless_of_how_they_are_written() {
    const SAMPLE: &str = r#"
        impl C {
            /// doc の中の `jm.request_copy_items(...)` は呼び出しではない。
            fn one_liner(&self) {
                jm.request_copy_items(a, b, c, d, e);
            }

            fn wrapped(&self) {
                // 呼び出しが複数行へ折れた形。
                self.jobs()
                    .request_move_items(
                        a,
                        b,
                    );
            }

            fn inside_a_closure(&self) {
                // クロージャの中でも、囲っている**関数**の名前で数える。
                with_jm(|jm| jm.request_sync_apply(plan));
            }

            fn nested_fn(&self) {
                fn inner(jm: &J) {
                    jm.request_duplicate_items(items);
                }
            }

            fn not_a_transfer(&self) {
                jm.request_restore_items(paths);
                // これも数えない（名前が似ているだけの別メソッド）。
                jm.request_copy_items_later(a);
            }
        }
    "#;

    let found: Vec<String> = parse_submissions(SAMPLE, Path::new("sample.rs"))
        .into_iter()
        .map(|s| format!("{}:{}", s.function, s.method))
        .collect();

    assert_eq!(
        found,
        vec![
            "inner:request_duplicate_items",
            "inside_a_closure:request_sync_apply",
            "one_liner:request_copy_items",
            "wrapped:request_move_items",
        ],
        "1 行・複数行・クロージャの中・入れ子関数の 4 形を拾い、doc コメントと別名は拾わないこと"
    );
}

/// 転送の投入 1 か所。
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Submission {
    /// リポジトリルートからの相対パス（区切りは `/`）。
    file: String,
    /// 囲っている関数の名前。
    function: String,
    /// 呼んだ `request_*`。
    method: String,
}

impl Submission {
    fn render(&self) -> String {
        format!(
            "  {} の `{}` が `{}`",
            self.file, self.function, self.method
        )
    }
}

fn collect_submissions() -> BTreeSet<Submission> {
    let mut out = BTreeSet::new();
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("ソースを読めること");
        out.extend(parse_submissions(&text, &file));
    }
    out
}

/// `syn` の AST から、`TRANSFER_REQUESTS` のメソッド呼び出しを囲っている関数ごとに拾う。
///
/// **構文エラーは黙って飛ばさない。** 読めないファイルを skip すると、そのファイルに入った
/// 新しい投入地点が検査対象から消えたまま緑になる。
fn parse_submissions(text: &str, file: &Path) -> Vec<Submission> {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} を Rust として解析できない: {e}", file.display()));
    let mut visitor = SubmissionVisitor {
        file: file.display().to_string().replace('\\', "/"),
        stack: Vec::new(),
        found: Vec::new(),
    };
    visitor.visit_file(&ast);
    visitor.found.sort();
    visitor.found
}

struct SubmissionVisitor {
    file: String,
    /// 囲っている関数の名前（入れ子の分だけ積む）。
    stack: Vec<String>,
    found: Vec<Submission>,
}

impl SubmissionVisitor {
    fn in_function<F: FnOnce(&mut Self)>(&mut self, name: String, body: F) {
        self.stack.push(name);
        body(self);
        self.stack.pop();
    }
}

impl<'ast> Visit<'ast> for SubmissionVisitor {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_item_fn(v, node));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_impl_item_fn(v, node));
    }

    /// `#[cfg(test)]` のモジュールは辿らない。テストが `request_*` を直に呼ぶのは当然で、
    /// 数えると例外の一覧がテストの都合で膨らむ。**製品コードの経路だけを縛る。**
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.attrs.iter().any(is_cfg_test) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        syn::visit::visit_expr_method_call(self, node);

        if !TRANSFER_REQUESTS.iter().any(|m| node.method == m) {
            return;
        }
        // トップレベルの `const` 初期化子などに現れることは無いが、関数の外なら数えようが
        // ないので落とす（見つけたら `<関数の外>` として一覧に出て赤くなる）。
        let function = self
            .stack
            .last()
            .cloned()
            .unwrap_or_else(|| "<関数の外>".into());
        self.found.push(Submission {
            file: self.file.clone(),
            function,
            method: node.method.to_string(),
        });
    }
}

fn is_cfg_test(attr: &syn::Attribute) -> bool {
    if !attr.path().is_ident("cfg") {
        return false;
    }
    let mut found = false;
    let _ = attr.parse_nested_meta(|meta| {
        found |= meta.path.is_ident("test");
        Ok(())
    });
    found
}

/// `dir` 配下の `.rs` を全部集める。
///
/// `#[cfg(test)]` の**別ファイル**（`job_manager_test/`）も読む。中身は上の
/// `visit_item_mod` では落とせないが、そこにある呼び出しは製品コードの投入地点ではないので
/// ディレクトリ名で外す——`mod` 宣言側の属性はこのファイルからは見えないため。
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{} を読めない: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("ディレクトリ項目").path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if path.is_dir() {
            if name.ends_with("_test") || name.ends_with("_tests") {
                continue;
            }
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}
