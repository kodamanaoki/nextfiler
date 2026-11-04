//! The shared foundation of pane control (#889).
//!
//! This file used to house several concerns — navigation, listing, display, watching, bar
//! updates, and so on — in the single `PaneController`, but it has been split into one controller
//! per concern:
//! [`NavigationController`] / [`DirectoryListingController`] / [`RolesController`] /
//! [`DirWatcherController`] / [`StatusUiController`] / [`ViewSettingsController`] /
//! [`PaneLifecycleController`].
//!
//! All that remains here is the borrow helper [`PaneController::with_pane_mut`] that they share.
//!
//! [`NavigationController`]: super::NavigationController
//! [`DirectoryListingController`]: super::DirectoryListingController
//! [`RolesController`]: super::RolesController
//! [`DirWatcherController`]: super::DirWatcherController
//! [`StatusUiController`]: super::StatusUiController
//! [`ViewSettingsController`]: super::ViewSettingsController
//! [`PaneLifecycleController`]: super::PaneLifecycleController

use super::WindowState;
use crate::domain::error::{AppError, ErrorDetail};
use crate::presentation::components::pane::Pane;

pub struct PaneController;

impl PaneController {
    /// A shared helper that mutably borrows the given pane and applies the closure `f`. A pane
    /// index that does not exist becomes `AppError::InternalError`. It is the foundation shared by
    /// the controllers after the split (navigation and others).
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
            .ok_or_else(|| {
                AppError::InternalError(ErrorDetail::with_diagnostic(
                    "error-detail-unexpected-state",
                    "Pane not found",
                ))
            })
            .and_then(f)
    }
}
