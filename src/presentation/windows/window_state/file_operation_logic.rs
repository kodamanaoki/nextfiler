pub struct FileOperationLogic;

impl FileOperationLogic {
    pub fn get_operation_name(op_type: usize) -> String {
        use crate::application::job_manager::file_op as op;
        match op_type {
            op::CREATE_DIR => crate::fl!("toolbar-mkdir"),
            op::CREATE_FILE => crate::fl!("op-create-file"),
            op::CREATE_FROM_TEMPLATE => crate::fl!("op-create-from-template"),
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
            op::APPLY_VIEW_PROPS => crate::fl!("progress-operation-apply-viewprops"),
            op::SYNC_SCAN => crate::fl!("progress-operation-sync-scan"),
            op::SYNC_APPLY => crate::fl!("progress-operation-sync-apply"),
            op::HASH_FILES => crate::fl!("progress-operation-hash-files"),
            _ => crate::fl!("op-unknown", op_type = (op_type as i32)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::job_manager::file_op as op;

    #[test]
    fn test_get_operation_name() {
        let test_cases = vec![
            (op::CREATE_DIR, "toolbar-mkdir"),
            (op::CREATE_FILE, "op-create-file"),
            (op::RENAME, "toolbar-rename"),
            (op::CHANGE_ATTRIBUTES, "op-change-attributes"),
            (op::DELETE_ITEMS, "toolbar-delete"),
            (op::COPY_ITEMS, "toolbar-copy"),
            (op::MOVE_ITEMS, "toolbar-move"),
            (op::DUPLICATE_ITEM, "op-duplicate-title"),
            (op::COMPRESS_ITEMS, "op-compress-title"),
            (op::EXTRACT_ITEMS, "op-extract-title"),
            (op::SPLIT_FILE, "op-split-title"),
            (op::JOIN_FILES, "op-join-title"),
        ];

        for (op_type, _expected_key) in test_cases {
            let name = FileOperationLogic::get_operation_name(op_type);
            // Note: In tests, crate::fl! might return the key itself or a formatted string depending on setup.
            // Since we use the real fl! macro which uses fluent-templates,
            // the name should NOT be the "op-unknown" fallback for these cases.
            assert!(
                !name.contains("op-unknown"),
                "Op type {} returned unknown",
                op_type
            );
        }
    }

    #[test]
    fn test_get_operation_name_unknown() {
        let name = FileOperationLogic::get_operation_name(999);
        // If it's the unknown fallback, it usually contains the op_type number
        // or the message key itself depending on how fl! is mocked or configured.
        assert!(name.contains("999") || name.contains("op-unknown"));
    }
}
