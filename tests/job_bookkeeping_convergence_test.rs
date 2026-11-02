//! Counts the places that **book a job submission into the UI** and pins down that no route that
//! bypasses the merge point has sprouted (#2018).
//!
//! The doc comment of `with_job_manager_history` long said "every file-operation job goes through
//! here", but measurement showed that was false. The 4 lines that book a job submission into the UI
//! (`processing_tasks_count += 1` / `pending_op_labels.insert` / `update_status_bar` /
//! `refresh_progress_dialog_labels`) were in 3 places in production, and the latter 2 (applying the
//! view settings of a subtree / submitting an Undo or Redo) had copied the same cleanup by hand.
//! Unless they are folded into one, only a running Undo and a running view-settings application
//! vanish from the job list (#2019).
//!
//! The 2 kinds of bookkeeping counted here were consolidated into the following merge point,
//! [`FileOperationController::record_job_submission`]
//! (`src/presentation/windows/window_state/file_operation_controller/operations.rs`):
//!
//! - the **increment** of `state.ui.processing_tasks_count`
//! - `state.ui.pending_op_labels.insert(…)`
//!
//! # Why use a real Rust parser
//!
//! `grep` would also count the `processing_tasks_count += 1` inside a doc comment, and conversely
//! would miss a call that is wrapped over several lines. The enclosing function must also be known
//! — "is it folded" is decided at the **granularity of a function**, and a look-alike operation
//! such as a subtraction by `saturating_sub` or `pending_op_labels.remove`, or a different field
//! whose name merely resembles it, must not be picked up. With the AST of `syn`, both are obtained
//! at once regardless of how it is written (the same judgment as
//! `tests/transfer_convergence_test.rs`,
//! #1916).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::Visit;

/// The scan target. All the bookkeeping of job submission is under it.
const SRC_DIR: &str = "src";

/// The only place where the bookkeeping should be consolidated.
const CONVERGENCE_FILE: &str =
    "src/presentation/windows/window_state/file_operation_controller/operations.rs";
const CONVERGENCE_FUNCTION: &str = "record_job_submission";

/// The merge point of the bookkeeping is exactly one.
///
/// **Fails when:** a fourth submission route of its own sprouts, or the folding is undone.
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
        "The bookkeeping of job submission (the increment of processing_tasks_count / \
         pending_op_labels.insert) is somewhere other than\n\
         `FileOperationController::record_job_submission` (#2018).\n\
         Move it into `FileOperationController::record_job_submission`. If there is a reason it \
         cannot be moved,\nadd it to the list of this test and write the reason in the doc \
         comment of `record_job_submission` too.\n\
         **Unless it is folded in, only the jobs of that route vanish from the job list (#2019)**"
    );
}

/// It is **not missed because of how it is written**, measured directly with samples that line up
/// the ways of writing (positive control).
///
/// Without this, the test above would stay green even if every hit fell to "out of scope".
#[test]
fn the_scan_finds_the_bookkeeping_regardless_of_how_it_is_written() {
    const SAMPLE: &str = r#"
        impl C {
            /// `processing_tasks_count += 1` inside a doc comment is not picked up.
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
                // Even inside a closure, it is counted under the name of the enclosing **function**.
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
                // A subtraction is not picked up.
                state.ui.processing_tasks_count.saturating_sub(1);
                // remove is not insert.
                state.ui.pending_op_labels.remove(&job_id);
                // A different field whose name is merely similar.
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
        "it should pick up the one-liner, the other form of increment, an insert wrapped over \
         several lines, one inside a closure, and a nested function, and should not pick up a doc \
         comment, a subtraction, a remove or a different field"
    );
}

/// The bookkeeping **really exists in the real tree, 2 or more of it** (the counterpart that keeps
/// the "always true" of #1663 from being produced).
///
/// The test above looks only at the equality of sets, so even when the collection picks up nothing
/// it can go red as "not every one in the list is there", which **looks as if the route vanished**.
/// This test takes charge of that distinction, and turns red by itself in the state where the
/// samples pass but the real tree is missed (when the exclusion conditions or the path
/// normalization of `rust_sources` leave out the real code).
#[test]
fn the_bookkeeping_exists_in_the_real_tree() {
    let found = collect_bookkeeping();
    assert!(
        found.len() >= 2,
        "the bookkeeping (1 increment + 1 insert) was not found in the real tree: only {} found",
        found.len()
    );
}

/// The scan looks at **production code only**.
///
/// `file_operation_controller.rs` has a `#[cfg(test)] mod tests` at the end of the file, and in it
/// there is `state.ui.processing_tasks_count = 2;`. Exclusion per file is not enough, so the
/// visitor is made not to descend into a `mod` marked `#[cfg(test)]`.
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
            "production code dropped out of the scan: {included}"
        );
    }
    for excluded in [
        "src/presentation/windows/window_state/transfer_report_controller_tests.rs",
        "src/application/job_manager_test/folder_sync_tests.rs",
        "src/domain/virtual_path/tests.rs",
    ] {
        assert!(
            !files.contains(excluded),
            "a separate `#[cfg(test)]` file is in the scan: {excluded}"
        );
    }
}

/// A job submission route sets a verb label (`state.ui.current_op_label = Some(…)`) (#2018).
///
/// If it does not, the operation label of the progress dialog becomes an **empty string**
/// (`build_operation_label` falls to an empty string when `pending_op_labels` has none). What is
/// counted here is only the assignment that "newly sets a verb", and putting back a lowered label
/// (a variable assignment such as `= op_label;`) and consuming it (`.take()`) are out of scope — it
/// is told apart by narrowing to the form whose right-hand side is a **call** of `Some(…)`.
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
        // [Restore], [Delete] and [Empty all] of the restore screen of the Virtual Trash (#2714).
        (OPERATIONS, "submit_virtual_trash_restore"),
        (OPERATIONS, "submit_virtual_trash_discard"),
        // The submission of a transfer to a bookmark moved to the part shared by the list dialog
        // and the cascading destination menu (#1359).
        (OPERATIONS, "finish_registered_transfer"),
        (OPERATIONS, "submit_duplicate"),
        (OPERATIONS, "open_partial_extract"),
        // Lift the contents of a folder (#1439). A move whose destination is fixed to the current
        // folder, with a separate entrance.
        (OPERATIONS, "handle_lift_contents"),
        // The 9 routes newly added in #2018.
        (OPERATIONS, "open_create_dir"),
        (OPERATIONS, "handle_create_file"),
        (OPERATIONS, "handle_create_from_template"),
        // Smart paste (#1367). Sets the same job as template creation, with the verb of pasting.
        (OPERATIONS, "paste_clipboard_content"),
        (OPERATIONS, "submit_single_rename"),
        (OPERATIONS, "submit_compress"),
        (OPERATIONS, "open_whole_archive_extract"),
        (OPERATIONS, "open_split_dialog"),
        (OPERATIONS, "open_join_dialog"),
        (OPERATIONS, "handle_restore_all_items"),
        // Link creation (#1342). The delivery destination of the destination-input dialog submits
        // it.
        (OPERATIONS, "open_create_links"),
        // Batch folder creation (#1365). The entrances it dispatched merge here to submit.
        (OPERATIONS, "submit_create_dirs"),
        // Copying a folder structure (#1365). The entrance submits a read-only scan job directly.
        (OPERATIONS, "handle_copy_dir_tree"),
        (FILE_OPS_PROPERTIES, "open_attribute_change"),
        (FILE_OPS_PROPERTIES, "submit_timestamp_change"),
        // Unblock (#1373). The entrances both with and without confirmation merge here to submit.
        (FILE_OPS_PROPERTIES, "start_unblock"),
        (FILE_VERIFY, "start"),
        // In #1383 the submission of the scan moved to `submit_scan` (the merge point of `start`
        // and the rescan for "Compare content (rescans)").
        (FOLDER_SYNC, "submit_scan"),
        (FOLDER_SYNC, "open_preview"),
        // In #1466 the submission moved to `submit` after the options dialog is closed (`start`
        // only posts).
        (DUPLICATE_FINDER, "submit"),
        // The pre-confirmation scan of a conditional delete (#2240). The deletion itself is
        // `submit_confirmed_delete` after the confirmation.
        (FILTERED_DELETE, "handle_delete_filtered"),
        // Automatic sorting into folders with similar names (#1368). Before the rows confirmed in
        // the preview are passed to `submit_transfer`, "Move" or "Copy" is set (the same role as
        // `submit_resolved_transfer`).
        (SIMILAR_SORT, "finish_similar_sort"),
        // List export (#1366). The delivery destination that chose the options and the save
        // location merges here to submit.
        (LIST_EXPORT, "submit"),
        // Content comparison of the folder comparison marks (#1349). Submitted only when "Files
        // with identical contents (reads files)" is chosen and there is a group.
        (FOLDER_COMPARE, "start_content_compare"),
        // Fetch for the diff tool (#1382). Submitted only when there is a remote side (two local
        // ones launch immediately).
        (DIFF, "request_remote"),
        // Editing a remote file (#1458). The fetch is when the judgment of `E` returned remote
        // editing, and the write-back is when the confirmation was answered [Yes] (a job that
        // writes to the edited item itself is submitted directly).
        (REMOTE_EDIT, "start"),
        (REMOTE_EDIT, "upload"),
        // Opening a file of a file system that neither the shell nor the browser can open (#2880).
        // Only when `open_directly` judges it a remote that can be fetched, the fetch into a
        // read-only copy is submitted.
        (REMOTE_OPEN, "start"),
        // Checksum file (#1391). Creation is submitted by the delivery destination that closed the
        // options dialog, merging into `submit_create`, and verification is submitted directly by
        // the entrance.
        (CHECKSUM, "submit_create"),
        (CHECKSUM, "start_verify"),
        // Text encoding conversion (#1369). The detection is submitted by the entrance with
        // `submit_analyze`, and the conversion by the delivery destination that closed the dialog
        // with `submit_convert`.
        (TEXT_CONVERT, "submit_analyze"),
        (TEXT_CONVERT, "submit_convert"),
        // Batch file creation (#2678). The delivery destination that closed the dialog merges into
        // `submit` to submit.
        (BULK_CREATE, "submit"),
        // Image rotation (#2016). The re-request from the confirmation of forward-facing /
        // re-encoding merges into `submit` to submit.
        (IMAGE_ROTATE, "submit"),
    ]
    .into_iter()
    .map(|(file, function)| (file.to_string(), function.to_string()))
    .collect();

    assert_eq!(
        locations, expected,
        "When you add a job submission route, also set the verb label shown in the progress dialog \
         and in the job list (of #2019)\n\
         together. If it is not set, the operation label of the progress dialog becomes an empty \
         string (#2018)."
    );
}

/// It is **not missed because of how it is written**, measured directly with samples that line up
/// the ways of writing (positive control).
///
/// A plain `Some(...)` assignment and a ternary `Some(if ... else ...)` are picked up; putting back
/// a lowered label (a variable assignment) and consuming it with `take()` are not.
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
                // Restoring a label that was taken down is not "setting a new one", so it is not picked up.
                state.ui.current_op_label = op_label;
            }

            fn consumes_the_label(&mut self) {
                // take() consumes; it does not set.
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
        "it should pick up a plain `Some(...)` assignment and a ternary `Some(if ... )`, and \
         should not pick up putting back a label (a variable assignment) or consuming it with `take()`"
    );
}

/// Collects `state.ui.current_op_label = Some(…)` per enclosing function (file, function).
fn collect_operation_label_assignments() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("the source should be readable");
        out.extend(parse_operation_label_assignments(&text, &file));
    }
    out.sort();
    out.dedup();
    out
}

fn parse_operation_label_assignments(text: &str, file: &Path) -> Vec<(String, String)> {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} cannot be parsed as Rust: {e}", file.display()));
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
    /// The names of the enclosing functions (stacked as deep as the nesting goes).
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

/// The expression is a **call** of `Some(…)`. A condition for telling it apart from `.take()`
/// (consuming) and from putting back a lowered label, `= op_label;` (a plain variable assignment).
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

    /// Does not walk into a `#[cfg(test)]` module (for the same reason as `BookkeepingVisitor`).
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
                .unwrap_or_else(|| "<outside a function>".into());
            self.found.push((self.file.clone(), function));
        }
    }
}

/// One place of bookkeeping.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Bookkeeping {
    /// The path relative to the repository root (separated by `/`).
    file: String,
    /// The name of the enclosing function.
    function: String,
    /// Whether it is `increment` (the increment of `processing_tasks_count`) or `insert`
    /// (`pending_op_labels.insert`).
    kind: &'static str,
}

fn collect_bookkeeping() -> Vec<Bookkeeping> {
    let mut out = Vec::new();
    for file in rust_sources(Path::new(SRC_DIR)) {
        let text = fs::read_to_string(&file).expect("the source should be readable");
        out.extend(parse_bookkeeping(&text, &file));
    }
    out.sort();
    out
}

/// Picks up the 2 kinds of bookkeeping from the AST of `syn`, per enclosing function.
///
/// **A syntax error is not skipped silently.** If a file that cannot be read were skipped, a new
/// submission route that entered that file would vanish from the scan target and stay green.
fn parse_bookkeeping(text: &str, file: &Path) -> Vec<Bookkeeping> {
    let ast = syn::parse_file(text)
        .unwrap_or_else(|e| panic!("{} cannot be parsed as Rust: {e}", file.display()));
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
    /// The names of the enclosing functions (stacked as deep as the nesting goes).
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
            .unwrap_or_else(|| "<outside a function>".into());
        self.found.push(Bookkeeping {
            file: self.file.clone(),
            function,
            kind,
        });
    }
}

/// The expression has the form `….processing_tasks_count` (a trailing field access).
fn is_processing_tasks_count_field(expr: &syn::Expr) -> bool {
    field_member_name(expr).as_deref() == Some("processing_tasks_count")
}

/// The expression has the form `….pending_op_labels` (a trailing field access).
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

    /// Does not walk into a `#[cfg(test)]` module. It is natural for tests to touch it directly,
    /// and counting them would swell the list for the convenience of the tests. **Only the routes
    /// of production code are pinned down.**
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if node.attrs.iter().any(is_cfg_test) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    /// The form `processing_tasks_count += 1` (the compound assignment operator of `ExprBinary`).
    fn visit_expr_binary(&mut self, node: &'ast syn::ExprBinary) {
        syn::visit::visit_expr_binary(self, node);

        if matches!(node.op, syn::BinOp::AddAssign(_))
            && is_processing_tasks_count_field(&node.left)
        {
            self.note("increment");
        }
    }

    /// The form `processing_tasks_count = processing_tasks_count + 1` (the other form of
    /// increment).
    fn visit_expr_assign(&mut self, node: &'ast syn::ExprAssign) {
        syn::visit::visit_expr_assign(self, node);

        if is_processing_tasks_count_field(&node.left)
            && let syn::Expr::Binary(rhs) = node.right.as_ref()
            && matches!(rhs.op, syn::BinOp::Add(_))
        {
            self.note("increment");
        }
    }

    /// The form `pending_op_labels.insert(…)`.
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

/// Collects the **production-code** `.rs` files under `dir`. Leaves out the same 3 ways of placing
/// tests as `tests/transfer_convergence_test.rs` (`<module>/tests.rs` / `*_tests.rs` / a `*_test/`
/// directory).
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let entries =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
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
