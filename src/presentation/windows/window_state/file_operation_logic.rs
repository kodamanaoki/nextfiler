use std::path::Path;

pub struct FileOperationLogic;

impl FileOperationLogic {
    pub fn get_operation_name(op_type: usize) -> String {
        use crate::application::job_manager::file_op as op;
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
            op::RESTORE_ITEMS => crate::fl!("op-restore-title"),
            _ => crate::fl!("op-unknown", op_type = (op_type as i32)),
        }
    }

    /// 新規ファイルの一意名を `New File` / `New File (2)` … の規則で解決する（#541）。
    ///
    /// 旧 `CreateFileJob` 内のループを presentation 側へ移したもの。生成名を投入前に確定させ、
    /// Undo（生成物の削除）が対象を特定できるようにする。`exists` は `parent.join(name)` の存在を返す。
    pub fn resolve_new_file_name<F>(exists: F) -> String
    where
        F: Fn(&str) -> bool,
    {
        let mut name = "New File".to_string();
        let mut counter = 2;
        while exists(&name) {
            name = format!("New File ({})", counter);
            counter += 1;
        }
        name
    }

    pub fn generate_unique_name<F>(path: &Path, exists_check: F) -> String
    where
        F: Fn(&Path, &str) -> bool,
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

        while exists_check(parent, &unique_name) {
            counter += 1;
            unique_name = format!("{}~{}{}", base_name, counter, extension);
        }

        unique_name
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

    #[test]
    fn test_resolve_new_file_name_no_conflict() {
        // 既存なし → "New File"
        let name = FileOperationLogic::resolve_new_file_name(|_n| false);
        assert_eq!(name, "New File");
    }

    #[test]
    fn test_resolve_new_file_name_with_conflicts() {
        // "New File" と "New File (2)" が既存 → "New File (3)"
        let existing: std::collections::HashSet<&str> =
            ["New File", "New File (2)"].into_iter().collect();
        let name = FileOperationLogic::resolve_new_file_name(|n| existing.contains(n));
        assert_eq!(name, "New File (3)");
    }

    #[test]
    fn test_generate_unique_name_no_conflict() {
        let name = FileOperationLogic::generate_unique_name(
            Path::new("/parent/foo.txt"),
            |_dir, _name| false,
        );
        assert_eq!(name, "foo~1.txt");
    }

    #[test]
    fn test_generate_unique_name_finds_next_free_slot() {
        let existing: std::collections::HashSet<&str> =
            ["foo~1.txt", "foo~2.txt"].into_iter().collect();
        let name =
            FileOperationLogic::generate_unique_name(Path::new("/parent/foo.txt"), |_dir, name| {
                existing.contains(name)
            });
        assert_eq!(name, "foo~3.txt");
    }

    #[test]
    fn test_generate_unique_name_single_existing() {
        let existing: std::collections::HashSet<&str> = ["foo~1.txt"].into_iter().collect();
        let name =
            FileOperationLogic::generate_unique_name(Path::new("/parent/foo.txt"), |_dir, name| {
                existing.contains(name)
            });
        assert_eq!(name, "foo~2.txt");
    }

    #[test]
    fn test_generate_unique_name_input_already_has_tilde() {
        // 入力が既にチルダ連番付き (`foo~1.txt`) の場合は次番号から探索し、
        // 空きが埋まっていれば更に進める。
        let existing: std::collections::HashSet<&str> = ["foo~2.txt"].into_iter().collect();
        let name = FileOperationLogic::generate_unique_name(
            Path::new("/parent/foo~1.txt"),
            |_dir, name| existing.contains(name),
        );
        assert_eq!(name, "foo~3.txt");
    }
}
