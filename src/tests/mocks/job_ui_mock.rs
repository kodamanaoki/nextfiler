use crate::domain::job_ui::{ConflictInfo, JobUiDelegate, OverwriteChoice};

/// A test `JobUiDelegate` that always returns a fixed `OverwriteChoice`.
///
/// Injects an overwrite choice without any UI in the `cross_fs_copy_items` and cloud FS
/// conflict-resolution tests.
pub struct FixedChoiceDelegate(pub OverwriteChoice);

impl JobUiDelegate for FixedChoiceDelegate {
    fn ask_overwrite(&self, _conflict: &ConflictInfo, _multiple: bool) -> OverwriteChoice {
        self.0
    }
}
