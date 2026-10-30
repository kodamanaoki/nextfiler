//! ジョブ投入を **UI へ記帳する場所** を数え、合流点を通らない経路が生えていないことを
//! 固定する（#2018）。
//!
//! `with_job_manager_history` の doc コメントは長らく「すべてのファイル操作ジョブはここを
//! 通す」と書いていたが、実測で偽だった。ジョブ投入を UI へ記帳する 4 行
//! （`processing_tasks_count += 1` / `pending_op_labels.insert` / `update_status_bar` /
//! `refresh_progress_dialog_labels`）は本番に 3 か所あり、後ろ 2 つ（サブツリーのビュー設定
//! 適用 / Undo・Redo の投入）は同じ後始末を自前で書き写していた。畳まないと、ジョブ一覧
//! （#2019）から Undo 中とビュー設定適用中だけが消える。
//!
//! ここで数える 2 種類の記帳は次の合流点 [`FileOperationController::record_job_submission`]
//! （`src/presentation/windows/window_state/file_operation_controller/operations.rs`）へ
//! 集約した:
//!
//! - `state.ui.processing_tasks_count` への**加算**
//! - `state.ui.pending_op_labels.insert(…)`
//!
//! # なぜ実際の Rust パーサーを使うか
//!
//! `grep` だと doc コメントの中の `processing_tasks_count += 1` まで数えてしまい、逆に
//! 呼び出しが複数行へ折れた形は取りこぼす。囲っている関数を知る必要もある——「畳まれて
//! いるか」は**関数の粒度**で決まるからで、`saturating_sub` による減算や
//! `pending_op_labels.remove` のような似て非なる操作、名前が似ているだけの別フィールドは
//! 拾ってはいけない。`syn` の AST なら書き方の揺れに依らず両方が同時に取れる
//! （`tests/transfer_convergence_test.rs` #1916 と同じ判断）。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// 検査対象。ジョブ投入の記帳はすべてこの下にある。
const SRC_DIR: &str = "src";

/// 記帳が集約されているべき唯一の場所。
const CONVERGENCE_FILE: &str =
    "src/presentation/windows/window_state/file_operation_controller/operations.rs";
const CONVERGENCE_FUNCTION: &str = "record_job_submission";

/// 記帳の合流点は 1 つだけであること。
///
/// **落ちる条件**: 4 本目の独自投入経路が生えた、または畳みが元へ戻った。
#[test]
fn the_submission_bookkeeping_lives_in_exactly_one_function() {
    let found = collect_bookkeeping();
    let locations: BTreeSet<(String, String)> = found
        .into_iter()
        .map(|entry| (entry.file, entry.function))
        .collect();

    assert_eq!(
        locations,
        BTreeSet::from([(
            CONVERGENCE_FILE.to_string(),
            CONVERGENCE_FUNCTION.to_string()
        )]),
        "ジョブ投入の記帳（processing_tasks_count の加算 / pending_op_labels.insert）が\n\
         `FileOperationController::record_job_submission` 以外にある（#2018）。\n\
         `FileOperationController::record_job_submission` へ寄せること。寄せられない理由が\n\
         あるならこのテストの一覧へ足し、`record_job_submission` の doc コメントにも理由を\n\
         書くこと。**畳まないとジョブ一覧（#2019）からその経路のジョブだけが消える**"
    );
}

/// **書き方の揺れで見落とさない**ことを、書き方を並べた見本で直に測る（陽性対照）。
///
/// これが無いと、上のテストは全ヒットが「対象外」に倒れても緑になる。
#[test]
fn the_scan_finds_the_bookkeeping_regardless_of_how_it_is_written() {
    const SAMPLE: &str = r#"
        impl C {
            /// doc コメントの中の `processing_tasks_count += 1` は拾わない。
            fn one_liner(&mut self) {
                state.ui.processing_tasks_count += 1;
            }

            fn compound_form(&mut self) {
                state.ui.processing_tasks_count = state.ui.processing_tasks_count + 1;
            }

            fn wrapped_insert(&mut self) {
                state.ui.pending_op_labels.insert(
                    id,
                    label,
                );
            }

            fn inside_a_closure(&mut self) {
                // クロージャの中でも、囲っている**関数**の名前で数える。
                with_state(|state| {
                    state.ui.processing_tasks_count += 1;
                });
            }

            fn nested_fn(&mut self) {
                fn inner(state: &mut WindowState) {
                    state.ui.pending_op_labels.insert(id, label);
                }
            }

            fn not_bookkeeping(&mut self) {
                // 減算は拾わない。
                state.ui.processing_tasks_count.saturating_sub(1);
                // remove は insert ではない。
                state.ui.pending_op_labels.remove(&job_id);
                // 名前が似ているだけの別フィールド。
                state.ui.processing_tasks_count_backup += 1;
            }
        }
    "#;

    let found: Vec<String> = parse_bookkeeping(SAMPLE, Path::new("sample.rs"))
        .into_iter()
        .map(|entry| format!("{}:{}", entry.function, entry.kind))
        .collect();

    assert_eq!(
        found,
        vec![
            "compound_form:increment",
            "inner:insert",
            "inside_a_closure:increment",
            "one_liner:increment",
            "wrapped_insert:insert",
        ],
        "1 行・加算の別形・複数行へ折れた insert・クロージャの中・入れ子関数を拾い、\
         doc コメント・減算・remove・別フィールドは拾わないこと"
    );
}

/// 記帳が**実ツリーに実在して 2 件以上**であること（#1663 の「常に真」を作らないための対）。
///
/// 上のテストは集合の一致しか見ないので、収集が 1 件も拾えていない状態でも
/// 「一覧が全部揃わない」という**経路が消えたように見える**赤になりうる。ここが受け持つのは
/// その切り分けで、見本は通るのに実ツリーから取りこぼしている状態
/// （`rust_sources` の除外条件やパス正規化が実コードを外した場合）を単独で赤にする。
#[test]
fn the_bookkeeping_exists_in_the_real_tree() {
    let found = collect_bookkeeping();
    assert!(
        found.len() >= 2,
        "記帳（加算 1 件 + insert 1 件）が実ツリーから見つからない: {} 件しか無い",
        found.len()
    );
}

/// 走査が**製品コードだけ**を見ていること。
///
/// `file_operation_controller.rs` はファイル末尾に `#[cfg(test)] mod tests` を持ち、その中に
/// `state.ui.processing_tasks_count = 2;` がある。ファイル単位の除外だけでは足りないので、
/// `#[cfg(test)]` の付いた `mod` を visitor で降りないようにしている。
#[test]
fn the_scan_covers_production_code_only() {
    let files: BTreeSet<String> = rust_sources(Path::new(SRC_DIR))
        .into_iter()
        .map(|p| p.display().to_string().replace('\\', "/"))
        .collect();

    for included in [
        "src/presentation/windows/window_state/file_operation_controller.rs",
        "src/presentation/windows/window_state/undo_controller.rs",
    ] {
        assert!(
            files.contains(included),
            "製品コードが走査から漏れた: {included}"
        );
    }
    for excluded in [
        "src/presentation/windows/window_state/transfer_report_controller_tests.rs",
        "src/application/job_manager_test/folder_sync_tests.rs",
        "src/domain/virtual_path/tests.rs",
    ] {
        assert!(
            !files.contains(excluded),
            "`#[cfg(test)]` の別ファイルが走査に入っている: {excluded}"
        );
    }
}

/// ジョブ投入経路は動詞ラベル（`state.ui.current_op_label = Some(…)`）を立てること（#2018）。
///
/// 立てないと進捗ダイアログの操作ラベルが**空文字**になる（`build_operation_label` は
/// `pending_op_labels` に無ければ空文字へ落ちる）。ここで数えるのは「新しく動詞を立てる」
/// 代入だけで、降ろしたラベルの立て直し（`= op_label;` のような変数代入）や消費
/// （`.take()`）は対象外——右辺が `Some(…)` の**呼び出し**である形に絞って見分ける。
#[test]
fn every_job_submission_path_sets_an_operation_label() {
    const OPERATIONS: &str =
        "src/presentation/windows/window_state/file_operation_controller/operations.rs";
    const FILE_OPS_PROPERTIES: &str =
        "src/presentation/windows/window_state/file_ops_properties.rs";
    const FILE_VERIFY: &str = "src/presentation/windows/window_state/file_verify_controller.rs";
    const FOLDER_SYNC: &str = "src/presentation/windows/window_state/folder_sync_controller.rs";
    const DUPLICATE_FINDER: &str =
        "src/presentation/windows/window_state/duplicate_finder_controller.rs";
    const FILTERED_DELETE: &str =
        "src/presentation/windows/window_state/file_operation_controller/filtered_delete.rs";
    const SIMILAR_SORT: &str =
        "src/presentation/windows/window_state/file_operation_controller/similar_sort.rs";
    const LIST_EXPORT: &str = "src/presentation/windows/window_state/list_export_controller.rs";
    const FOLDER_COMPARE: &str =
        "src/presentation/windows/window_state/folder_compare_controller.rs";
    const DIFF: &str = "src/presentation/windows/window_state/diff_controller.rs";
    const REMOTE_EDIT: &str = "src/presentation/windows/window_state/remote_edit_controller.rs";
    const REMOTE_OPEN: &str = "src/presentation/windows/window_state/remote_open_controller.rs";
    const CHECKSUM: &str = "src/presentation/windows/window_state/checksum_controller.rs";
    const TEXT_CONVERT: &str = "src/presentation/windows/window_state/text_convert_controller.rs";
    const BULK_CREATE: &str = "src/presentation/windows/window_state/bulk_create_controller.rs";
    const IMAGE_ROTATE: &str = "src/presentation/windows/window_state/image_rotate_controller.rs";

    let found = collect_operation_label_assignments();
    let locations: BTreeSet<(String, String)> = found.into_iter().collect();

    let expected: BTreeSet<(String, String)> = [
        (OPERATIONS, "move_into_created_dir"),
        (OPERATIONS, "submit_confirmed_delete"),
        (OPERATIONS, "open_batch_rename_dialog"),
        (OPERATIONS, "submit_resolved_transfer"),
        (OPERATIONS, "handle_internal_drop"),
        (OPERATIONS, "submit_shortcuts"),
        (OPERATIONS, "handle_external_drop"),
        (OPERATIONS, "submit_clipboard_paste"),
        (OPERATIONS, "submit_virtual_move_delete"),
        // 仮想ごみ箱の復元画面（#2714）の［元に戻す］と［完全に削除］［すべて空にする］。
        (OPERATIONS, "submit_virtual_trash_restore"),
        (OPERATIONS, "submit_virtual_trash_discard"),
        // 登録フォルダーへの転送の投入は、一覧ダイアログとカスケード宛先メニュー（#1359）の
        // 共通部へ移った。
        (OPERATIONS, "finish_registered_transfer"),
        (OPERATIONS, "submit_duplicate"),
        (OPERATIONS, "open_partial_extract"),
        // フォルダーの中身を引き上げ（#1439）。宛先がカレント固定の移動で、入口が別。
        (OPERATIONS, "handle_lift_contents"),
        // #2018 で新設した 9 経路。
        (OPERATIONS, "open_create_dir"),
        (OPERATIONS, "handle_create_file"),
        (OPERATIONS, "handle_create_from_template"),
        // スマートペースト（#1367）。テンプレート作成と同じジョブを、貼り付けの動詞で立てる。
        (OPERATIONS, "paste_clipboard_content"),
        (OPERATIONS, "submit_single_rename"),
        (OPERATIONS, "submit_compress"),
        (OPERATIONS, "open_whole_archive_extract"),
        (OPERATIONS, "open_split_dialog"),
        (OPERATIONS, "open_join_dialog"),
        (OPERATIONS, "handle_restore_all_items"),
        // リンク作成（#1342）。宛先入力ダイアログの配送先が投入する。
        (OPERATIONS, "open_create_links"),
        // 一括フォルダー作成（#1365）。振り分けた入口はここへ合流して投入する。
        (OPERATIONS, "submit_create_dirs"),
        // フォルダー構造のコピー（#1365）。読み取りのみの走査ジョブを入口が直接投入する。
        (OPERATIONS, "handle_copy_dir_tree"),
        (FILE_OPS_PROPERTIES, "open_attribute_change"),
        (FILE_OPS_PROPERTIES, "submit_timestamp_change"),
        // ブロックの解除（#1373）。確認あり／なし両方の入口がここへ合流して投入する。
        (FILE_OPS_PROPERTIES, "start_unblock"),
        (FILE_VERIFY, "start"),
        // #1383 で走査の投入は `submit_scan` へ移った（`start` と「内容も比較」の再走査の合流点）。
        (FOLDER_SYNC, "submit_scan"),
        (FOLDER_SYNC, "open_preview"),
        // #1466 で投入はオプションダイアログを閉じた後の `submit` へ移った（`start` は投函だけ）。
        (DUPLICATE_FINDER, "submit"),
        // 条件付き削除（#2240）の確認前走査。削除そのものは確認後に `submit_confirmed_delete`。
        (FILTERED_DELETE, "handle_delete_filtered"),
        // 似た名前のフォルダーへの自動仕分け（#1368）。プレビューで確定した行を `submit_transfer`
        // へ渡す前に「移動」「コピー」を立てる（`submit_resolved_transfer` と同じ役）。
        (SIMILAR_SORT, "finish_similar_sort"),
        // 一覧エクスポート（#1366）。オプションと保存先を選んだ配送先がここへ合流して投入する。
        (LIST_EXPORT, "submit"),
        // フォルダー比較マークの内容比較（#1349）。「内容が一致」を選んで組があるときだけ投入する。
        (FOLDER_COMPARE, "start_content_compare"),
        // 差分ツール用の取得（#1382）。リモートの側があるときだけ投入する（ローカル同士は即起動）。
        (DIFF, "request_remote"),
        // リモートファイルの編集（#1458）。取得は `E` の判定がリモート編集を返したとき、
        // 書き戻しは確認に［はい］と答えたとき（編集した項目そのものへ書くジョブを直に投入する）。
        (REMOTE_EDIT, "start"),
        (REMOTE_EDIT, "upload"),
        // シェルでもブラウザーでも開けない FS のファイルを開く（#2880）。`open_directly` が
        // 取得できるリモートと判定したときだけ、読み取り専用のコピーへの取得を投入する。
        (REMOTE_OPEN, "start"),
        // チェックサムファイル（#1391）。作成はオプションダイアログを閉じた配送先が `submit_create`
        // へ合流して投入し、検証は入口が直接投入する。
        (CHECKSUM, "submit_create"),
        (CHECKSUM, "start_verify"),
        // テキストの文字コード変換（#1369）。判定は入口が `submit_analyze` で投入し、変換は
        // ダイアログを閉じた配送先が `submit_convert` で投入する。
        (TEXT_CONVERT, "submit_analyze"),
        (TEXT_CONVERT, "submit_convert"),
        // ファイル一括作成（#2678）。ダイアログを閉じた配送先が `submit` へ合流して投入する。
        (BULK_CREATE, "submit"),
        // 画像の回転（#2016）。前向き・再エンコードの確認からの頼み直しが `submit` へ合流して投入する。
        (IMAGE_ROTATE, "submit"),
    ]
    .into_iter()
    .map(|(file, function)| (file.to_string(), function.to_string()))
    .collect();

    assert_eq!(
        locations, expected,
        "ジョブ投入経路を足したら、進捗ダイアログと（#2019 の）ジョブ一覧に出す動詞ラベルも\n\
         一緒に立てること。立てないと進捗ダイアログの操作ラベルが空文字になる（#2018）。"
    );
}

/// **書き方の揺れで見落とさない**ことを、書き方を並べた見本で直に測る（陽性対照）。
///
/// 単純な `Some(...)` 代入と三項の `Some(if ... else ...)` は拾い、降ろしたラベルの
/// 立て直し（変数代入）と `take()` による消費は拾わないこと。
#[test]
fn the_label_scan_finds_assignments_regardless_of_how_they_are_written() {
    const SAMPLE: &str = r#"
        impl C {
            fn sets_a_plain_label(&mut self) {
                state.ui.current_op_label = Some(crate::fl!("progress-operation-copy"));
            }

            fn sets_a_ternary_label(&mut self) {
                state.ui.current_op_label = Some(if is_move {
                    crate::fl!("progress-operation-move")
                } else {
                    crate::fl!("progress-operation-copy")
                });
            }

            fn restores_a_lowered_label(&mut self) {
                // 降ろしたラベルの立て直しは「新しく立てる」ではないので拾わない。
                state.ui.current_op_label = op_label;
            }

            fn consumes_the_label(&mut self) {
                // take() は消費であって設定ではない。
                let _ = state.ui.current_op_label.take();
            }
        }
    "#;

    let found: Vec<String> = parse_operation_label_assignments(SAMPLE, Path::new("sample.rs"))
        .into_iter()
        .map(|(_, function)| function)
        .collect();

    assert_eq!(
        found,
        vec![
            "sets_a_plain_label".to_string(),
            "sets_a_ternary_label".to_string(),
        ],
        "単純な `Some(...)` 代入と三項の `Some(if ... )` は拾い、ラベルの立て直し（変数代入）と\
         `take()` による消費は拾わないこと"
    );
}

/// `state.ui.current_op_label = Some(…)` を囲っている関数ごとに集める（file, function）。
fn collect_operation_label_assignments() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("ソースを読めること");
        out.extend(parse_operation_label_assignments(&text, &file));
    }
    out.sort();
    out.dedup();
    out
}

fn parse_operation_label_assignments(text: &str, file: &Path) -> Vec<(String, String)> {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} を Rust として解析できない: {e}", file.display()));
    let mut visitor = LabelAssignmentVisitor {
        file: file.display().to_string().replace('\\', "/"),
        stack: Vec::new(),
        found: Vec::new(),
    };
    visitor.visit_file(&ast);
    visitor.found.sort();
    visitor.found.dedup();
    visitor.found
}

struct LabelAssignmentVisitor {
    file: String,
    /// 囲っている関数の名前（入れ子の分だけ積む）。
    stack: Vec<String>,
    found: Vec<(String, String)>,
}

impl LabelAssignmentVisitor {
    fn in_function<F: FnOnce(&mut Self)>(&mut self, name: String, body: F) {
        self.stack.push(name);
        body(self);
        self.stack.pop();
    }
}

/// 式が `Some(…)` の**呼び出し**であること。`.take()`（消費）や、降ろしたラベルの立て直し
/// `= op_label;`（単純な変数代入）と区別するための条件。
fn is_some_call(expr: &syn::Expr) -> bool {
    if let syn::Expr::Call(call) = expr
        && let syn::Expr::Path(path) = call.func.as_ref()
    {
        return path.path.is_ident("Some");
    }
    false
}

impl<'ast> Visit<'ast> for LabelAssignmentVisitor {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_item_fn(v, node));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_impl_item_fn(v, node));
    }

    /// `#[cfg(test)]` のモジュールは辿らない（`BookkeepingVisitor` と同じ理由）。
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.attrs.iter().any(is_cfg_test) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
        syn::visit::visit_expr_assign(self, node);

        if field_member_name(&node.left).as_deref() == Some("current_op_label")
            && is_some_call(&node.right)
        {
            let function = self
                .stack
                .last()
                .cloned()
                .unwrap_or_else(|| "<関数の外>".into());
            self.found.push((self.file.clone(), function));
        }
    }
}

/// 記帳の 1 か所。
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Bookkeeping {
    /// リポジトリルートからの相対パス（区切りは `/`）。
    file: String,
    /// 囲っている関数の名前。
    function: String,
    /// `increment`（`processing_tasks_count` への加算）か `insert`
    /// （`pending_op_labels.insert`）か。
    kind: &'static str,
}

fn collect_bookkeeping() -> Vec<Bookkeeping> {
    let mut out = Vec::new();
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("ソースを読めること");
        out.extend(parse_bookkeeping(&text, &file));
    }
    out.sort();
    out
}

/// `syn` の AST から、記帳の 2 種類を囲っている関数ごとに拾う。
///
/// **構文エラーは黙って飛ばさない。** 読めないファイルを skip すると、そのファイルに入った
/// 新しい投入経路が検査対象から消えたまま緑になる。
fn parse_bookkeeping(text: &str, file: &Path) -> Vec<Bookkeeping> {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} を Rust として解析できない: {e}", file.display()));
    let mut visitor = BookkeepingVisitor {
        file: file.display().to_string().replace('\\', "/"),
        stack: Vec::new(),
        found: Vec::new(),
    };
    visitor.visit_file(&ast);
    visitor.found.sort();
    visitor.found
}

struct BookkeepingVisitor {
    file: String,
    /// 囲っている関数の名前（入れ子の分だけ積む）。
    stack: Vec<String>,
    found: Vec<Bookkeeping>,
}

impl BookkeepingVisitor {
    fn in_function<F: FnOnce(&mut Self)>(&mut self, name: String, body: F) {
        self.stack.push(name);
        body(self);
        self.stack.pop();
    }

    fn note(&mut self, kind: &'static str) {
        let function = self
            .stack
            .last()
            .cloned()
            .unwrap_or_else(|| "<関数の外>".into());
        self.found.push(Bookkeeping {
            file: self.file.clone(),
            function,
            kind,
        });
    }
}

/// 式が `….processing_tasks_count` の形（末尾の field access）であること。
fn is_processing_tasks_count_field(expr: &syn::Expr) -> bool {
    field_member_name(expr).as_deref() == Some("processing_tasks_count")
}

/// 式が `….pending_op_labels` の形（末尾の field access）であること。
fn is_pending_op_labels_field(expr: &syn::Expr) -> bool {
    field_member_name(expr).as_deref() == Some("pending_op_labels")
}

fn field_member_name(expr: &syn::Expr) -> Option<String> {
    if let syn::Expr::Field(field) = expr
        && let syn::Member::Named(ident) = &field.member
    {
        return Some(ident.to_string());
    }
    None
}

impl<'ast> Visit<'ast> for BookkeepingVisitor {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_item_fn(v, node));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        let name = node.sig.ident.to_string();
        self.in_function(name, |v| syn::visit::visit_impl_item_fn(v, node));
    }

    /// `#[cfg(test)]` のモジュールは辿らない。テストが直に触るのは当然で、数えると一覧が
    /// テストの都合で膨らむ。**製品コードの経路だけを縛る。**
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.attrs.iter().any(is_cfg_test) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    /// `processing_tasks_count += 1` の形（`ExprBinary` の複合代入演算子）。
    fn visit_expr_binary(&mut self, node: &'ast syn::ExprBinary) {
        syn::visit::visit_expr_binary(self, node);

        if matches!(node.op, syn::BinOp::AddAssign(_))
            && is_processing_tasks_count_field(&node.left)
        {
            self.note("increment");
        }
    }

    /// `processing_tasks_count = processing_tasks_count + 1` の形（加算の別形）。
    fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
        syn::visit::visit_expr_assign(self, node);

        if is_processing_tasks_count_field(&node.left)
            && let syn::Expr::Binary(rhs) = node.right.as_ref()
            && matches!(rhs.op, syn::BinOp::Add(_))
        {
            self.note("increment");
        }
    }

    /// `pending_op_labels.insert(…)` の形。
    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        syn::visit::visit_expr_method_call(self, node);

        if node.method == "insert" && is_pending_op_labels_field(&node.receiver) {
            self.note("insert");
        }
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

/// `dir` 配下の**製品コードの** `.rs` を集める。`tests/transfer_convergence_test.rs` と同じ
/// 3 通りの置き方（`<module>/tests.rs` / `*_tests.rs` / `*_test/` ディレクトリ）を外す。
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("{} を読めない: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("ディレクトリ項目").path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if path.is_dir() {
            if name.ends_with("_test") || name.ends_with("_tests") {
                continue;
            }
            out.extend(rust_sources(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            if name == "tests.rs" || name.ends_with("_tests.rs") || name.ends_with("_test.rs") {
                continue;
            }
            out.push(path);
        }
    }
    out
}
