use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};

/// 常に固定の `OverwriteChoice` を返すテスト用 `JobUiDelegate`。
///
/// `cross_fs_copy_items` や cloud FS の競合解決テストで、UI を伴わずに上書き選択を注入する。
pub struct FixedChoiceDelegate(pub OverwriteChoice);

impl JobUiDelegate for FixedChoiceDelegate {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}
