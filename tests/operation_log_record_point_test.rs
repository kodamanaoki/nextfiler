//! Pins that the persistent operation log (#1449) has **exactly two record points**.
//!
//! `FileOperationController::handle_file_op_complete` posts the record one entry at a time, from
//! the same material it pushes into the in-session history (#2020). That there is exactly one
//! such place for jobs is the basis for "every mutating job that went through `JobManager` is
//! recorded, and none is recorded twice" (the only production delivery destination of the
//! completion notification is there, and the subjects are declared by the job itself with
//! `log_subjects()`).
//!
//! The second is `FileOperationController::run_recycle_bin_shell_op` (#3030): the three Recycle
//! Bin operations the shell runs synchronously (restore and delete of the selection, emptying)
//! have no job and so no completion notification, and they all merge in that one function (#3047).
//! A third place is a route that passes through neither merge point, and fails here.
//!
//! Writing it in prose alone cannot protect it — deleting the recording line makes not a single
//! other test fail (the repository's tests hit the writer directly; the pattern measured in
//! #1411). So this scans the AST and counts where in the production code the 2 stages of the
//! record are: `record_completed_job(…)`, which the record point calls, and the writer's
//! `.record_configured(…)`, which only that calls. `record_with`, which passes the count
//! directly, is a private method of the writer, so a second place cannot be made from outside. The
//! reason for using `syn` is the same as in `tests/job_bookkeeping_convergence_test.rs` (it does
//! not pick up spellings inside doc comments, and does not miss calls folded across lines).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

const SRC_DIR: &str = "src";

/// The record point of jobs: the merge point of the completion notification.
const RECORD_FILE: &str = "src/presentation/windows/window_state/file_operation_controller.rs";
const RECORD_FUNCTION: &str = "handle_file_op_complete";

/// The record point of the shell-run Recycle Bin operations (#3030): their merge point (#3047).
const SHELL_RECORD_FILE: &str =
    "src/presentation/windows/window_state/file_operation_controller/operations.rs";
const SHELL_RECORD_FUNCTION: &str = "run_recycle_bin_shell_op";

/// The only entry that calls the writer (a seam that tests can swap out).
const SEAM_FILE: &str = "src/presentation/components/operation_log.rs";
const SEAM_FUNCTION: &str = "record_completed_job";

/// The definition of the writer itself (`record_configured` calls `record`) is not counted.
const WRITER_FILE: &str = "src/infrastructure/operation_log_repository.rs";

/// **Fails when**: a record point is gone (no mutating job, or no shell-run Recycle Bin operation,
/// is recorded any more), or a third place has sprung up (the same operation is recorded twice / a
/// record enters from a route that passes through neither merge point).
#[test]
fn the_operation_log_is_recorded_in_exactly_two_functions() {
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
                "record_completed_job".to_string(),
                SHELL_RECORD_FILE.to_string(),
                SHELL_RECORD_FUNCTION.to_string()
            ),
            (
                "record_configured".to_string(),
                SEAM_FILE.to_string(),
                SEAM_FUNCTION.to_string()
            ),
        ]),
        "the record into the persistent operation log (#1449) (`.record_configured(…)`) is not in\n\
         exactly the two places `FileOperationController::handle_file_op_complete` (jobs) and\n\
         `FileOperationController::run_recycle_bin_shell_op` (shell-run Recycle Bin operations,\n\
         #3030) (the only caller of the writer is `components::operation_log::record_completed_job`).\n\
         Declare the subjects with the job's `log_subjects()` and record at the merge point of the \
         completion notification"
    );
}

/// Positive control: picks up the one-line form, the form folded across lines and the one inside
/// a closure, and does not pick up similar names or doc comments.
#[test]
fn the_scan_finds_record_calls_regardless_of_how_they_are_written() {
    const SAMPLE: &str = r#"
        impl C {
            /// A `writer.record_configured(entry)` inside a doc comment is not picked up.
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
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        out.extend(parse_record_calls(&text, &path));
    }
    out
}

fn parse_record_calls(text: &str, file: &Path) -> Vec<(String, String, String)> {
    let syntax =
        syn::parse_file(text).unwrap_or_else(|e| panic!("cannot parse {}: {e}", file.display()));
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
    /// (which stage, file, enclosing function).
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

    /// `#[cfg(test)]` modules are not walked (only the routes of production code are restricted).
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

    /// The forms `record_completed_job(…)` / `operation_log::record_completed_job(…)` (looked at by
    /// the end of the path).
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

/// The `.rs` files of production code under `dir` (the same exclusion as
/// `tests/job_bookkeeping_convergence_test.rs`).
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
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
