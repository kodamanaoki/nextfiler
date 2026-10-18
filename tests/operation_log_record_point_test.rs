//! 永続操作ログ（#1449）の**記録点が 1 か所である**ことを固定する。
//!
//! 記録は `FileOperationController::handle_file_op_complete` が、セッション内履歴（#2020）へ
//! 積むのと同じ材料で 1 件ずつ投函する。ここが 1 か所であることが「`JobManager` を通った
//! 変更系ジョブはすべて載り、二重には載らない」の根拠になっている（完了通知の本番の配送先は
//! そこだけで、対象はジョブ自身が `log_subjects()` で宣言する）。
//!
//! 散文で書いておくだけでは守れない——記録の行を消しても他のテストは 1 本も落ちない
//! （リポジトリのテストは書き込み口を直に叩いている。#1411 で実測した型）。そこで AST を
//! 走査して、記録の 2 段（記録点が呼ぶ `record_completed_job(…)` と、そこだけが呼ぶ書き込み口の
//! `.record_configured(…)`）が製品コードのどこにあるかを数える。件数を直に渡す `record_with` は
//! 書き込み口の非公開メソッドなので、外から 2 か所目は作れない。`syn` を使う理由は `tests/job_bookkeeping_convergence_test.rs` と同じ
//! （doc コメントの中の綴りを拾わず、複数行へ折れた呼び出しも取りこぼさない）。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

const SRC_DIR: &str = "src";

/// 記録点があるべき唯一の場所。
const RECORD_FILE: &str = "src/presentation/windows/window_state/file_operation_controller.rs";
const RECORD_FUNCTION: &str = "handle_file_op_complete";

/// 書き込み口を呼ぶ唯一の口（テストで差し替えられる縫い目）。
const SEAM_FILE: &str = "src/presentation/components/operation_log.rs";
const SEAM_FUNCTION: &str = "record_completed_job";

/// 書き込み口の定義そのもの（`record_configured` が `record` を呼ぶ）は数えない。
const WRITER_FILE: &str = "src/infrastructure/operation_log_repository.rs";

/// **落ちる条件**: 記録点が消えた（変更系ジョブが 1 件も載らなくなる）、または 2 か所目が
/// 生えた（同じ操作が二重に載る／完了通知を通らない経路から記録が入る）。
#[test]
fn the_operation_log_is_recorded_in_exactly_one_function() {
    let found: BTreeSet<(String, String, String)> = collect_record_calls().into_iter().collect();
    assert_eq!(
        found,
        BTreeSet::from([
            (
                "record_completed_job".to_string(),
                RECORD_FILE.to_string(),
                RECORD_FUNCTION.to_string()
            ),
            (
                "record_configured".to_string(),
                SEAM_FILE.to_string(),
                SEAM_FUNCTION.to_string()
            ),
        ]),
        "永続操作ログ（#1449）への記録（`.record_configured(…)`）が\n\
         `FileOperationController::handle_file_op_complete` の 1 か所ではない\n\
         （書き込み口を呼ぶのは `components::operation_log::record_completed_job` だけ）。\n\
         対象はジョブの `log_subjects()` で宣言し、完了通知の合流点で記録すること"
    );
}

/// 陽性対照: 1 行・複数行へ折れた形・クロージャの中を拾い、doc コメントと似た名前は拾わない。
#[test]
fn the_scan_finds_record_calls_regardless_of_how_they_are_written() {
    const SAMPLE: &str = r#"
        impl C {
            /// doc コメントの中の `writer.record_configured(entry)` は拾わない。
            fn one_liner() {
                OperationLogWriter::global().record_configured(entry);
            }

            fn wrapped() {
                OperationLogWriter::global()
                    .record_configured(
                        entry_from(&completed, origin, subjects),
                    );
            }

            fn inside_a_closure() {
                with(|w| w.record_configured(entry));
            }

            fn not_a_record() {
                w.record_configured_later(entry);
                w.set_max_entries(3);
                record_completed_jobs(entry);
            }

            fn via_the_seam() {
                operation_log::record_completed_job(entry);
                record_completed_job(entry);
            }
        }

        #[cfg(test)]
        mod tests {
            fn in_tests() {
                w.record_configured(entry);
            }
        }
    "#;
    let found: Vec<String> = parse_record_calls(SAMPLE, Path::new("sample.rs"))
        .into_iter()
        .map(|(kind, _, function)| format!("{function}:{kind}"))
        .collect();
    assert_eq!(
        found,
        vec![
            "one_liner:record_configured",
            "wrapped:record_configured",
            "inside_a_closure:record_configured",
            "via_the_seam:record_completed_job",
            "via_the_seam:record_completed_job",
        ]
    );
}

fn collect_record_calls() -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for path in rust_sources(Path::new(SRC_DIR)) {
        let display = path.display().to_string().replace('\\', "/");
        if display == WRITER_FILE {
            continue;
        }
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} を読めない: {e}", path.display()));
        out.extend(parse_record_calls(&text, &path));
    }
    out
}

fn parse_record_calls(text: &str, file: &Path) -> Vec<(String, String, String)> {
    let syntax = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} を構文解析できない: {e}", file.display()));
    let mut visitor = RecordVisitor {
        file: file.display().to_string().replace('\\', "/"),
        function: Vec::new(),
        found: Vec::new(),
    };
    visitor.visit_file(&syntax);
    visitor.found
}

struct RecordVisitor {
    file: String,
    function: Vec<String>,
    /// （どちらの段か, ファイル, 囲っている関数）。
    found: Vec<(String, String, String)>,
}

impl RecordVisitor {
    fn note(&mut self, kind: &str) {
        let function = self.function.first().cloned().unwrap_or_default();
        self.found
            .push((kind.to_string(), self.file.clone(), function));
    }
}

impl<'ast> Visit<'ast> for RecordVisitor {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.function.push(node.sig.ident.to_string());
        syn::visit::visit_item_fn(self, node);
        self.function.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.function.push(node.sig.ident.to_string());
        syn::visit::visit_impl_item_fn(self, node);
        self.function.pop();
    }

    /// `#[cfg(test)]` のモジュールは辿らない（製品コードの経路だけを縛る）。
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.attrs.iter().any(is_cfg_test) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        syn::visit::visit_expr_method_call(self, node);
        if node.method == "record_configured" {
            self.note("record_configured");
        }
    }

    /// `record_completed_job(…)` / `operation_log::record_completed_job(…)` の形（パスの末尾で見る）。
    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        syn::visit::visit_expr_call(self, node);
        if let syn::Expr::Path(path) = node.func.as_ref()
            && path
                .path
                .segments
                .last()
                .is_some_and(|seg| seg.ident == "record_completed_job")
        {
            self.note("record_completed_job");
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

/// `dir` 配下の製品コードの `.rs`（`tests/job_bookkeeping_convergence_test.rs` と同じ除外）。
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
