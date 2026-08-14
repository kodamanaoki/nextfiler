//! ペイン制御の共有基盤（#889）。
//!
//! かつてこのファイルはナビ・列挙・表示・監視・バー更新など複数の関心軸を単一の
//! `PaneController` に同居させていたが、関心軸ごとに別コントローラーへ分割した:
//! [`NavigationController`] / [`DirectoryListingController`] / [`RolesController`] /
//! [`DirWatcherController`] / [`StatusUiController`] / [`ViewSettingsController`] /
//! [`PaneLifecycleController`]。
//!
//! ここに残るのは、それらが共有する借用ヘルパ [`PaneController::with_pane_mut`] のみ。
//!
//! [`NavigationController`]: super::NavigationController
//! [`DirectoryListingController`]: super::DirectoryListingController
//! [`RolesController`]: super::RolesController
//! [`DirWatcherController`]: super::DirWatcherController
//! [`StatusUiController`]: super::StatusUiController
//! [`ViewSettingsController`]: super::ViewSettingsController
//! [`PaneLifecycleController`]: super::PaneLifecycleController

use super::WindowState;
use crate::domain::error::AppError;
use crate::presentation::components::pane::Pane;

pub struct PaneController;

impl PaneController {
    /// 指定ペインを可変借用してクロージャ `f` を適用する共有ヘルパ。存在しないペイン index は
    /// `AppError::PathNotFound` にする。分割後の各コントローラー（ナビゲーション等）が共有する基盤。
    pub(crate) fn with_pane_mut<T, F>(
        state: &mut WindowState,
        pane_index: usize,
        f: F,
    ) -> Result<T, AppError>
    where
        F: FnOnce(&mut Pane) -> Result<T, AppError>,
    {
        state
            .ui
            .pane_manager
            .panes
            .get_mut(pane_index)
            .ok_or_else(|| AppError::PathNotFound("Pane not found".to_string()))
            .and_then(f)
    }
}
