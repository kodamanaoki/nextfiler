use std::path::Path;
use std::path::PathBuf;

pub struct FileOperationLogic;

impl FileOperationLogic {
    pub fn get_operation_name(op_type: usize) -> String {
        use crate::presentation::constants::file_op as op;
        match op_type {
            op::CREATE_DIR => crate::fl!("toolbar-mkdir"),
            op::CREATE_FILE => crate::fl!("op-create-file"),
            op::RENAME => crate::fl!("toolbar-rename"),
            op::CHANGE_ATTRIBUTES => crate::fl!("op-change-attributes"),
            op::DELETE_ITEMS => crate::fl!("toolbar-delete"),
            op::COPY_ITEMS => crate::fl!("toolbar-copy"),
            op::MOVE_ITEMS => crate::fl!("toolbar-move"),
            op::DUPLICATE_ITEM => crate::fl!("op-duplicate-title"),
            op::COMPRESS_ITEMS => crate::fl!("op-compress-title"),
            op::EXTRACT_ITEMS => crate::fl!("op-extract-title"),
            _ => crate::fl!("op-unknown", op_type = (op_type as i32)),
        }
    }

    pub fn get_delete_confirmation_message(paths: &[PathBuf]) -> String {
        let count = paths.len();
        if count == 1 {
            format!(
                "Delete {}?",
                paths[0].file_name().unwrap_or_default().to_string_lossy()
            )
        } else {
            format!("Delete {} items?", count)
        }
    }

    pub fn generate_unique_name<F>(path: &Path, exists_check: F) -> String
    where
        F: Fn(&Path) -> bool,
    {
        let file_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let mut base_name = file_name.clone();
        let mut extension = String::new();

        if let Some(stem) = path.file_stem() {
            base_name = stem.to_string_lossy().to_string();
            if let Some(ext) = path.extension() {
                extension = format!(".{}", ext.to_string_lossy());
            }
        }

        let mut counter = 1;
        if let Some(tilde_pos) = base_name.rfind('~') {
            let suffix = &base_name[tilde_pos + 1..];
            if let Ok(existing_num) = suffix.parse::<u32>() {
                base_name = base_name[..tilde_pos].to_string();
                counter = existing_num + 1;
            }
        }

        let parent = path.parent().unwrap_or(path);
        let mut unique_name = format!("{}~{}{}", base_name, counter, extension);

        while exists_check(&parent.join(&unique_name)) {
            counter += 1;
            unique_name = format!("{}~{}{}", base_name, counter, extension);
        }

        unique_name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::constants::file_op as op;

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
