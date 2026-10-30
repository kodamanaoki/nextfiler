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
            // 以下 5 つは `progress-operation-*`（「…を適用中...」）を返していたが、ここは
            // **名詞**を返す場所——エラーの題名（`error-title-with-op`）とジョブ履歴（#2020）の
            // 種別に使われ、終わった行に進行形を付けると「適用中... | 成功」と読める
            // （PR#2065 レビュー P2）。進行形は `OpLabel` が進捗ダイアログのために別に持つ。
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
            // 利用者が起こす操作なのに未知へ落ちていた 3 つ（#2020）。ジョブ履歴の種別は
            // ここから引くので、落ちると「操作(12)」のような行になる。
            op::UPDATE_TIMESTAMPS => crate::fl!("dialog-timestamp-title"),
            op::CREATE_SHORTCUTS => crate::fl!("cmd-create-shortcut"),
            op::CREATE_LINKS => crate::fl!("cmd-create-link"),
            op::UNBLOCK_ITEMS => crate::fl!("op-unblock"),
            // 専用経路のジョブが panic したときの失敗通知の題名（#2646）。通知を出す種別だけ。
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

    /// 各操作種別が**自分のラベル**を引くこと（未知フォールバックへ落ちない）。
    ///
    /// どのキーから来ているかは [`i18n::resolved_like`] で見る（#1663）。実値と期待値を
    /// 1 回ずつ引く形は、`i18n::LOADER`（プロセス全体で 1 つ）を別のテストが初期化する瞬間を
    /// 跨ぐと片方だけ訳文になるので、期待値は産出の前後 2 回引く。元は
    /// `!name.contains("op-unknown")` だけを見ていたが、それは**初期化済みだと常に真**
    /// （訳文にキーは現れない）で、対応が入れ替わっていても通る。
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
            .unwrap_or_else(|e| panic!("op_type={op_type} が引くラベル: {e}"));
        }
    }

    /// 未知の種別は種別番号を差し込んだフォールバックへ落ちる。
    ///
    /// 引数を差し込むので [`i18n::resolved_like`]（引数なし解決）では引けない。同じ理由で
    /// 期待値を産出の前後 2 回引き、どちらかと一致すればよいとする（#1663）。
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
            "未知の種別が op-unknown へ落ちていない: {name:?}（前 {before:?} / 後 {after:?}）"
        );
    }
}
