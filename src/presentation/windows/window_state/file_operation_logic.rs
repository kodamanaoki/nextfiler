pub struct FileOperationLogic;

impl FileOperationLogic {
    pub fn get_operation_name(op_type: usize) -> String {
        use crate::application::job_manager::file_op as op;
        match op_type {
            op::CREATE_DIR => crate::fl!("toolbar-mkdir"),
            op::CREATE_DIRS => crate::fl!("toolbar-mkdir"),
            op::CREATE_FILE => crate::fl!("op-create-file"),
            op::CREATE_FROM_TEMPLATE => crate::fl!("op-create-from-template"),
            op::CREATE_FILES_FROM_TEMPLATE => crate::fl!("op-create-files-from-template"),
            op::RENAME => crate::fl!("toolbar-rename"),
            op::BATCH_RENAME => crate::fl!("batch-rename-title"),
            op::CHANGE_ATTRIBUTES => crate::fl!("op-change-attributes"),
            op::DELETE_ITEMS => crate::fl!("toolbar-delete"),
            op::COPY_ITEMS => crate::fl!("toolbar-copy"),
            op::MOVE_ITEMS => crate::fl!("toolbar-move"),
            op::DUPLICATE_ITEM => crate::fl!("op-duplicate-title"),
            op::COMPRESS_ITEMS => crate::fl!("op-compress-title"),
            op::EXTRACT_ITEMS => crate::fl!("op-extract-title"),
            op::SPLIT_FILE => crate::fl!("op-split-title"),
            op::JOIN_FILES => crate::fl!("op-join-title"),
            op::RESTORE_ITEMS => crate::fl!("op-restore-title"),
            // The following 5 used to return `progress-operation-*` ("Applying..."), but this is a
            // place that returns a **noun** — it is used for the error title
            // (`error-title-with-op`) and for the kind in the job history (#2020), and putting a
            // progressive form on a finished row reads as "Applying... | Succeeded"
            // (PR#2065 review P2). The progressive form is kept separately by `OpLabel`, for the
            // progress dialog.
            op::APPLY_VIEW_PROPS => crate::fl!("op-apply-viewprops-title"),
            op::SYNC_SCAN | op::SYNC_APPLY => crate::fl!("sync-preview-title"),
            op::HASH_FILES => crate::fl!("file-verify-title"),
            op::CREATE_CHECKSUM => crate::fl!("op-create-checksum-title"),
            op::VERIFY_CHECKSUMS => crate::fl!("op-verify-checksum-title"),
            op::ANALYZE_TEXT => crate::fl!("op-analyze-text-title"),
            op::CONVERT_TEXT => crate::fl!("op-convert-text-title"),
            op::ROTATE_IMAGES => crate::fl!("op-rotate-images-title"),
            op::DISCARD_VIRTUAL_TRASH => crate::fl!("op-discard-virtual-trash-title"),
            op::FIND_DUPLICATES => crate::fl!("op-find-duplicates-title"),
            op::COLLECT_FILTERED_DELETE => crate::fl!("op-filtered-delete-scan-title"),
            op::EXPORT_LIST => crate::fl!("op-export-list-title"),
            op::COPY_DIR_TREE => crate::fl!("op-copy-dir-tree-title"),
            op::COMPARE_CONTENT => crate::fl!("op-compare-content-title"),
            op::FETCH_FOR_DIFF => crate::fl!("op-fetch-for-diff-title"),
            op::FETCH_FOR_EDIT => crate::fl!("op-fetch-for-edit-title"),
            op::FETCH_FOR_OPEN => crate::fl!("op-fetch-for-open-title"),
            op::EDIT_WRITE_BACK => crate::fl!("op-edit-write-back-title"),
            // The 3 that fell through to unknown even though the user triggers them (#2020). The
            // kind in the job history is looked up from here, so when they fall through the row
            // reads like "Operation(12)".
            op::UPDATE_TIMESTAMPS => crate::fl!("dialog-timestamp-title"),
            op::CREATE_SHORTCUTS => crate::fl!("cmd-create-shortcut"),
            op::CREATE_LINKS => crate::fl!("cmd-create-link"),
            op::UNBLOCK_ITEMS => crate::fl!("op-unblock"),
            // The title of the failure notification when a job on a dedicated route panics
            // (#2646). Only the kinds that raise a notification.
            op::FOLDER_SIZE => crate::fl!("cmd-folder-size"),
            op::RESOLVE_DUPLICATE_NAME => crate::fl!("op-duplicate-title"),
            op::METADATA_SCAN => crate::fl!("cmd-mark-pattern"),
            op::RESOLVE_SHORTCUT => crate::fl!("op-resolve-shortcut-title"),
            _ => crate::fl!("op-unknown", op_type = (op_type as i32)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::file_op as op;

    /// Each operation kind looks up **its own label** (it does not fall through to the unknown
    /// fallback).
    ///
    /// Which key a label came from is checked with [`i18n::resolved_like`] (#1663). A form that
    /// looks up the actual value and the expected value once each would get a translated text for
    /// only one of them if another test initializes `i18n::LOADER` (one per process) between the
    /// two lookups, so the expected value is looked up twice, before and after the production.
    /// It originally checked only `!name.contains("op-unknown")`, but that is **always true once
    /// initialized** (the key never appears in the translated text), so it passes even when the
    /// mapping is swapped.
    #[test]
    fn test_get_operation_name() {
        let test_cases = vec![
            (op::CREATE_DIR, "toolbar-mkdir"),
            (op::CREATE_DIRS, "toolbar-mkdir"),
            (op::CREATE_FILE, "op-create-file"),
            (op::CREATE_FROM_TEMPLATE, "op-create-from-template"),
            (
                op::CREATE_FILES_FROM_TEMPLATE,
                "op-create-files-from-template",
            ),
            (op::RENAME, "toolbar-rename"),
            (op::BATCH_RENAME, "batch-rename-title"),
            (op::CHANGE_ATTRIBUTES, "op-change-attributes"),
            (op::DELETE_ITEMS, "toolbar-delete"),
            (op::COPY_ITEMS, "toolbar-copy"),
            (op::MOVE_ITEMS, "toolbar-move"),
            (op::DUPLICATE_ITEM, "op-duplicate-title"),
            (op::COMPRESS_ITEMS, "op-compress-title"),
            (op::EXTRACT_ITEMS, "op-extract-title"),
            (op::SPLIT_FILE, "op-split-title"),
            (op::JOIN_FILES, "op-join-title"),
            (op::RESTORE_ITEMS, "op-restore-title"),
            (op::APPLY_VIEW_PROPS, "op-apply-viewprops-title"),
            (op::SYNC_SCAN, "sync-preview-title"),
            (op::SYNC_APPLY, "sync-preview-title"),
            (op::HASH_FILES, "file-verify-title"),
            (op::CREATE_CHECKSUM, "op-create-checksum-title"),
            (op::VERIFY_CHECKSUMS, "op-verify-checksum-title"),
            (op::ANALYZE_TEXT, "op-analyze-text-title"),
            (op::CONVERT_TEXT, "op-convert-text-title"),
            (op::ROTATE_IMAGES, "op-rotate-images-title"),
            (op::DISCARD_VIRTUAL_TRASH, "op-discard-virtual-trash-title"),
            (op::FIND_DUPLICATES, "op-find-duplicates-title"),
            (op::COLLECT_FILTERED_DELETE, "op-filtered-delete-scan-title"),
            (op::EXPORT_LIST, "op-export-list-title"),
            (op::COPY_DIR_TREE, "op-copy-dir-tree-title"),
            (op::COMPARE_CONTENT, "op-compare-content-title"),
            (op::FETCH_FOR_DIFF, "op-fetch-for-diff-title"),
            (op::FETCH_FOR_EDIT, "op-fetch-for-edit-title"),
            (op::FETCH_FOR_OPEN, "op-fetch-for-open-title"),
            (op::EDIT_WRITE_BACK, "op-edit-write-back-title"),
            (op::UPDATE_TIMESTAMPS, "dialog-timestamp-title"),
            (op::CREATE_SHORTCUTS, "cmd-create-shortcut"),
            (op::CREATE_LINKS, "cmd-create-link"),
            (op::UNBLOCK_ITEMS, "op-unblock"),
            (op::FOLDER_SIZE, "cmd-folder-size"),
            (op::RESOLVE_DUPLICATE_NAME, "op-duplicate-title"),
            (op::METADATA_SCAN, "cmd-mark-pattern"),
            (op::RESOLVE_SHORTCUT, "op-resolve-shortcut-title"),
        ];

        for (op_type, expected_key) in test_cases {
            crate::infrastructure::i18n::resolved_like(expected_key, || {
                FileOperationLogic::get_operation_name(op_type)
            })
            .unwrap_or_else(|e| panic!("label looked up for op_type={op_type}: {e}"));
        }
    }

    /// An unknown kind falls through to the fallback with the kind number substituted in.
    ///
    /// It substitutes an argument, so it cannot be looked up with [`i18n::resolved_like`]
    /// (argument-less resolution). For the same reason, the expected value is looked up twice,
    /// before and after the production, and a match with either one is accepted (#1663).
    #[test]
    fn test_get_operation_name_unknown() {
        crate::tests::i18n::init_i18n();
        let expected = || crate::fl!("op-unknown", op_type = 999i32);
        let (before, name, after) = (
            expected(),
            FileOperationLogic::get_operation_name(999),
            expected(),
        );
        assert!(
            name == before || name == after,
            "an unknown kind did not fall through to op-unknown: {name:?} (before {before:?} / after {after:?})"
        );
    }
}
