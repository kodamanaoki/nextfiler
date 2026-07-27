use crate::domain::file_system::FileSystem;
use std::path::Path;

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
            op::RESTORE_ITEMS => crate::fl!("op-restore-title"),
            op::APPLY_VIEW_PROPS => crate::fl!("progress-operation-apply-viewprops"),
            op::SYNC_SCAN => crate::fl!("progress-operation-sync-scan"),
            op::SYNC_APPLY => crate::fl!("progress-operation-sync-apply"),
            _ => crate::fl!("op-unknown", op_type = (op_type as i32)),
        }
    }

    /// 新規ファイルの一意名を `New File` / `New File (2)` … の規則で解決する（#541）。
    ///
    /// 旧 `CreateFileJob` 内のループを presentation 側へ移したもの。生成名を投入前に確定させ、
    /// Undo（生成物の削除）が対象を特定できるようにする。`exists(name)` は当該フォルダー直下に
    /// その名前が既に存在すれば `true` を返す（FS 能力に応じてパスベース／実 id 照合を使い分ける。#774）。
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

    /// フォルダー `dir` 直下に名前 `name` が既に存在するかを、FS 能力に応じて判定する。
    ///
    /// フラットID系クラウド(Box/GD)は `dir.join(name)` が有効な id にならず `exists` が常に
    /// false を返すため、既存同名を検知できず新規作成が 409 になる（#774）。書き込み能力があれば
    /// `resolve_existing`（フラットIDは子を列挙して名前一致で実 id を解決）で判定し、未対応
    /// （`None` かつ書き込み前 create 不要＝階層パス系）や能力なしの FS は従来の
    /// `exists(dir.join(name))` にフォールバックする。
    pub fn name_exists(fs: &dyn FileSystem, dir: &Path, name: &str) -> bool {
        if let Some(w) = fs.as_writable() {
            match w.resolve_existing(dir, name) {
                Ok(Some(_)) => return true,
                Ok(None) if w.requires_create_before_write() => return false,
                _ => {}
            }
        }
        fs.exists(&dir.join(name))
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
    fn test_name_exists_flat_id_cloud_detects_existing() {
        // #774: フラットID系(Box/GD)は `exists` が合成パスを引けず常に false になるが、
        // `resolve_existing` で既存同名を検知できること（旧実装は検知漏れ→409）。
        use crate::tests::mocks::MockFileSystem;
        let fs = MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["New File"]);
        let dir = Path::new("box://0");
        assert!(FileOperationLogic::name_exists(&fs, dir, "New File"));
        assert!(!FileOperationLogic::name_exists(&fs, dir, "New File (2)"));
    }

    #[test]
    fn test_resolve_new_file_name_flat_id_cloud_auto_numbering() {
        // #774: フラットID系で既存 "New File" があれば "New File (2)" へ採番されること。
        use crate::tests::mocks::MockFileSystem;
        let fs = MockFileSystem::new(vec![]).with_flat_id_children("box://0", vec!["New File"]);
        let dir = Path::new("box://0").to_path_buf();
        let name = FileOperationLogic::resolve_new_file_name(|n| {
            FileOperationLogic::name_exists(&fs, &dir, n)
        });
        assert_eq!(name, "New File (2)");
    }

    #[test]
    fn test_name_exists_hierarchical_fallback_to_exists() {
        // 階層系(ローカル/Dropbox/SMB): `resolve_existing` はデフォルト None・書き込み前 create 不要
        // のため、従来どおり `exists(dir.join(name))` にフォールバックすること。
        use crate::tests::mocks::MockFileSystem;
        let fs = MockFileSystem::new(vec!["C:/dir/New File"]);
        let dir = Path::new("C:/dir");
        assert!(FileOperationLogic::name_exists(&fs, dir, "New File"));
        assert!(!FileOperationLogic::name_exists(&fs, dir, "Other"));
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
